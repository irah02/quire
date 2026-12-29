//! Unsaved changes: closing or quitting a dirty document asks Save /
//! Don't save / Cancel through a modal, and only then closes or quits.
//!
//! Closing several documents (Close Others) walks them in order, prompting
//! for each dirty one. Quitting does the same, and exits once every dirty
//! document has been saved or discarded.

use std::cell::RefCell;
use std::path::PathBuf;

use crate::view::use_theme;
use pdfcraft_engine::DocId;
use ripplet::dialogs;
use ripplet::gpui::AsyncApp;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::recovery;

/// What happens after the current prompted document is resolved.
#[derive(Clone, PartialEq)]
enum Pending {
    /// Close these documents next, in order.
    Close(Vec<DocId>),
    /// Quit once no dirty documents remain.
    Quit,
    /// The same, then start again with these files.
    Restart(Vec<PathBuf>),
}

#[derive(Clone, Copy)]
struct Prompt {
    open: Signal<bool>,
    name: Signal<String>,
    doc: Signal<Option<Doc>>,
    pending: Signal<Option<Pending>>,
}

thread_local! {
    static PROMPT: RefCell<Option<Prompt>> = const { RefCell::new(None) };
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
    static RESTART: RefCell<Option<Vec<PathBuf>>> = const { RefCell::new(None) };
}

/// Creates the prompt signals and keeps an app handle for quitting. Call
/// once in the app's root component.
pub fn init(cx: &mut ripplet::gpui::App) {
    APP.with(|a| *a.borrow_mut() = Some(cx.to_async()));
    PROMPT.with(|p| {
        *p.borrow_mut() = Some(Prompt {
            open: signal(false),
            name: signal(String::new()),
            doc: signal(None),
            pending: signal(None),
        });
    });
}

fn prompt() -> Option<Prompt> {
    PROMPT.with(|p| *p.borrow())
}

fn find_doc(ws: Workspace, id: DocId) -> Option<Doc> {
    ws.docs.with_untracked(|d| d.iter().find(|d| d.id == id).copied())
}

fn next_dirty(ws: Workspace) -> Option<Doc> {
    ws.docs.get_untracked().into_iter().find(|d| d.dirty.get_untracked())
}

/// Applies text still being typed into the document, so it counts as an
/// unsaved change. Says why and returns false when it can't be applied; the
/// document then stays open, and Escape drops the typing.
fn commit_typing(doc: Doc) -> bool {
    crate::doc::commit_open_edits(doc).map_err(toast::error).is_ok()
}

fn commit_all_typing(ws: Workspace) -> bool {
    let stuck = ws.docs.get_untracked().into_iter().find(|doc| !commit_typing(*doc));
    if let Some(doc) = stuck {
        // Show what the message is about.
        ws.active.set(Some(doc.id));
    }
    stuck.is_none()
}

fn show_prompt(doc: Doc, pending: Pending) {
    let Some(prompt) = prompt() else { return };
    prompt.name.set(doc.name.get_untracked());
    prompt.doc.set(Some(doc));
    prompt.pending.set(Some(pending));
    prompt.open.set(true);
}

fn dismiss() {
    let Some(prompt) = prompt() else { return };
    prompt.open.set(false);
    prompt.doc.set(None);
    prompt.pending.set(None);
}

/// Whether the unsaved-changes modal is showing.
pub fn prompt_open() -> bool {
    prompt().is_some_and(|p| p.open.get_untracked())
}

/// Asks to close a document, prompting first if it has unsaved changes.
pub fn request_close(ws: Workspace, id: DocId) {
    close_sequence(ws, vec![id]);
}

/// Asks to close every document except `keep`.
pub fn request_close_others(ws: Workspace, keep: DocId) {
    let ids: Vec<DocId> = ws.docs.get_untracked().iter().filter(|d| d.id != keep).map(|d| d.id).collect();
    close_sequence(ws, ids);
}

/// Asks to close every open document, prompting for each dirty one.
pub fn request_close_all(ws: Workspace) {
    let ids: Vec<DocId> = ws.docs.get_untracked().iter().map(|d| d.id).collect();
    close_sequence(ws, ids);
}

fn close_sequence(ws: Workspace, ids: Vec<DocId>) {
    for (i, &id) in ids.iter().enumerate() {
        let Some(doc) = find_doc(ws, id) else { continue };
        if !commit_typing(doc) {
            return;
        }
        if doc.dirty.get_untracked() {
            show_prompt(doc, Pending::Close(ids[i + 1..].to_vec()));
            return;
        }
        ws.close(id);
    }
}

/// Asks to quit, prompting for dirty documents first.
pub fn request_quit(ws: Workspace) -> Result<Value, String> {
    request_leaving(ws, Pending::Quit)
}

/// Asks to quit and start again, as after an update, with the same files.
pub fn request_restart(ws: Workspace) -> Result<Value, String> {
    let mut files = open_files(ws);
    // The last one opened is the one shown.
    if let Some(shown) = ws.doc().and_then(|d| d.path.get_untracked()) {
        files.retain(|f| *f != shown);
        files.push(shown);
    }
    request_leaving(ws, Pending::Restart(files))
}

fn open_files(ws: Workspace) -> Vec<PathBuf> {
    ws.docs.get_untracked().iter().filter_map(|d| d.path.get_untracked()).collect()
}

fn request_leaving(ws: Workspace, how: Pending) -> Result<Value, String> {
    if !commit_all_typing(ws) {
        return Ok(json!({ "quitting": false }));
    }
    if let Some(doc) = next_dirty(ws) {
        show_prompt(doc, how);
        return Ok(json!({ "prompted": true }));
    }
    leave(ws, how);
    Ok(json!({ "quitting": true }))
}

/// Asked by the window before it closes: false keeps it open while a dirty
/// document is resolved (or the prompt is already showing).
pub fn allow_window_close(ws: Workspace) -> bool {
    if prompt_open() || !commit_all_typing(ws) {
        return false;
    }
    if let Some(doc) = next_dirty(ws) {
        show_prompt(doc, Pending::Quit);
        return false;
    }
    true
}

fn continue_quit(ws: Workspace, how: Pending) {
    if let Some(doc) = next_dirty(ws) {
        show_prompt(doc, how);
    } else {
        leave(ws, how);
    }
}

fn leave(ws: Workspace, how: Pending) {
    if let Pending::Restart(mut files) = how {
        // A new document may have been saved just now.
        for file in open_files(ws) {
            if !files.contains(&file) {
                files.push(file);
            }
        }
        RESTART.with(|r| *r.borrow_mut() = Some(files));
    }
    quit_app();
}

/// The files to start again with, if quitting is to be followed by that.
pub fn take_restart() -> Option<Vec<PathBuf>> {
    RESTART.with(|r| r.borrow_mut().take())
}

fn quit_app() {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        // The app is borrowed while event handlers run; quit on the next tick.
        spawn_local(async move {
            app.update(|cx| cx.quit());
        })
        .detach();
    }
}

/// Saves the prompted document, asking for a path when it has none, then
/// continues closing or quitting.
pub fn accept_save(ws: Workspace) {
    let Some(prompt) = prompt() else { return };
    let Some(doc) = prompt.doc.get_untracked() else {
        dismiss();
        return;
    };
    if doc.path.get_untracked().is_some() {
        match doc.save(None) {
            Ok(path) => {
                toast::success(format!("Saved {}", path.display()));
                after_saved(ws, doc.id);
            }
            Err(e) => {
                toast::error(e);
            }
        }
        return;
    }
    let dir = dirs_home().unwrap_or_else(|| PathBuf::from("."));
    let name = doc.name.get_untracked();
    spawn_local(async move {
        if let Some(path) = dialogs::save(dir, Some(&name)).await {
            match doc.save(Some(&path)) {
                Ok(saved) => {
                    toast::success(format!("Saved {}", saved.display()));
                    after_saved(ws, doc.id);
                }
                Err(e) => {
                    toast::error(e);
                }
            }
        }
    })
    .detach();
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

fn after_saved(ws: Workspace, id: DocId) {
    let Some(prompt) = prompt() else { return };
    let pending = prompt.pending.get_untracked();
    dismiss();
    match pending {
        Some(Pending::Close(rest)) => {
            if find_doc(ws, id).is_some() {
                ws.close(id);
            }
            close_sequence(ws, rest);
        }
        Some(how) => continue_quit(ws, how),
        None => {}
    }
}

/// Discards the prompted document's changes, then continues closing or
/// quitting.
pub fn accept_discard(ws: Workspace) {
    let Some(prompt) = prompt() else { return };
    let Some(doc) = prompt.doc.get_untracked() else {
        dismiss();
        return;
    };
    let pending = prompt.pending.get_untracked();
    dismiss();
    recovery::forget(doc.id);
    match pending {
        Some(Pending::Close(rest)) => {
            if find_doc(ws, doc.id).is_some() {
                ws.close(doc.id);
            }
            close_sequence(ws, rest);
        }
        Some(how) => {
            if find_doc(ws, doc.id).is_some() {
                ws.close(doc.id);
            }
            continue_quit(ws, how);
        }
        None => {}
    }
}

/// Keeps the document open and dismisses the prompt.
pub fn cancel() {
    dismiss();
}

/// The app-wide unsaved-changes modal.
pub fn dialog(ws: Workspace) -> AnyElement {
    let Some(prompt) = prompt() else { return div().into_any_element() };
    modal(prompt.open, "Unsaved Changes", move || prompt_body(ws, prompt)).into_any_element()
}

fn prompt_body(ws: Workspace, prompt: Prompt) -> impl IntoElement {
    let t = use_theme();
    let name = prompt.name.get();
    let quitting = matches!(prompt.pending.get(), Some(Pending::Quit | Pending::Restart(_)));
    let detail = if quitting {
        "Your changes will be lost if you quit without saving."
    } else {
        "Your changes will be lost if you close without saving."
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div().font_weight(ripplet::gpui::FontWeight::MEDIUM).child(format!("Save changes to “{name}”?")),
        )
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(detail))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("unsaved-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| cancel()))
                .child(
                    button("unsaved-discard", "Don't save", Variant::Danger)
                        .on_click(move |_, _, _| accept_discard(ws)),
                )
                .child(
                    button("unsaved-save", "Save", Variant::Primary).on_click(move |_, _, _| accept_save(ws)),
                ),
        )
}
