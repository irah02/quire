//! Background jobs that report progress, can be cancelled, and finish on
//! the UI thread.
//!
//! Create and export operations run off the UI thread through [`run`]:
//! interactively they become a Ripplet [`task`] with a progress modal and a
//! Cancel button; from automation (`--run`, MCP) they run on a worker thread
//! and finish synchronously so the command returns its JSON result. Either
//! way the work closure returns plain values, and its `finish` callback runs
//! on the UI thread to open new documents and show toasts.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use pdfcraft_engine::PreparedDocument;
use ripplet::command;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::view::use_theme;

/// The error string a cancelled job returns.
pub const CANCELLED: &str = "cancelled";

/// A new unsaved document a job asks the UI thread to open.
#[derive(Clone)]
pub struct NewDocument {
    /// Its tab name.
    pub name: String,
    /// Its PDF bytes.
    pub bytes: Arc<Vec<u8>>,
    /// Whether to show it in the page organizer grid.
    pub organize: bool,
    /// The success toast shown after it opens.
    pub message: String,
    /// The parsed document, once [`run`] has read `bytes` in the background:
    /// all but the last step of opening it.
    prepared: Arc<Mutex<Option<PreparedDocument>>>,
}

/// What a job produces: JSON for automation, optionally a document to open
/// or a toast to show.
#[derive(Clone)]
pub struct Outcome {
    /// The command's JSON result.
    pub value: Value,
    /// A newly made document to open as an unsaved tab.
    pub open: Option<NewDocument>,
    /// A success toast when no document is opened.
    pub toast: Option<String>,
}

impl Outcome {
    /// A result with a success toast.
    pub fn toast(message: impl Into<String>, value: Value) -> Self {
        Outcome { value, open: None, toast: Some(message.into()) }
    }

    /// A result that opens a new, unsaved document.
    pub fn open(
        name: impl Into<String>,
        bytes: Arc<Vec<u8>>,
        organize: bool,
        message: impl Into<String>,
        value: Value,
    ) -> Self {
        Outcome {
            value,
            open: Some(NewDocument {
                name: name.into(),
                bytes,
                organize,
                message: message.into(),
                prepared: Arc::default(),
            }),
            toast: None,
        }
    }
}

/// Cancellation and progress for the work a job runs.
pub struct JobCtx {
    inner: Ctx,
    stage: Arc<AtomicU8>,
}

/// It can still be cancelled.
const OPEN: u8 = 0;
const STOPPED: u8 = 1;
/// Its result is being written or sent: it ends as if nobody had pressed Cancel.
const COMMITTED: u8 = 2;

enum Ctx {
    Sync,
    Task(TaskCtx),
}

impl JobCtx {
    fn sync() -> Self {
        JobCtx { inner: Ctx::Sync, stage: Arc::default() }
    }

    fn task(ctx: TaskCtx, stage: Arc<AtomicU8>) -> Self {
        JobCtx { inner: Ctx::Task(ctx), stage }
    }

    /// Call right before writing or sending the result: from then on the job
    /// can't be cancelled, so nobody is told "Cancelled" about a file that is
    /// there. An error if it was cancelled before.
    pub fn commit(&self) -> Result<(), String> {
        let was = self.stage.compare_exchange(OPEN, COMMITTED, Ordering::SeqCst, Ordering::SeqCst);
        if was == Err(STOPPED) { Err(CANCELLED.to_string()) } else { Ok(()) }
    }

    /// Whether the user cancelled the job. Work checks this between pages
    /// and files and stops early.
    pub fn cancelled(&self) -> bool {
        self.stage.load(Ordering::SeqCst) == STOPPED
            || matches!(&self.inner, Ctx::Task(ctx) if ctx.cancelled())
    }

    /// Reports progress in `0..=1`.
    pub fn progress(&self, fraction: f32) {
        if let Ctx::Task(ctx) = &self.inner {
            ctx.progress(fraction);
        }
    }
}

/// The UI-side callback that turns a finished job into a command result.
type Finish = Box<dyn FnOnce(Result<Outcome, String>) -> Result<Value, String>>;

struct ActiveJob {
    handle: Rc<TaskHandle<Result<Outcome, String>>>,
    finish: Finish,
    stage: Arc<AtomicU8>,
}

#[derive(Clone, Copy)]
struct Ui {
    active: Signal<bool>,
    label: Signal<String>,
    tick: Signal<u64>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static JOB: RefCell<Option<ActiveJob>> = const { RefCell::new(None) };
}

/// Creates the job modal's signals and completion watcher. Call once in the
/// app's root component setup.
pub fn init() {
    let ui = Ui { active: signal(false), label: signal(String::new()), tick: signal(0u64) };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    effect(move || {
        let _ = ui.tick.get();
        let active = ui.active.get();
        let status = JOB.with(|job| job.borrow().as_ref().map(|job| job.handle.status()));
        let Some(status) = status else { return };
        if status == TaskStatus::Running {
            // Dismissing the modal (Escape or a backdrop click) cancels the job.
            if !active {
                cancel();
            }
            return;
        }
        let Some(job) = JOB.with(|slot| slot.borrow_mut().take()) else { return };
        untrack(|| {
            ui.active.set(false);
            ui.label.set(String::new());
        });
        let ActiveJob { handle, finish, .. } = job;
        let result = match status {
            TaskStatus::Done => {
                handle.result().unwrap_or_else(|| Err("The task returned no result".to_string()))
            }
            TaskStatus::Cancelled => Err(CANCELLED.to_string()),
            _ => Err("The task failed unexpectedly".to_string()),
        };
        drop(handle);
        if result.as_ref().err().is_some_and(|e| e == CANCELLED) {
            toast::info("Cancelled");
            return;
        }
        let handled = untrack(|| finish(result));
        if let Err(error) = handled {
            toast::error(error);
        }
    });
}

/// Runs a job's `work` off the UI thread and finishes it with `finish` on the
/// UI thread, returning the command result (the finished JSON from
/// automation, a started acknowledgement interactively).
pub fn run(
    label: impl Into<String>,
    work: impl FnOnce(&JobCtx) -> Result<Outcome, String> + Send + 'static,
    finish: impl FnOnce(Result<Outcome, String>) -> Result<Value, String> + 'static,
) -> Result<Value, String> {
    // A document the job makes is also read there: a large one takes long.
    let opener = crate::doc::with_session(|s| s.open_context());
    let work = move |ctx: &JobCtx| {
        let outcome = work(ctx)?;
        if let Some(new) = outcome.open.as_ref().filter(|_| !ctx.cancelled()) {
            let prepared = opener
                .prepare_open(new.name.clone(), None, new.bytes.clone(), None)
                .map_err(|e| format!("Couldn't open {}: {e}", new.name))?;
            *new.prepared.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepared);
        }
        Ok(outcome)
    };
    if command::from_automation() {
        let ctx = JobCtx::sync();
        let joined = std::thread::Builder::new()
            .name("quire-job".into())
            .spawn(move || work(&ctx))
            .map_err(|e| format!("Couldn't start the task: {e}"))?
            .join();
        let result = match joined {
            Ok(result) => result,
            Err(_) => Err("The task failed unexpectedly".to_string()),
        };
        return finish(result);
    }
    if JOB.with(|slot| slot.borrow().is_some()) {
        return Err("Another task is still running".to_string());
    }
    let ui = UI.with(|slot| *slot.borrow()).ok_or_else(|| "The job system is not ready".to_string())?;
    let label = label.into();
    let stage = Arc::new(AtomicU8::new(OPEN));
    let seen = stage.clone();
    let handle = cancellable_task(move |ctx: TaskCtx| {
        let job_ctx = JobCtx::task(ctx, seen);
        let result = work(&job_ctx);
        if job_ctx.cancelled() || result.as_ref().err().is_some_and(|error| error == CANCELLED) {
            None
        } else {
            Some(result)
        }
    });
    JOB.with(|slot| {
        *slot.borrow_mut() = Some(ActiveJob { handle: Rc::new(handle), finish: Box::new(finish), stage });
    });
    batch(|| {
        ui.label.set(label.clone());
        ui.active.set(true);
        ui.tick.update(|n| *n += 1);
    });
    Ok(json!({ "started": true, "job": label }))
}

/// The current job's progress in `0..=1` (tracked).
pub fn progress() -> f32 {
    JOB.with(|slot| slot.borrow().as_ref().map_or(0.0, |job| job.handle.progress()))
}

/// Cancels the running job, if any. One that is writing or sending its result
/// goes on, and says what it did.
pub fn cancel() {
    // Cancelling runs the completion watcher right away, and it takes the job
    // out of `JOB`: don't hold the borrow meanwhile.
    let job = JOB.with(|slot| slot.borrow().as_ref().map(|job| (job.handle.clone(), job.stage.clone())));
    let Some((handle, stage)) = job else { return };
    if stage.compare_exchange(OPEN, STOPPED, Ordering::SeqCst, Ordering::SeqCst) == Err(COMMITTED) {
        let shown = UI.with(|slot| *slot.borrow()).is_some_and(|ui| ui.active.get_untracked());
        if shown {
            toast::info("Too late to cancel: the result is being written");
        }
        return;
    }
    handle.cancel();
}

/// Opens the job's new document (if it made one), shows its toast and returns
/// the JSON result. Runs on the UI thread.
pub fn finish(ws: Workspace, result: Result<Outcome, String>) -> Result<Value, String> {
    let outcome = result?;
    let Outcome { mut value, open, toast: message } = outcome;
    if let Some(new) = open {
        let prepared = new.prepared.lock().unwrap_or_else(|e| e.into_inner()).take();
        let doc = match prepared {
            Some(prepared) => Doc::open_prepared(new.name.clone(), prepared),
            None => Doc::open_new(new.name.clone(), new.bytes)?,
        };
        if new.organize {
            doc.organize.set(true);
        }
        ws.add(doc);
        if let Some(map) = value.as_object_mut() {
            map.insert("opened".into(), json!(true));
            map.insert("name".into(), json!(doc.name.get_untracked()));
            map.insert("pages".into(), json!(doc.page_count()));
            map.insert("dirty".into(), json!(doc.dirty.get_untracked()));
            map.insert("path".into(), json!(doc.path.get_untracked().map(|p| p.display().to_string())));
        }
        toast::success(new.message);
    } else if let Some(message) = message.filter(|m| !m.is_empty()) {
        toast::success(message);
    }
    Ok(value)
}

/// The app-wide progress modal, shown while a job runs.
pub fn dialog() -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return div().into_any_element() };
    crate::view::dialog(ui.active, "Working", move || job_body(ui)).into_any_element()
}

fn job_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let label = ui.label.get();
    let fraction = progress().clamp(0.0, 1.0);
    div()
        .w(px(420.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).child(label))
        .child(
            div()
                .h(px(8.))
                .w_full()
                .rounded_full()
                .bg(t.border)
                .overflow_hidden()
                .child(div().h_full().w(px(420. * fraction)).bg(t.accent)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(format!("{:.0}%", fraction * 100.)),
                )
                .child(button("job-cancel", "Cancel", Variant::Ghost).on_click(|_, _, _| cancel())),
        )
}
