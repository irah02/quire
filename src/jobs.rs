//! Background jobs that report progress, can be cancelled, and finish on
//! the UI thread.
//!
//! Create and export operations run off the UI thread through [`run`]:
//! interactively they become a Ripplet [`job`] with a progress window and a
//! Cancel button; from automation (`--run`, MCP) they run on a worker thread
//! and finish synchronously so the command returns its JSON result. Either
//! way the work closure returns plain values, and its `finish` callback runs
//! on the UI thread to open new documents and show toasts.

use std::cell::Cell;
use std::sync::{Arc, Mutex};

use pdfcraft_engine::PreparedDocument;
/// Cancellation and progress for the work a job runs.
pub use ripplet::TaskCtx as JobCtx;
use ripplet::prelude::*;
use ripplet::{JobError, command};
use ripplet_update::{Files, Need, OnDemand, on_demand};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};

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

/// The UI-side parts, made in the app's root component.
#[derive(Clone, Copy)]
struct Ui {
    job: Job,
    parts: OnDemand,
}

thread_local! {
    static UI: Cell<Option<Ui>> = const { Cell::new(None) };
}

/// Call once in the app's root component setup.
pub fn init() {
    let job = job();
    UI.set(Some(Ui { job, parts: on_demand(job) }));
    on_cleanup(|| UI.set(None));
}

fn ui() -> Result<Ui, String> {
    UI.get().ok_or_else(|| "Quire is still starting".to_string())
}

/// Runs `then` once `need`'s files are there. If they aren't, the user is asked
/// first, and they are downloaded.
pub fn need(need: Need, then: impl FnOnce() + 'static) -> Result<(), String> {
    ui()?.parts.need(need, then);
    Ok(())
}

/// Downloads `files`, for a command that says so.
pub fn fetch(
    label: impl Into<String>,
    files: Files,
    finish: impl FnOnce() -> Result<Value, String> + 'static,
) -> Result<Value, String> {
    crate::outside_the_app()?;
    let work = move |ctx: &JobCtx| {
        files.fetch(ctx)?;
        Ok(Outcome { value: Value::Null, open: None, toast: None })
    };
    run(label, work, move |result| result.and_then(|_| finish()))
}

/// Files to fetch in Quire's name.
pub fn files() -> Files {
    Files::new(concat!("Quire/", env!("CARGO_PKG_VERSION")))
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
        let ctx = JobCtx::default();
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
    let job = ui()?.job;
    if job.running() {
        return Err("Another task is still running".to_string());
    }
    let label = label.into();
    job.run(label.clone(), work, move |result| {
        let result = match result {
            Err(e) if e == JobError::Cancelled || e == JobError::Failed(CANCELLED.into()) => {
                toast::info("Cancelled");
                return;
            }
            result => result.map_err(String::from),
        };
        if let Err(error) = finish(result) {
            toast::error(error);
        }
    });
    Ok(json!({ "started": true, "job": label }))
}

/// Cancels the running job, if any. One that is writing or sending its result
/// goes on.
#[cfg(test)]
pub fn cancel() {
    ui().unwrap().job.cancel();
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

/// The window of the running job, and the question before a download.
pub fn dialogs() -> AnyElement {
    let Ok(ui) = ui() else { return div().into_any_element() };
    div().child(ui.parts.dialog()).child(ui.job.dialog()).into_any_element()
}
