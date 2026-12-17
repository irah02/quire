//! Multi-document file operations: Combine, Extract, Split, Reopen Closed Tab
//! and Reveal in File Manager.
//!
//! Combine and Extract build new PDFs with the engine and open them as
//! unsaved tabs. Split writes one PDF per part into a folder chosen in a
//! modal (or passed to the command for automation), naming them
//! `NAME-part-01.pdf`, ....

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::view::use_theme;
use pdfcraft_engine::SplitBy;
use ripplet::dialogs::{self, OpenDialog};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace, with_session, write_atomically};

/// How many closed file-backed tabs can be reopened, newest first.
const MAX_CLOSED: usize = 32;

thread_local! {
    /// Paths of closed file-backed tabs, oldest first.
    static CLOSED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    /// Bumped when the closed-tab stack changes, so menus and commands update.
    static CLOSED_TICK: Cell<Option<Signal<u64>>> = const { Cell::new(None) };
    /// The app-wide Split dialog's signals.
    static SPLIT_DIALOG: RefCell<Option<SplitDialog>> = const { RefCell::new(None) };
    /// The app-wide Revert confirmation dialog's signals.
    static REVERT_DIALOG: RefCell<Option<RevertDialog>> = const { RefCell::new(None) };
}

/// Creates the file operation signals. Call once in the app's root component.
pub fn init() {
    CLOSED_TICK.with(|t| t.set(Some(signal(0u64))));
    SPLIT_DIALOG.with(|d| {
        *d.borrow_mut() = Some(SplitDialog {
            open: signal(false),
            doc: signal(None),
            mode: signal(SplitMode::Every),
            every: signal("1".to_string()),
            dir: signal(String::new()),
        });
    });
    REVERT_DIALOG.with(|d| {
        *d.borrow_mut() =
            Some(RevertDialog { open: signal(false), doc: signal(None), error: signal(String::new()) });
    });
}

// ===========================================================================
// Closed tabs
// ===========================================================================

/// Remembers a closed file-backed tab so `file.reopen-closed` can restore it.
pub fn remember_closed(path: PathBuf) {
    CLOSED.with(|c| {
        let mut c = c.borrow_mut();
        c.push(path);
        if c.len() > MAX_CLOSED {
            c.remove(0);
        }
    });
    bump_closed();
}

fn bump_closed() {
    CLOSED_TICK.with(|t| {
        if let Some(tick) = t.get() {
            untrack(|| tick.update(|n| *n += 1));
        }
    });
}

/// Whether there is a closed file-backed tab to reopen.
pub fn can_reopen_closed() -> bool {
    CLOSED_TICK.with(|t| {
        if let Some(tick) = t.get() {
            let _ = tick.get();
        }
    });
    CLOSED.with(|c| !c.borrow().is_empty())
}

/// Reopens the most recently closed file-backed tab.
pub fn reopen_closed(ws: Workspace) -> Result<Value, String> {
    let path = CLOSED
        .with(|c| c.borrow_mut().pop())
        .ok_or_else(|| "There is no closed tab to reopen".to_string())?;
    bump_closed();
    let doc = ws.open_path(&path)?;
    Ok(json!({
        "path": doc.path.get_untracked().map(|p| p.display().to_string()),
        "name": doc.name.get_untracked(),
        "pages": doc.page_count(),
    }))
}

// ===========================================================================
// Reveal in file manager
// ===========================================================================

/// Opens the folder containing `path` in the platform's file manager.
pub fn reveal(path: &Path) -> Result<Value, String> {
    let folder = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    if !folder.exists() {
        return Err(format!("The folder {} does not exist", folder.display()));
    }
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&folder);
        c
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = std::process::Command::new("open");
        c.arg(&folder);
        c
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = std::process::Command::new("explorer");
        c.arg(&folder);
        c
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&folder);
        c
    };
    command.spawn().map_err(|e| format!("Couldn't open {}: {e}", folder.display()))?;
    Ok(json!({ "folder": folder.display().to_string() }))
}

// ===========================================================================
// Combine and Extract
// ===========================================================================

/// Combines PDF files in order into a new unsaved document. Each file becomes
/// a top-level bookmark with its own outline nested under it.
pub fn combine(ws: Workspace, paths: &[PathBuf]) -> Result<Value, String> {
    if paths.is_empty() {
        return Err("Choose at least one PDF to combine".to_string());
    }
    let mut sources = Vec::with_capacity(paths.len());
    for path in paths {
        let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        sources.push((name, Arc::new(bytes)));
    }
    let bytes = with_session(|s| s.combine(&sources)).map_err(|e| e.to_string())?;
    let doc = Doc::open_new("Combined.pdf".to_string(), bytes.to_vec())?;
    ws.add(doc);
    let count = paths.len();
    toast::success(format!(
        "Combined {count} {} into Combined.pdf",
        if count == 1 { "file" } else { "files" }
    ));
    Ok(json!({
        "name": doc.name.get_untracked(),
        "path": doc.path.get_untracked().map(|p| p.display().to_string()),
        "pages": doc.page_count(),
        "outline": doc.outline.with_untracked(|o| o.len()),
        "dirty": doc.dirty.get_untracked(),
    }))
}

/// Copies pages of `doc` into a new unsaved document.
pub fn extract(ws: Workspace, doc: Doc, numbers: Option<Vec<usize>>) -> Result<Value, String> {
    let pages = match numbers {
        Some(numbers) => {
            let n = doc.page_count();
            let mut pages = Vec::with_capacity(numbers.len());
            for number in numbers {
                if number == 0 || number > n {
                    return Err(format!("The document has pages 1 to {n}"));
                }
                pages.push(number - 1);
            }
            if pages.is_empty() {
                return Err("Choose at least one page to extract".to_string());
            }
            pages
        }
        None => crate::organize::targets(doc),
    };
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let bytes = with_session(|s| s.extract(doc.id, &pages)).map_err(|e| e.to_string())?;
    let stem = file_stem(&doc.name.get_untracked());
    let name = format!("{stem} (extract).pdf");
    let new_doc = Doc::open_new(name, bytes.to_vec())?;
    ws.add(new_doc);
    let count = pages.len();
    toast::success(format!("Extracted {count} {}", if count == 1 { "page" } else { "pages" }));
    Ok(json!({
        "name": new_doc.name.get_untracked(),
        "path": new_doc.path.get_untracked().map(|p| p.display().to_string()),
        "pages": count,
        "source_pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
        "dirty": new_doc.dirty.get_untracked(),
    }))
}

// ===========================================================================
// Split
// ===========================================================================

/// How Split cuts the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitMode {
    /// Every N pages.
    Every,
    /// Before each selected page (other than the first).
    BeforeSelected,
}

#[derive(Clone, Copy)]
struct SplitDialog {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    mode: Signal<SplitMode>,
    every: Signal<String>,
    dir: Signal<String>,
}

fn split_dialog() -> Option<SplitDialog> {
    SPLIT_DIALOG.with(|d| *d.borrow())
}

/// The pages a "Before selected pages" split cuts before.
pub fn selected_cuts(doc: Doc) -> Result<Vec<usize>, String> {
    let n = doc.page_count();
    let cuts: Vec<usize> = doc.selected.get_untracked().into_iter().filter(|&p| p > 0 && p < n).collect();
    if cuts.is_empty() {
        Err("Select at least one page after the first to split before".to_string())
    } else {
        Ok(cuts)
    }
}

/// Default folder for output files: beside the document, or the home folder.
fn default_folder(doc: Doc) -> PathBuf {
    doc.path
        .get_untracked()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Opens the Split dialog for `doc`, optionally preselecting a mode.
pub fn prompt_split(doc: Doc, every: Option<i64>, before_selected: bool) {
    let Some(dialog) = split_dialog() else { return };
    dialog.mode.set(if before_selected { SplitMode::BeforeSelected } else { SplitMode::Every });
    dialog.every.set(every.map(|n| n.max(1).to_string()).unwrap_or_else(|| "1".to_string()));
    dialog.dir.set(default_folder(doc).display().to_string());
    dialog.doc.set(Some(doc));
    dialog.open.set(true);
}

/// Splits `doc` by `by` and writes the parts into `dir`.
pub fn split_to_dir(doc: Doc, by: SplitBy, dir: &Path) -> Result<Value, String> {
    let parts = with_session(|s| s.split(doc.id, &by)).map_err(|e| e.to_string())?;
    if parts.is_empty() {
        return Err("The document has no pages to split".to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let stem = file_stem(&doc.name.get_untracked());
    let total = parts.len();
    let mut files = Vec::with_capacity(total);
    for (i, (first, last, bytes)) in parts.into_iter().enumerate() {
        let file = format!("{stem}-part-{:02}.pdf", i + 1);
        let path = dir.join(&file);
        write_atomically(&path, &bytes)?;
        files.push(json!({
            "file": file,
            "path": path.display().to_string(),
            "first_page": first,
            "last_page": last,
        }));
    }
    toast::success(format!(
        "Wrote {total} {} to {}",
        if total == 1 { "file" } else { "files" },
        dir.display()
    ));
    Ok(json!({
        "dir": dir.display().to_string(),
        "count": total,
        "files": files,
    }))
}

/// Builds a split plan from an explicit page count or the selection.
pub fn plan_from_selection(doc: Doc) -> Result<SplitBy, String> {
    Ok(SplitBy::Before(selected_cuts(doc)?))
}

fn confirm_split(dialog: SplitDialog) {
    let Some(doc) = dialog.doc.get_untracked() else {
        dialog.open.set(false);
        return;
    };
    let dir = dialog.dir.get_untracked().trim().to_string();
    if dir.is_empty() {
        toast::error("Choose an output folder");
        return;
    }
    let by = match dialog.mode.get_untracked() {
        SplitMode::Every => {
            let text = dialog.every.get_untracked();
            match text.trim().parse::<usize>() {
                Ok(n) if n > 0 => SplitBy::PageCount(n),
                _ => {
                    toast::error("Enter how many pages go in each file");
                    return;
                }
            }
        }
        SplitMode::BeforeSelected => match selected_cuts(doc) {
            Ok(cuts) => SplitBy::Before(cuts),
            Err(e) => {
                toast::error(e);
                return;
            }
        },
    };
    match split_to_dir(doc, by, Path::new(&dir)) {
        Ok(_) => dialog.open.set(false),
        Err(e) => {
            toast::error(e);
        }
    }
}

/// The app-wide file modals: Split Document and Revert.
pub fn dialog() -> AnyElement {
    let mut root = div().into_any_element();
    if let Some(dialog) = split_dialog() {
        root = div()
            .child(root)
            .child(modal(dialog.open, "Split Document", move || split_dialog_body(dialog)))
            .into_any_element();
    }
    if let Some(revert) = revert_dialog() {
        root = div()
            .child(root)
            .child(modal(revert.open, "Revert Document", move || revert_dialog_body(revert)))
            .into_any_element();
    }
    root
}

// ===========================================================================
// Revert
// ===========================================================================

#[derive(Clone, Copy)]
struct RevertDialog {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    error: Signal<String>,
}

fn revert_dialog() -> Option<RevertDialog> {
    REVERT_DIALOG.with(|d| *d.borrow())
}

/// Reverts `doc` to its last saved version (or the file as opened), returning
/// JSON with the document's new page count and dirty state.
pub fn revert_document(doc: Doc) -> Result<Value, String> {
    doc.revert()?;
    crate::edit_text::on_document_changed(doc);
    Ok(json!({
        "reverted": true,
        "name": doc.name.get_untracked(),
        "pages": doc.page_count(),
        "dirty": doc.dirty.get_untracked(),
    }))
}

/// The `file.revert` command: reverts directly under automation, or asks for
/// confirmation in a modal when the document has unsaved changes.
pub fn revert_command(ws: Workspace, _args: &Args) -> Result<Value, String> {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if !doc.dirty.get_untracked() {
        let value = revert_document(doc)?;
        toast::info("The document is already as saved");
        return Ok(value);
    }
    if command::from_automation() {
        let value = revert_document(doc)?;
        toast::success("Reverted to the saved version");
        return Ok(value);
    }
    let Some(dialog) = revert_dialog() else {
        return revert_document(doc);
    };
    untrack(|| {
        dialog.doc.set(Some(doc));
        dialog.error.set(String::new());
        dialog.open.set(true);
    });
    Ok(json!({ "prompted": true }))
}

fn confirm_revert(dialog: RevertDialog) {
    let Some(doc) = dialog.doc.get_untracked() else {
        dialog.open.set(false);
        return;
    };
    match revert_document(doc) {
        Ok(_) => {
            dialog.open.set(false);
            toast::success("Reverted to the saved version");
        }
        Err(error) => dialog.error.set(error),
    }
}

fn revert_dialog_body(dialog: RevertDialog) -> impl IntoElement {
    let t = use_theme();
    let name = dialog.doc.get().map(|d| d.name.get()).unwrap_or_default();
    let error = dialog.error.get();
    div()
        .w(px(420.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child(format!(
                    "Discard all unsaved changes to “{name}” and return to the last saved version? The undo history will be cleared."
                )),
        )
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("revert-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| dialog.open.set(false)),
                )
                .child(
                    button("revert-ok", "Revert", Variant::Danger)
                        .on_click(move |_, _, _| confirm_revert(dialog)),
                ),
        )
}

fn split_dialog_body(dialog: SplitDialog) -> impl IntoElement {
    let t = use_theme();
    let mode = dialog.mode.get();
    let selected_note = dialog.doc.get().map(|doc| match selected_cuts(doc) {
        Ok(cuts) => format!(
            "Cuts before page{} {}.",
            if cuts.len() == 1 { "" } else { "s" },
            cuts.iter().map(|p| (p + 1).to_string()).collect::<Vec<_>>().join(", ")
        ),
        Err(e) => e,
    });
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Split this document into separate PDF files, named NAME-part-01.pdf, …"),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Split by"))
                .child(segmented(
                    "split-mode",
                    dialog.mode,
                    [
                        (SplitMode::Every, "Every N pages"),
                        (SplitMode::BeforeSelected, "Before selected pages"),
                    ],
                )),
        )
        .when(mode == SplitMode::Every, |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Pages per file"))
                    .child(
                        text_input(dialog.every)
                            .key("split-every")
                            .autofocus()
                            .text_size(t.scaled(13.))
                            .placeholder("1")
                            .on_submit(move |_| confirm_split(dialog)),
                    ),
            )
        })
        .when(mode == SplitMode::BeforeSelected, |d| {
            d.child(
                div().text_size(t.scaled(13.)).text_color(t.muted).child(selected_note.unwrap_or_default()),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Output folder"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().child(
                                text_input(dialog.dir)
                                    .key("split-dir")
                                    .text_size(t.scaled(13.))
                                    .placeholder("Folder")
                                    .on_submit(move |_| confirm_split(dialog)),
                            ),
                        )
                        .child(button("split-browse", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                            spawn_local(async move {
                                if let Some(paths) =
                                    dialogs::open(OpenDialog::directories().prompt("Choose Folder")).await
                                    && let Some(path) = paths.first()
                                {
                                    dialog.dir.set(path.display().to_string());
                                }
                            })
                            .detach();
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("split-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| dialog.open.set(false)),
                )
                .child(
                    button("split-ok", "Split", Variant::Primary)
                        .on_click(move |_, _, _| confirm_split(dialog)),
                ),
        )
}

/// The document's name without its `.pdf` extension, for naming parts.
fn file_stem(name: &str) -> String {
    let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name).trim();
    if stem.is_empty() { "document".to_string() } else { stem.to_string() }
}
