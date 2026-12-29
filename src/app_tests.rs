//! The whole app, headless: the real root component in a test window, driven
//! through its commands (as the menus, shortcuts and agents are) and clicks.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ripplet::gpui::{self, TestAppContext, VisualTestContext};
use ripplet::prelude::*;
use ripplet::testing::{click, mount_app, press, settle};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::save_tests::{all_text, open};

thread_local! {
    static DATA_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub fn data_dir() -> Option<PathBuf> {
    DATA_DIR.with(|d| d.borrow().clone())
}

/// A running app with a folder of its own, removed afterwards.
struct Quire<'a> {
    cx: &'a mut VisualTestContext,
    ws: Workspace,
    dir: PathBuf,
}

impl Drop for Quire<'_> {
    fn drop(&mut self) {
        DATA_DIR.with(|d| d.borrow_mut().take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("quire-app-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    dir
}

fn start<'a>(cx: &'a mut TestAppContext, tag: &str) -> Quire<'a> {
    start_in(cx, fresh_dir(tag))
}

fn start_in(cx: &mut TestAppContext, dir: PathBuf) -> Quire<'_> {
    DATA_DIR.with(|d| *d.borrow_mut() = Some(dir.join("data")));
    ripplet::persist::set_location(dir.join("state.json"));
    let (root, ws) = ripplet::reactive::Root::new(Workspace::new);
    std::mem::forget(root);
    let cx = mount_app(cx, move || crate::app(ws, false, Arc::new(Vec::new())));
    settle(cx);
    Quire { cx, ws, dir }
}

impl Quire<'_> {
    /// Runs a command as an agent would.
    fn try_run(&mut self, id: &str, args: Value) -> Result<Value, String> {
        let reply =
            self.cx.update(|_, _| ripplet::automation::handle_json(&json!({ "command": id, "args": args })));
        settle(self.cx);
        match reply.get("error") {
            Some(e) => Err(e.as_str().unwrap_or_default().to_string()),
            None => Ok(reply["ok"].clone()),
        }
    }

    #[track_caller]
    fn run(&mut self, id: &str, args: Value) -> Value {
        self.try_run(id, args).unwrap_or_else(|e| panic!("{id}: {e}"))
    }

    /// Runs a command as its menu item does: it may ask, and works in the
    /// background.
    fn choose(&mut self, id: &str, args: Args) -> Result<Value, String> {
        let result = self.cx.update(|_, _| command::run(id, args));
        settle(self.cx);
        result
    }

    /// A copy of a sample in the test's folder.
    fn copy(&self, sample: &str) -> PathBuf {
        let to = self.dir.join(sample);
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("samples").join(sample), &to).unwrap();
        to
    }

    #[track_caller]
    fn open(&mut self, sample: &str) -> Doc {
        let path = self.copy(sample);
        self.run("file.open", json!({ "path": path }));
        self.ws.doc().expect("opened")
    }
}

/// Everything of a document that its views show, to tell whether an edit,
/// undo, or save and reopen changed it.
fn contents(doc: Doc) -> Vec<(&'static str, String)> {
    let annotations = doc.annotations.get_untracked();
    let mut properties = (*doc.description.get_untracked()).clone();
    // Saving dates the file.
    (properties.modified, properties.modified_raw) = Default::default();
    vec![
        ("pages", format!("{:?}", doc.pages.get_untracked())),
        ("text", all_text(doc)),
        ("outline", format!("{:?}", doc.outline.get_untracked())),
        ("properties", format!("{properties:?}")),
        ("annotations", format!("{annotations:?}")),
        ("forms", format!("{:?}", doc.forms.get_untracked())),
        ("layers", format!("{:?}", doc.layers.get_untracked())),
        ("attachments", format!("{:?}", doc.attachments.get_untracked())),
    ]
}

fn bytes(doc: Doc) -> Arc<Vec<u8>> {
    crate::doc::working_source(doc.id).unwrap().0
}

#[track_caller]
fn assert_same(what: &str, a: &[(&str, String)], b: &[(&str, String)]) {
    for ((part, a), (_, b)) in a.iter().zip(b) {
        if a != b {
            let at = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
            let near = |s: &str| {
                String::from_utf8_lossy(
                    &s.as_bytes()[at.saturating_sub(80).min(s.len())..(at + 160).min(s.len())],
                )
                .into_owned()
            };
            panic!("{what}: the {part} differ:\n  {}\n  {}", near(a), near(b));
        }
    }
}

// ---- Unsaved changes ------------------------------------------------------

#[gpui::test]
fn closing_an_unsaved_document_asks_and_cancel_keeps_it(cx: &mut TestAppContext) {
    let mut q = start(cx, "close-cancel");
    let doc = q.open("field-guide.pdf");
    q.run("pages.rotate-right", json!({}));
    q.choose("file.close", Args::new()).unwrap();
    assert!(crate::safety::prompt_open());
    click(q.cx, "unsaved-cancel");
    assert!(!crate::safety::prompt_open());
    assert_eq!(q.ws.docs.get_untracked().len(), 1);
    assert!(doc.dirty.get_untracked());
}

#[gpui::test]
fn discarding_closes_without_touching_the_file(cx: &mut TestAppContext) {
    let mut q = start(cx, "close-discard");
    q.open("field-guide.pdf");
    let path = q.dir.join("field-guide.pdf");
    let before = std::fs::read(&path).unwrap();
    q.run("pages.rotate-right", json!({}));
    q.choose("file.close", Args::new()).unwrap();
    click(q.cx, "unsaved-discard");
    assert!(q.ws.docs.get_untracked().is_empty());
    assert!(std::fs::read(&path).unwrap() == before);
}

#[gpui::test]
fn saving_from_the_prompt_writes_then_closes(cx: &mut TestAppContext) {
    let mut q = start(cx, "close-save");
    let doc = q.open("field-guide.pdf");
    q.run("pages.rotate-right", json!({}));
    let rotated = doc.pages.get_untracked()[0].rotation;
    q.choose("file.close", Args::new()).unwrap();
    click(q.cx, "unsaved-save");
    assert!(q.ws.docs.get_untracked().is_empty());
    assert_eq!(open(&q.dir.join("field-guide.pdf")).pages.get_untracked()[0].rotation, rotated);
}

#[gpui::test]
fn a_failed_save_keeps_the_document_open(cx: &mut TestAppContext) {
    let mut q = start(cx, "close-fail");
    let folder = q.dir.join("gone");
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("a.pdf");
    std::fs::copy(q.copy("field-guide.pdf"), &path).unwrap();
    q.run("file.open", json!({ "path": path }));
    q.run("pages.rotate-right", json!({}));
    std::fs::remove_dir_all(&folder).unwrap();
    q.choose("file.close", Args::new()).unwrap();
    click(q.cx, "unsaved-save");
    assert_eq!(q.ws.docs.get_untracked().len(), 1, "the changes are still here");
    assert!(q.ws.doc().unwrap().dirty.get_untracked());
    assert!(crate::safety::prompt_open(), "still asking");
}

#[gpui::test]
fn a_new_document_asks_where_to_save(cx: &mut TestAppContext) {
    let mut q = start(cx, "close-new");
    q.run("create.blank", json!({}));
    assert!(q.ws.doc().unwrap().path.get_untracked().is_none());
    q.choose("file.close", Args::new()).unwrap();
    click(q.cx, "unsaved-save");
    assert!(q.cx.did_prompt_for_new_path());
    q.cx.simulate_new_path_selection(|_| None);
    settle(q.cx);
    assert_eq!(q.ws.docs.get_untracked().len(), 1, "dismissing the file dialog closes nothing");

    let to = q.dir.join("new.pdf");
    click(q.cx, "unsaved-save");
    q.cx.simulate_new_path_selection(|_| Some(to.clone()));
    settle(q.cx);
    assert!(q.ws.docs.get_untracked().is_empty());
    assert_eq!(open(&to).page_count(), 1);
}

#[gpui::test]
fn quitting_asks_about_each_unsaved_document(cx: &mut TestAppContext) {
    let mut q = start(cx, "quit");
    q.open("field-guide.pdf");
    q.run("pages.rotate-right", json!({}));
    q.open("mixed-sizes.pdf");
    q.run("pages.rotate-right", json!({}));
    q.open("form.pdf");

    assert!(!q.cx.update(|window, _| crate::safety::may_close(window)), "the window waits too");
    settle(q.cx);
    click(q.cx, "unsaved-cancel");
    assert_eq!(q.ws.docs.get_untracked().len(), 3, "cancel stops the quit");

    q.choose("file.quit", Args::new()).unwrap();
    click(q.cx, "unsaved-discard");
    assert!(crate::safety::prompt_open(), "the second one asks as well");
    assert_eq!(q.ws.docs.get_untracked().len(), 3, "a Cancel would still keep the first");
    let second = q.dir.join("mixed-sizes.pdf");
    let before = std::fs::read(&second).unwrap();
    click(q.cx, "unsaved-save");
    assert!(!crate::safety::prompt_open());
    assert!(std::fs::read(&second).unwrap() != before, "saved on the way out");
}

#[gpui::test]
fn close_all_stops_at_cancel(cx: &mut TestAppContext) {
    let mut q = start(cx, "close-all");
    q.open("field-guide.pdf");
    q.open("mixed-sizes.pdf");
    q.run("pages.rotate-right", json!({}));
    q.open("form.pdf");
    q.choose("file.close-all", Args::new()).unwrap();
    click(q.cx, "unsaved-cancel");
    let left: Vec<String> = q.ws.docs.get_untracked().iter().map(|d| d.name.get_untracked()).collect();
    assert_eq!(left, ["mixed-sizes.pdf", "form.pdf"]);
}

// ---- Crash recovery -------------------------------------------------------

/// Edits a document in an app of its own thread, as another process would,
/// and leaves without closing it.
fn crash_after_editing(dir: &Path) {
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let mut cx = TestAppContext::single();
        let mut q = start_in(&mut cx, dir);
        q.open("field-guide.pdf");
        q.run("pages.rotate-right", json!({}));
        q.cx.executor().advance_clock(std::time::Duration::from_secs(61));
        settle(q.cx);
        std::mem::forget(q);
    })
    .join()
    .unwrap();
}

fn backups(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("data/recovery")).map_or(0, |d| {
        d.filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|e| e == "pdf")).count()
    })
}

#[gpui::test]
fn autosave_brings_unsaved_changes_back_after_a_crash(cx: &mut TestAppContext) {
    let dir = fresh_dir("crash");
    crash_after_editing(&dir);
    assert_eq!(backups(&dir), 1, "backed up within a minute");
    let original = open(&dir.join("field-guide.pdf")).pages.get_untracked()[0].rotation;

    let mut q = start_in(cx, dir);
    assert_eq!(crate::recovery::pending().len(), 1, "offered at start");
    click(q.cx, "recovery-restore");
    let doc = q.ws.doc().expect("restored");
    assert!(doc.dirty.get_untracked(), "still unsaved");
    assert_ne!(doc.pages.get_untracked()[0].rotation, original);
    assert_eq!(backups(&q.dir), 1, "still backed up");
    q.run("file.save", json!({}));
    assert_ne!(open(&q.dir.join("field-guide.pdf")).pages.get_untracked()[0].rotation, original);
    assert_eq!(backups(&q.dir), 0, "a saved document needs no backup");
}

#[gpui::test]
fn discarding_recovered_documents_removes_them(cx: &mut TestAppContext) {
    let dir = fresh_dir("crash-discard");
    crash_after_editing(&dir);
    let q = start_in(cx, dir);
    click(q.cx, "recovery-discard");
    assert!(q.ws.docs.get_untracked().is_empty());
    assert_eq!(backups(&q.dir), 0);
}

// ---- Privacy --------------------------------------------------------------

#[gpui::test]
fn redacting_through_the_dialogs_removes_the_text_from_the_file(cx: &mut TestAppContext) {
    let mut q = start(cx, "redact");
    let doc = q.open("compare-old.pdf");
    let original = std::fs::read(q.dir.join("compare-old.pdf")).unwrap();
    q.run("redact.search", json!({ "query": "March" }));
    q.choose("redact.apply", Args::new()).unwrap();
    click(q.cx, "redact-confirm-cancel");
    assert!(all_text(doc).contains("March"), "cancel applies nothing");
    q.choose("redact.apply", Args::new()).unwrap();
    click(q.cx, "redact-confirm-apply");
    q.run("file.save", json!({}));
    let saved = std::fs::read(q.dir.join("compare-old.pdf")).unwrap();
    assert!(!saved.starts_with(&original), "the original is not kept inside");
    let text = all_text(open(&q.dir.join("compare-old.pdf")));
    assert!(!text.contains("March") && text.contains("Budget review"), "{text}");
}

#[gpui::test]
fn sanitizing_leaves_nothing_hidden_in_the_saved_file(cx: &mut TestAppContext) {
    for sample in ["commented.pdf", "attachments.pdf", "layers.pdf", "form.pdf"] {
        let mut q = start(cx, "sanitize");
        q.open(sample);
        q.run("document.properties", json!({ "author": "Someone Private", "title": "Hidden title" }));
        q.run("file.save", json!({}));
        let original = std::fs::read(q.dir.join(sample)).unwrap();
        assert!(q.run("document.hidden-info", json!({}))["total"].as_u64().unwrap() > 0);
        q.run("document.sanitize", json!({ "all": true }));
        q.run("file.save", json!({}));
        q.run("file.close", json!({}));
        let saved = std::fs::read(q.dir.join(sample)).unwrap();
        assert!(!saved.starts_with(&original), "{sample}: the original is not kept inside");
        q.run("file.open", json!({ "path": q.dir.join(sample) }));
        let left = q.run("document.hidden-info", json!({}));
        let doc = q.ws.doc().unwrap();
        // The date of the save is all that's left.
        let mut properties = (*doc.description.get_untracked()).clone();
        (properties.modified, properties.modified_raw) = Default::default();
        assert_eq!(properties, Default::default(), "{sample}");
        for category in left["categories"].as_array().unwrap() {
            let allowed = u64::from(category["id"] == "metadata");
            assert!(category["count"].as_u64().unwrap() <= allowed, "{sample}: {left}");
        }
        assert!(doc.attachments.get_untracked().is_empty(), "{sample}");
    }
}

#[gpui::test]
fn the_sanitize_checklist_removes_what_is_checked(cx: &mut TestAppContext) {
    let mut q = start(cx, "sanitize-list");
    let doc = q.open("attachments.pdf");
    assert!(!doc.attachments.get_untracked().is_empty());
    q.choose("document.sanitize", Args::new()).unwrap();
    click(q.cx, "sanitize-cancel");
    assert!(!doc.dirty.get_untracked());
    q.choose("document.sanitize", Args::new()).unwrap();
    click(q.cx, "sanitize-apply");
    assert!(doc.attachments.get_untracked().is_empty());
}

#[gpui::test]
fn a_password_locks_the_saved_file_until_removed(cx: &mut TestAppContext) {
    let mut q = start(cx, "password");
    let path = q.dir.join("field-guide.pdf");
    let doc = q.open("field-guide.pdf");
    let text = all_text(doc);
    q.run(
        "document.protect",
        json!({ "open_password": "open sesame", "permissions_password": "owner", "copy": false }),
    );
    q.run("file.save", json!({}));
    q.run("file.close", json!({}));

    for password in [None, Some("wrong"), Some("")] {
        assert!(Doc::open_with_password(&path, password).is_err(), "{password:?} opens it");
    }
    q.run("file.open", json!({ "path": path, "password": "open sesame" }));
    let doc = q.ws.doc().unwrap();
    assert_eq!(all_text(doc), text);
    assert!(q.try_run("document.remove-protection", json!({})).is_err(), "needs the owner password");
    assert!(q.try_run("document.unlock", json!({ "password": "wrong" })).is_err());
    q.run("document.unlock", json!({ "password": "owner" }));
    q.run("document.remove-protection", json!({}));
    q.run("file.save", json!({}));
    assert_eq!(all_text(open(&path)), text, "opens without a password again");
}

// ---- Every edit: undo, redo, save, reopen ---------------------------------

fn edits() -> Vec<(&'static str, &'static str, Value)> {
    let guide = "field-guide.pdf";
    vec![
        (guide, "pages.rotate-left", json!({})),
        (guide, "pages.rotate-right", json!({})),
        (guide, "pages.delete", json!({})),
        (guide, "pages.insert-blank", json!({})),
        (guide, "pages.insert-from-file", json!({ "path": "form.pdf" })),
        (guide, "pages.move-later", json!({})),
        (guide, "pages.move-to", json!({ "to": 2 })),
        (guide, "pages.duplicate", json!({})),
        (guide, "page.duplicate_before", json!({})),
        (guide, "pages.reverse", json!({})),
        (guide, "page.cut", json!({})),
        (guide, "page.boxes", json!({ "box": "crop", "margins": [10, 10, 10, 10] })),
        (guide, "page.crop", json!({ "margins": [20, 20, 20, 20] })),
        (guide, "page.number", json!({ "prefix": "A-", "start": 5 })),
        (guide, "page.rotate_dialog", json!({ "degrees": 180, "pages": "1" })),
        (guide, "page.properties", json!({ "order": "row" })),
        (guide, "page.replace", json!({ "path": "form.pdf", "page": 1 })),
        (guide, "edit.header_footer", json!({ "text": "Page <<1>>" })),
        (guide, "edit.watermark", json!({ "text": "DRAFT" })),
        (guide, "edit.background", json!({ "color": "#ffeecc" })),
        (guide, "edit.bates", json!({ "prefix": "Q" })),
        (guide, "edit.text", json!({ "text": "Added words", "at": [72, 72] })),
        (guide, "edit.link", json!({ "url": "https://example.org", "rect": [72, 72, 200, 100] })),
        (guide, "edit.attach", json!({ "path": "form.pdf" })),
        (guide, "bookmark.add", json!({ "title": "A place" })),
        (
            guide,
            "annot.add",
            json!({ "kind": "rectangle", "type": "rectangle", "rect": [72, 72, 200, 140], "text": "Boxed" }),
        ),
        (guide, "comment.stamp", json!({ "stamp": "Approved", "at": [200, 200] })),
        (guide, "document.properties", json!({ "title": "A new title" })),
        (guide, "redact.mark", json!({ "rect": [72, 72, 200, 100] })),
        ("commented.pdf", "comment.flatten", json!({})),
        ("commented.pdf", "annot.delete", json!({})),
        ("commented.pdf", "annot.edit", json!({ "text": "Changed" })),
        ("commented.pdf", "annot.reply", json!({ "text": "A reply" })),
        ("form.pdf", "form.set", json!({})),
        ("form.pdf", "form.flatten", json!({})),
    ]
}

/// Runs one edit in an app (and thread) of its own.
fn check_edit(n: usize, sample: &str, id: &str, mut args: Value) {
    let mut cx = TestAppContext::single();
    let mut q = start(&mut cx, &format!("edit-{n}"));
    let doc = q.open(sample);
    if let Some(path) = args.get("path").and_then(Value::as_str) {
        args["path"] = json!(q.copy(path));
    }
    if id.starts_with("annot.") && id != "annot.add" {
        args["id"] = first_id(&q.run("annot.list", json!({})));
    }
    if id == "form.set" {
        let fields = doc.forms.get_untracked();
        let field = fields.iter().find(|f| format!("{f:?}").contains("Text")).unwrap();
        args = json!({ "name": field.name, "value": "Filled in" });
    }
    let (before, original) = (contents(doc), bytes(doc));
    q.run(id, args);
    assert!(doc.dirty.get_untracked() && bytes(doc) != original, "changed nothing");
    let after = contents(doc);
    q.run("edit.undo", json!({}));
    assert_same("undone", &before, &contents(doc));
    q.run("edit.redo", json!({}));
    assert_same("redone", &after, &contents(doc));
    let to = q.dir.join("saved.pdf");
    q.run("file.save-as", json!({ "path": to }));
    assert_same("reopened", &after, &contents(open(&to)));
}

#[test]
fn every_edit_can_be_undone_redone_saved_and_reopened() {
    let runs: Vec<_> = edits()
        .into_iter()
        .enumerate()
        .map(|(n, (sample, id, args))| (id, std::thread::spawn(move || check_edit(n, sample, id, args))))
        .collect();
    let failures: Vec<String> = runs
        .into_iter()
        .filter_map(|(id, run)| {
            let panic = run.join().err()?;
            let message = panic.downcast_ref::<String>().cloned();
            Some(format!(
                "{id}: {}",
                message.or(panic.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
            ))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn first_id(list: &Value) -> Value {
    match list {
        Value::Array(a) => a.iter().map(first_id).find(|v| !v.is_null()).unwrap_or(Value::Null),
        Value::Object(o) => match o.get("id") {
            Some(id) if id.is_string() => id.clone(),
            _ => o.values().map(first_id).find(|v| !v.is_null()).unwrap_or(Value::Null),
        },
        _ => Value::Null,
    }
}

// ---- Jobs -----------------------------------------------------------------

#[gpui::test]
fn a_cancelled_job_finishes_nothing_and_the_next_one_runs(cx: &mut TestAppContext) {
    let mut q = start(cx, "job-cancel");
    q.open("field-guide.pdf");
    let finished = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut job = |cancel: bool| {
        let finished = finished.clone();
        q.cx.update(|_, _| {
            let work = |_: &crate::jobs::JobCtx| Ok(crate::jobs::Outcome::toast("Done", json!(null)));
            crate::jobs::run("Test", work, move |r| {
                finished.set(finished.get() + 1);
                r.map(|o| o.value)
            })
            .unwrap();
            assert!(crate::jobs::run("Second", work, |_| Ok(json!(null))).is_err(), "one at a time");
            if cancel {
                crate::jobs::cancel();
            }
        });
        settle(q.cx);
    };
    job(true);
    assert_eq!(finished.get(), 0, "cancelled");
    job(false);
    assert_eq!(finished.get(), 1);
}

#[gpui::test]
fn a_job_that_fails_or_panics_says_so_and_frees_the_next(cx: &mut TestAppContext) {
    let q = start(cx, "job-fail");
    let result = std::rc::Rc::new(RefCell::new(None));
    for panics in [false, true] {
        let sink = result.clone();
        q.cx.update(|_, _| {
            let work = move |_: &crate::jobs::JobCtx| {
                if panics {
                    panic!("on purpose");
                }
                Err("No room".to_string())
            };
            crate::jobs::run("Test", work, move |r| {
                *sink.borrow_mut() = r.as_ref().err().cloned();
                r.map(|o| o.value)
            })
            .unwrap();
        });
        settle(q.cx);
        let error = result.borrow_mut().take().expect("finished");
        assert_eq!(error, if panics { "The task failed unexpectedly" } else { "No room" });
    }
}

#[gpui::test]
fn files_made_in_the_background_are_complete(cx: &mut TestAppContext) {
    let mut q = start(cx, "job-files");
    let doc = q.open("field-guide.pdf");
    let (pages, dir) = (doc.page_count(), q.dir.clone());
    q.choose("pages.extract", Args::new().with("pages", json!([2]))).unwrap();
    let extracted = q.ws.doc().unwrap();
    assert!(extracted.id != doc.id && extracted.page_count() == 1, "opened when done");
    q.ws.active.set(Some(doc.id));
    settle(q.cx);
    q.choose(
        "file.print",
        Args::new().with("path", dir.join("print.pdf").to_str().unwrap()).with("range", "1-2"),
    )
    .unwrap();
    assert_eq!(open(&dir.join("print.pdf")).page_count(), 2);
    q.choose("file.split", Args::new().with("dir", dir.join("parts").to_str().unwrap()).with("every", 1))
        .unwrap();
    assert_eq!(std::fs::read_dir(dir.join("parts")).unwrap().count(), pages);
    let files = [q.copy("form.pdf"), q.copy("layers.pdf")];
    let sum: usize = files.iter().map(|f| open(f).page_count()).sum();
    q.choose("file.combine", Args::new().with("paths", json!(files))).unwrap();
    assert_eq!(q.ws.doc().unwrap().page_count(), sum);
}

// ---- Nothing typed or waiting is lost -------------------------------------

/// Fill & Sign text can't go on the page of a document that became read-only.
/// It stays open until it can, or is dropped on purpose.
#[gpui::test]
fn text_that_cannot_be_placed_stays_open(cx: &mut TestAppContext) {
    use crate::view::{Tool, tool};
    let mut q = start(cx, "unplaceable");
    let other = q.open("form.pdf");
    let doc = q.open("field-guide.pdf");
    let before = doc.annotations.get_untracked().len();
    q.choose("sign.fill.text", Args::new()).unwrap();
    let info = doc.pages.get_untracked()[0].clone();
    q.cx.update(|_, _| crate::fillsign::page_clicked(doc, 0, &info, [80., 80.])).unwrap();
    settle(q.cx);
    ripplet::testing::type_text(q.cx, "Hi");
    doc.read_only.set(Some("It is locked".into()));
    settle(q.cx);
    assert!(crate::fillsign::has_open_text(doc));

    // Another tool can't take over, and quitting waits.
    q.cx.update(|_, _| crate::view::set_tool(Tool::Hand));
    assert_eq!(tool(), Tool::FillSign);
    assert!(crate::fillsign::has_open_text(doc));
    // Another document can; the text waits in its own.
    q.ws.active.set(Some(other.id));
    settle(q.cx);
    q.cx.update(|_, _| crate::view::set_tool(Tool::Hand));
    assert_eq!(tool(), Tool::Hand);
    q.choose("file.quit", Args::new()).unwrap();
    assert_eq!(q.ws.active.get_untracked(), Some(doc.id), "quitting shows what is unfinished");
    settle(q.cx);
    assert_eq!(tool(), Tool::FillSign);
    assert!(crate::fillsign::has_open_text(doc));

    // Once it can, it goes on the page.
    doc.read_only.set(None);
    settle(q.cx);
    q.cx.update(|_, _| crate::view::set_tool(Tool::Hand));
    assert_eq!(tool(), Tool::Hand);
    assert_eq!(doc.annotations.get_untracked().len(), before + 1);

    // Letters PDF's standard fonts lack are kept, but show as ?: it says so.
    q.choose("sign.fill.text", Args::new()).unwrap();
    q.cx.update(|_, _| crate::fillsign::page_clicked(doc, 0, &info, [80., 200.])).unwrap();
    settle(q.cx);
    ripplet::testing::type_text(q.cx, "Hi 你好");
    q.cx.update(|_, _| crate::view::set_tool(Tool::Hand));
    assert!(doc.annotations.get_untracked().iter().any(|a| a.contents.as_deref() == Some("Hi 你好")));
    let said = untrack(ripplet::prelude::toast::current);
    assert!(said.iter().any(|t| t.message.contains('你')), "it warns");
}

#[gpui::test]
fn dismissing_the_password_prompt_drops_the_files_waiting(cx: &mut TestAppContext) {
    let mut q = start(cx, "password-escape");
    let encrypted = q.copy("encrypted.pdf");
    let second = q.dir.join("second.pdf");
    std::fs::copy(&encrypted, &second).unwrap();
    let ws = q.ws;
    let ask = |q: &mut Quire, paths: &[&Path]| {
        for path in paths {
            q.cx.update(|_, _| crate::security::open_path(ws, path));
        }
        settle(q.cx);
        assert!(ripplet::testing::exists(q.cx, "password-cancel"), "it asks");
    };
    ask(&mut q, &[&encrypted, &second]);
    press(q.cx, "escape");
    assert!(!ripplet::testing::exists(q.cx, "password-cancel"));
    // The next prompt is for the file just opened, and the only one.
    ask(&mut q, &[&second]);
    assert_eq!(crate::security::prompt_path(), second);
    click(q.cx, "password-cancel");
    assert!(!ripplet::testing::exists(q.cx, "password-cancel"));
}

#[gpui::test]
fn large_pages_are_copied_and_cut_in_the_background(cx: &mut TestAppContext) {
    let mut q = start(cx, "organize-copy");
    let doc = q.open("field-guide.pdf");
    let pages = doc.page_count();
    doc.organize.set(true);
    doc.selected.set([1].into());
    settle(q.cx);
    let started = q.choose("page.cut", Args::new()).unwrap();
    assert_eq!(started["started"], true, "a job with progress and Cancel");
    assert_eq!(doc.page_count(), pages - 1);
    q.choose("page.paste", Args::new()).unwrap();
    assert_eq!(doc.page_count(), pages);
    // A small document needs no dialog.
    let form = q.open("form.pdf");
    form.organize.set(true);
    settle(q.cx);
    assert_eq!(q.choose("page.copy", Args::new()).unwrap()["copied"], 1);
}

// ---- Every command --------------------------------------------------------

/// Chooses every command as a user would, on `sample`, drawing the app after
/// each: whatever it opens or refuses, nothing may panic.
fn choose_everything(cx: &mut TestAppContext, sample: Option<&str>) {
    let mut q = start(cx, &format!("sweep-{}", sample.unwrap_or("none")));
    let ids: Vec<String> = {
        if let Some(sample) = sample {
            q.open(sample);
        }
        command::commands().iter().map(|c| c.id.to_string()).collect()
    };
    assert!(ids.len() > 200, "{}", ids.len());
    for id in ids {
        if let Some(sample) = sample
            && q.ws.docs.get_untracked().is_empty()
        {
            q.open(sample);
        }
        println!("{id}");
        let _ = q.choose(&id, Args::new());
        for _ in 0..3 {
            press(q.cx, "escape");
        }
    }
}

#[gpui::test]
fn every_command_with_nothing_open(cx: &mut TestAppContext) {
    choose_everything(cx, None);
}

#[gpui::test]
fn every_command_on_a_document(cx: &mut TestAppContext) {
    choose_everything(cx, Some("field-guide.pdf"));
}

#[gpui::test]
fn every_command_on_a_form(cx: &mut TestAppContext) {
    choose_everything(cx, Some("form.pdf"));
}

#[gpui::test]
fn every_command_on_a_commented_document(cx: &mut TestAppContext) {
    choose_everything(cx, Some("commented.pdf"));
}

#[gpui::test]
fn every_command_on_a_restricted_document(cx: &mut TestAppContext) {
    choose_everything(cx, Some("restricted.pdf"));
}

// ---- Links ----------------------------------------------------------------

/// Where a point of a page (from its top left, in points) is in the window.
fn on_page(q: &mut Quire, doc: Doc, page: usize, x: f32, y: f32) -> gpui::Point<gpui::Pixels> {
    let view = q.cx.debug_bounds("page-view").unwrap();
    let l = crate::viewer::layout(doc).unwrap();
    let (sx, sy) = doc.scroll.get_untracked();
    let r = l.rects[page];
    let at = (r[0] + x * l.zoom - sx, r[1] + y * l.zoom - sy);
    gpui::point(view.origin.x + px(at.0), view.origin.y + px(at.1))
}

#[gpui::test]
fn clicking_a_link_goes_there_and_previous_view_comes_back(cx: &mut TestAppContext) {
    let mut q = start(cx, "links");
    let doc = q.open("field-guide.pdf");
    q.run("edit.link", json!({ "page": 1, "rect": [100, 60, 200, 80], "to_page": 3 }));
    q.run("edit.link", json!({ "page": 1, "rect": [100, 100, 200, 120], "url": "https://example.com/a" }));
    q.run("edit.link", json!({ "page": 1, "rect": [100, 140, 200, 160], "url": "file:///etc/passwd" }));
    q.run("view.select-tool", json!({}));
    let listed = q.run("view.follow_link", json!({ "page": 1 }));
    assert_eq!(listed["links"][0]["to_page"], 3, "{listed}");
    assert_eq!(listed["links"][1]["url"], "https://example.com/a");
    assert!(listed["links"][2]["unavailable"].is_string(), "never opens files: {listed}");

    // Scrolled a little, to see that it is remembered.
    doc.scroll.update(|s| s.1 += 20.);
    settle(q.cx);
    let before = doc.scroll.get_untracked();
    let link = on_page(&mut q, doc, 0, 150., 70.);

    // Resting on it shows the page, and leaving hides that.
    q.cx.simulate_mouse_move(link, None, gpui::Modifiers::default());
    assert!(!ripplet::testing::exists(q.cx, "link-preview"), "not at once");
    q.cx.executor().advance_clock(std::time::Duration::from_millis(400));
    settle(q.cx);
    assert!(ripplet::testing::exists(q.cx, "link-preview"));
    assert_eq!(doc.scroll.get_untracked(), before, "looking doesn't move the view");
    let beside = on_page(&mut q, doc, 0, 20., 70.);
    q.cx.simulate_mouse_move(beside, None, gpui::Modifiers::default());
    settle(q.cx);
    assert!(!ripplet::testing::exists(q.cx, "link-preview"));

    q.cx.simulate_click(link, gpui::Modifiers::default());
    settle(q.cx);
    assert_eq!(doc.current.get_untracked(), 2);
    q.run("view.previous_view", json!({}));
    assert_eq!((doc.current.get_untracked(), doc.scroll.get_untracked()), (0, before));

    // Dragging from a link selects text instead.
    let to = on_page(&mut q, doc, 0, 190., 200.);
    q.cx.simulate_mouse_down(link, gpui::MouseButton::Left, gpui::Modifiers::default());
    q.cx.simulate_mouse_move(to, gpui::MouseButton::Left, gpui::Modifiers::default());
    q.cx.simulate_mouse_up(to, gpui::MouseButton::Left, gpui::Modifiers::default());
    settle(q.cx);
    assert_eq!(doc.current.get_untracked(), 0);
}

#[gpui::test]
fn each_file_keeps_its_own_layout(cx: &mut TestAppContext) {
    use crate::view::{ViewMode, state};
    let dir = fresh_dir("layouts");
    let guide = dir.join("field-guide.pdf");
    {
        let mut q = start_in(cx, dir.clone());
        let a = q.open("field-guide.pdf");
        q.run("view.two-up", json!({}));
        state().rotation.set(90);
        settle(q.cx);
        assert_eq!(state().mode.get_untracked(), ViewMode::TwoUp);
        let b = q.open("form.pdf");
        state().mode.set(ViewMode::SinglePage);
        state().rotation.set(0);
        settle(q.cx);
        // Going from one to the other brings each one's layout along.
        q.ws.active.set(Some(a.id));
        settle(q.cx);
        let l = state().layout_untracked();
        assert_eq!((l.mode, l.rotation), (ViewMode::TwoUp, 90));
        q.ws.active.set(Some(b.id));
        settle(q.cx);
        let l = state().layout_untracked();
        assert_eq!((l.mode, l.rotation), (ViewMode::SinglePage, 0));
        // And so does closing and opening again.
        q.ws.close(a.id);
        settle(q.cx);
        q.run("file.open", json!({ "path": guide }));
        let l = state().layout_untracked();
        assert_eq!((l.mode, l.rotation), (ViewMode::TwoUp, 90));
    }
}

// ---- Carry over comments ---------------------------------------------------

/// The older version with two highlights: on words that stay, and on "March.",
/// which the newer one replaced.
fn commented_old(q: &mut Quire) -> PathBuf {
    let old = q.open("compare-old.pdf");
    for (x0, x1, text) in [(268.6, 393.1, "When?"), (420.6, 469.5, "Really?")] {
        let quad = [x0, 186.5, x1, 186.5, x0, 204.4, x1, 204.4];
        q.run("annot.add", json!({ "type": "highlight", "page": 1, "quads": [quad], "text": text }));
    }
    old.path.get_untracked().unwrap()
}

fn said(doc: Doc) -> Vec<String> {
    let mut all: Vec<String> = doc
        .annotations
        .with_untracked(|l| l.iter().filter(|a| a.is_comment()).filter_map(|a| a.contents.clone()).collect());
    all.sort();
    all
}

#[gpui::test]
fn comments_carry_over_to_the_same_words_and_unsure_ones_are_listed(cx: &mut TestAppContext) {
    let mut q = start(cx, "carry");
    // Not saved: an open document counts as it is now.
    let old = commented_old(&mut q);
    let doc = q.open("compare-new.pdf");
    let same = q.try_run("comment.carry_over", json!({ "path": doc.path.get_untracked().unwrap() }));
    assert!(same.unwrap_err().contains("older version"));

    let reply = q.run("comment.carry_over", json!({ "path": old }));
    assert_eq!(reply["carried"], 1, "{reply}");
    assert_eq!(reply["unsure"][0]["contents"], "Really?", "{reply}");
    assert_eq!(reply["unsure"][0]["old_page"], 1);
    assert!(!reply["unsure"][0]["reason"].as_str().unwrap().is_empty());
    assert_eq!(said(doc), ["When?"]);
    // On "launch is planned", which starts 8 points further right here.
    let x = doc.annotations.with_untracked(|l| l[0].quads[0][0]);
    assert!((x - 276.6).abs() < 1., "{x}");

    let again = q.run("comment.carry_over", json!({ "path": old }));
    assert_eq!((&again["carried"], &again["already_there"]), (&json!(0), &json!(1)), "{again}");
    assert_eq!(said(doc), ["When?"]);

    // One step to undo.
    q.run("edit.undo", json!({}));
    assert!(said(doc).is_empty());
    let all = q.run("comment.carry_over", json!({ "path": old, "place_unsure": true }));
    assert_eq!(all["carried"], 2, "{all}");
    q.run("edit.undo", json!({}));
    assert!(said(doc).is_empty());
}

#[gpui::test]
fn an_unsure_comment_is_placed_from_the_list(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut q = start(cx, "carry-list");
    let old = commented_old(&mut q);
    let doc = q.open("compare-new.pdf");
    let args = Args::new().with("path", old.display().to_string());
    q.choose("comment.carry_over", args).unwrap();
    for _ in 0..500 {
        if ripplet::testing::exists(q.cx, "carry-place") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        settle(q.cx);
    }
    assert_eq!(said(doc), ["When?"], "the sure one is there");
    assert!(ripplet::testing::exists(q.cx, "carry-picture"));
    click(q.cx, "carry-place");
    settle(q.cx);
    assert_eq!(said(doc), ["Really?", "When?"]);
    assert!(!ripplet::testing::exists(q.cx, "carry-place"), "nothing left to place");
    let selected = doc.selected_annot.get_untracked().expect("the placed one, to move it");
    let text = |key| {
        doc.annotations.with_untracked(|l| l.iter().find(|a| a.key() == key).and_then(|a| a.contents.clone()))
    };
    assert_eq!(text(selected).as_deref(), Some("Really?"));
}

#[gpui::test]
fn an_open_older_version_is_offered(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut q = start(cx, "carry-choose");
    commented_old(&mut q);
    let doc = q.open("compare-new.pdf");
    q.choose("comment.carry_over", Args::new()).unwrap();
    click(q.cx, "carry-from-0");
    for _ in 0..500 {
        if ripplet::testing::exists(q.cx, "carry-skip") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        settle(q.cx);
    }
    assert_eq!(said(doc), ["When?"]);
    // Skipping the last one ends it.
    click(q.cx, "carry-skip");
    settle(q.cx);
    assert!(!ripplet::testing::exists(q.cx, "carry-skip"));
    assert_eq!(said(doc), ["When?"]);
}

#[gpui::test]
fn a_protected_older_version_asks_for_its_password(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut q = start(cx, "carry-password");
    let old = commented_old(&mut q);
    q.run("protect.password", json!({ "open_password": "sesame" }));
    q.run("file.save", json!({}));
    q.run("file.close", json!({}));
    let doc = q.open("compare-new.pdf");
    let no = q.try_run("comment.carry_over", json!({ "path": old })).unwrap_err();
    assert!(no.contains("password"), "{no}");
    let wrong = q.try_run("comment.carry_over", json!({ "path": old, "password": "nope" }));
    assert!(wrong.unwrap_err().contains("wrong"));
    assert!(said(doc).is_empty());

    q.choose("comment.carry_over", Args::new().with("path", old.display().to_string())).unwrap();
    let wait = |q: &mut Quire, id: &'static str| {
        for _ in 0..500 {
            if ripplet::testing::exists(q.cx, id) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            settle(q.cx);
        }
        let toasts: Vec<String> = untrack(toast::current).iter().map(|t| t.message.to_string()).collect();
        let asks = ripplet::testing::exists(q.cx, "carry-password-go");
        panic!("no {id}; said {toasts:?}; still asking: {asks}");
    };
    wait(&mut q, "carry-password-go");
    ripplet::testing::type_text(q.cx, "sesame");
    click(q.cx, "carry-password-go");
    wait(&mut q, "carry-place");
    assert_eq!(said(doc), ["When?"]);
}

// ---- The research board ----------------------------------------------------

/// Presses, moves in steps and lets go.
fn drag_by_hand(q: &mut Quire, from: gpui::Point<gpui::Pixels>, to: gpui::Point<gpui::Pixels>) {
    let (left, none) = (gpui::MouseButton::Left, gpui::Modifiers::default());
    q.cx.simulate_mouse_down(from, left, none);
    for i in 1..=4 {
        q.cx.simulate_mouse_move(from + (to - from) * (i as f32 / 4.), left, none);
        settle(q.cx);
    }
    q.cx.simulate_mouse_up(to, left, none);
    settle(q.cx);
}

/// Where a card is, a little inside its corner.
fn on_card(q: &mut Quire, card: &'static str) -> gpui::Point<gpui::Pixels> {
    q.cx.debug_bounds(card).unwrap_or_else(|| panic!("{card} isn't shown")).origin
        + gpui::point(px(14.), px(14.))
}

fn click_at(q: &mut Quire, at: gpui::Point<gpui::Pixels>, times: usize) {
    for click_count in 1..=times {
        let (button, modifiers) = (gpui::MouseButton::Left, gpui::Modifiers::default());
        q.cx.simulate_event(gpui::MouseDownEvent {
            position: at,
            modifiers,
            button,
            click_count,
            first_mouse: false,
        });
        q.cx.simulate_event(gpui::MouseUpEvent { position: at, modifiers, button, click_count });
        settle(q.cx);
    }
}

fn card_texts(q: &mut Quire) -> Vec<String> {
    let cards = q.run("board.list", json!({}));
    cards.as_array().unwrap().iter().map(|c| c["text"].as_str().unwrap_or("figure").to_string()).collect()
}

#[gpui::test]
fn a_passage_is_dragged_to_the_board_and_leads_back(cx: &mut TestAppContext) {
    let mut q = start(cx, "board");
    let doc = q.open("compare-old.pdf");
    q.run("view.select-tool", json!({}));
    q.run("view.board", json!({}));
    assert_eq!(q.run("board.list", json!({})), json!([]));
    let (hint, pane) = (q.cx.debug_bounds("board-hint").unwrap(), q.cx.debug_bounds("board").unwrap());
    assert_eq!(hint, pane, "it says what to do");

    // Select "launch is planned", then take it over.
    let (from, to) = (on_page(&mut q, doc, 0, 270., 195.), on_page(&mut q, doc, 0, 391., 195.));
    drag_by_hand(&mut q, from, to);
    assert_eq!(crate::selection::selected_text(doc).unwrap().trim(), "launch is planned");
    let on = on_page(&mut q, doc, 0, 330., 195.);
    let board = q.cx.debug_bounds("board-view").unwrap();
    let place = board.origin + gpui::point(px(60.), px(80.));
    drag_by_hand(&mut q, on, place);
    let cards = q.run("board.list", json!({}));
    assert_eq!((&cards[0]["text"], &cards[0]["page"]), (&json!("launch is planned"), &json!(1)), "{cards}");
    assert!(crate::selection::has_selection(doc), "dragging it keeps the selection");
    let shown = q.cx.debug_bounds("board-card-1").unwrap();
    assert!((f32::from(shown.origin.x - place.x)).abs() < 2., "it is where it was dropped");
    assert!((f32::from(shown.size.width) - 260.).abs() < 2., "at full size, readable");

    // Dragged on the board, it moves; the space beside it moves everything.
    let grab = on_card(&mut q, "board-card-1");
    drag_by_hand(&mut q, grab, grab + gpui::point(px(-40.), px(30.)));
    let after = q.cx.debug_bounds("board-card-1").unwrap().origin;
    assert!((f32::from(after.x - shown.origin.x) + 40.).abs() < 2., "{shown:?} {after:?}");
    let ground = board.origin + gpui::point(px(200.), px(500.));
    drag_by_hand(&mut q, ground, ground + gpui::point(px(25.), px(-60.)));
    let panned = q.cx.debug_bounds("board-card-1").unwrap().origin;
    assert!((f32::from(panned.y - after.y) + 60.).abs() < 2., "{after:?} {panned:?}");
    assert_eq!(q.run("board.list", json!({}))[0]["y"], {
        let y = cards[0]["y"].as_f64().unwrap() + 30.;
        json!(y)
    });

    // From another document, its source leads back to the words. A click on
    // the card only selects it.
    let other = q.open("field-guide.pdf");
    crate::selection::clear(doc);
    let card = on_card(&mut q, "board-card-1");
    click_at(&mut q, card, 1);
    assert_eq!(q.ws.doc().unwrap().id, other.id);
    click(q.cx, "board-source-1");
    settle(q.cx);
    assert_eq!(q.ws.doc().unwrap().id, doc.id);
    assert_eq!(crate::selection::selected_text(doc).unwrap().trim(), "launch is planned");
    // So does a double-click.
    q.ws.active.set(Some(other.id));
    settle(q.cx);
    let card = on_card(&mut q, "board-card-1");
    click_at(&mut q, card, 2);
    assert_eq!(q.ws.doc().unwrap().id, doc.id);
    let text = q.run("board.copy", json!({}));
    assert_eq!(text["text"], "> launch is planned\n>\n> (compare-old.pdf, page 1)");
}

/// A smaller view makes the page smaller. What is under the pointer is still
/// what one sees there.
#[gpui::test]
fn presses_land_where_they_look_after_a_resize(cx: &mut TestAppContext) {
    let mut q = start(cx, "resize");
    q.cx.simulate_resize(gpui::size(px(1600.), px(1500.)));
    let doc = q.open("compare-old.pdf");
    q.run("view.fit-page", json!({}));
    q.cx.simulate_resize(gpui::size(px(800.), px(1500.)));
    settle(q.cx);
    let max = crate::viewer::layout(doc).unwrap().max_scroll();
    let at = doc.scroll.get_untracked();
    assert!(at.0 <= max.0 && at.1 <= max.1, "scrolled to {at:?}, but drawn within {max:?}");
}

/// Editing a paragraph happens where it is: the page stays put, and what is
/// typed wraps at the page's margin. The sample was printed from a browser,
/// which cuts off whatever is drawn beyond.
#[gpui::test]
fn text_is_edited_in_its_place(cx: &mut TestAppContext) {
    let mut q = start(cx, "edit-place");
    let doc = q.open("compare-old.pdf");
    q.run("edit.edit_text", json!({}));
    let block = |q: &mut Quire, n: usize| q.run("edit.text-blocks", json!({}))["blocks"][n].clone();
    let side = |b: &Value, n: usize| b["rect"][n].as_f64().unwrap();
    let before = block(&mut q, 1);
    let page = on_page(&mut q, doc, 0, 0., 0.);
    let view = before["view_rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32);
    let view: Vec<f32> = view.collect();
    let at = on_page(&mut q, doc, 0, view[0] + 40., (view[1] + view[3]) / 2.);
    click_at(&mut q, at, 1);
    assert!(crate::edit_text::is_editing());
    assert_eq!(on_page(&mut q, doc, 0, 0., 0.), page, "opening a paragraph doesn't move the page");
    let editor = q.cx.debug_bounds("edit-text-editor-1").expect("the editor is shown");
    assert!((editor.left() - on_page(&mut q, doc, 0, view[0], 0.).x).abs() < px(1.));
    assert!(editor.contains(&at));

    q.cx.simulate_input(" and a few words more than the line has room for");
    settle(q.cx);
    q.run("edit.edit-text.apply", json!({}));
    settle(q.cx);
    let after = block(&mut q, 1);
    assert_eq!(after["rows"], json!(2), "{after}");
    assert!(
        (side(&after, 0) - side(&before, 0)).abs() < 0.5 && (side(&after, 3) - side(&before, 3)).abs() < 0.5
    );
    let margin = doc.pages.get_untracked()[0].width as f64 - side(&before, 0);
    assert!(side(&after, 2) <= margin + 0.5, "{after} stays within {margin}");
}

/// On a turned page too, longer text wraps within the page.
#[gpui::test]
fn text_is_edited_on_a_turned_page(cx: &mut TestAppContext) {
    let mut q = start(cx, "edit-turned");
    let doc = q.open("compare-old.pdf");
    for turns in 1..4 {
        q.run("pages.rotate-right", json!({}));
        let block = |q: &mut Quire| q.run("edit.text-blocks", json!({}))["blocks"][1].clone();
        let side = |b: &Value, i: usize| b["view_rect"][i].as_f64().unwrap();
        let before = block(&mut q);
        let words =
            format!("{} and a few words more than the line has room for", before["text"].as_str().unwrap());
        q.run("edit.edit-block", json!({ "block": 1, "text": words }));
        settle(q.cx);
        let after = block(&mut q);
        let page = doc.pages.get_untracked()[0].clone();
        for i in 0..4 {
            let most = if i % 2 == 0 { page.width } else { page.height } as f64;
            assert!(
                (0. ..=most).contains(&side(&after, i)),
                "{turns}: {after} in {}x{}",
                page.width,
                page.height
            );
        }
        doc.undo().unwrap();
    }
}

#[gpui::test]
fn the_board_has_keys_and_an_undo_of_its_own(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-keys");
    let doc = q.open("compare-old.pdf");
    q.run("pages.rotate-right", json!({}));
    let turned = doc.pages.get_untracked()[0].clone();
    q.run("view.board", json!({}));
    for (text, x, y) in [("One", 0, 0), ("Two", 0, 100), ("Three", 0, 200)] {
        q.run("board.note", json!({ "text": text, "x": x, "y": y }));
    }
    let one = on_card(&mut q, "board-card-1");
    click_at(&mut q, one, 1);
    press(q.cx, "down");
    press(q.cx, "delete");
    assert_eq!(card_texts(&mut q), ["One", "Three"]);
    // Undoing here leaves the document alone.
    press(q.cx, "ctrl-z");
    assert_eq!(card_texts(&mut q), ["One", "Two", "Three"]);
    press(q.cx, "ctrl-shift-z");
    assert_eq!(card_texts(&mut q), ["One", "Three"]);
    press(q.cx, "ctrl-z");
    assert_eq!(doc.pages.get_untracked()[0], turned);

    // Moving with the keys is one step.
    click_at(&mut q, one, 1);
    for _ in 0..3 {
        press(q.cx, "shift-right");
    }
    assert_eq!(q.run("board.list", json!({}))[0]["x"], json!(30.0));
    press(q.cx, "ctrl-z");
    assert_eq!(q.run("board.list", json!({}))[0]["x"], json!(0.0));
    // Moves of different cards are different steps.
    press(q.cx, "shift-right");
    press(q.cx, "down");
    press(q.cx, "shift-right");
    let xs = |q: &mut Quire| {
        let cards = q.run("board.list", json!({}));
        cards.as_array().unwrap().iter().map(|c| c["x"].as_f64().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(xs(&mut q), [10., 10., 0.]);
    press(q.cx, "ctrl-z");
    assert_eq!(xs(&mut q), [10., 0., 0.]);
    press(q.cx, "ctrl-z");
    // A new note left empty goes, and nothing else is undone with it.
    let texts = card_texts(&mut q);
    press(q.cx, "n");
    let undo = q.cx.debug_bounds("board-undo").unwrap().center();
    click_at(&mut q, undo, 1);
    assert_eq!(card_texts(&mut q), texts);
    // What is being written is kept when Quire quits.
    press(q.cx, "n");
    q.cx.simulate_input("Half a thought");
    q.cx.update(|_, _| crate::board::keep_note());
    settle(q.cx);
    assert!(card_texts(&mut q).contains(&"Half a thought".to_string()));
    // It is one step, and Undo stays where it is for the next press.
    click_at(&mut q, undo, 1);
    assert_eq!(card_texts(&mut q), texts);
    click_at(&mut q, undo, 1);
    assert_eq!(card_texts(&mut q), ["One", "Two"]);
    click(q.cx, "board-redo");
    settle(q.cx);
    assert_eq!(card_texts(&mut q), texts);
    // A button on the board doesn't keep the keyboard.
    let tidy = q.cx.debug_bounds("board-tidy").unwrap().center();
    let places = |q: &mut Quire| {
        let cards = q.run("board.list", json!({}));
        cards.as_array().unwrap().iter().map(|c| (c["x"].clone(), c["y"].clone())).collect::<Vec<_>>()
    };
    let before = places(&mut q);
    click_at(&mut q, tidy, 1);
    assert_ne!(places(&mut q), before);
    press(q.cx, "ctrl-z");
    assert_eq!(places(&mut q), before);
    press(q.cx, "ctrl-a");
    press(q.cx, "delete");
    assert!(card_texts(&mut q).is_empty());
    press(q.cx, "ctrl-z");
    assert_eq!(card_texts(&mut q).len(), 3);

    // In the document, the keys are the document's again.
    let page = on_page(&mut q, doc, 0, 20., 20.);
    q.cx.simulate_click(page, gpui::Modifiers::default());
    settle(q.cx);
    press(q.cx, "ctrl-z");
    assert_ne!(doc.pages.get_untracked()[0], turned);
    assert_eq!(card_texts(&mut q).len(), 3);
}

#[gpui::test]
fn notes_are_written_on_the_board(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-notes");
    q.run("view.board", json!({}));
    let empty = q.cx.debug_bounds("board-view").unwrap().origin + gpui::point(px(90.), px(300.));
    click_at(&mut q, empty, 2);
    ripplet::testing::type_text(q.cx, "Ask n0 one");
    // Typing is not the board's keys: "n" started no other note, and undo is
    // the text field's.
    press(q.cx, "backspace");
    press(q.cx, "ctrl-enter");
    assert_eq!(card_texts(&mut q), ["Ask n0 on"]);
    // Then the keys are the board's again, and all of the note is one step.
    press(q.cx, "ctrl-z");
    assert!(card_texts(&mut q).is_empty());
    press(q.cx, "ctrl-shift-z");
    assert_eq!(card_texts(&mut q), ["Ask n0 on"]);
    press(q.cx, "n");
    press(q.cx, "escape");
    assert_eq!(card_texts(&mut q), ["Ask n0 on"]);
    press(q.cx, "ctrl-a");
    press(q.cx, "delete");
    assert!(card_texts(&mut q).is_empty());
    press(q.cx, "ctrl-z");
    // A double-click changes it.
    let card = on_card(&mut q, "board-card-1");
    click_at(&mut q, card, 2);
    press(q.cx, "ctrl-a");
    ripplet::testing::type_text(q.cx, "Ask them");
    click_at(&mut q, empty + gpui::point(px(0.), px(200.)), 1);
    assert_eq!(card_texts(&mut q), ["Ask them"]);
    // One left empty was never there.
    click_at(&mut q, empty + gpui::point(px(0.), px(200.)), 2);
    click_at(&mut q, empty + gpui::point(px(100.), px(-250.)), 1);
    assert_eq!(card_texts(&mut q), ["Ask them"]);
    click(q.cx, "board-undo");
    settle(q.cx);
    assert_eq!(card_texts(&mut q), ["Ask n0 on"]);
}

#[gpui::test]
fn an_area_of_a_page_goes_on_the_board(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-area");
    let doc = q.open("field-guide.pdf");
    q.choose("board.add-area", Args::new()).unwrap();
    let (from, to) = (on_page(&mut q, doc, 0, 100., 100.), on_page(&mut q, doc, 0, 300., 200.));
    drag_by_hand(&mut q, from, to);
    let cards = q.run("board.list", json!({}));
    assert_eq!((&cards[0]["kind"], &cards[0]["page"]), (&json!("figure"), &json!(1)), "{cards}");
    let png = std::fs::read(cards[0]["picture"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    let shown = q.cx.debug_bounds("board-card-1").unwrap().size;
    assert!(shown.height > px(130.) && shown.height < px(180.), "as wide as high: {shown:?}");
    // Only that one: the next drag selects text again.
    assert_eq!(crate::view::tool(), crate::view::Tool::Select);
    assert!(!crate::board::wants_area());
    click(q.cx, "board-source-1");
    assert_eq!(q.run("board.copy", json!({}))["text"], "[Figure: field-guide.pdf, page 1]");
}

#[gpui::test]
fn boards_are_kept_apart_and_across_starts(cx: &mut TestAppContext) {
    let mut q = start(cx, "boards");
    q.run("board.note", json!({ "text": "On the first" }));
    q.run("board.new", json!({ "name": "Thesis" }));
    assert!(card_texts(&mut q).is_empty());
    q.run("board.note", json!({ "text": "On the second" }));
    q.run("board.show", json!({ "id": 1 }));
    assert_eq!(card_texts(&mut q), ["On the first"]);
    // Undoing shows the board it happens on.
    click(q.cx, "board-undo");
    settle(q.cx);
    assert!(card_texts(&mut q).is_empty());
    let boards = q.run("board.boards", json!({}));
    assert_eq!((&boards[1]["name"], &boards[1]["shown"]), (&json!("Thesis"), &json!(true)));
    click(q.cx, "board-redo");
    settle(q.cx);
    assert_eq!(card_texts(&mut q), ["On the second"]);
    q.cx.update(|_, _| ripplet::persist::flush());
    let saved = std::fs::read_to_string(q.dir.join("state.json")).unwrap();
    assert!(saved.contains("On the first") && saved.contains("Thesis"));
}

#[gpui::test]
fn a_changed_file_never_leads_to_other_words(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-changed");
    let doc = q.open("compare-old.pdf");
    let at = |glyph| crate::selection::GlyphPos { page: 0, glyph };
    crate::selection::set(doc, at(20), at(30));
    settle(q.cx);
    q.run("board.add", json!({}));
    q.run("file.close", json!({}));
    std::fs::copy(q.copy("compare-new.pdf"), q.dir.join("compare-old.pdf")).unwrap();
    let went = q.run("board.go", json!({ "id": 1 }));
    assert_eq!(went, json!({ "page": 1, "found": false }));
    assert!(!crate::selection::has_selection(q.ws.doc().unwrap()));
}

// ---- Updates ---------------------------------------------------------------

#[gpui::test]
fn an_update_is_offered_and_restarting_asks_about_changes(cx: &mut TestAppContext) {
    let mut q = start(cx, "update");
    let doc = q.open("compare-old.pdf");
    let path = doc.path.get_untracked().unwrap();
    assert!(!ripplet::testing::exists(q.cx, "update-badge"));
    q.cx.update(|_, _| {
        crate::update::updater().pretend_found("9.0.0", "### Better\n\n- **Fast.** Very\n  fast\n")
    });
    settle(q.cx);
    click(q.cx, "update-badge");
    settle(q.cx);
    assert!(ripplet::testing::exists(q.cx, "update-notes"));
    // Tests run a copy built from source: that isn't replaced.
    assert!(
        ripplet::testing::exists(q.cx, "update-page") && !ripplet::testing::exists(q.cx, "update-install")
    );
    q.cx.update(|_, _| crate::update::updater().pretend_installed());
    settle(q.cx);
    q.run("pages.rotate-right", json!({}));
    click(q.cx, "update-restart");
    settle(q.cx);
    assert!(crate::safety::prompt_open(), "unsaved changes come first");
    assert!(crate::safety::take_restart().is_none());
    click(q.cx, "unsaved-cancel");
    settle(q.cx);

    // Skipped, it isn't mentioned again, but a later one is.
    q.cx.update(|_, _| crate::update::updater().pretend_found("9.0.0", "- x"));
    settle(q.cx);
    click(q.cx, "update-badge");
    settle(q.cx);
    click(q.cx, "update-skip");
    settle(q.cx);
    q.cx.update(|_, _| crate::update::updater().pretend_found("9.0.0", "- x"));
    settle(q.cx);
    assert!(!ripplet::testing::exists(q.cx, "update-badge"));
    q.cx.update(|_, _| crate::update::updater().pretend_found("9.0.1", "- x"));
    settle(q.cx);
    assert!(ripplet::testing::exists(q.cx, "update-badge"));

    // Not saving is an answer: the same files open again.
    q.cx.update(|_, _| crate::update::updater().pretend_installed());
    settle(q.cx);
    click(q.cx, "update-badge");
    settle(q.cx);
    click(q.cx, "update-restart");
    settle(q.cx);
    click(q.cx, "unsaved-discard");
    settle(q.cx);
    assert_eq!(crate::safety::take_restart(), Some(vec![path]));
}

// ---- Continue where you left off -------------------------------------------

#[gpui::test]
fn a_file_opens_where_it_was_left(cx: &mut TestAppContext) {
    let mut q = start(cx, "resume");
    let doc = q.open("field-guide.pdf");
    let path = doc.path.get_untracked().unwrap();
    let last = doc.page_count() - 1;
    assert!(last >= 2);
    crate::viewer::zoom_to(doc, 1.5, None);
    crate::viewer::show_place(doc, last - 1, Some(100.));
    settle(q.cx);
    let left = (crate::viewer::place(doc).unwrap(), doc.zoom.get_untracked());
    q.run("file.close", json!({}));

    let reopen = |q: &mut Quire| {
        q.run("file.open", json!({ "path": path }));
        q.ws.doc().unwrap()
    };
    let doc = reopen(&mut q);
    let now = (crate::viewer::place(doc).unwrap(), doc.zoom.get_untracked());
    assert!(now.0.0 == left.0.0 && (now.0.1 - left.0.1).abs() < 0.01 && now.1 == left.1, "{now:?} {left:?}");

    // Also noted while reading, in case the app is killed.
    crate::viewer::show_page(doc, 1);
    q.cx.executor().advance_clock(std::time::Duration::from_secs(4));
    settle(q.cx);
    doc.path.set(None); // Closing now notes nothing.
    q.ws.close(doc.id);
    let doc = reopen(&mut q);
    assert_eq!(crate::viewer::place(doc).unwrap().0, 1);

    // Clearing the recent files forgets it.
    q.ws.close(doc.id);
    q.cx.update(|_, _| crate::home::clear_recent()).unwrap();
    let doc = reopen(&mut q);
    assert_eq!((doc.current.get_untracked(), doc.scroll.get_untracked().1), (0, 0.));
}

/// Page pictures and text are cached by a document's `look`, so two states
/// must never share one.
#[gpui::test]
fn no_two_states_of_a_document_share_an_identity(cx: &mut TestAppContext) {
    let mut q = start(cx, "looks");
    let doc = q.open("compare-old.pdf");
    let bytes = || crate::doc::with_document(doc.id, |d| d.display.to_vec()).unwrap();
    let mut seen = std::collections::HashMap::from([(doc.look.get_untracked(), bytes())]);
    for i in 0..60 {
        let edit = pdfcraft_engine::Edit::EditTextBlock {
            page: 0,
            block: 1,
            text: format!("number {i}"),
            style: Default::default(),
        };
        doc.apply(edit).unwrap();
        let now = bytes();
        let old = seen.insert(doc.look.get_untracked(), now.clone());
        assert!(old.is_none_or(|old| old == now), "edit {i} has the identity of an earlier state");
        if i % 3 == 2 {
            doc.undo().unwrap();
            let now = bytes();
            let old = seen.insert(doc.look.get_untracked(), now.clone());
            assert!(old.is_none_or(|old| old == now), "undoing {i} has the identity of another state");
        }
    }
}

/// Deleting the last pages while one is shown changes the pages and the page
/// number together.
#[gpui::test]
fn a_change_to_a_document_is_seen_whole(cx: &mut TestAppContext) {
    let mut q = start(cx, "whole-change");
    let doc = q.open("field-guide.pdf");
    let count = doc.page_count();
    doc.current.set(count - 1);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = seen.clone();
    let _root = ripplet::Root::new(|| {
        effect(move || log.borrow_mut().push((doc.current.get(), doc.pages.with(|p| p.len()))));
    });
    doc.apply(pdfcraft_engine::Edit::DeletePages { pages: (1..count).collect() }).unwrap();
    assert_eq!(*seen.borrow(), [(count - 1, count), (0, 1)]);
}

// ---- The window's look ----------------------------------------------------

#[gpui::test]
fn recent_files_show_their_first_page_unless_they_took_a_password(cx: &mut TestAppContext) {
    let mut q = start(cx, "covers");
    let doc = q.open("field-guide.pdf");
    let path = doc.path.get_untracked().unwrap().canonicalize().unwrap().display().to_string();
    q.cx.executor().advance_clock(std::time::Duration::from_secs(2));
    settle(q.cx);
    let cover = q.cx.update(|_, _| crate::covers::of(&path)).expect("a picture of the first page");
    assert!(crate::covers::png_ratio(cover.straight.bytes()) > 1.2);
    let folder = q.dir.join("data/covers");
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
    #[cfg(unix)]
    for private in [q.dir.join("data"), folder.clone()] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&private).unwrap().permissions().mode() & 0o777, 0o700, "{private:?}");
    }

    // One that asked for a password gets a plain card.
    let locked = q.dir.join("form.pdf");
    q.open("form.pdf");
    q.cx.executor().advance_clock(std::time::Duration::from_secs(2));
    settle(q.cx);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 6);
    q.run("document.protect", json!({ "open_password": "open sesame" }));
    q.run("file.save", json!({}));
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3, "it has a password now");
    q.run("file.close", json!({}));
    q.run("file.open", json!({ "path": locked, "password": "open sesame" }));
    q.cx.executor().advance_clock(std::time::Duration::from_secs(2));
    settle(q.cx);
    let locked = locked.canonicalize().unwrap().display().to_string();
    assert!(q.cx.update(|_, _| crate::home::is_recent(&locked)));
    assert!(q.cx.update(|_, _| crate::covers::of(&locked)).is_none());
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);

    // The home screen opens them; clearing the list deletes the pictures.
    for doc in q.ws.docs.get_untracked() {
        q.ws.close(doc.id);
    }
    settle(q.cx);
    click(q.cx, "recent-1");
    assert_eq!(q.ws.doc().unwrap().name.get_untracked(), "field-guide.pdf");
    q.cx.update(|_, _| crate::home::clear_recent()).unwrap();
    assert!(!folder.exists());
    assert!(q.cx.update(|_, _| crate::covers::of(&path)).is_none());
}

#[gpui::test]
fn the_dock_switches_tools_and_steps_aside_while_scrolling(cx: &mut TestAppContext) {
    let mut q = start(cx, "dock");
    let doc = q.open("field-guide.pdf");
    for (button, tool) in [
        ("strip-hand", crate::view::Tool::Hand),
        ("strip-redact", crate::view::Tool::Redact),
        ("strip-select", crate::view::Tool::Select),
    ] {
        click(q.cx, button);
        assert_eq!(crate::view::state().tool.get_untracked(), tool);
    }
    // The dock and the pills never overlap, however narrow the window is.
    for width in [1600., 1310., 1290., 1100., 1070., 1000., 960., 900., 800., 640.] {
        q.cx.simulate_resize(gpui::size(px(width), px(800.)));
        settle(q.cx);
        let [page, dock, zoom] = ["page-pill", "tool-strip", "zoom-pill"]
            .map(|s| q.cx.debug_bounds(s).unwrap_or_else(|| panic!("no {s} at {width}")));
        for (a, b) in [(page, dock), (dock, zoom), (page, zoom)] {
            assert!(!a.intersects(&b), "{width}: {a:?} {b:?}");
        }
        assert!(zoom.right() <= px(width), "{width}: {zoom:?}");
    }
    q.cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    settle(q.cx);
    click(q.cx, "status-next");
    assert_eq!(doc.current.get_untracked(), 1);
    click(q.cx, "status-zoom");
    click(q.cx, "status-actual-size");
    assert_eq!(doc.zoom.get_untracked(), 1.);
    assert!(q.cx.debug_bounds("zoom-panel").is_none());

    let shown = |q: &mut Quire| q.cx.update(|_, _| crate::toolstrip::shown());
    assert_eq!(shown(&mut q), 1.);
    let place = q.cx.debug_bounds("tool-strip").unwrap();
    q.cx.update(|_, _| crate::toolstrip::hush());
    q.cx.executor().advance_clock(std::time::Duration::from_millis(300));
    settle(q.cx);
    assert_eq!(shown(&mut q), 0.);
    assert!(q.cx.debug_bounds("tool-strip").unwrap().top() >= px(800.), "out of sight");
    q.cx.executor().advance_clock(std::time::Duration::from_secs(2));
    settle(q.cx);
    assert_eq!(shown(&mut q), 1.);
    assert_eq!(q.cx.debug_bounds("tool-strip").unwrap(), place);
    // It stays where it is for those who asked for less motion.
    q.cx.update(|_, cx| ripplet::set_reduced_motion(cx, true));
    q.cx.update(|_, _| crate::toolstrip::hush());
    q.cx.executor().advance_clock(std::time::Duration::from_millis(300));
    settle(q.cx);
    assert_eq!(shown(&mut q), 1.);
    q.cx.update(|_, cx| ripplet::set_reduced_motion(cx, false));
}

#[gpui::test]
fn dragging_a_pane_makes_the_others_give_way(cx: &mut TestAppContext) {
    let mut q = start(cx, "panes");
    q.open("field-guide.pdf");
    q.cx.simulate_resize(gpui::size(px(1300.), px(900.)));
    settle(q.cx);
    click(q.cx, "board-toggle");
    let width = |q: &mut Quire, name: &'static str| {
        settle(q.cx);
        settle(q.cx);
        f32::from(q.cx.debug_bounds(name).unwrap().size.width)
    };
    let (panel, board) = (width(&mut q, "panel-thumbnails"), width(&mut q, "board"));
    let set = |q: &mut Quire, to: f32| q.cx.update(|_, _| crate::board::width().unwrap().set(to));
    set(&mut q, 1200.);
    assert!(width(&mut q, "board") > board + 100.);
    assert!(width(&mut q, "panel-thumbnails") < panel - 50.);
    assert!(width(&mut q, "page-view") >= 355.);
    // Given back, the panel is as wide as before.
    set(&mut q, 420.);
    assert_eq!(width(&mut q, "panel-thumbnails"), panel);
    click(q.cx, "board-toggle");
    assert!(q.cx.debug_bounds("board").is_none());
    click(q.cx, "status-fit-page");
    click(q.cx, "status-fit-width");
}

/// The page and the home screen keep room to be used, whatever else is open.
#[gpui::test]
fn the_board_never_squeezes_the_page_or_the_home_screen(cx: &mut TestAppContext) {
    let mut q = start(cx, "squeezed");
    q.run("view.board", json!({}));
    for (width, height) in [(1500., 900.), (1100., 700.), (760., 808.), (620., 900.), (900., 600.)] {
        q.cx.simulate_resize(gpui::size(px(width), px(height)));
        settle(q.cx);
        settle(q.cx);
        let title = q.cx.debug_bounds("home-title").unwrap();
        assert!(title.size.height < px(75.), "{width}: the title is on one line: {title:?}");
        let board = q.cx.debug_bounds("board").unwrap();
        assert!(board.size.width >= px(280.) && board.size.height >= px(160.), "{width}: {board:?}");
    }
    q.open("field-guide.pdf");
    for (width, height) in [(1500., 900.), (1100., 700.), (760., 808.), (620., 900.)] {
        q.cx.simulate_resize(gpui::size(px(width), px(height)));
        settle(q.cx);
        settle(q.cx);
        let page = q.cx.debug_bounds("page-view").unwrap().size;
        assert!(page.width >= px(280.) && page.height >= px(300.), "{width}: {page:?}");
        let [left, dock, right] =
            ["page-pill", "tool-strip", "zoom-pill"].map(|id| q.cx.debug_bounds(id).unwrap());
        assert!(!left.intersects(&dock) && !dock.intersects(&right), "{width}: {left:?} {dock:?} {right:?}");
    }
}

#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn a_submenu_opens_beside_its_item_and_waits_for_the_pointer(cx: &mut TestAppContext) {
    let mut q = start(cx, "submenus");
    q.open("field-guide.pdf");
    let size = |q: &mut Quire, w: f32, h: f32| {
        q.cx.simulate_resize(gpui::size(px(w), px(h)));
        settle(q.cx);
    };
    size(&mut q, 1300., 800.);
    let place = |q: &mut Quire, name: &'static str| q.cx.debug_bounds(name);
    let point = |q: &mut Quire, name: &'static str| {
        let to = q.cx.debug_bounds(name).unwrap().center();
        q.cx.simulate_mouse_move(to, None, gpui::Modifiers::default());
        settle(q.cx);
    };
    let wait = |q: &mut Quire| {
        q.cx.executor().advance_clock(std::time::Duration::from_millis(300));
        settle(q.cx);
    };
    click(q.cx, "menubar-View");
    point(&mut q, "menu-item-Page Layout");
    let (item, sub) = (place(&mut q, "menu-item-Page Layout").unwrap(), place(&mut q, "submenu-1").unwrap());
    assert!(sub.left() >= item.right() && sub.top() <= item.top(), "{item:?} {sub:?}");
    // The click that often follows the hover keeps it open.
    click(q.cx, "menu-item-Page Layout");
    assert!(place(&mut q, "submenu-1").is_some());
    // Crossing another item on the way to the submenu doesn't change it.
    point(&mut q, "menu-item-Rotate View");
    assert_eq!(place(&mut q, "submenu-1"), Some(sub));
    q.cx.simulate_mouse_move(sub.center(), None, gpui::Modifiers::default());
    wait(&mut q);
    assert_eq!(place(&mut q, "submenu-1"), Some(sub));
    // Resting on it does, and an item without a submenu closes it.
    point(&mut q, "menu-item-Rotate View");
    wait(&mut q);
    assert!(place(&mut q, "submenu-1").unwrap().top() > sub.top());
    point(&mut q, "menu-item-Zoom In");
    wait(&mut q);
    assert!(place(&mut q, "submenu-1").is_none());
    // With a menu open, pointing at another's name goes to that one.
    point(&mut q, "menubar-Edit");
    assert!(place(&mut q, "menu-item-Zoom In").is_none());
    press(q.cx, "escape");
    q.cx.executor().advance_clock(std::time::Duration::from_millis(400));
    settle(q.cx);
    // At the right edge it opens to the left of its item, and in a low
    // window the menu stays below the bar.
    size(&mut q, 420., 420.);
    click(q.cx, "menubar-menus");
    click(q.cx, "menubar-View");
    let bar = place(&mut q, "menubar-View").unwrap();
    assert!(place(&mut q, "menu-item-Select Tool").unwrap().top() >= bar.bottom());
    point(&mut q, "menu-item-Page Layout");
    let sub = place(&mut q, "submenu-1").unwrap();
    assert!(sub.left() >= px(0.) && sub.right() <= px(420.), "{sub:?}");
}

#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn menus_fold_into_one_button_in_a_narrow_window(cx: &mut TestAppContext) {
    let q = start(cx, "folded");
    q.cx.simulate_resize(gpui::size(px(1300.), px(800.)));
    settle(q.cx);
    assert!(q.cx.debug_bounds("menubar-File").is_some() && q.cx.debug_bounds("menubar-menus").is_none());
    q.cx.simulate_resize(gpui::size(px(800.), px(800.)));
    settle(q.cx);
    assert!(q.cx.debug_bounds("menubar-File").is_none());
    click(q.cx, "menubar-menus");
    click(q.cx, "menubar-View");
    press(q.cx, "escape");
    q.cx.executor().advance_clock(std::time::Duration::from_millis(400));
    settle(q.cx);
    assert!(q.cx.debug_bounds("menubar-menus").is_some());
}

#[gpui::test]
fn the_accent_colour_applies_at_once_and_is_remembered(cx: &mut TestAppContext) {
    let mut q = start(cx, "accent");
    let accent = |q: &mut Quire| q.cx.update(|_, _| crate::view::state().accent.get_untracked());
    let first = accent(&mut q);
    q.run("view.accent.teal", json!({}));
    let teal = accent(&mut q);
    assert_ne!(first, teal);
    q.cx.executor().advance_clock(std::time::Duration::from_secs(3));
    settle(q.cx);
    let saved = std::fs::read_to_string(q.dir.join("state.json")).unwrap();
    assert!(saved.contains("view_accent"), "{saved}");
}

#[gpui::test]
fn dialogs_keep_their_buttons_inside(cx: &mut TestAppContext) {
    let mut q = start(cx, "dialogs");
    q.open("field-guide.pdf");
    for (id, button) in [
        ("doc.compare", "compare-picker-go"),
        ("ocr.recognize", "ocr-recognize-go"),
        ("app.preferences", "prefs-accent-more"),
    ] {
        q.choose(id, Args::new()).unwrap();
        let card = q.cx.debug_bounds("modal").unwrap_or_else(|| panic!("{id} shows no dialog"));
        let button = q.cx.debug_bounds(button).unwrap_or_else(|| panic!("{id} has no {button}"));
        assert!(button.right() + px(12.) <= card.right(), "{id}: {button:?} in {card:?}");
        press(q.cx, "escape");
        assert!(q.cx.debug_bounds("modal").is_none(), "{id}");
    }
}
