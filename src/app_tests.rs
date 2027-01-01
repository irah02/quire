//! The whole app, headless: the real root component in a test window, driven
//! through its commands (as the menus, shortcuts and agents are) and clicks.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfcraft_engine::Edit;
use ripplet::gpui::{self, TestAppContext, VisualTestContext};
use ripplet::prelude::*;
use ripplet::testing::{click, mount_app, press, settle};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::save_tests::{all_text, open};

mod random;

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
    ripplet::persist::set_location(dir.join("data/state.json"));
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
    // Without their object numbers, which are others once the file is rewritten.
    let layers = doc
        .layers
        .with_untracked(|l| l.iter().map(|l| (l.name.clone(), l.visible, l.initial)).collect::<Vec<_>>());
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
        ("layers", format!("{layers:?}")),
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

/// Another program puts a different PDF where the open document's file is.
fn replaced(q: &mut Quire) -> (Doc, PathBuf, Vec<u8>) {
    let doc = q.open("field-guide.pdf");
    let path = doc.path.get_untracked().unwrap();
    q.run("pages.rotate-right", json!({}));
    std::fs::copy(q.copy("compare-old.pdf"), &path).unwrap();
    let theirs = std::fs::read(&path).unwrap();
    (doc, path, theirs)
}

#[gpui::test]
fn saving_asks_before_it_undoes_another_programs_changes(cx: &mut TestAppContext) {
    let mut q = start(cx, "overwrite");
    let (doc, path, theirs) = replaced(&mut q);
    let pages = doc.page_count();
    q.choose("file.save", Args::new()).unwrap();
    assert!(std::fs::read(&path).unwrap() == theirs, "nothing is written before the answer");
    for leave in ["button", "escape", "enter"] {
        if leave == "button" {
            click(q.cx, "overwrite-cancel");
        } else {
            q.choose("file.save", Args::new()).unwrap();
            press(q.cx, leave);
        }
        settle(q.cx);
        assert!(std::fs::read(&path).unwrap() == theirs && doc.dirty.get_untracked(), "{leave}");
    }
    // Elsewhere: both versions are kept.
    q.choose("file.save", Args::new()).unwrap();
    click(q.cx, "overwrite-copy");
    settle(q.cx);
    let copy = q.dir.join("mine.pdf");
    q.cx.simulate_new_path_selection(|_| Some(copy.clone()));
    settle(q.cx);
    assert!(std::fs::read(&path).unwrap() == theirs);
    assert_eq!(open(&copy).page_count(), pages);
    assert_eq!(doc.path.get_untracked(), Some(copy));
    assert!(!doc.dirty.get_untracked());
    // The new file is the document's own: no more questions.
    q.run("pages.rotate-right", json!({}));
    q.run("file.save", json!({}));
}

#[gpui::test]
fn closing_asks_about_another_programs_changes_too(cx: &mut TestAppContext) {
    let mut q = start(cx, "overwrite-close");
    let (doc, path, theirs) = replaced(&mut q);
    let pages = doc.page_count();
    q.choose("file.close", Args::new()).unwrap();
    click(q.cx, "unsaved-save");
    settle(q.cx);
    click(q.cx, "overwrite-cancel");
    settle(q.cx);
    assert!(std::fs::read(&path).unwrap() == theirs);
    assert!(crate::safety::prompt_open(), "still open, and still asking");
    click(q.cx, "unsaved-save");
    settle(q.cx);
    click(q.cx, "overwrite-yes");
    settle(q.cx);
    assert!(q.ws.docs.get_untracked().is_empty());
    assert_eq!(open(&path).page_count(), pages);
}

#[gpui::test]
fn an_agent_is_told_about_another_programs_changes(cx: &mut TestAppContext) {
    let mut q = start(cx, "overwrite-agent");
    let (doc, path, theirs) = replaced(&mut q);
    let error = q.try_run("file.save", json!({})).unwrap_err();
    assert!(error.contains("Another program changed"), "{error}");
    assert!(std::fs::read(&path).unwrap() == theirs);
    q.run("file.save", json!({ "overwrite": true }));
    assert!(!doc.dirty.get_untracked());
}

#[gpui::test]
fn a_file_that_only_got_a_new_date_or_is_gone_is_just_saved(cx: &mut TestAppContext) {
    let mut q = start(cx, "overwrite-touched");
    let doc = q.open("field-guide.pdf");
    let path = doc.path.get_untracked().unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
    q.run("pages.rotate-right", json!({}));
    q.run("file.save", json!({}));
    std::fs::remove_file(&path).unwrap();
    q.run("pages.rotate-right", json!({}));
    q.run("file.save", json!({}));
    assert!(path.exists());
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
    crash_with(dir, "field-guide.pdf", None);
}

fn crash_with(dir: &Path, name: &'static str, password: Option<&'static str>) {
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let mut cx = TestAppContext::single();
        let mut q = start_in(&mut cx, dir);
        let path = q.copy(name);
        q.run("file.open", json!({ "path": path, "password": password }));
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
fn a_recovered_document_knows_its_file_changed(cx: &mut TestAppContext) {
    let mut q = start(cx, "recover-changed");
    let doc = q.open("field-guide.pdf");
    let path = doc.path.get_untracked().unwrap();
    q.run("pages.rotate-right", json!({}));
    q.run("recovery.snapshot", json!({}));
    let index = std::fs::read_to_string(q.dir.join("data/recovery/index.json")).unwrap();
    let entry: Vec<crate::recovery::Entry> = serde_json::from_str(&index).unwrap();
    std::fs::copy(q.copy("compare-old.pdf"), &path).unwrap();
    let bytes = std::fs::read(q.dir.join("data/recovery").join(&entry[0].file)).unwrap();
    let again = Doc::open_recovered("a".into(), bytes, entry[0].path.as_deref(), None).unwrap();
    again.set_stamp(entry[0].stamp);
    assert!(again.changed_on_disk());
}

#[gpui::test]
fn protected_documents_are_restored_with_their_password(cx: &mut TestAppContext) {
    let dir = fresh_dir("crash-protected");
    crash_with(&dir, "encrypted.pdf", Some("keeper"));
    let q = start_in(cx, dir);
    click(q.cx, "recovery-restore");
    settle(q.cx);
    assert!(ripplet::testing::exists(q.cx, "password-ok"), "it asks");
    q.cx.simulate_input("wrong");
    click(q.cx, "password-ok");
    settle(q.cx);
    assert!(q.ws.docs.get_untracked().is_empty() && ripplet::testing::exists(q.cx, "password-ok"));
    press(q.cx, "escape");
    settle(q.cx);
    assert!(ripplet::testing::exists(q.cx, "recovery-restore"), "still on offer");
    assert_eq!(backups(&q.dir), 1);
    click(q.cx, "recovery-restore");
    settle(q.cx);
    q.cx.simulate_input("keeper");
    click(q.cx, "password-ok");
    settle(q.cx);
    let doc = q.ws.doc().expect("restored");
    assert!(doc.dirty.get_untracked());
    assert_eq!(doc.pages.get_untracked()[0].rotation, 90);
    assert!(!ripplet::testing::exists(q.cx, "password-ok"));
    assert!(!ripplet::testing::exists(q.cx, "recovery-restore"));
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
fn redacting_finds_text_in_hidden_layers(cx: &mut TestAppContext) {
    let mut q = start(cx, "redact-layers");
    let doc = q.open("layers.pdf");
    let notes = |q: &mut Quire, doc: Doc| {
        q.ws.active.set(Some(doc.id));
        q.run("layers.set", json!({ "name": "Draft notes", "visible": true }));
        let text = all_text(doc);
        q.run("layers.reset", json!({}));
        text.contains("DRAFT NOTES")
    };
    assert!(notes(&mut q, doc) && !all_text(doc).contains("DRAFT NOTES"), "hidden, but there");
    q.run("redact.search", json!({ "query": "DRAFT NOTES" }));
    q.choose("redact.apply", Args::new()).unwrap();
    click(q.cx, "redact-confirm-apply");
    q.run("file.save", json!({}));
    let path = doc.path.get_untracked().unwrap();
    q.run("file.close", json!({}));
    q.run("file.open", json!({ "path": path }));
    let again = q.ws.doc().unwrap();
    assert!(!notes(&mut q, again));
}

#[gpui::test]
fn the_picture_of_a_file_goes_as_soon_as_it_is_saved(cx: &mut TestAppContext) {
    let mut q = start(cx, "cover-redacted");
    let doc = q.open("compare-old.pdf");
    let path = crate::files::real_path(&doc.path.get_untracked().unwrap()).display().to_string();
    q.cx.executor().advance_clock(std::time::Duration::from_secs(2));
    settle(q.cx);
    assert!(q.cx.update(|_, _| crate::covers::of(&path)).is_some());
    q.cx.update(|_, _| {
        doc.apply(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        doc.save(None).unwrap();
        // Closed before there is time for a new one.
        assert!(crate::covers::of(&path).is_none());
    });
    assert!(!q.dir.join("data/covers").read_dir().is_ok_and(|mut d| d.next().is_some()));
}

/// Saved on the way out: its cover is waited for, or drawn, when Quire closes.
#[gpui::test]
fn closing_while_a_cover_is_made_does_no_harm(cx: &mut TestAppContext) {
    for waited in [0, 1, 2, 3, 5, 8] {
        let mut q = start(cx, &format!("cover-closing-{waited}"));
        let doc = q.open("compare-old.pdf");
        q.cx.update(|_, _| {
            doc.apply(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
            doc.save(None).unwrap();
        });
        for _ in 0..waited {
            q.cx.executor().tick();
        }
        q.cx.update(|window, _| window.remove_window());
        q.cx.executor().advance_clock(std::time::Duration::from_secs(5));
        q.cx.run_until_parked();
    }
}

#[gpui::test]
fn nothing_is_copied_from_a_document_that_forbids_it(cx: &mut TestAppContext) {
    let mut q = start(cx, "no-copying");
    let doc = q.open("restricted.pdf");
    let refused = [
        q.cx.update(|_, _| crate::selection::copy(doc)),
        q.cx.update(|_, _| crate::snapshot::copy_area(doc, 0, [10., 10., 90., 90.], None, None, 0)),
        q.cx.update(|_, _| crate::board::add_area(doc, 0, [10., 10., 90., 90.])),
        q.try_run("comment.export", json!({ "path": q.dir.join("out.xfdf") })),
        q.try_run("text.get", json!({ "all": true })),
        q.try_run("edit.column_select", json!({ "page": 1, "rect": [0, 0, 500, 500] })),
    ];
    for result in refused {
        assert!(result.as_ref().is_err_and(|e| e.contains("doesn't allow copying")), "{result:?}");
    }
    assert!(!q.dir.join("out.xfdf").exists());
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

// ---- Signing --------------------------------------------------------------

fn signing(password: &str, output: &Path) -> Value {
    let certificate = Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/test-signer.p12");
    json!({
        "certificate": certificate, "password": password, "output": output,
        "page": 1, "rect": [72, 72, 260, 130], "reason": "Checked",
    })
}

#[gpui::test]
fn a_signature_is_valid_once_trusted_and_broken_by_a_change(cx: &mut TestAppContext) {
    let mut q = start(cx, "sign");
    q.open("field-guide.pdf");
    let to = q.dir.join("signed.pdf");
    let refused = q.try_run("sign.digital", signing("wrong", &to)).unwrap_err();
    assert!(refused.contains("password"), "{refused}");
    assert!(!to.exists(), "a refused signature writes nothing");

    let signed = q.run("sign.digital", signing("quire-test", &to));
    assert_eq!(
        (&signed["signed"], &signed["validity"]),
        (&json!(true), &json!("unknown")),
        "not trusted yet"
    );
    // What counts is the file, read again.
    let read = |path: &Path| open(path).signatures.get_untracked().first().cloned().expect("a signature");
    let entry = read(&to);
    assert!(entry.signed && entry.visible && entry.status_name() == "unknown");
    assert_eq!((entry.page, entry.reason.as_deref()), (Some(0), Some("Checked")));
    // A person is shown the fingerprint first.
    q.choose("sign.trust", Args::new().with("field", entry.field.clone())).unwrap();
    click(q.cx, "trust-cancel");
    assert_eq!(read(&to).status_name(), "unknown");
    q.choose("sign.trust", Args::new().with("field", entry.field.clone())).unwrap();
    click(q.cx, "trust-confirm");
    settle(q.cx);
    assert_eq!(read(&to).status_name(), "valid");
    // And can take it back.
    q.choose("sign.trusted", Args::new()).unwrap();
    click(q.cx, "untrust-0");
    settle(q.cx);
    assert_eq!(read(&to).status_name(), "unknown");
    click(q.cx, "trusted-close");
    q.run("sign.trust", json!({ "field": entry.field }));
    assert_eq!(read(&to).status_name(), "valid");
    let listed = q.run("sign.trusted", json!({}));
    assert_eq!(listed["trusted"].as_array().unwrap().len(), 1, "{listed}");

    // One changed letter in the signed part.
    let mut bytes = std::fs::read(&to).unwrap();
    let reason = b"Checked";
    let at = bytes.windows(reason.len()).position(|w| w == reason).expect("the reason is in the file");
    bytes[at] = b'X';
    let forged = q.dir.join("forged.pdf");
    std::fs::write(&forged, bytes).unwrap();
    assert_eq!(read(&forged).status_name(), "invalid");
}

#[gpui::test]
fn a_signed_file_keeps_its_signature_when_a_comment_is_added(cx: &mut TestAppContext) {
    let mut q = start(cx, "sign-then-edit");
    q.open("field-guide.pdf");
    let to = q.dir.join("signed.pdf");
    let field = q.run("sign.digital", signing("quire-test", &to))["field"].clone();
    q.run("sign.trust", json!({ "field": field }));
    let before = std::fs::read(&to).unwrap();
    q.run("annot.add", json!({ "type": "note", "page": 1, "at": [300, 300], "text": "Later" }));
    q.run("file.save", json!({}));
    let after = std::fs::read(&to).unwrap();
    assert!(after.starts_with(&before) && after.len() > before.len(), "added after the signed part");
    let entry = open(&to).signatures.get_untracked()[0].clone();
    assert_ne!(entry.status_name(), "invalid", "{:?}", entry.details);
    // Under another name too.
    let copy = q.dir.join("copy.pdf");
    q.run("file.save-as", json!({ "path": copy }));
    let entry = open(&copy).signatures.get_untracked()[0].clone();
    assert_ne!(entry.status_name(), "invalid", "{:?}", entry.details);
}

#[gpui::test]
fn signing_over_another_programs_changes_is_refused(cx: &mut TestAppContext) {
    let mut q = start(cx, "sign-changed");
    let (_, path, theirs) = replaced(&mut q);
    let error = q.try_run("sign.digital", signing("quire-test", &path)).unwrap_err();
    assert!(error.contains("Another program changed"), "{error}");
    assert!(std::fs::read(&path).unwrap() == theirs);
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

/// A file that is being written is written: "Cancelled" would be wrong.
#[gpui::test]
fn a_job_past_cancelling_ends_as_usual(cx: &mut TestAppContext) {
    let q = start(cx, "job-commit");
    let result = std::rc::Rc::new(RefCell::new(None));
    for late in [true, false] {
        let sink = result.clone();
        // Cancelled from inside the work: just after, or just before it commits.
        q.cx.update(|_, _| {
            let work = move |ctx: &crate::jobs::JobCtx| {
                if !late {
                    crate::jobs::cancel();
                }
                ctx.commit()?;
                if late {
                    crate::jobs::cancel();
                }
                assert!(!ctx.cancelled());
                Ok(crate::jobs::Outcome::toast("Written", json!(true)))
            };
            crate::jobs::run("Test", work, move |r| {
                *sink.borrow_mut() = r.as_ref().ok().map(|o| o.value.clone());
                r.map(|o| o.value)
            })
            .unwrap();
        });
        settle(q.cx);
        assert_eq!(result.borrow_mut().take(), late.then(|| json!(true)));
    }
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
        assert_eq!(error, if panics { "It stopped unexpectedly" } else { "No room" });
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

#[gpui::test]
fn numbered_copies_never_replace_a_file(cx: &mut TestAppContext) {
    let mut q = start(cx, "bates");
    q.open("form.pdf");
    let source = q.copy("compare-old.pdf");
    let original = std::fs::read(&source).unwrap();
    let mut number = |files: Value, folder: &Path| {
        q.try_run("edit.bates_files", json!({ "files": files, "folder": folder, "ending": "" }))
    };
    let folder = source.parent().unwrap();
    let error = number(json!([source]), folder).unwrap_err();
    assert!(error.contains("replace an original"), "{error}");
    let error = number(json!([source]), &folder.join(".").join("..").join(folder.file_name().unwrap()));
    assert!(error.unwrap_err().contains("replace an original"), "however the folder is spelled");
    assert!(std::fs::read(&source).unwrap() == original);

    let out = folder.join("out");
    std::fs::create_dir_all(folder.join("b")).unwrap();
    let namesake = folder.join("b/compare-old.pdf");
    std::fs::copy(&source, &namesake).unwrap();
    let error = number(json!([source, namesake]), &out).unwrap_err();
    assert!(error.contains("Two copies"), "{error}");
    number(json!([source]), &out).unwrap();
    assert!(out.join("compare-old.pdf").is_file());
    let error = number(json!([source]), &out).unwrap_err();
    assert!(error.contains("already exists"), "{error}");
}

#[gpui::test]
fn splitting_and_exporting_never_replace_a_file(cx: &mut TestAppContext) {
    let mut q = start(cx, "no-replacing");
    q.open("compare-old.pdf");
    let out = q.dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    for (theirs, id, args) in [
        ("compare-old-part-01.pdf", "file.split", json!({ "dir": out, "every": 1 })),
        ("compare-old_page_1.png", "export.image", json!({ "dir": out, "dpi": 36, "format": "png" })),
    ] {
        std::fs::write(out.join(theirs), "theirs").unwrap();
        let done = q.run(id, args);
        assert!(done["files"].to_string().contains(" (2)."), "{done}");
        assert_eq!(std::fs::read(out.join(theirs)).unwrap(), b"theirs");
    }
}

#[gpui::test]
fn an_edited_paragraph_that_cannot_be_applied_stays_open(cx: &mut TestAppContext) {
    use crate::view::{Tool, tool};
    let mut q = start(cx, "unappliable");
    let other = q.open("form.pdf");
    let doc = q.open("field-guide.pdf");
    q.run("edit.edit_text", json!({}));
    let block = q.run("edit.text-blocks", json!({}))["blocks"][1].clone();
    let rect: Vec<f32> =
        block["view_rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
    let at = on_page(&mut q, doc, 0, rect[0] + 40., (rect[1] + rect[3]) / 2.);
    click_at(&mut q, at, 1);
    q.cx.simulate_input("typed");
    doc.read_only.set(Some("It is locked".into()));
    settle(q.cx);
    q.cx.update(|_, _| crate::view::set_tool(Tool::Hand));
    assert_eq!(tool(), Tool::EditText);
    q.ws.active.set(Some(other.id));
    settle(q.cx);
    assert!(crate::edit_text::has_open_edit(doc), "it waits in its document");
    q.ws.active.set(Some(doc.id));
    doc.read_only.set(None);
    settle(q.cx);
    q.cx.update(|_, _| crate::view::set_tool(Tool::Hand));
    assert_eq!(tool(), Tool::Hand);
    assert!(all_text(doc).contains("typed"));
}

/// What is typed and not applied yet is in the backup, and stays open.
#[gpui::test]
fn what_is_being_typed_is_backed_up(cx: &mut TestAppContext) {
    let mut q = start(cx, "typing-backup");
    let doc = q.open("field-guide.pdf");
    let backup = |q: &mut Quire| {
        q.cx.executor().advance_clock(std::time::Duration::from_secs(61));
        // The files are written on another thread.
        q.cx.executor().allow_parking();
        settle(q.cx);
        let folder = q.dir.join("data/recovery");
        let files = std::fs::read_dir(folder).into_iter().flatten().map(|e| e.unwrap().path());
        files.filter(|p| p.extension().is_some_and(|e| e == "pdf")).collect::<Vec<_>>()
    };
    assert!(backup(&mut q).is_empty(), "nothing to keep");
    q.run("edit.edit_text", json!({}));
    let block = q.run("edit.text-blocks", json!({}))["blocks"][1].clone();
    let rect: Vec<f32> =
        block["view_rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
    let at = on_page(&mut q, doc, 0, rect[0] + 40., (rect[1] + rect[3]) / 2.);
    click_at(&mut q, at, 1);
    q.cx.simulate_input(" first");
    settle(q.cx);
    let files = backup(&mut q);
    assert_eq!(files.len(), 1);
    assert!(all_text(open(&files[0])).contains("first"));
    assert!(!doc.dirty.get_untracked() && crate::edit_text::has_open_edit(doc), "still being typed");
    q.cx.simulate_input(" more");
    settle(q.cx);
    assert_eq!(backup(&mut q), files, "in the same file");
    assert!(all_text(open(&files[0])).contains("more"));
    // Given up: there is nothing to restore any more.
    q.run("edit.edit-text.cancel", json!({}));
    assert!(backup(&mut q).is_empty());
}

#[gpui::test]
fn a_copy_saved_elsewhere_is_among_the_recent_files(cx: &mut TestAppContext) {
    let mut q = start(cx, "recent-copy");
    q.open("form.pdf");
    let to = q.dir.join("copy.pdf");
    q.run("file.save-as", json!({ "path": to }));
    assert!(crate::home::is_recent(&crate::files::real_path(&to).display().to_string()));
    assert_eq!(crate::home::recent_paths().len(), 2);
}

#[gpui::test]
fn what_is_being_typed_is_signed_too(cx: &mut TestAppContext) {
    let mut q = start(cx, "sign-typing");
    let doc = q.open("field-guide.pdf");
    q.choose("sign.fill.text", Args::new()).unwrap();
    let info = doc.pages.get_untracked()[0].clone();
    q.cx.update(|_, _| crate::fillsign::page_clicked(doc, 0, &info, [80., 80.])).unwrap();
    settle(q.cx);
    ripplet::testing::type_text(q.cx, "Agreed");
    let to = q.dir.join("signed.pdf");
    let before = open(&doc.path.get_untracked().unwrap()).annotations.get_untracked().len();
    q.run("sign.digital", signing("quire-test", &to));
    assert!(open(&to).annotations.get_untracked().len() > before);
}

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

    // Letters PDF's standard fonts lack are kept, but show as ? until their font is there.
    q.choose("sign.fill.text", Args::new()).unwrap();
    q.cx.update(|_, _| crate::fillsign::page_clicked(doc, 0, &info, [80., 200.])).unwrap();
    settle(q.cx);
    ripplet::testing::type_text(q.cx, "Hi 你好");
    q.cx.update(|_, _| crate::view::set_tool(Tool::Hand));
    assert!(doc.annotations.get_untracked().iter().any(|a| a.contents.as_deref() == Some("Hi 你好")));
    assert!(crate::font_files::is_open(), "it offers the font");
}

#[gpui::test]
fn a_protected_file_needs_its_password_and_keeps_its_limits(cx: &mut TestAppContext) {
    use crate::doc::OpenFailure;
    let mut q = start(cx, "protect");
    let doc = q.open("field-guide.pdf");
    let words = all_text(doc);
    q.run(
        "document.protect",
        json!({ "open_password": "let me in", "permissions_password": "the owner", "changes": "none", "copy": false }),
    );
    let to = q.dir.join("protected.pdf");
    q.run("file.save-as", json!({ "path": to }));
    let raw = std::fs::read(&to).unwrap();
    assert!(raw.windows(8).any(|w| w == b"/Encrypt"));
    // The file itself: closed without the password, or with a wrong one.
    assert!(matches!(Doc::open_with_password(&to, None), Err(OpenFailure::NeedsPassword)));
    assert!(matches!(Doc::open_with_password(&to, Some("guess")), Err(OpenFailure::WrongPassword)));
    let reader = Doc::open_with_password(&to, Some("let me in")).expect("opens");
    assert_eq!(all_text(reader), words);
    let limits = reader.security.get_untracked();
    assert!(!limits.owner && limits.restricted && !limits.permissions.copying);
    assert!(reader.read_only.get_untracked().is_some(), "a reader can't edit");
    let owner = Doc::open_with_password(&to, Some("the owner")).expect("opens");
    assert!(owner.security.get_untracked().owner && owner.read_only.get_untracked().is_none());

    q.run("document.remove-protection", json!({}));
    q.run("file.save", json!({}));
    let free = open(&to);
    assert_eq!(all_text(free), words);
    assert!(!free.security.get_untracked().encrypted);
}

#[gpui::test]
fn form_data_goes_into_another_copy(cx: &mut TestAppContext) {
    let mut q = start(cx, "form-data");
    let doc = q.open("form.pdf");
    let values =
        |d: Doc| d.forms.get_untracked().iter().map(|f| f.json()["value"].clone()).collect::<Vec<_>>();
    let name = {
        let fields = doc.forms.get_untracked();
        fields.iter().find(|f| format!("{f:?}").contains("Text")).unwrap().name.clone()
    };
    q.run("form.set", json!({ "name": name, "value": "Åsa & <Ben>" }));
    for format in ["xfdf", "fdf", "xml"] {
        q.ws.active.set(Some(doc.id));
        let data = q.dir.join(format!("data.{format}"));
        q.run("form.export_data", json!({ "path": data }));
        let fresh = q.dir.join(format!("fresh-{format}.pdf"));
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/form.pdf"), &fresh).unwrap();
        q.run("file.open", json!({ "path": fresh }));
        assert_ne!(values(q.ws.doc().unwrap()), values(doc));
        q.run("form.import_data", json!({ "path": data }));
        q.run("file.save", json!({}));
        assert_eq!(values(open(&fresh)), values(doc), "{format}");
    }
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

/// Runs every 20th command from `first` on and closes the window at once, or a few steps
/// later: what is still at work in the background finds nothing of the app any more.
/// Before a release, each command in turn: `QUIRE_CLOSING=12,1` does one from the 12th.
fn close_after_every_command(cx: &mut TestAppContext, first: usize) {
    let asked = std::env::var("QUIRE_CLOSING").ok();
    let asked = asked.as_deref().and_then(|a| a.split_once(','));
    let (first, count) = asked.map_or((first, usize::MAX), |(f, n)| (f.parse().unwrap(), n.parse().unwrap()));
    let mut at = first;
    for _ in 0..count {
        for steps in [0, 1, 4] {
            let mut q = start(cx, &format!("closing-{first}"));
            let Some(id) = command::commands().get(at).map(|c| c.id.to_string()) else { return };
            println!("{at} {id}, closed after {steps}");
            // Once, past the timer that backs up unsaved work.
            let backup = at == 0 && steps == 0;
            if !backup {
                // Without the pictures of recent files, which take long here.
                DATA_DIR.with(|d| *d.borrow_mut() = None);
            }
            q.open("commented.pdf");
            let _ = q.cx.update(|_, _| command::run(&id, Args::new()));
            for _ in 0..steps {
                q.cx.executor().tick();
            }
            if q.cx.windows().is_empty() {
                continue;
            }
            q.cx.update(|window, _| window.remove_window());
            let wait = if backup { 61 } else { 3 };
            q.cx.executor().advance_clock(std::time::Duration::from_secs(wait));
            q.cx.run_until_parked();
        }
        at += 20;
    }
}

#[gpui::test]
fn closing_after_a_command_a(cx: &mut TestAppContext) {
    close_after_every_command(cx, 0);
}

#[gpui::test]
fn closing_after_a_command_b(cx: &mut TestAppContext) {
    close_after_every_command(cx, 10);
}

/// Commands, keys, clicks, drags, window sizes, and documents that open and close, in a
/// random order, with a screen reader listening. Nothing may panic, and a dialog has to
/// stay inside the window.
fn at_random(cx: &mut TestAppContext, seed: u64, steps: usize) {
    const SAMPLES: [&str; 8] = [
        "field-guide.pdf",
        "form.pdf",
        "commented.pdf",
        "mixed-sizes.pdf",
        "layers.pdf",
        "attachments.pdf",
        "restricted.pdf",
        "scan-sample.pdf",
    ];
    const KEYS: [&str; 30] = [
        "escape",
        "enter",
        "tab",
        "shift-tab",
        "space",
        "down",
        "up",
        "left",
        "right",
        "home",
        "end",
        "pagedown",
        "delete",
        "backspace",
        "ctrl-z",
        "ctrl-shift-z",
        "ctrl-a",
        "ctrl-c",
        "ctrl-v",
        "ctrl-x",
        "ctrl-f",
        "ctrl-w",
        "ctrl-tab",
        "ctrl-shift-p",
        "f3",
        "n",
        "1",
        "a",
        "alt-left",
        "ctrl-0",
    ];
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut roll = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as usize % below
    };
    let _voice = crate::aloud::tests::StandIn::install();
    let mut q = start(cx, &format!("random-{seed}"));
    q.open(SAMPLES[roll(SAMPLES.len())]);
    let ids: Vec<String> =
        command::commands().iter().map(|c| c.id.to_string()).filter(|id| id != "file.quit").collect();
    let left = gpui::MouseButton::Left;
    let none = gpui::Modifiers::default();
    for step in 0..steps {
        let size = q.cx.update(|window, _| window.viewport_size());
        let mut spot = || {
            gpui::point(size.width * (roll(1000) as f32 / 1000.), size.height * (roll(1000) as f32 / 1000.))
        };
        let (from, to) = (spot(), spot());
        match roll(20) {
            0..=8 => {
                let id = &ids[roll(ids.len())];
                println!("{seed}.{step} {id}");
                let _ = q.choose(id, Args::new());
            }
            9..=12 => {
                let key = KEYS[roll(KEYS.len())];
                println!("{seed}.{step} key {key}");
                press(q.cx, key);
            }
            13..=14 => {
                let times = 1 + roll(3);
                println!("{seed}.{step} click {from:?} {times}");
                click_at(&mut q, from, times);
            }
            15 => {
                println!("{seed}.{step} right click {from:?}");
                q.cx.simulate_mouse_down(from, gpui::MouseButton::Right, none);
                q.cx.simulate_mouse_up(from, gpui::MouseButton::Right, none);
            }
            16 => {
                println!("{seed}.{step} drag {from:?} {to:?}");
                q.cx.simulate_mouse_down(from, left, none);
                q.cx.simulate_mouse_move(from + (to - from) * 0.5, left, none);
                q.cx.simulate_mouse_move(to, left, none);
                q.cx.simulate_mouse_up(to, left, none);
            }
            17 => {
                let (w, h) = [(1400., 900.), (1000., 700.), (800., 560.), (480., 360.)][roll(4)];
                println!("{seed}.{step} size {w} {h}");
                q.cx.simulate_resize(ripplet::gpui::size(px(w), px(h)));
            }
            18 => {
                let sample = SAMPLES[roll(SAMPLES.len())];
                println!("{seed}.{step} open {sample}");
                q.open(sample);
            }
            _ => {
                println!("{seed}.{step} type");
                ripplet::testing::type_text(q.cx, ["12", "Word", "0", "é漢", "-3.5"][roll(5)]);
            }
        }
        settle(q.cx);
        // Makes the window tell it everything, in which two of one name panic.
        ripplet::testing::screen_reader(q.cx);
        let size = q.cx.update(|window, _| window.viewport_size());
        if let Some(card) = q.cx.debug_bounds("modal") {
            assert!(
                card.top() >= px(0.) && card.bottom() <= size.height && card.right() <= size.width + px(1.),
                "{card:?} in {size:?}"
            );
        }
    }
    assert_eq!(ripplet::testing::warnings(), Vec::<String>::new());
}

/// `QUIRE_RANDOM=7,400` runs seed 7 for 400 steps.
#[gpui::test]
fn anything_in_any_order(cx: &mut TestAppContext) {
    let asked = std::env::var("QUIRE_RANDOM").ok();
    let (seed, steps) = asked.as_deref().and_then(|a| a.split_once(',')).unwrap_or(("1", "150"));
    at_random(cx, seed.parse().unwrap(), steps.parse().unwrap());
}

/// Every dialog, with its document closed under it. Those that stay are about no document.
/// One of four parts of the commands, to run beside each other.
fn no_dialog_outlives_its_document(cx: &mut TestAppContext, part: usize) {
    const STAY: [&str; 27] = [
        "aloud.toggle",
        "actions.distribution",
        "actions.optimize_scans",
        "actions.wizard",
        "app.preferences",
        "board.new",
        "create.blank",
        "doc.compare",
        "edit.advanced_search",
        "edit.replace",
        "file.close",
        "file.close-all",
        "file.close-others",
        "fonts.download",
        "help.about",
        "help.shortcuts",
        "help.whats-new",
        "ocr.correct",
        "ocr.enhance",
        "ocr.recognize",
        "redact.properties",
        "sign.fill.initials",
        "sign.fill.initials.change",
        "sign.fill.signature",
        "sign.fill.signature.change",
        "sign.trusted",
        "view.all-tools",
    ];
    let mut q = start(cx, &format!("dialogs-outlive-{part}"));
    q.open("form.pdf");
    let ids: Vec<String> =
        command::commands().iter().map(|c| c.id.to_string()).filter(|i| i != "file.quit").collect();
    let (mut seen, mut doc, mut wrong) = (0, None::<Doc>, Vec::new());
    for id in ids.into_iter().skip(part).step_by(4) {
        // A new one only after the last was closed: opening takes the time.
        if doc.is_none_or(|d| !d.is_open() || q.ws.active.get_untracked() != Some(d.id)) {
            for old in q.ws.docs.get_untracked() {
                q.ws.close(old.id);
            }
            q.open("form.pdf");
            doc = Some(q.open("commented.pdf"));
            // Something to revert and to save.
            q.run("pages.rotate-right", json!({}));
        }
        let doc = doc.unwrap();
        doc.selected.set([1].into());
        println!("{id}");
        let _ = q.choose(&id, Args::new());
        if ripplet::testing::exists(q.cx, "modal") && q.ws.doc().is_some_and(|d| d.id == doc.id) {
            seen += 1;
            q.ws.close(doc.id);
            q.cx.update(|window, _| window.refresh());
            settle(q.cx);
            let stays = ripplet::testing::exists(q.cx, "modal");
            if stays && !STAY.contains(&id.as_str()) {
                wrong.push(id.clone());
            }
            press(q.cx, "enter");
        }
        for _ in 0..3 {
            if ripplet::testing::exists(q.cx, "modal") {
                press(q.cx, "escape");
            }
        }
    }
    assert!(wrong.is_empty(), "stay open: {wrong:?}");
    assert!(seen > 8, "only {seen} dialogs");
}

#[gpui::test]
fn dialogs_close_with_theirs_a(cx: &mut TestAppContext) {
    no_dialog_outlives_its_document(cx, 0);
}

#[gpui::test]
fn dialogs_close_with_theirs_b(cx: &mut TestAppContext) {
    no_dialog_outlives_its_document(cx, 1);
}

#[gpui::test]
fn dialogs_close_with_theirs_c(cx: &mut TestAppContext) {
    no_dialog_outlives_its_document(cx, 2);
}

#[gpui::test]
fn dialogs_close_with_theirs_d(cx: &mut TestAppContext) {
    no_dialog_outlives_its_document(cx, 3);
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

    // A web address is asked about, with the site it really leads to.
    let web = on_page(&mut q, doc, 0, 150., 110.);
    q.cx.simulate_click(web, gpui::Modifiers::default());
    settle(q.cx);
    assert!(ripplet::testing::exists(q.cx, "link-open"));
    press(q.cx, "escape");
    settle(q.cx);
    assert!(!ripplet::testing::exists(q.cx, "link-open"));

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
fn a_note_left_empty_takes_nothing_else_with_it(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-empty-note");
    q.run("view.board", json!({}));
    q.run("board.note", json!({ "text": "First" }));
    let empty = q.cx.debug_bounds("board-view").unwrap().origin + gpui::point(px(90.), px(300.));
    click_at(&mut q, empty, 2);
    assert_eq!(card_texts(&mut q).len(), 2, "a note is being written");
    // Something else changes while it is being written.
    q.run("board.edit", json!({ "id": 1, "text": "Changed" }));
    click_at(&mut q, empty + gpui::point(px(100.), px(-250.)), 1);
    assert_eq!(card_texts(&mut q), ["Changed"]);
}

#[gpui::test]
fn the_boards_keys_rest_in_read_mode(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-read-mode");
    q.open("field-guide.pdf");
    q.run("board.note", json!({ "text": "Stays" }));
    let card = on_card(&mut q, "board-card-1");
    click_at(&mut q, card, 1);
    q.run("view.read-mode", json!({}));
    settle(q.cx);
    press(q.cx, "delete");
    q.run("view.read-mode", json!({}));
    assert_eq!(card_texts(&mut q), ["Stays"]);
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
    let saved = std::fs::read_to_string(q.dir.join("data/state.json")).unwrap();
    assert!(saved.contains("On the first") && saved.contains("Thesis"));
}

#[gpui::test]
fn two_windows_keep_each_others_boards(cx: &mut TestAppContext) {
    let mut q = start(cx, "boards-two");
    let file = q.dir.join("data/state.json");
    q.run("board.note", json!({ "text": "From here" }));
    crate::shared::window_left();
    // Another Quire adds a note and a board.
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let mut card = saved["boards"][0]["cards"][0].clone();
    card["id"] = json!(2);
    card["content"]["text"] = json!("From there");
    saved["boards"][0]["cards"].as_array_mut().unwrap().push(card);
    let sheet = json!({ "id": 2, "name": "Theirs", "cards": [] });
    saved["pinned_folders"] = json!(["/theirs"]);
    saved["boards"].as_array_mut().unwrap().push(sheet);
    std::fs::write(&file, saved.to_string()).unwrap();
    q.cx.update(|_, _| crate::shared::window_entered());
    settle(q.cx);
    assert_eq!(card_texts(&mut q), ["From here", "From there"]);
    assert_eq!(crate::home::pinned_folders(), ["/theirs"]);
    // What is added now overwrites neither, and undoing it takes back only that.
    q.run("board.note", json!({ "text": "Again from here" }));
    click(q.cx, "board-undo");
    click(q.cx, "board-undo");
    settle(q.cx);
    assert_eq!(card_texts(&mut q), ["From here", "From there"]);
    q.cx.update(|_, _| ripplet::persist::flush());
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("From there") && saved.contains("Theirs") && !saved.contains("Again"));
    // Nothing is taken over while this one has something newer.
    q.cx.update(|_, _| crate::shared::window_left());
    q.run("board.note", json!({ "text": "By an agent" }));
    std::fs::write(&file, saved).unwrap();
    q.cx.update(|_, _| crate::shared::window_entered());
    assert_eq!(card_texts(&mut q), ["From here", "From there", "By an agent"]);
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

/// Quire 0.5 wrote paths on Windows as `\\?\C:\…`: where each file was read,
/// the recent files and their pictures are still there after the update.
#[gpui::test]
fn what_an_older_quire_remembered_is_kept(cx: &mut TestAppContext) {
    let dir = {
        let mut q = start(cx, "old-paths");
        let doc = q.open("field-guide.pdf");
        q.cx.executor().advance_clock(std::time::Duration::from_secs(2));
        settle(q.cx);
        q.cx.update(|_, _| crate::viewer::show_page(doc, 3));
        settle(q.cx);
        crate::reading::note_all(q.ws);
        crate::home::age_paths();
        crate::reading::age_paths();
        let dir = q.dir.clone();
        // Its folder goes with it.
        std::mem::forget(q);
        dir
    };
    let q = start_in(cx, dir.clone());
    settle(q.cx);
    let path = crate::files::real_path(&dir.join("field-guide.pdf"));
    let name = path.display().to_string();
    assert!(crate::home::is_recent(&name));
    assert!(q.cx.update(|_, _| crate::covers::of(&name)).is_some(), "its picture");
    let doc = q.ws.open_path(&path).unwrap();
    settle(q.cx);
    assert_eq!(doc.current.get_untracked(), 3, "where it was read");
}

// ---- The window's look ----------------------------------------------------

#[gpui::test]
fn recent_files_show_their_first_page_unless_they_took_a_password(cx: &mut TestAppContext) {
    let mut q = start(cx, "covers");
    let doc = q.open("field-guide.pdf");
    let path = crate::files::real_path(&doc.path.get_untracked().unwrap()).display().to_string();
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
    let locked = crate::files::real_path(&locked).display().to_string();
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
    click(q.cx, "status-page");
    settle(q.cx);
    assert!(ripplet::testing::exists(q.cx, "view-go-ok"), "the page number asks where to go");
    press(q.cx, "escape");
    settle(q.cx);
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
    let saved = std::fs::read_to_string(q.dir.join("data/state.json")).unwrap();
    assert!(saved.contains("view_accent"), "{saved}");
}

#[gpui::test]
fn dialogs_keep_their_buttons_inside(cx: &mut TestAppContext) {
    let mut q = start(cx, "dialogs");
    q.open("field-guide.pdf");
    for (id, button) in [
        ("doc.compare", "compare-picker-go"),
        ("ocr.recognize", "ocr-recognize-go"),
        ("edit.header_footer", "hf-apply"),
        ("edit.watermark", "wm-apply"),
        ("edit.background", "bg-apply"),
        ("edit.bates", "bates-apply"),
        ("optimize.advanced", "opt-run"),
        ("help.shortcuts", "shortcuts-close"),
    ] {
        q.choose(id, Args::new()).unwrap();
        for (w, h) in [(1120., 720.), (800., 600.), (720., 480.)] {
            q.cx.simulate_resize(ripplet::gpui::size(px(w), px(h)));
            settle(q.cx);
            let card = q.cx.debug_bounds("modal").unwrap_or_else(|| panic!("{id} shows no dialog"));
            let button = q.cx.debug_bounds(button).unwrap_or_else(|| panic!("{id} has no {button}"));
            assert!(
                button.right() + px(12.) <= card.right() && button.bottom() + px(12.) <= card.bottom(),
                "{id} at {w}×{h}: {button:?} in {card:?}"
            );
        }
        press(q.cx, "escape");
        assert!(q.cx.debug_bounds("modal").is_none(), "{id}");
    }
}

#[gpui::test]
fn the_reading_bar_fits_a_small_window(cx: &mut TestAppContext) {
    let _voice = crate::aloud::tests::StandIn::install();
    let mut q = start(cx, "aloud-small");
    q.open("field-guide.pdf");
    q.run("aloud.toggle", json!({}));
    let sizes = [(1120., 720.), (800., 600.), (560., 480.)];
    let problems = ripplet::testing::check_layout(q.cx, &sizes, &["aloud-bar", "aloud-play", "aloud-stop"]);
    assert!(problems.is_empty(), "{problems:#?}");
}

/// Every command that opens a dialog, also ones added later.
#[gpui::test]
fn every_dialog_fits_a_small_window(cx: &mut TestAppContext) {
    let mut q = start(cx, "dialogs-fit");
    q.open("field-guide.pdf");
    let ids: Vec<String> = ripplet::command::commands()
        .into_iter()
        .filter(|c| c.label.ends_with('…') && c.enabled)
        .map(|c| c.id.to_string())
        .collect();
    let (mut seen, mut problems) = (0, Vec::new());
    for id in &ids {
        // A picker of the system, or a reason why not, is no dialog of Quire.
        let _ = q.choose(id, Args::new());
        settle(q.cx);
        if ripplet::testing::exists(q.cx, "modal") {
            seen += 1;
            let sizes = [(1120., 720.), (800., 600.), (480., 360.)];
            let found = ripplet::testing::check_layout(q.cx, &sizes, &[]);
            problems.extend(found.iter().map(|p| format!("{id} {p}")));
        }
        for _ in 0..3 {
            if ripplet::testing::exists(q.cx, "modal") {
                press(q.cx, "escape");
            }
        }
        assert!(!ripplet::testing::exists(q.cx, "modal"), "{id} closes with Escape");
    }
    assert!(seen > 25, "only {seen} of {} opened a dialog", ids.len());
    assert!(problems.is_empty(), "{problems:#?}");
    assert_eq!(ripplet::testing::warnings(), Vec::<String>::new());
}

// ---- Dialogs and pickers that outlive their document ------------------------

#[gpui::test]
fn dialogs_close_with_their_document(cx: &mut TestAppContext) {
    let mut q = start(cx, "stale-dialogs");
    let opens = [
        "edit.header_footer",
        "export.image",
        "protect.password",
        "optimize.advanced",
        "pages.move-to",
        "page.number",
        "edit.image",
    ];
    for id in opens {
        q.open("field-guide.pdf");
        q.choose(id, Args::new()).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(ripplet::testing::exists(q.cx, "modal"), "{id} opens a dialog");
        q.run("file.close", json!({}));
        assert!(q.ws.doc().is_none(), "{id}");
        assert!(!ripplet::testing::exists(q.cx, "modal"), "{id} closes with it");
        // Drawn again, and answered: neither may touch what is gone.
        q.cx.update(|window, _| window.refresh());
        press(q.cx, "enter");
        settle(q.cx);
    }
}

#[gpui::test]
fn a_picker_answered_after_the_document_closed_does_nothing(cx: &mut TestAppContext) {
    let mut q = start(cx, "stale-picker");
    let data = q.copy("field-guide.pdf");
    for id in ["page.replace", "form.import_data", "pages.insert-from-file", "comment.import"] {
        q.open("field-guide.pdf");
        q.choose(id, Args::new()).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(q.cx.did_prompt_for_paths(), "{id} asks for a file");
        q.run("file.close", json!({}));
        let data = data.clone();
        q.cx.simulate_path_prompt_response(move |_| Some(vec![data]));
        settle(q.cx);
        assert!(q.ws.doc().is_none());
    }
    q.open("field-guide.pdf");
    q.choose("file.save-as", Args::new()).unwrap();
    q.run("file.close", json!({}));
    let to = q.dir.join("late.pdf");
    let answer = to.clone();
    q.cx.simulate_new_path_selection(move |_| Some(answer));
    settle(q.cx);
    assert!(!to.exists());
}

#[gpui::test]
fn results_made_from_an_older_version_are_refused(cx: &mut TestAppContext) {
    let mut q = start(cx, "stale-results");
    let doc = q.open("field-guide.pdf");
    let before = bytes(doc);
    assert!(crate::doc::ensure_unchanged(doc.id, &before).is_ok());
    q.run("annot.add", json!({ "type": "note", "page": 1, "at": [100, 100], "text": "New" }));
    assert!(crate::doc::ensure_unchanged(doc.id, &before).is_err());
    let recovery = q.dir.join("data").join("recovery");
    let kept = || {
        let files = std::fs::read_dir(&recovery).unwrap().map(|e| e.unwrap().path());
        files.filter(|p| std::fs::read(p).is_ok_and(|b| b.starts_with(b"%PDF"))).count()
    };
    crate::recovery::snapshot(q.ws).unwrap();
    assert_eq!(kept(), 1);
    q.run("file.revert", json!({}));
    assert_eq!(kept(), 0, "nothing of what was discarded is kept");
}

// ---- Read Aloud -----------------------------------------------------------

#[gpui::test]
fn reading_aloud_marks_each_word_and_goes_through_the_document(cx: &mut TestAppContext) {
    use crate::aloud::tests::{StandIn, marked};
    let voice = StandIn::install();
    let mut q = start(cx, "aloud");
    let doc = q.open("field-guide.pdf");
    assert_eq!(q.run("aloud.toggle", json!({}))["playing"], true);
    assert!(voice.playing() && q.cx.debug_bounds("aloud-bar").is_some());
    voice.hears(0, 0);
    voice.hears(0, 1);
    let (page, sentence, word) = marked(doc).unwrap();
    println!("{:?}", voice.said());
    assert_eq!(page, 0);
    assert_eq!(voice.said()[0].split(' ').nth(1), Some(word.as_str()));
    assert!(sentence.contains(&word));

    // It is given more before it runs out, across pages, to the very end.
    let mut heard = 0;
    while crate::aloud::is_open(doc) {
        heard += 1;
        let given = voice.said().len();
        voice.hears(given - 1, 0);
        if voice.said().len() == given {
            // The last ones, or pages without text.
            voice.finishes();
        }
        assert!(heard < 5_000, "it ends");
    }
    let last = doc.pages.get_untracked().len() - 1;
    let end = crate::text::ensure_pages_sync(doc, &[last]).unwrap()[0].plain_text();
    let end = end.split_whitespace().last().unwrap().to_string();
    assert!(voice.said().last().unwrap().ends_with(&end), "{:?} {end}", voice.said().last());
    settle(q.cx);
    assert!(q.cx.debug_bounds("aloud-bar").is_none() && marked(doc).is_none());
}

#[gpui::test]
fn reading_aloud_goes_on_from_the_word_that_is_clicked(cx: &mut TestAppContext) {
    use crate::aloud::tests::{StandIn, marked};
    let voice = StandIn::install();
    let mut q = start(cx, "aloud-click");
    let doc = q.open("field-guide.pdf");
    q.run("aloud.toggle", json!({}));
    voice.hears(0, 0);
    voice.hears(1, 0);
    let text = crate::text::ensure_pages_sync(doc, &[0]).unwrap().remove(0);
    let middle = (text.glyphs.len() / 2..).find(|&i| !text.glyphs[i].text.trim().is_empty()).unwrap();
    let (first, last) = text.word_at(middle).unwrap();
    let word = text.text_of(first..last + 1);
    let r = text.glyphs[middle].rect;
    let at = on_page(&mut q, doc, 0, (r[0] + r[2]) / 2., (r[1] + r[3]) / 2.);
    click_at(&mut q, at, 1);
    voice.hears(0, 0);
    let (_, _, marked_word) = marked(doc).unwrap();
    assert!(marked_word.contains(word.trim()), "{marked_word} {word}");

    // Another voice or speed starts over at that word, not at the beginning.
    q.run("aloud.settings", json!({ "voice": "bf_emma", "speed": 1.5 }));
    assert_eq!(voice.settings(), "bf_emma 1.5");
    voice.hears(0, 0);
    assert_eq!(marked(doc).unwrap().2, marked_word);
    assert!(q.try_run("aloud.settings", json!({ "voice": "nobody" })).is_err());

    let before = marked(doc).unwrap().1;
    q.run("aloud.next", json!({}));
    voice.hears(0, 0);
    let next = marked(doc).unwrap().1;
    q.run("aloud.previous", json!({}));
    voice.hears(0, 0);
    assert_ne!(before, next);
    assert_ne!(marked(doc).unwrap().1, next);
}

#[gpui::test]
fn reading_aloud_pauses_out_of_sight_and_stops_with_its_document(cx: &mut TestAppContext) {
    use crate::aloud::tests::StandIn;
    let voice = StandIn::install();
    let mut q = start(cx, "aloud-tabs");
    let doc = q.open("field-guide.pdf");
    q.run("aloud.toggle", json!({}));
    voice.hears(0, 0);
    q.run("aloud.toggle", json!({}));
    assert!(!voice.playing() && crate::aloud::is_open(doc), "paused");
    q.run("aloud.toggle", json!({}));
    let other = q.open("form.pdf");
    assert!(!voice.playing() && crate::aloud::is_open(doc) && !crate::aloud::is_open(other));
    q.run("aloud.toggle", json!({}));
    assert!(voice.playing() && crate::aloud::is_open(other), "one document at a time");
    voice.fails("No sound");
    settle(q.cx);
    assert!(!crate::aloud::is_open(other));
}

#[gpui::test]
fn the_window_can_be_closed_in_mid_sentence(cx: &mut TestAppContext) {
    use crate::aloud::tests::StandIn;
    let voice = StandIn::install();
    let mut q = start(cx, "aloud-window");
    q.open("field-guide.pdf");
    q.choose("aloud.toggle", Args::new()).unwrap();
    voice.hears(0, 0);
    assert!(voice.playing());
    q.cx.update(|window, _| window.remove_window());
    q.cx.executor().advance_clock(std::time::Duration::from_millis(200));
    q.cx.executor().run_until_parked();
}

#[gpui::test]
fn the_voice_is_only_fetched_when_told_to(cx: &mut TestAppContext) {
    let mut q = start(cx, "aloud-offer");
    let doc = q.open("field-guide.pdf");
    assert!(q.try_run("aloud.toggle", json!({})).unwrap_err().contains("aloud.download"));
    q.choose("aloud.toggle", Args::new()).unwrap();
    assert!(q.cx.debug_bounds("aloud-offer-yes").is_some());
    click(q.cx, "aloud-offer-no");
    assert!(!crate::aloud::is_open(doc));
    assert!(!q.dir.join("data/voice").exists());
}

// ---- Closing the window ---------------------------------------------------

/// Everything written in the app's folder.
fn written(dir: &Path) -> String {
    let mut out = String::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out += &written(&path);
        } else if path.extension().is_some_and(|e| e == "json") {
            out += &std::fs::read_to_string(&path).unwrap_or_default();
        }
    }
    out
}

#[gpui::test]
fn closing_the_window_keeps_the_note_and_the_place(cx: &mut TestAppContext) {
    // As the window manager does, which asks nobody.
    note_and_place_are_kept(cx, "close-window", |q| {
        q.cx.update(|window, _| window.remove_window());
        q.cx.executor().run_until_parked();
    });
}

#[gpui::test]
fn quitting_keeps_the_note_and_the_place(cx: &mut TestAppContext) {
    note_and_place_are_kept(cx, "close-quit", |_| {});
}

fn note_and_place_are_kept(cx: &mut TestAppContext, tag: &str, close: impl FnOnce(&mut Quire)) {
    let mut q = start(cx, tag);
    q.open("field-guide.pdf");
    q.run("go.page", json!({ "page": 4 }));
    q.run("view.board", json!({}));
    click(q.cx, "board-note");
    q.cx.simulate_input("Half a thought");
    assert!(!written(&q.dir).contains("Half a thought"), "not kept yet");
    close(&mut q);
    q.cx.cx.update(|cx| cx.shutdown());
    let written = written(&q.dir);
    assert!(written.contains("Half a thought"), "{written}");
    assert!(written.contains("\"page\": 3"), "{written}");
}

// ---- Screen readers -------------------------------------------------------

/// What a screen reader is told once the pages in view have been read.
fn heard(q: &mut Quire) -> Vec<ripplet::testing::Spoken> {
    for _ in 0..500 {
        let all = ripplet::testing::screen_reader(q.cx);
        if !all.iter().any(|s| s.value == "Reading the page…") {
            return all;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the page was never read");
}

#[gpui::test]
fn a_screen_reader_is_told_what_is_on_the_page(cx: &mut TestAppContext) {
    let mut q = start(cx, "screen-reader");
    q.open("field-guide.pdf");
    q.run("go.page", json!({ "page": 2 }));
    let all = heard(&mut q);
    let is = |role: &str, name: &str| all.iter().any(|s| s.role == role && s.name == name);
    assert!(is("Tab", "field-guide.pdf") && is("Document", "field-guide.pdf"));
    assert!(is("Heading", "1. What a ripple is") && is("Status", "Page 2 of 6"));
    let text = |start: &str| all.iter().any(|s| s.value.starts_with(start));
    assert!(text("Page 2 of 6") && text("Drop a pebble into still water"));
    let unnamed: Vec<_> = all.iter().filter(|s| s.clickable && s.name.is_empty()).collect();
    assert!(unnamed.is_empty(), "{unnamed:#?}");
    // A scan says what to do about it.
    q.open("scan-sample.pdf");
    assert!(heard(&mut q).iter().any(|s| s.value.contains("Recognize Text")));
}

#[gpui::test]
fn many_pages_in_view_are_each_read_once(cx: &mut TestAppContext) {
    let mut q = start(cx, "screen-reader-many");
    let doc = q.open("field-guide.pdf");
    for _ in 0..3 {
        q.run("pages.select-all", json!({}));
        q.run("pages.duplicate", json!({}));
    }
    q.run("view.two-up-continuous", json!({}));
    q.run("view.zoom", json!({ "percent": 10 }));
    q.cx.simulate_resize(ripplet::gpui::size(px(1400.), px(1500.)));
    settle(q.cx);
    let layout = crate::viewer::layout(doc).unwrap();
    let shown = crate::viewer::pages_in_view(&layout, doc.scroll.get_untracked()).len();
    assert!(shown > 24, "{shown} of {} in view", doc.pages.with_untracked(|p| p.len()));
    heard(&mut q);
}

#[gpui::test]
fn pages_are_not_read_without_a_screen_reader(cx: &mut TestAppContext) {
    let mut q = start(cx, "no-screen-reader");
    q.open("field-guide.pdf");
    settle(q.cx);
    assert_eq!(crate::reader::kept(), 0);
}

// ---- Recognizing text -----------------------------------------------------

/// Reads the sample scan with Quire's own engine, as on a computer without
/// Tesseract. Needs its files: `QUIRE_OCR=folder`, which CI sets.
#[gpui::test]
fn a_scan_is_read_without_any_other_program(cx: &mut TestAppContext) {
    use crate::ocr_files::tests::TESSERACT;
    TESSERACT.set(Some(false));
    let mut q = start(cx, "ocr-fresh");
    q.open("scan-sample.pdf");
    q.choose("ocr.recognize", Args::new()).unwrap();
    settle(q.cx);
    click(q.cx, "ocr-recognize-go");
    // It asks first, and nothing is fetched if the answer is no.
    assert!(ripplet::testing::exists(q.cx, "ocr-offer-yes"));
    click(q.cx, "ocr-offer-no");
    assert!(!ripplet::testing::exists(q.cx, "ocr-offer-yes"));
    if std::env::var_os("QUIRE_OCR").is_none() {
        eprintln!("QUIRE_OCR isn't set: the scan is not read");
        return;
    }
    q.choose("ocr.recognize", Args::new().with("page", 1)).unwrap();
    settle(q.cx);
    click(q.cx, "ocr-offer-yes");
    let mut text = String::new();
    for _ in 0..3000 {
        settle(q.cx);
        text = q.run("text.get", json!({ "page": 1 }))["text"].as_str().unwrap_or_default().to_string();
        if !text.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(text.contains("The quick brown fox jumps over the lazy dog"), "{text}");
}

#[gpui::test]
fn changing_one_thing_about_a_link_keeps_the_rest(cx: &mut TestAppContext) {
    let mut q = start(cx, "link-style");
    let doc = q.open("field-guide.pdf");
    let place = json!({ "page": 1, "rect": [100, 60, 200, 80], "url": "https://example.org/", "visible": true, "width": 3 });
    q.run("edit.link", place);
    let link = |q: &mut Quire| {
        let all = q.run("edit.link", json!({ "action": "list" }));
        all["links"].as_array().unwrap().iter().find(|l| l["url"] == "https://example.org/").unwrap().clone()
    };
    let index = link(&mut q)["index"].clone();
    q.run("edit.link", json!({ "action": "edit", "page": 1, "index": index, "color": "#ff0000" }));
    let after = link(&mut q);
    assert_eq!((&after["width"], &after["visible"]), (&json!(3.0), &json!(true)), "{after}");
    assert_eq!(doc.page_count(), 6);
}

/// Messages say what happened, also when it was nothing.
#[gpui::test]
fn no_message_is_empty_or_claims_too_much(cx: &mut TestAppContext) {
    let mut q = start(cx, "messages");
    let said = |q: &mut Quire, id: &str, args: Value| {
        for t in ripplet::toast::current() {
            ripplet::toast::dismiss(t.id);
        }
        q.run(id, args);
        ripplet::toast::current().iter().map(|t| t.message.to_string()).collect::<Vec<_>>()
    };
    q.open("field-guide.pdf");
    let links = said(&mut q, "edit.links_from_urls", json!({}));
    assert!(links.len() == 1 && links[0].starts_with("No unlinked"), "{links:?}");
    let dir = q.dir.join("pictures");
    let none = said(&mut q, "export.all_images", json!({ "dir": dir }));
    assert_eq!(none, ["There are no pictures to export on these pages"]);
    let replaced = said(&mut q, "edit.replace", json!({ "find": "the", "replace": "日本", "all": true }));
    assert!(replaced[0].contains("skipped: the "), "it says why: {replaced:?}");
}

// ---- Found by the audit before 0.6 ----------------------------------------

#[gpui::test]
fn dialogs_about_a_document_close_with_it(cx: &mut TestAppContext) {
    let mut q = start(cx, "dialogs-close");
    for id in ["file.print", "document.sanitize", "redact.pages", "redact.search"] {
        q.open("field-guide.pdf");
        q.choose(id, Args::new()).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(ripplet::testing::exists(q.cx, "modal"), "{id}");
        q.run("file.close", json!({}));
        assert!(!ripplet::testing::exists(q.cx, "modal"), "{id}");
    }
    q.open("field-guide.pdf");
    q.run("redact.pages", json!({ "pages": [2] }));
    q.choose("redact.apply", Args::new()).unwrap();
    assert!(ripplet::testing::exists(q.cx, "modal"));
    q.ws.docs.get_untracked()[0].dirty.set(false);
    q.run("file.close", json!({}));
    assert!(!ripplet::testing::exists(q.cx, "modal"));
}

#[gpui::test]
fn redacting_a_page_also_removes_what_its_crop_hides(cx: &mut TestAppContext) {
    let mut q = start(cx, "redact-crop");
    let doc = q.open("compare-old.pdf");
    let text =
        |q: &mut Quire| q.run("text.get", json!({ "page": 1 }))["text"].as_str().unwrap().trim().to_string();
    assert!(text(&mut q).contains("Project"));
    // Nothing of the text is left in view.
    q.run("page.crop", json!({ "pages": [1], "margins": [0, 0, 0, 780] }));
    q.run("redact.pages", json!({ "pages": [1] }));
    q.run("redact.apply", json!({}));
    q.run("page.crop", json!({ "pages": [1], "remove": true }));
    assert_eq!(text(&mut q), "", "gone from the file");
    assert_eq!(doc.page_count(), 1);
}

#[gpui::test]
fn exporting_text_from_the_dialog_never_replaces_a_file(cx: &mut TestAppContext) {
    let mut q = start(cx, "export-text-twice");
    q.open("field-guide.pdf");
    let mine = q.dir.join("field-guide.txt");
    std::fs::write(&mine, "mine").unwrap();
    q.choose("export.text", Args::new()).unwrap();
    click(q.cx, "export-text-ok");
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
    assert_eq!(
        std::fs::read_dir(&q.dir)
            .unwrap()
            .flatten()
            .filter(|f| f.path().extension().is_some_and(|e| e == "txt"))
            .count(),
        2
    );
}

/// Without the files to read with, the wizard asks for them; it doesn't fail
/// on every scan.
#[gpui::test]
fn the_wizard_asks_for_text_recognition_too(cx: &mut TestAppContext) {
    let mut q = start(cx, "wizard-ocr");
    let scans = q.dir.join("scans");
    std::fs::create_dir_all(&scans).unwrap();
    std::fs::copy(q.copy("scan-sample.pdf"), scans.join("scan.pdf")).unwrap();
    let args = Args::new().with("input", &scans).with("output", q.dir.join("out"));
    q.choose("actions.optimize_scans", args).unwrap();
    assert!(ripplet::testing::exists(q.cx, "ocr-offer-yes"));
}

/// Presses a field of the form as a click on the page does.
fn press_field(q: &mut Quire, doc: Doc, name: &str) -> Result<(), String> {
    let at = doc.forms.with_untracked(|f| f.iter().position(|f| f.name == name)).unwrap();
    let done = q.cx.update(|window, cx| crate::forms::press_widget(doc, at, 0, window, cx));
    settle(q.cx);
    done
}

fn field(doc: Doc, name: &str) -> crate::forms::FormFieldInfo {
    doc.forms.with_untracked(|f| f.iter().find(|f| f.name == name).unwrap().clone())
}

#[gpui::test]
fn a_multi_line_field_takes_several_lines(cx: &mut TestAppContext) {
    let mut q = start(cx, "form-lines");
    let doc = q.open("field-guide.pdf");
    let add = Edit::AddField {
        page: 0,
        rect: [72., 500., 300., 600.],
        kind: pdfcraft_engine::NewField::Text { multiline: true },
        name: Some("address".into()),
    };
    doc.apply(add).unwrap();
    press_field(&mut q, doc, "address").unwrap();
    q.cx.simulate_input("1 High Street");
    press(q.cx, "enter");
    q.cx.simulate_input("Springfield");
    crate::forms::page_clicked(doc);
    assert_eq!(field(doc, "address").value, ["1 High Street\nSpringfield"]);
}

#[gpui::test]
fn what_a_form_field_refuses_stays_to_be_put_right(cx: &mut TestAppContext) {
    let mut q = start(cx, "form-refused");
    let doc = q.open("field-guide.pdf");
    let add = |name: &str, x: f64| Edit::AddField {
        page: 0,
        rect: [x, 500., x + 100., 520.],
        kind: pdfcraft_engine::NewField::Text { multiline: false },
        name: Some(name.into()),
    };
    doc.apply(add("code", 72.)).unwrap();
    doc.apply(add("secret", 200.)).unwrap();
    q.run("form.field.properties", json!({ "name": "code", "max_length": 4 }));
    press_field(&mut q, doc, "code").unwrap();
    q.cx.simulate_input("too long");
    crate::forms::page_clicked(doc);
    assert!(crate::forms::has_open_edit(doc), "still being typed");
    crate::forms::blur(doc);
    // A password is dots in the list of fields too.
    q.run("form.field.properties", json!({ "name": "secret", "flags": { "password": true } }));
    q.run("form.set", json!({ "name": "secret", "value": "hunter2" }));
    assert_eq!(field(doc, "secret").display_value, "•••••••");
}

#[gpui::test]
fn buttons_in_a_form_do_what_they_say(cx: &mut TestAppContext) {
    let mut q = start(cx, "form-buttons");
    let doc = q.open("field-guide.pdf");
    let kinds = [
        ("name", pdfcraft_engine::NewField::Text { multiline: false }),
        ("clear", pdfcraft_engine::NewField::Button { caption: "Clear".into() }),
        ("greet", pdfcraft_engine::NewField::Button { caption: "Greet".into() }),
        ("broken", pdfcraft_engine::NewField::Button { caption: "Broken".into() }),
    ];
    for (i, (name, kind)) in kinds.into_iter().enumerate() {
        let x = 72. + 100. * i as f64;
        let rect = [x, 500., x + 90., 520.];
        doc.apply(Edit::AddField { page: 0, rect, kind, name: Some(name.into()) }).unwrap();
    }
    for (name, script) in [
        ("clear", "this.resetForm();"),
        ("greet", "this.getField('name').value = 'Hello ' + (1 + 1);"),
        ("broken", "nothing.here();"),
    ] {
        let script = Some(script.to_string());
        doc.apply(Edit::SetFieldScript { name: name.into(), event: "mouse_up".into(), script }).unwrap();
    }
    press_field(&mut q, doc, "greet").unwrap();
    assert_eq!(field(doc, "name").value, ["Hello 2"]);
    press_field(&mut q, doc, "clear").unwrap();
    assert!(field(doc, "name").value.concat().is_empty());
    let failed = press_field(&mut q, doc, "broken").unwrap_err();
    assert!(failed.contains("script failed"), "{failed}");
}

#[gpui::test]
fn delete_leaves_the_page_being_read_alone(cx: &mut TestAppContext) {
    let mut q = start(cx, "delete-key");
    let doc = q.open("field-guide.pdf");
    let pages = doc.page_count();
    press(q.cx, "delete");
    assert_eq!(doc.page_count(), pages, "nothing was selected");
    doc.selected.set([1].into());
    press(q.cx, "delete");
    assert_eq!(doc.page_count(), pages - 1);
}

#[gpui::test]
fn page_dialogs_take_the_pages_they_show(cx: &mut TestAppContext) {
    let mut q = start(cx, "rotate-pages");
    let doc = q.open("field-guide.pdf");
    doc.selected.set([1, 2].into());
    q.choose("page.rotate_dialog", Args::new()).unwrap();
    click(q.cx, "rotate-ok");
    let turned: Vec<usize> =
        doc.pages.with_untracked(|p| (0..p.len()).filter(|&i| p[i].rotation != 0).collect());
    assert_eq!(turned, [1, 2]);
}

#[gpui::test]
fn reverting_says_what_it_did(cx: &mut TestAppContext) {
    let mut q = start(cx, "revert-honest");
    let doc = q.open("field-guide.pdf");
    q.run("page.rotate_dialog", json!({ "pages": [1], "degrees": 90 }));
    q.run("file.save", json!({}));
    assert_eq!(q.run("file.revert", json!({}))["reverted"], false);
    assert!(doc.undo.with_untracked(Option::is_some), "nothing was lost");
    // Brought back after a crash: there is no saved version to go back to.
    let path = doc.path.get_untracked().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let back = Doc::open_recovered("back.pdf".into(), bytes, path.to_str(), None).ok().unwrap();
    assert!(back.revert().unwrap_err().contains("close it without saving"));
    back.close();
}

#[gpui::test]
fn a_file_opened_from_here_has_its_whole_path(_: &mut TestAppContext) {
    let doc = Doc::open_with_password(Path::new("samples/form.pdf"), None).ok().unwrap();
    assert!(doc.path.get_untracked().unwrap().is_absolute());
    doc.close();
}

#[gpui::test]
fn a_document_can_be_signed_once_its_restrictions_are_lifted(cx: &mut TestAppContext) {
    let mut q = start(cx, "sign-unlocked");
    let doc = q.open("field-guide.pdf");
    let locked = q.dir.join("locked.pdf");
    q.run("document.protect", json!({ "permissions_password": "owner", "changes": "none" }));
    assert!(!doc.security.get_untracked().restricted, "it doesn't restrict who protected it");
    q.run("file.save-as", json!({ "path": locked }));
    q.run("file.close", json!({}));
    q.run("file.open", json!({ "path": locked }));
    let to = q.dir.join("signed.pdf");
    assert!(q.try_run("sign.digital", signing("quire-test", &to)).is_err(), "restricted");
    q.run("document.unlock", json!({ "password": "owner" }));
    assert_eq!(q.run("sign.digital", signing("quire-test", &to))["signed"], true);
}

#[gpui::test]
fn attachments_with_one_name_are_told_apart(cx: &mut TestAppContext) {
    let mut q = start(cx, "attachments-twins");
    q.open("field-guide.pdf");
    for text in ["first", "second"] {
        let folder = q.dir.join(text);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.txt"), text).unwrap();
        q.run("edit.attach", json!({ "path": folder.join("notes.txt") }));
    }
    let mut saved = Vec::new();
    for at in [1, 2] {
        let to = q.dir.join(format!("{at}.txt"));
        q.run("attachments.save", json!({ "index": at, "path": to }));
        saved.push(std::fs::read_to_string(&to).unwrap());
    }
    saved.sort();
    assert_eq!(saved, ["first", "second"]);
}

#[gpui::test]
fn a_documents_scripts_speak_and_can_be_turned_off(cx: &mut TestAppContext) {
    let mut q = start(cx, "scripts");
    let doc = q.open("field-guide.pdf");
    for (name, x) in [("age", 72.), ("go", 200.)] {
        let kind = match name {
            "go" => pdfcraft_engine::NewField::Button { caption: "Go".into() },
            _ => pdfcraft_engine::NewField::Text { multiline: false },
        };
        let rect = [x, 500., x + 90., 520.];
        doc.apply(Edit::AddField { page: 0, rect, kind, name: Some(name.into()) }).unwrap();
    }
    let script = |name: &str, event: &str, script: &str| Edit::SetFieldScript {
        name: name.into(),
        event: event.into(),
        script: Some(script.into()),
    };
    doc.apply(script("age", "validate", "console.println('checked ' + event.value);")).unwrap();
    doc.apply(script("go", "mouse_up", "this.getField('age').value = '7';")).unwrap();
    q.run("form.set", json!({ "name": "age", "value": "42" }));
    let lines = q.run("tools.js_console", json!({}))["log_lines"].clone();
    assert_eq!(lines, 1, "what the script printed");

    crate::view::state().scripts.set(false);
    settle(q.cx);
    let off = press_field(&mut q, doc, "go").unwrap_err();
    assert!(off.contains("scripts are off"), "{off}");
    assert_eq!(field(doc, "age").value, ["42"]);
    crate::view::state().scripts.set(true);
    settle(q.cx);
}

#[gpui::test]
fn tab_starts_on_the_page_being_read(cx: &mut TestAppContext) {
    let mut q = start(cx, "form-tab");
    let doc = q.open("field-guide.pdf");
    for (name, page) in [("one", 0), ("three", 2)] {
        let kind = pdfcraft_engine::NewField::Text { multiline: false };
        let rect = [72., 500., 200., 520.];
        doc.apply(Edit::AddField { page, rect, kind, name: Some(name.into()) }).unwrap();
    }
    doc.current.set(2);
    q.cx.update(|window, cx| crate::forms::tab_move(doc, true, window, cx));
    settle(q.cx);
    q.cx.simulate_input("here");
    crate::forms::page_clicked(doc);
    assert_eq!(field(doc, "three").value, ["here"]);
}

/// Turning the page or hiding a layer while a paragraph is open keeps what
/// was typed.
#[gpui::test]
fn a_paragraph_being_edited_survives_changes_to_the_page(cx: &mut TestAppContext) {
    let mut q = start(cx, "edit-kept");
    let doc = q.open("compare-old.pdf");
    q.run("edit.edit_text", json!({}));
    let block = q.run("edit.text-blocks", json!({}))["blocks"][1].clone();
    let view: Vec<f32> =
        block["view_rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
    let at = on_page(&mut q, doc, 0, view[0] + 40., (view[1] + view[3]) / 2.);
    click_at(&mut q, at, 1);
    q.cx.simulate_input("KEPT");
    q.run("pages.rotate-right", json!({}));
    settle(q.cx);
    assert!(crate::edit_text::has_open_edit(doc), "still open with what was typed");
    q.run("edit.edit-text.apply", json!({}));
    settle(q.cx);
    let after = q.run("edit.text-blocks", json!({}))["blocks"][1].clone();
    assert!(after["text"].as_str().unwrap().contains("KEPT"), "{after}");
}

#[gpui::test]
fn printing_checks_its_options(cx: &mut TestAppContext) {
    let mut q = start(cx, "print-options");
    q.open("field-guide.pdf");
    let error = q.try_run("file.print", json!({ "sides": "three" })).unwrap_err();
    assert!(error.contains("both-short"), "{error}");
    let grey = q.dir.join("grey.pdf");
    q.run("file.print", json!({ "path": grey, "range": "1", "grayscale": true, "sides": "both" }));
    assert_eq!(open(&grey).page_count(), 1);
    q.run("file.print", json!({}));
    settle(q.cx);
    assert!(q.cx.debug_bounds("print-submit").is_some());
    assert!(q.cx.debug_bounds("print-sides").is_some());
}

/// A dropdown can be used without the mouse.
#[gpui::test]
fn dropdowns_work_from_the_keyboard(cx: &mut TestAppContext) {
    let mut q = start(cx, "dropdown-keys");
    let doc = q.open("field-guide.pdf");
    let options = json!(["One", "Two", "Three", "Four"]);
    q.run(
        "form.add.combo",
        json!({ "page": 1, "rect": [100, 200, 300, 220], "name": "pick", "options": options }),
    );
    q.run("view.hand-tool", json!({}));
    press_field(&mut q, doc, "pick").unwrap();
    assert!(q.cx.debug_bounds("form-option-0").is_some(), "the list is open");
    press(q.cx, "t");
    press(q.cx, "enter");
    assert_eq!(field(doc, "pick").picked, [1], "T goes to Two");
    press_field(&mut q, doc, "pick").unwrap();
    press(q.cx, "down");
    press(q.cx, "enter");
    assert_eq!(field(doc, "pick").picked, [2], "down moves on from what was chosen");
    press_field(&mut q, doc, "pick").unwrap();
    press(q.cx, "end");
    press(q.cx, "escape");
    assert_eq!(field(doc, "pick").picked, [2], "Escape chooses nothing");
}

/// A dropdown that allows it takes text that isn't among its options.
#[gpui::test]
fn a_dropdown_takes_other_text(cx: &mut TestAppContext) {
    let mut q = start(cx, "dropdown-other");
    let doc = q.open("field-guide.pdf");
    let options = json!(["One", "Two"]);
    let rect = json!([100, 200, 300, 220]);
    q.run(
        "form.add.combo",
        json!({ "page": 1, "rect": rect, "name": "pick", "options": options, "editable": true }),
    );
    q.run("view.hand-tool", json!({}));
    press_field(&mut q, doc, "pick").unwrap();
    q.cx.simulate_input("Thirteen");
    press(q.cx, "enter");
    assert_eq!(field(doc, "pick").value, ["Thirteen"]);
    assert!(!ripplet::testing::exists(q.cx, "form-dropdown"), "done");
    // The arrows still choose, and an option typed out is that option.
    press_field(&mut q, doc, "pick").unwrap();
    press(q.cx, "down");
    press(q.cx, "enter");
    assert_eq!((field(doc, "pick").value, field(doc, "pick").picked), (vec!["One".to_string()], vec![0]));
    press_field(&mut q, doc, "pick").unwrap();
    press(q.cx, "ctrl-a");
    q.cx.simulate_input("Two");
    q.run("file.save-as", json!({ "path": q.dir.join("saved.pdf") }));
    assert_eq!(field(doc, "pick").picked, [1], "applied before saving");
}

#[gpui::test]
fn a_signature_field_is_signed_by_pressing_it(cx: &mut TestAppContext) {
    let mut q = start(cx, "press-signature");
    let doc = q.open("field-guide.pdf");
    q.run("form.add.signature", json!({ "page": 2, "rect": [100, 200, 300, 260], "name": "here" }));
    press_field(&mut q, doc, "here").unwrap();
    assert!(ripplet::testing::exists(q.cx, "sign-confirm"));
}

/// The pad's empty margin doesn't push a drawn signature away from the click.
#[gpui::test]
fn a_drawn_signature_starts_where_it_is_put(cx: &mut TestAppContext) {
    let mut q = start(cx, "drawn-signature");
    let doc = q.open("field-guide.pdf");
    let strokes = json!([[[0.5, 0.4], [0.6, 0.6], [0.7, 0.4]]]);
    q.run("sign.fill.signature", json!({ "page": 1, "at": [100, 300], "strokes": strokes }));
    let rect = doc.annotations.get_untracked().last().unwrap().rect;
    assert!((rect[0] - 100.).abs() < 4. && (rect[2] - 130.).abs() < 4., "{rect:?}");
}

/// A comment still being typed is unsaved work like any other.
#[gpui::test]
fn a_comment_being_typed_is_not_lost(cx: &mut TestAppContext) {
    let mut q = start(cx, "typing-comment");
    let doc = q.open("field-guide.pdf");
    let note = json!({ "type": "note", "page": 1, "at": [100, 100], "text": "First" });
    q.run("annot.add", note);
    q.run("file.save", json!({}));
    let index = doc.annotations.get_untracked().iter().find(|a| a.subtype == "Text").unwrap().index;
    crate::annot::open_edit(doc, 0, index).unwrap();
    settle(q.cx);
    assert!(!crate::doc::has_open_edits(doc), "nothing typed yet");
    q.cx.simulate_input(" and second");
    settle(q.cx);
    assert!(crate::doc::has_open_edits(doc) && crate::doc::draft_edit(doc).is_some());
    crate::safety::request_quit(q.ws).unwrap();
    settle(q.cx);
    assert!(crate::safety::prompt_open(), "asks first");
    let said = doc.annotations.get_untracked()[index].contents.clone().unwrap();
    assert!(said.contains("First") && said.contains("and second"), "{said}");
}

/// Files given at launch are read before the window is there.
#[gpui::test]
fn files_read_ahead_open_like_any_other(cx: &mut TestAppContext) {
    let q = start(cx, "read-ahead");
    let (good, missing) = (q.copy("field-guide.pdf"), q.dir.join("missing.pdf"));
    crate::security::read_ahead(&[missing.clone(), good.clone()]);
    crate::security::open_path_now(q.ws, &missing);
    assert!(q.ws.doc().is_none());
    crate::security::open_path_now(q.ws, &good);
    let doc = q.ws.doc().expect("open");
    assert!(!doc.dirty.get_untracked() && !doc.changed_on_disk());
    // Read once: given again, it is the same document.
    crate::security::open_path_now(q.ws, &good);
    assert_eq!(q.ws.docs.get_untracked().len(), 1);
}

/// What a page's crop hides is found, and gone after redacting.
#[gpui::test]
fn text_outside_the_crop_is_redacted_too(cx: &mut TestAppContext) {
    let mut q = start(cx, "redact-cropped");
    let doc = q.open("field-guide.pdf");
    let count = |doc: Doc| all_text(doc).matches("still water").count();
    assert_eq!(count(doc), 1);
    let box_ = crate::doc::with_document(doc.id, |d| d.page_boxes()[1][0]).unwrap();
    // Only the bottom of the page is left to see.
    let height = box_[3] - box_[1];
    q.run("page.boxes", json!({ "page": 2, "box": "crop", "margins": [20, 0, 0, height * 0.7] }));
    assert_eq!(count(doc), 0, "hidden");
    let found = q.run("redact.search", json!({ "text": "still water" }));
    assert_eq!(found["marked"], 1, "{found}");
    q.run("redact.apply", json!({}));
    q.run("page.boxes", json!({ "page": 2, "box": "crop", "remove": true }));
    let text = all_text(doc);
    assert!(!text.contains("still water") && text.contains("bobs up"), "{text}");
}

/// Print, Export and the page dialogs read "1-3" alike, and as the page box
/// does.
#[gpui::test]
fn page_ranges_mean_the_same_everywhere(cx: &mut TestAppContext) {
    use crate::doc::{page_range_text, parse_page_list, parse_page_range_text};
    let mut q = start(cx, "page-ranges");
    let doc = q.open("field-guide.pdf");
    // i, ii, 1, 2, 3, 4
    q.run("page.number", json!({ "from": 1, "to": 2, "style": "lower_roman" }));
    q.run("page.number", json!({ "from": 3, "to": 6, "style": "decimal" }));
    let pages = doc.pages.get_untracked();
    let read = |text: &str| parse_page_range_text(&pages, text).unwrap();
    assert_eq!(read("1-3"), [2, 3, 4]);
    assert_eq!(read("(1)-(3)"), [0, 1, 2]);
    assert_eq!(read("ii-2, last"), [1, 2, 3, 5]);
    assert_eq!(read("3-1"), [2, 3, 4]);
    assert_eq!(parse_page_list(&pages, "2, i").unwrap(), [3, 0], "printed in this order");
    assert!(parse_page_range_text(&pages, "9").is_err());
    for chosen in [vec![0], vec![0, 1, 2], vec![0, 2, 3, 5], (0..6).collect()] {
        let text = page_range_text(&pages, &chosen);
        assert_eq!(read(&text), chosen, "{text}");
    }
    assert_eq!(page_range_text(&pages, &[1, 2, 3, 5]), "ii-2, 4");
    // The same number twice names the first; the other is named by its place.
    q.run("page.number", json!({ "from": 1, "to": 2, "style": "decimal" }));
    let pages = doc.pages.get_untracked();
    let text = page_range_text(&pages, &[2, 3]);
    assert_eq!(text, "(3)-(4)");
    assert_eq!(parse_page_range_text(&pages, &text).unwrap(), [2, 3]);
}

#[gpui::test]
fn each_page_box_shows_its_own_numbers(cx: &mut TestAppContext) {
    let mut q = start(cx, "page-boxes");
    let doc = q.open("field-guide.pdf");
    let media = crate::doc::with_document(doc.id, |d| d.page_boxes()[0][0]).unwrap();
    q.run("page.boxes", json!({ "page": 1, "box": "crop", "margins": [10, 20, 30, 40] }));
    q.run("page.boxes", json!({ "page": 1, "box": "trim", "margins": [50, 60, 70, 80] }));
    let crop = [media[0] + 10., media[1] + 20., media[2] - 30., media[3] - 40.];
    let trim = [media[0] + 50., media[1] + 60., media[2] - 70., media[3] - 80.];
    let near = |(margins, rect): ([f64; 4], [f64; 4]), m: [f64; 4], r: [f64; 4]| {
        margins.iter().zip(m).chain(rect.iter().zip(r)).all(|(a, b)| (a - b).abs() < 0.02)
    };
    q.choose("page.boxes", Args::new()).unwrap();
    assert!(near(crate::pageops::box_fields(), [10., 20., 30., 40.], crop));
    q.cx.update(|_, _| crate::pageops::choose_trim());
    settle(q.cx);
    assert!(near(crate::pageops::box_fields(), [50., 60., 70., 80.], trim));
}

/// What a script asks for happens, or the console says that it doesn't.
#[gpui::test]
fn the_console_does_what_a_script_asks(cx: &mut TestAppContext) {
    let mut q = start(cx, "script-asks");
    let doc = q.open("form.pdf");
    let name = doc.forms.with_untracked(|f| {
        f.iter().find(|f| f.kind == crate::forms::FormKind::Text && !f.read_only).unwrap().name.clone()
    });
    let done = q.run("tools.js_console", json!({ "script": "this.zoom = 200;" }));
    assert_eq!(done["requests"], json!(["zoom 200%"]));
    assert_eq!(doc.zoom.get_untracked(), 2.);
    q.run("tools.js_console", json!({ "script": format!("this.getField({name:?}).setFocus();") }));
    let focused = crate::forms::focused_widget(doc).map(|(at, _)| doc.forms.get_untracked()[at].name.clone());
    assert_eq!(focused, Some(name));
}

/// A large file is read in the background, once, and then shown.
#[gpui::test]
fn large_files_open_in_the_background(cx: &mut TestAppContext) {
    let mut q = start(cx, "open-large");
    q.cx.executor().allow_parking();
    let ws = q.ws;
    // Filled up after its end, which PDF readers allow.
    let large = |q: &mut Quire, sample: &str, name: &str| {
        let path = q.dir.join(name);
        let mut bytes = std::fs::read(q.copy(sample)).unwrap();
        bytes.resize(5 << 20, b'\n');
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let wait = |q: &mut Quire, done: &dyn Fn(&mut Quire) -> bool| {
        for _ in 0..500 {
            settle(q.cx);
            if done(q) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("it took too long");
    };
    let path = large(&mut q, "field-guide.pdf", "large.pdf");
    for _ in 0..2 {
        q.cx.update(|_, _| crate::security::open_path(ws, &path));
    }
    assert!(ws.doc().is_none(), "the window doesn't wait");
    wait(&mut q, &|_| ws.doc().is_some());
    let doc = ws.doc().unwrap();
    assert_eq!(doc.path.get_untracked(), Some(path));
    assert!(!doc.changed_on_disk() && !doc.dirty.get_untracked());
    assert_eq!(ws.docs.with_untracked(|d| d.len()), 1);

    let broken = q.dir.join("broken.pdf");
    std::fs::write(&broken, vec![b'x'; 5 << 20]).unwrap();
    q.cx.update(|_, _| crate::security::open_path(ws, &broken));
    settle(q.cx);
    assert_eq!(ws.docs.with_untracked(|d| d.len()), 1, "a file that isn't a PDF opens nothing");
}

// ---- Fonts for other scripts ----------------------------------------------

/// The engine keeps a font for all tests, and others here count on there being
/// none: this one runs by itself, in a Quire of its own.
#[test]
fn a_font_is_fetched_when_its_script_is_written() {
    let own = std::env::current_exe().unwrap();
    let only = "app_tests::fonts_in_a_quire_of_their_own";
    let out = std::process::Command::new(own).args([only, "--exact", "--ignored"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
}

#[gpui::test]
#[ignore = "run by a_font_is_fetched_when_its_script_is_written"]
fn fonts_in_a_quire_of_their_own(cx: &mut TestAppContext) {
    let mut q = start(cx, "fonts");
    let asked = |q: &mut Quire| ripplet::testing::exists(q.cx, "fonts-offer-yes");
    let marks = |doc: Doc| {
        crate::doc::with_document(doc.id, |d| {
            d.edit_notices.iter().map(|n| n.to_string()).collect::<Vec<_>>()
        })
        .unwrap()
    };

    // An agent is told what to do, and nothing is asked on the screen.
    let doc = q.open("compare-old.pdf");
    let error = q.try_run("edit.text", json!({ "text": "你好", "at": [72, 60], "page": 1 })).unwrap_err();
    assert!(error.contains("fonts.download") && error.contains("Jpan"), "{error}");
    assert!(!asked(&mut q));

    // A form keeps what is typed, shows ? and has it drawn once the font is there.
    q.run("form.add.text", json!({ "page": 1, "rect": [72, 600, 372, 630], "name": "name" }));
    let mut args = Args::new();
    args = args.with("name", "name").with("value", "日本語です。(1) 価格");
    q.choose("form.set", args.clone()).unwrap();
    assert!(asked(&mut q));
    // Escape is a no as well.
    press(q.cx, "escape");
    assert!(!asked(&mut q));
    q.choose("form.set", args.with("value", "日本語")).unwrap();
    assert!(!asked(&mut q), "asked once is enough while the text is kept");
    let error = q
        .choose("edit.text", Args::new().with("text", "日本語").with("page", 1).with("at", json!([72, 60])))
        .unwrap_err();
    assert!(error.contains("Chinese, Japanese and Korean"), "{error}");
    assert!(asked(&mut q), "this can't be written without it");
    click(q.cx, "fonts-offer-yes");
    settle(q.cx);
    assert!(!asked(&mut q));

    // Everything writes it now.
    for (script, text) in [
        ("Japanese", "こんにちは 漢字"),
        ("Korean", "안녕하세요 세계"),
        ("Arabic", "مرحبا بالعالم"),
        ("Hebrew", "שלום עולם (1) abc"),
        ("Tamil", "வணக்கம் உலகம்"),
        ("Thai", "สวัสดี"),
    ] {
        q.run("fonts.download", json!({ "script": script }));
        q.run("form.set", json!({ "name": "name", "value": text }));
        assert_eq!(marks(doc), [] as [&str; 0], "{script}, in a form");
        q.run(
            "annot.add",
            json!({ "type": "freetext", "page": 1, "rect": [72, 650, 372, 690], "text": text }),
        );
        assert_eq!(marks(doc), [] as [&str; 0], "{script}, in a comment");
        q.run("edit.text", json!({ "text": text, "at": [72, 60], "page": 1 }));
        let on_page =
            q.run("text.get", json!({ "page": 1 }))["text"].as_str().unwrap_or_default().to_string();
        let first = text.split(' ').next().unwrap();
        assert!(on_page.contains(first), "{script}, added: {on_page}");
        assert!(!on_page.contains('?'), "{script}: {on_page}");
    }

    // A PDF made of text writes them too, on as many pages as it takes.
    let text = q.dir.join("notes.txt");
    let line = "Mixed: 日本語 안녕하세요 สวัสดี\nمرحبا بالعالم\n";
    std::fs::write(&text, line.repeat(60)).unwrap();
    q.run("create.file", json!({ "path": text }));
    let made = q.ws.doc().unwrap();
    assert!(made.id != doc.id && made.page_count() == 3, "{} pages", made.page_count());
    let last = q.run("text.get", json!({ "page": 3 }))["text"].as_str().unwrap().to_string();
    assert!(last.contains("日本語 안녕하세요") && last.contains("مرحبا") && !last.contains('?'), "{last}");
    std::fs::write(&text, "A smile: 🙂 日本").unwrap();
    assert!(q.try_run("create.file", json!({ "path": text })).unwrap_err().contains('🙂'));
    q.ws.active.set(Some(doc.id));
    settle(q.cx);

    // Changing a paragraph: some scripts can be, and the others say what can.
    q.run("edit.edit-block", json!({ "page": 1, "block": 1, "text": "안녕하세요" }));
    let error = q.try_run("edit.edit-block", json!({ "page": 1, "block": 1, "text": "مرحبا" })).unwrap_err();
    assert!(error.contains("Add Text"), "{error}");
}

/// Text already in a form or a comment is drawn again when its font arrives.
#[test]
fn what_showed_question_marks_is_drawn_again() {
    let own = std::env::current_exe().unwrap();
    let only = "app_tests::fonts_that_arrive_later";
    let out = std::process::Command::new(own).args([only, "--exact", "--ignored"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
}

#[gpui::test]
#[ignore = "run by what_showed_question_marks_is_drawn_again"]
fn fonts_that_arrive_later(cx: &mut TestAppContext) {
    let mut q = start(cx, "fonts-later");
    let doc = q.open("compare-old.pdf");
    q.run("form.add.text", json!({ "page": 1, "rect": [72, 600, 372, 630], "name": "name" }));
    q.run("form.set", json!({ "name": "name", "value": "שלום" }));
    let comment =
        Args::new().with("type", "freetext").with("page", 1).with("rect", json!([72, 650, 372, 690]));
    q.choose("annot.add", comment.with("text", "עולם")).unwrap();
    click(q.cx, "fonts-offer-yes");
    settle(q.cx);
    let undrawn = |doc: Doc| {
        let bytes = crate::doc::with_session(|s| s.save_full_bytes(doc.id)).unwrap();
        bytes.windows(9).filter(|w| *w == b"PCUndrawn").count()
    };
    assert_eq!(undrawn(doc), 0);
    q.run("edit.undo", json!({}));
    assert_eq!(doc.forms.get_untracked()[0].value, ["שלום"], "undo takes back the drawing, not the text");
}

#[gpui::test]
fn a_click_with_the_link_tool_changes_or_deletes_a_link(cx: &mut TestAppContext) {
    let mut q = start(cx, "link-tool");
    let doc = q.open("field-guide.pdf");
    let look = json!({ "page": 1, "rect": [100, 60, 200, 80], "to_page": 3, "zoom": "133%",
        "visible": true, "dashed": true, "width": 3 });
    q.run("edit.link", look);
    let links = |q: &mut Quire| q.run("edit.link", json!({ "action": "list" }))["links"].clone();
    let before = links(&mut q);
    q.run("edit.link", json!({}));
    let at = on_page(&mut q, doc, 0, 150., 70.);
    click_at(&mut q, at, 1);
    click(q.cx, "link-highlight");
    press(q.cx, "down enter");
    click(q.cx, "link-apply");
    let after = links(&mut q);
    assert_ne!(before, after, "the highlight changed");
    // What the dialog can't show stays: the odd zoom and the dashes.
    let link = crate::doc::with_document(doc.id, |d| d.links().last().cloned()).flatten().unwrap();
    assert_eq!((link.style.width, link.style.dashed), (3., true));
    let odd = pdfcraft_engine::LinkZoom::Percent(133.);
    assert_eq!(link.action, pdfcraft_engine::LinkAction::Page { page: 2, zoom: odd });
    q.run("edit.link", json!({}));
    click_at(&mut q, at, 1);
    click(q.cx, "link-delete");
    assert_eq!(links(&mut q).as_array().unwrap().len(), before.as_array().unwrap().len() - 1);
}

#[gpui::test]
fn the_header_dialog_previews_what_it_makes(cx: &mut TestAppContext) {
    let mut q = start(cx, "marks-preview");
    let doc = q.open("field-guide.pdf");
    q.run("edit.header_footer", json!({ "header_left": "Keep me", "footer_center": "<<1>>" }));
    // Changing one thing leaves the texts alone.
    q.run("edit.header_footer.update", json!({ "font_size": 14 }));
    let marks = crate::doc::with_document(doc.id, |d| d.header_footers()).unwrap();
    assert_eq!((marks[0].settings.text[0].as_str(), marks[0].settings.font_size), ("Keep me", 14.));
    assert!(q.try_run("edit.header_footer.update", json!({ "index": 3, "font_size": 9 })).is_err());
    q.choose("edit.watermark", ripplet::command::Args::default()).unwrap();
    let drawn = |q: &mut Quire| {
        for _ in 0..400 {
            q.cx.executor().advance_clock(std::time::Duration::from_millis(200));
            settle(q.cx);
            if let Some(made) = crate::marks::previewed() {
                return made;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no preview was drawn");
    };
    let (plain, note) = drawn(&mut q);
    assert!(note.unwrap().contains("Type the watermark text"));
    q.cx.simulate_input("DRAFT");
    let mut marked = plain.clone();
    for _ in 0..100 {
        marked = drawn(&mut q).0;
        if marked != plain {
            break;
        }
    }
    assert!(marked != plain, "the watermark shows in the preview");
}

/// What the page view shows at its middle.
fn page_in_the_middle(doc: Doc) -> usize {
    let l = crate::viewer::layout(doc).unwrap();
    l.page_at(doc.scroll.get_untracked().1)
}

#[gpui::test]
fn fit_page_stays_at_a_page_of_another_size(cx: &mut TestAppContext) {
    let mut q = start(cx, "mixed-sizes");
    let doc = q.open("field-guide.pdf");
    doc.selected.set(std::collections::BTreeSet::from([3]));
    q.run("pages.rotate-right", json!({}));
    q.run("view.fit-page", json!({}));
    settle(q.cx);
    for page in [3, 4, 5, 4, 3] {
        q.run("go.page", json!({ "page": page }));
        settle(q.cx);
        assert_eq!(doc.current.get_untracked() + 1, page);
        assert_eq!(page_in_the_middle(doc) + 1, page, "page {page} is what is shown");
    }
    // Scrolling on from page 3 comes to 4, and doesn't jump about.
    let mut seen = vec![doc.current.get_untracked()];
    for _ in 0..60 {
        crate::viewer::scroll_by(doc, 0., 40.);
        settle(q.cx);
        let page = doc.current.get_untracked();
        if seen.last() != Some(&page) {
            seen.push(page);
        }
    }
    assert!(seen.is_sorted() && seen.contains(&3) && seen.contains(&4), "{seen:?}");
}

#[gpui::test]
fn the_page_asked_for_is_the_current_one_at_any_zoom(cx: &mut TestAppContext) {
    let mut q = start(cx, "small-pages");
    let doc = q.open("field-guide.pdf");
    q.run("view.zoom", json!({ "percent": 25 }));
    settle(q.cx);
    q.run("go.page", json!({ "page": 3 }));
    settle(q.cx);
    assert_eq!(doc.current.get_untracked(), 2);
    q.run("go.previous-page", json!({}));
    settle(q.cx);
    assert_eq!(doc.current.get_untracked(), 1);
    q.run("go.previous-page", json!({}));
    settle(q.cx);
    assert_eq!(doc.current.get_untracked(), 0);
    // A page taller than the view is read to its end first.
    q.run("view.zoom", json!({ "percent": 200 }));
    q.run("go.page", json!({ "page": 1 }));
    settle(q.cx);
    let top = doc.scroll.get_untracked().1;
    press(q.cx, "pagedown");
    assert_eq!(doc.current.get_untracked(), 0);
    assert!(doc.scroll.get_untracked().1 > top);
    let before = doc.scroll.get_untracked().1;
    let at = q.cx.debug_bounds("page-view").unwrap().center();
    click_at(&mut q, at, 1);
    press(q.cx, "down");
    assert!(doc.scroll.get_untracked().1 > before);
    for _ in 0..4 {
        press(q.cx, "pagedown");
    }
    assert!(doc.current.get_untracked() >= 1);
}

#[gpui::test]
fn an_eraser_stroke_takes_only_what_it_touches(cx: &mut TestAppContext) {
    let mut q = start(cx, "eraser");
    let doc = q.open("field-guide.pdf");
    q.run("annot.add", json!({ "type": "ink", "page": 1, "points": [[100, 100], [130, 100]] }));
    q.run("annot.add", json!({ "type": "ink", "page": 1, "points": [[100, 300], [130, 300]] }));
    q.run("annot.add", json!({ "type": "note", "page": 1, "at": [300, 300], "text": "stays" }));
    let kinds = |q: &mut Quire| {
        settle(q.cx);
        let all = doc.annotations.get_untracked();
        all.iter().filter(|a| a.is_comment()).map(|a| a.subtype.clone()).collect::<Vec<_>>()
    };
    assert_eq!(kinds(&mut q), ["Ink", "Ink", "Text"]);
    let undo = doc.undo.get_untracked();
    let erase = |q: &mut Quire, y: f32| {
        crate::annot::draft_start(doc, 0, crate::annot::AnnotTool::Eraser, [80., y]);
        let l = crate::viewer::layout(doc).unwrap();
        let r = l.rects[0];
        let pages = doc.pages.get_untracked();
        for x in (80..=150).step_by(5) {
            crate::annot::draft_move(doc, &l, &pages, r[0] + x as f32 * l.zoom, r[1] + y * l.zoom);
        }
        crate::annot::draft_finish(doc).unwrap();
        settle(q.cx);
    };
    // Over nothing: nothing to undo.
    erase(&mut q, 500.);
    assert_eq!(doc.undo.get_untracked(), undo);
    erase(&mut q, 100.);
    assert_eq!(kinds(&mut q), ["Ink", "Text"]);
}

#[gpui::test]
fn bookmarks_are_named_renamed_and_deleted(cx: &mut TestAppContext) {
    let mut q = start(cx, "bookmark-names");
    let doc = q.open("field-guide.pdf");
    let titles =
        || doc.outline.with_untracked(|items| items.iter().map(|b| b.title.clone()).collect::<Vec<_>>());
    let before = titles().len();
    q.choose("bookmark.add", ripplet::command::Args::default()).unwrap();
    settle(q.cx);
    q.cx.simulate_input("Mine");
    press(q.cx, "enter");
    assert_eq!(titles().last().unwrap(), "Mine");
    q.run("bookmark.rename", json!({ "path": [before], "title": "Ours" }));
    assert_eq!(titles().last().unwrap(), "Ours");
    assert!(q.try_run("bookmark.delete", json!({ "path": [before + 5] })).is_err());
    q.run("bookmark.delete", json!({ "path": [before] }));
    assert_eq!(titles().len(), before);
}

#[gpui::test]
fn a_page_edit_keeps_the_paragraph_being_typed(cx: &mut TestAppContext) {
    let mut q = start(cx, "typing-kept");
    let doc = q.open("compare-old.pdf");
    q.run("edit.edit_text", json!({}));
    let block = q.run("edit.text-blocks", json!({}))["blocks"][1].clone();
    let view: Vec<f32> =
        block["view_rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
    let at = on_page(&mut q, doc, 0, view[0] + 40., (view[1] + view[3]) / 2.);
    click_at(&mut q, at, 1);
    q.cx.simulate_input("KEPT");
    q.run("pages.insert-blank", json!({}));
    settle(q.cx);
    assert!(all_text(doc).contains("KEPT"), "applied, not dropped");
}

/// Turns the wheel over the page view: a notch down is negative.
fn wheel(q: &mut Quire, notches: f32) {
    let position = q.cx.debug_bounds("page-view").unwrap().center();
    let delta = gpui::ScrollDelta::Lines(gpui::point(0., notches * 3.));
    q.cx.simulate_event(gpui::ScrollEvent { position, delta, ..Default::default() });
    settle(q.cx);
}

#[gpui::test]
fn the_wheel_turns_whole_pages_shown_one_at_a_time(cx: &mut TestAppContext) {
    let mut q = start(cx, "one-page");
    let doc = q.open("field-guide.pdf");
    q.run("view.single-page", json!({}));
    q.run("view.fit-page", json!({}));
    settle(q.cx);
    let whole = |doc: Doc| {
        let l = crate::viewer::layout(doc).unwrap();
        let page = doc.current.get_untracked();
        (l.scroll_to(page) - doc.scroll.get_untracked().1).abs() < 1.
    };
    for page in [1, 2, 3] {
        wheel(&mut q, -1.);
        assert_eq!(doc.current.get_untracked(), page);
        assert!(whole(doc), "not half of two pages");
    }
    wheel(&mut q, 1.);
    assert_eq!(doc.current.get_untracked(), 2);
    // Larger than the view: through the page first.
    q.run("view.zoom", json!({ "percent": 200 }));
    q.run("go.page", json!({ "page": 2 }));
    settle(q.cx);
    let top = doc.scroll.get_untracked().1;
    wheel(&mut q, -1.);
    assert_eq!(doc.current.get_untracked(), 1);
    assert!(doc.scroll.get_untracked().1 > top);
    for _ in 0..5 {
        press(q.cx, "pagedown");
    }
    assert!(doc.current.get_untracked() > 1, "Page Down comes to the next page");
}

#[gpui::test]
fn selecting_goes_on_by_words_and_past_the_edge(cx: &mut TestAppContext) {
    let mut q = start(cx, "select-far");
    let doc = q.open("field-guide.pdf");
    q.cx.executor().advance_clock(std::time::Duration::from_millis(200));
    settle(q.cx);
    let text = crate::text::cached_page(doc, 0).expect("read before anything is pressed");
    // Two words of one line.
    let (first, last) = (0..text.glyphs.len())
        .find_map(|g| {
            let word = text.word_at(g)?;
            let line = text.line_at(g)?;
            (line.1 > word.1 + 6 && word.1 > word.0 + 2).then_some((word, line))
        })
        .map(|(word, line)| (word, text.word_at(line.1).unwrap()))
        .unwrap();
    let middle = |glyph: usize| {
        let r = text.line_rects(glyph..glyph + 1)[0];
        ((r[0] + r[2]) / 2., (r[1] + r[3]) / 2.)
    };
    let (a, b) = (middle(first.0 + 1), middle(last.0));
    let from = on_page(&mut q, doc, 0, a.0, a.1);
    let to = on_page(&mut q, doc, 0, b.0, b.1);
    click_at(&mut q, from, 1);
    let (button, modifiers) = (gpui::MouseButton::Left, gpui::Modifiers::default());
    let down = |position, click_count| gpui::MouseDownEvent {
        position,
        modifiers,
        button,
        click_count,
        first_mouse: false,
    };
    q.cx.simulate_event(down(from, 2));
    q.cx.simulate_mouse_move(to, button, modifiers);
    settle(q.cx);
    let selection = doc.selection.get_untracked().unwrap().ordered();
    assert_eq!((selection.0.glyph, selection.1.glyph), (first.0, last.1), "whole words at both ends");
    // Below the view, it scrolls and selects on, for as long as it is held.
    let view = q.cx.debug_bounds("page-view").unwrap();
    let below = gpui::point(from.x, view.bottom() + px(60.));
    q.cx.simulate_mouse_move(below, button, modifiers);
    for _ in 0..80 {
        q.cx.executor().advance_clock(std::time::Duration::from_millis(17));
        settle(q.cx);
    }
    let far = doc.scroll.get_untracked().1;
    assert!(far > 500., "{far}");
    assert!(doc.selection.get_untracked().unwrap().ordered().1.page > 0);
    q.cx.simulate_mouse_up(below, button, modifiers);
    for _ in 0..5 {
        q.cx.executor().advance_clock(std::time::Duration::from_millis(17));
        settle(q.cx);
    }
    assert!((doc.scroll.get_untracked().1 - far).abs() < 20., "released, it stays");
}

#[gpui::test]
fn a_snapshot_is_turned_like_the_view(cx: &mut TestAppContext) {
    let mut q = start(cx, "turned-snapshot");
    let doc = q.open("field-guide.pdf");
    let size = |turned| {
        let (_, w, h, _) =
            crate::snapshot::render_area_png(doc, 0, [0., 0., 100., 40.], Some(1.), turned).unwrap();
        (w, h)
    };
    assert_eq!((size(0), size(90), size(180)), ((100, 40), (40, 100), (100, 40)));
    click(q.cx, "thumbnails-list");
    press(q.cx, "end");
    assert_eq!(doc.current.get_untracked() + 1, doc.page_count());
    press(q.cx, "up home down");
    assert_eq!(doc.current.get_untracked(), 1);
}

#[gpui::test]
fn searching_again_after_an_edit_or_in_another_tab_keeps_the_place(cx: &mut TestAppContext) {
    let mut q = start(cx, "find-place");
    let doc = q.open("field-guide.pdf");
    let wait = |q: &mut Quire| {
        for _ in 0..4 {
            q.cx.executor().advance_clock(std::time::Duration::from_millis(300));
            settle(q.cx);
        }
    };
    press(q.cx, "ctrl-f");
    q.cx.simulate_input("the");
    wait(&mut q);
    let at = || crate::find::current_matches(doc);
    assert!(at().len() > 5, "{}", at().len());
    for _ in 0..5 {
        press(q.cx, "f3");
    }
    let place = doc.scroll.get_untracked();
    let last = crate::find::current_index();
    q.run("annot.add", json!({ "type": "note", "page": 1, "at": [300, 300], "text": "x" }));
    wait(&mut q);
    assert_eq!(doc.scroll.get_untracked(), place, "an edit doesn't move the view");
    assert_eq!(crate::find::current_index(), last, "nor the match");
    assert_eq!(last, 5);
    // Closed, the next match opens the search again.
    press(q.cx, "escape");
    assert!(!crate::find::is_open());
    press(q.cx, "f3");
    wait(&mut q);
    assert!(crate::find::is_open() && !at().is_empty());
    // A search in another tab finds what is there; back here, all is as it was.
    let (place, here) = (doc.scroll.get_untracked(), at().len());
    let other = q.open("compare-old.pdf");
    wait(&mut q);
    press(q.cx, "f3");
    wait(&mut q);
    let there = crate::find::current_matches(other).len();
    assert!(there > 0 && there != here, "{there} {here}");
    q.open("field-guide.pdf");
    wait(&mut q);
    assert_eq!(doc.scroll.get_untracked(), place);
}

#[gpui::test]
fn commands_from_programs_say_what_is_missing(cx: &mut TestAppContext) {
    let mut q = start(cx, "missing");
    q.open("field-guide.pdf");
    for id in ["file.save-as", "file.combine", "pages.insert-from-file"] {
        assert!(q.try_run(id, json!({})).unwrap_err().contains("missing argument"), "{id}");
    }
    assert!(q.try_run("a11y.alt_text", json!({ "figure": 1 })).is_err());
}

#[gpui::test]
fn a_polygon_is_clicked_corner_by_corner(cx: &mut TestAppContext) {
    let mut q = start(cx, "corners");
    let doc = q.open("field-guide.pdf");
    q.run("annot.polygon", json!({}));
    let count = || doc.annotations.get_untracked().len();
    let before = count();
    for (x, y) in [(100., 100.), (200., 100.), (200., 200.)] {
        let at = on_page(&mut q, doc, 0, x, y);
        click_at(&mut q, at, 1);
        assert_eq!(count(), before, "not done yet");
    }
    press(q.cx, "enter");
    settle(q.cx);
    assert_eq!(count(), before + 1);
    // Escape gives one up, Backspace takes a corner back.
    let at = on_page(&mut q, doc, 0, 300., 300.);
    click_at(&mut q, at, 1);
    assert!(crate::annot::placing_corners(doc));
    press(q.cx, "backspace");
    assert!(!crate::annot::placing_corners(doc));
    click_at(&mut q, at, 1);
    press(q.cx, "escape");
    assert!(!crate::annot::placing_corners(doc) && count() == before + 1);
}

#[gpui::test]
fn a_scale_belongs_to_the_page_it_was_asked_for(cx: &mut TestAppContext) {
    let mut q = start(cx, "scale-page");
    q.open("field-guide.pdf");
    q.run("measure.scale", json!({ "page": 2, "units_per_point": 0.5, "unit": "m" }));
    // Only a page number is a full request.
    let two = q.run("measure.scale", json!({ "page": 2 }));
    let one = q.run("measure.scale", json!({ "page": 1 }));
    assert_eq!((&two["page"], &two["unit"]), (&json!(2), &json!("m")), "{two}");
    assert!(one["page"] == 1 && one["unit"] != "m", "{one}");
    // On a turned page a callout would lie on its side: that is said.
    q.run("pages.rotate-right", json!({}));
    let error = q.try_run("annot.add", json!({ "type": "callout", "text": "x" })).unwrap_err();
    assert!(error.contains("turned page"), "{error}");
}

/// On a small or scaled-up screen the comparison is as large as the window allows, with its close
/// button inside.
#[gpui::test]
fn a_comparison_fits_its_window(cx: &mut TestAppContext) {
    let mut q = start(cx, "compare-fits");
    let (old, new) = (q.open("compare-old.pdf").path.get_untracked().unwrap(), q.copy("compare-new.pdf"));
    for (width, height) in [(1400., 1000.), (1120., 720.), (820., 560.)] {
        q.cx.simulate_resize(gpui::size(px(width), px(height)));
        let args = Args::new().with("old", old.display().to_string()).with("new", new.display().to_string());
        q.choose("doc.compare", args).unwrap();
        settle(q.cx);
        let dialog = q.cx.debug_bounds("modal").expect("the comparison is open");
        for part in ["compare-view", "compare-close"] {
            let part = q.cx.debug_bounds(part).unwrap();
            assert!(part.left() >= dialog.left() && part.right() <= dialog.right(), "{part:?} in {dialog:?}");
            assert!(part.top() >= dialog.top() && part.bottom() <= dialog.bottom(), "{part:?} in {dialog:?}");
        }
        assert!(dialog.top() >= px(0.) && dialog.bottom() <= px(height), "{dialog:?} at {width}×{height}");
        click(q.cx, "compare-close");
        settle(q.cx);
    }
}

/// Only what the engine says it can't draw asks for a font: a file's name may hold such letters too.
#[gpui::test]
fn an_error_about_a_file_is_not_about_a_font(cx: &mut TestAppContext) {
    let q = start(cx, "font-errors");
    q.cx.update(|_, _| {
        let about_a_file = "Couldn't read /tmp/日本語.txt: No such file or directory".to_string();
        assert_eq!(crate::font_files::lacking(about_a_file.clone()), about_a_file);
        assert!(!crate::font_files::is_open());
        let drawn =
            "neither Helvetica nor the bundled Inter face can draw \"語\" (U+8A9E) in the text".to_string();
        assert!(crate::font_files::lacking(drawn).starts_with("Quire has no font for Chinese"));
    });
}

/// The name in the research board's header is the way to its other boards.
#[gpui::test]
fn a_boards_name_opens_the_menu_of_boards(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-menu");
    q.choose("view.board", Args::new()).unwrap();
    let said = |cx: &mut VisualTestContext| {
        let all = ripplet::testing::screen_reader(cx);
        all.iter().any(|s| s.name.contains("Rename"))
    };
    assert!(!said(q.cx));
    click(q.cx, "board-name");
    assert!(said(q.cx), "the menu is open");
    click(q.cx, "board-name");
    assert!(!said(q.cx), "and closes again");
}

#[gpui::test]
fn the_board_refuses_what_it_cannot_do(cx: &mut TestAppContext) {
    let mut q = start(cx, "board-refuses");
    let doc = q.open("compare-old.pdf");
    q.run("view.select-tool", json!({}));
    q.run("view.board", json!({}));
    assert!(q.try_run("board.note", json!({ "text": "a", "x": 5 })).unwrap_err().contains("both"));
    q.run("board.note", json!({ "text": "a", "x": 5, "y": 5 }));
    // A note that is being written takes the new text, and keeps it.
    let card = on_card(&mut q, "board-card-1");
    click_at(&mut q, card, 2);
    q.cx.simulate_input(" and b");
    q.run("board.edit", json!({ "id": 1, "text": "c" }));
    press(q.cx, "escape");
    assert_eq!(card_texts(&mut q), ["c"]);

    // Nothing lands on a board that was closed during the drag.
    let (from, to) = (on_page(&mut q, doc, 0, 270., 195.), on_page(&mut q, doc, 0, 391., 195.));
    drag_by_hand(&mut q, from, to);
    let place = q.cx.debug_bounds("board-view").unwrap().center();
    let on = on_page(&mut q, doc, 0, 330., 195.);
    q.cx.simulate_mouse_down(on, gpui::MouseButton::Left, gpui::Modifiers::default());
    for step in 1..=4 {
        let at = on + (place - on) * (step as f32 / 4.);
        q.cx.simulate_mouse_move(at, gpui::MouseButton::Left, gpui::Modifiers::default());
    }
    q.run("view.board", json!({}));
    q.cx.simulate_mouse_up(place, gpui::MouseButton::Left, gpui::Modifiers::default());
    settle(q.cx);
    q.run("view.board", json!({}));
    assert_eq!(card_texts(&mut q), ["c"]);
}

#[gpui::test]
fn files_that_cannot_be_read_are_not_called_a_success(cx: &mut TestAppContext) {
    let mut q = start(cx, "batch-fails");
    let bad = q.dir.join("bad.pdf");
    std::fs::write(&bad, "nothing").unwrap();
    let request = json!({ "paths": [bad], "folder": q.dir.join("out") });
    // Without a document too. Without its files it says so, which is an error as well.
    let error = q.try_run("ocr.recognize_batch", request).unwrap_err();
    assert!(!error.contains("not available"), "{error}");
}

#[gpui::test]
fn settings_given_to_the_optimizer_are_used_whichever_they_are(cx: &mut TestAppContext) {
    let mut q = start(cx, "optimize-args");
    q.open("field-guide.pdf");
    let shown = |q: &mut Quire| ripplet::testing::exists(q.cx, "modal");
    let _ = q.choose("optimize.advanced", Args::new().with("discard_thumbnails", true));
    assert!(!shown(&mut q), "it was told what to do");
    q.choose("optimize.advanced", Args::new()).unwrap();
    assert!(shown(&mut q));
    press(q.cx, "escape");
    // What takes up space is told of the document in front only.
    q.choose("optimize.audit", Args::new()).unwrap();
    settle(q.cx);
    assert!(shown(&mut q));
    q.open("compare-old.pdf");
    settle(q.cx);
    assert!(!shown(&mut q), "another document is in front");
}

#[gpui::test]
fn an_agent_is_told_what_is_missing_instead_of_shown_a_dialog(cx: &mut TestAppContext) {
    let mut q = start(cx, "agent-args");
    q.open("field-guide.pdf");
    for id in ["edit.text", "edit.image"] {
        assert!(q.try_run(id, json!({ "page": 1 })).unwrap_err().starts_with("Give the "), "{id}");
        assert!(!ripplet::testing::exists(q.cx, "modal"), "{id}");
    }
}

#[gpui::test]
fn a_paused_voice_follows_pages_that_change(cx: &mut TestAppContext) {
    use crate::aloud::tests::{StandIn, marked};
    let voice = StandIn::install();
    let mut q = start(cx, "aloud-edit");
    let doc = q.open("field-guide.pdf");
    let last = doc.page_count();
    q.run("view.focus_page_input", json!({ "page": last }));
    q.run("aloud.toggle", json!({}));
    voice.hears(0, 0);
    assert_eq!(marked(doc).unwrap().0, last - 1);
    q.run("aloud.toggle", json!({}));
    q.run("pages.delete", json!({ "pages": format!("{last}") }));
    settle(q.cx);
    assert!(crate::aloud::is_open(doc), "it goes on with what is left");
    assert!(marked(doc).is_none_or(|m| m.0 < last - 1));
}
