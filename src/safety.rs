//! Unsaved changes: Ripplet's guard asks Save / Don't save / Cancel before
//! documents close or Quire quits. This says what Quire's documents are.

use std::cell::Cell;
use std::path::PathBuf;

use pdfcraft_engine::DocId;
use ripplet::dialogs;
use ripplet::gpui::{Task, Window};
use ripplet::prelude::*;
use ripplet::unsaved::{Documents, Guard, Saved, guard};
use ripplet_update::Updater;
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::recovery;

thread_local! {
    static GUARD: Cell<Option<Guard<Workspace>>> = const { Cell::new(None) };
}

/// Call once in the app's root component.
pub fn init(ws: Workspace) {
    GUARD.set(Some(guard(ws)));
}

/// The guard of the documents. Only once [`init`] has run.
pub fn unsaved() -> Guard<Workspace> {
    GUARD.get().expect("safety::init has run")
}

fn find(ws: &Workspace, id: &DocId) -> Option<Doc> {
    ws.docs.with(|d| d.iter().find(|d| d.id == *id).copied())
}

impl Documents for Workspace {
    type Id = DocId;

    fn open(&self) -> Vec<DocId> {
        self.docs.with(|d| d.iter().map(|d| d.id).collect())
    }

    fn name(&self, id: &DocId) -> String {
        find(self, id).map(|d| d.name.get()).unwrap_or_default()
    }

    fn is_unsaved(&self, id: &DocId) -> bool {
        find(self, id).is_some_and(|d| d.dirty.get())
    }

    fn save(&self, id: &DocId) -> Task<Saved> {
        let Some(doc) = find(self, id) else { return Task::ready(Saved::Yes) };
        let write = move |path: Option<&std::path::Path>| match doc.save(path) {
            Ok(path) => {
                toast::success(format!("Saved {}", path.display()));
                Saved::Yes
            }
            Err(e) => Saved::Failed(e),
        };
        if doc.path.get().is_some() {
            if doc.changed_on_disk() {
                return spawn_local(crate::overwrite::ask_and_save(doc));
            }
            return Task::ready(write(None));
        }
        let home = crate::files::home_dir();
        let name = doc.name.get();
        spawn_local(async move {
            match dialogs::save(home.unwrap_or_else(|| ".".into()), Some(&name)).await {
                Some(path) => write(Some(&path)),
                None => Saved::Cancelled,
            }
        })
    }

    fn close(&self, id: &DocId) {
        Workspace::close(self, *id);
    }

    fn show(&self, id: &DocId) {
        self.active.set(Some(*id));
    }

    /// Applies text still being typed into the document. If it can't be, the
    /// message says why, and Escape drops the typing.
    fn finish_typing(&self, id: &DocId) -> bool {
        find(self, id).is_none_or(|doc| crate::doc::commit_open_edits(doc).map_err(toast::error).is_ok())
    }

    fn discarded(&self, id: &DocId) {
        recovery::forget(*id);
    }
}

/// Whether the unsaved-changes question is showing.
pub fn prompt_open() -> bool {
    GUARD.get().is_some_and(|g| g.is_asking())
}

/// Asks to close a document, prompting first if it has unsaved changes.
pub fn request_close(_: Workspace, id: DocId) {
    unsaved().close(id);
}

/// Asks to close every document except `keep`.
pub fn request_close_others(ws: Workspace, keep: DocId) {
    unsaved().close_all(untrack(|| ws.open()).into_iter().filter(|id| *id != keep));
}

/// Asks to close every open document, prompting for each unsaved one.
pub fn request_close_all(ws: Workspace) {
    unsaved().close_all(untrack(|| ws.open()));
}

/// Asks to quit, prompting for unsaved documents first.
pub fn request_quit(ws: Workspace) -> Result<Value, String> {
    let open = untrack(|| ws.open());
    if let Some(stuck) = open.iter().find(|id| !ws.finish_typing(id)) {
        // Show what the message is about.
        ws.show(stuck);
        return Ok(json!({ "quitting": false }));
    }
    unsaved().quit();
    Ok(if prompt_open() { json!({ "prompted": true }) } else { json!({ "quitting": true }) })
}

/// Asks to quit and start again, as after an update, with the same files.
pub fn restart(ws: Workspace, updater: Updater) {
    // The last one opened is the one shown.
    let shown = ws.doc().and_then(|d| d.path.get_untracked());
    unsaved().leave(move |cx| {
        // A new document may have been saved just now.
        let docs = ws.docs.get_untracked();
        let mut files: Vec<PathBuf> = docs.iter().filter_map(|d| d.path.get_untracked()).collect();
        if let Some(shown) = &shown {
            files.retain(|f| f != shown);
            files.push(shown.clone());
        }
        #[cfg(test)]
        RESTARTED.set(Some(files.clone()));
        updater.restart(&files, cx);
    });
}

/// Whether the window may close now; asks if something is unsaved.
#[cfg(test)]
pub fn may_close(window: &mut Window) -> bool {
    unsaved().may_close(window)
}

#[cfg(test)]
thread_local! {
    static RESTARTED: Cell<Option<Vec<PathBuf>>> = const { Cell::new(None) };
}

/// The files Quire was started again with.
#[cfg(test)]
pub fn take_restart() -> Option<Vec<PathBuf>> {
    RESTARTED.take()
}

/// Asks before the main window closes.
pub fn watch(window: &mut Window, cx: &mut ripplet::gpui::App) {
    unsaved().watch(window, cx);
}
