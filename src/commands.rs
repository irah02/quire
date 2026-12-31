//! Every action is a command: menus, shortcuts, the command palette and
//! automation (`quire --mcp`) all run these.

use std::path::PathBuf;

use ripplet::command::{self, Command, CommandResult, Param, ParamKind};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::prelude::*;
use ripplet::unsaved::Saved;
use serde_json::json;

use crate::annot;
use crate::attachments;
use crate::compare;
use crate::doc::{self, Doc, Fit, OpenFailure, Workspace};
use crate::fillsign;
use crate::find;
use crate::forms;
use crate::forms_author;
use crate::home;
use crate::layers;
use crate::look;
use crate::measure;
use crate::ocr;
use crate::optimize;
use crate::organize;
use crate::properties;
use crate::redact;
use crate::sanitize;
use crate::security;
use crate::selection;
use crate::sidebar::{self, Sidebar};
use crate::text;
use crate::view::{self, Tool, ViewMode};
use crate::viewer;
use crate::{files, recovery, safety};

/// Opens files, asking for a password through the password modal when one
/// is needed and reporting other failures as toasts.
pub fn open_paths(ws: Workspace, paths: impl IntoIterator<Item = PathBuf>) {
    for path in paths {
        security::open_path(ws, &path);
    }
}

fn doc_ok(ws: Workspace) -> bool {
    ws.doc().is_some()
}

/// Whether the shown document can be edited: it is open and neither its
/// structure nor its security settings make it read-only.
fn doc_editable(ws: Workspace) -> bool {
    ws.doc().is_some_and(|d| d.read_only.get().is_none())
}

/// Whether the shown document's pages may be extracted into a new file.
fn doc_allows_extraction(ws: Workspace) -> bool {
    ws.doc().is_some_and(|d| d.read_only.get().is_none() && d.security.get().permissions.page_extraction)
}

fn with_doc(ws: Workspace, f: impl FnOnce(Doc) -> CommandResult) -> CommandResult {
    match ws.doc() {
        Some(doc) => f(doc),
        None => Err("No document is open".to_string()),
    }
}

pub fn register(ws: Workspace, side: Sidebar) {
    // ---- File --------------------------------------------------------------
    command::register(
        Command::new("file.open", "Open…")
            .category("File")
            .description("Open PDF files")
            .keys("mod-o")
            .param(Param::new("path", ParamKind::String, "A PDF to open (asks when left out)").optional())
            .param(
                Param::new("password", ParamKind::String, "The document password, when it needs one")
                    .optional(),
            )
            .run_with(move |args| {
                if let Ok(path) = args.get::<String>("path") {
                    let password = args.opt::<String>("password")?;
                    let path = PathBuf::from(path);
                    match ws.open_path_with_password(&path, password.as_deref()) {
                        Ok(doc) => {
                            return Ok(json!({
                                "name": doc.name.get_untracked(),
                                "pages": doc.pages.get_untracked().len(),
                                "password_required": false,
                            }));
                        }
                        Err(OpenFailure::NeedsPassword | OpenFailure::WrongPassword)
                            if password.is_some() =>
                        {
                            return Err("the password is incorrect".to_string());
                        }
                        Err(OpenFailure::NeedsPassword | OpenFailure::WrongPassword) => {
                            let display = path.display().to_string();
                            security::prompt_open(ws, path);
                            return Ok(json!({ "password_required": true, "path": display }));
                        }
                        Err(OpenFailure::Other(e)) => return Err(e),
                    }
                }
                spawn_local(async move {
                    if let Some(paths) = dialogs::open(OpenDialog::files().multiple().prompt("Open")).await {
                        open_paths(ws, paths);
                    }
                })
                .detach();
                Ok(json!(null))
            }),
    );
    command::register(
        Command::new("file.recent", "Open Recent File")
            .category("File")
            .description("Open a recent file by its position in the list, newest first from 0")
            .param(Param::integer("index", "The recent file's position, newest first (0 is the newest)"))
            .hide_from_palette()
            .run_with(move |args| {
                let index: i64 = args.get("index")?;
                home::open_recent(ws, index)
            }),
    );
    command::register(
        Command::new("file.remove-recent", "Remove Recent File")
            .category("File")
            .description("Remove a file from the recent files list without touching the file")
            .param(Param::integer("index", "The recent file's position, newest first (0 is the newest)"))
            .hide_from_palette()
            .run_with(move |args| {
                let index: i64 = args.get("index")?;
                home::remove_recent(index)
            }),
    );
    command::register(
        Command::new("file.clear-recent", "Clear Recent Files")
            .category("File")
            .description("Clear the recent files list")
            .enabled_when(home::has_recent)
            .run_with(move |_| home::clear_recent()),
    );
    command::register(
        Command::new("file.pin_folder", "Pin folder to Home…")
            .category("File")
            .description("Pin a folder to the home screen; opens a folder picker unless a path is given")
            .param(Param::string("path", "The folder to pin").optional())
            .param(Param::string("folder", "Alias for path").optional())
            .run_with(move |args| home::pin_folder_command(ws, args)),
    );
    command::register(
        Command::new("file.unpin_folder", "Unpin Folder")
            .category("File")
            .description("Remove a folder from the home screen's pinned folders")
            .param(Param::string("path", "The pinned folder to remove").optional())
            .param(Param::integer("index", "The pinned folder's position").optional())
            .hide_from_palette()
            .run_with(home::unpin_folder_command),
    );
    command::register(
        Command::new("file.combine", "Combine Files…")
            .category("File")
            .description(
                "Combine PDF files into a new unsaved document, in order, with one bookmark per file",
            )
            .keys("mod-shift-m")
            .param(Param::json("paths", "PDF files to combine, in order, as a JSON array").optional())
            .run_with(move |args| {
                if let Some(paths) = args.opt::<Vec<String>>("paths")? {
                    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
                    return files::combine(ws, &paths);
                }
                if command::from_automation() {
                    return Err("missing argument `paths`: the PDF files to combine".to_string());
                }
                spawn_local(async move {
                    if let Some(paths) = dialogs::open(OpenDialog::files().multiple().prompt("Combine")).await
                        && let Err(e) = files::combine(ws, &paths)
                    {
                        toast::error(e);
                    }
                })
                .detach();
                Ok(json!(null))
            }),
    );
    command::register(
        Command::new("file.save", "Save")
            .category("File")
            .description("Save the document, appending changes to the original file")
            .keys("mod-s")
            .param(
                Param::boolean("overwrite", "Save even if another program changed the file meanwhile")
                    .optional(),
            )
            .enabled_when(move || ws.doc().is_some_and(|d| d.dirty.get() || crate::doc::has_open_edits(d)))
            .run_with(move |args| {
                with_doc(ws, |doc| {
                    crate::doc::commit_open_edits(doc)?;
                    if doc.path.get_untracked().is_none() {
                        if command::from_automation() {
                            return Err("This document has no file yet: use file.save-as with a path".into());
                        }
                        command::trigger("file.save-as", Args::new());
                        return Ok(json!(null));
                    }
                    if !args.opt::<bool>("overwrite")?.unwrap_or(false) && doc.changed_on_disk() {
                        if command::from_automation() {
                            return Err(crate::overwrite::refusal(doc));
                        }
                        spawn_local(async move {
                            if let Saved::Failed(e) = crate::overwrite::ask_and_save(doc).await {
                                toast::error(e);
                            }
                        })
                        .detach();
                        return Ok(json!({ "prompted": true }));
                    }
                    let path = doc.save(None)?;
                    toast::success(format!("Saved {}", path.display()));
                    Ok(json!({ "path": path }))
                })
            }),
    );
    command::register(
        Command::new("file.save-as", "Save As…")
            .category("File")
            .description("Save a copy of the document under a new name")
            .keys("mod-shift-s")
            .param(Param::new("path", ParamKind::String, "Where to save (asks when left out)").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                with_doc(ws, |doc| {
                    crate::doc::commit_open_edits(doc)?;
                    if let Ok(path) = args.get::<String>("path") {
                        let path = doc.save(Some(std::path::Path::new(&path)))?;
                        return Ok(json!({ "path": path }));
                    }
                    if command::from_automation() {
                        return Err("missing argument `path`: where to save".to_string());
                    }
                    let dir = doc
                        .path
                        .get_untracked()
                        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                        .or_else(files::home_dir)
                        .unwrap_or_else(|| PathBuf::from("."));
                    let name = doc.name.get_untracked();
                    spawn_local(async move {
                        if let Some(path) = crate::doc::ask_save(doc, dir, &name).await {
                            match doc.save(Some(&path)) {
                                Ok(p) => toast::success(format!("Saved {}", p.display())),
                                Err(e) => toast::error(e),
                            };
                        }
                    })
                    .detach();
                    Ok(json!(null))
                })
            }),
    );
    command::register(
        Command::new("file.split", "Split Document…")
            .category("File")
            .description(
                "Split into PDF files named NAME-part-01.pdf, every N pages or before selected pages",
            )
            .param(
                Param::new("dir", ParamKind::String, "Output folder (asks in a dialog when left out)")
                    .optional(),
            )
            .param(Param::new("every", ParamKind::Integer, "Split every N pages").optional())
            .param(
                Param::new("before_selected", ParamKind::Boolean, "Split before the selected pages instead")
                    .optional(),
            )
            .enabled_when(move || doc_allows_extraction(ws))
            .run_with(move |args| {
                let dir = args.opt::<String>("dir")?;
                let every = args.opt::<i64>("every")?;
                let before_selected = args.opt::<bool>("before_selected")?.unwrap_or(false);
                with_doc(ws, |doc| {
                    if let Some(dir) = dir {
                        let by = if before_selected {
                            files::plan_from_selection(doc)?
                        } else {
                            let n = every.unwrap_or(1);
                            if n < 1 {
                                return Err("every must be at least 1".to_string());
                            }
                            pdfcraft_engine::SplitBy::PageCount(n as usize)
                        };
                        files::split_to_dir(ws, doc, by, std::path::Path::new(&dir))
                    } else {
                        if every.is_some_and(|n| n < 1) {
                            return Err("every must be at least 1".to_string());
                        }
                        files::prompt_split(doc, every, before_selected);
                        Ok(json!({ "prompted": true }))
                    }
                })
            }),
    );
    command::register(
        Command::new("file.close", "Close Document")
            .category("File")
            .description("Close the shown document, asking to save unsaved changes first")
            .keys("mod-w")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    safety::request_close(ws, doc.id);
                    let closed = !ws.docs.with_untracked(|d| d.iter().any(|d| d.id == doc.id));
                    Ok(json!({ "closed": closed, "prompted": safety::prompt_open() }))
                })
            }),
    );
    command::register(
        Command::new("file.close-others", "Close Other Documents")
            .category("File")
            .description("Close every document except the active one")
            .enabled_when(move || ws.docs.with(|d| d.len() > 1))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    safety::request_close_others(ws, doc.id);
                    Ok(json!({ "prompted": safety::prompt_open() }))
                })
            }),
    );
    command::register(
        Command::new("file.close-all", "Close All Documents")
            .category("File")
            .description("Close every open document, asking to save unsaved changes first")
            .enabled_when(move || ws.docs.with(|d| !d.is_empty()))
            .run_with(move |_| {
                let count = ws.docs.with_untracked(|d| d.len());
                safety::request_close_all(ws);
                Ok(json!({ "closing": count }))
            }),
    );
    command::register(
        Command::new("file.revert", "Revert")
            .category("File")
            .description("Discard unsaved changes and return the document to its last saved version")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| files::revert_command(ws, args)),
    );
    command::register(
        Command::new("file.reopen-closed", "Reopen Closed Tab")
            .category("File")
            .description("Reopen the last closed file-backed tab")
            .keys("mod-shift-t")
            .enabled_when(files::can_reopen_closed)
            .run_with(move |_| files::reopen_closed(ws)),
    );
    command::register(
        Command::new("file.reveal", "Reveal in File Manager")
            .category("File")
            .description("Open the folder containing the document in the file manager")
            .param(
                Param::new(
                    "path",
                    ParamKind::String,
                    "A file or folder to reveal (defaults to the shown document)",
                )
                .optional(),
            )
            .run_with(move |args| {
                let path = match args.opt::<String>("path")? {
                    Some(path) => PathBuf::from(path),
                    None => {
                        let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                        doc.path
                            .get_untracked()
                            .ok_or_else(|| "The document has no file yet; save it first".to_string())?
                    }
                };
                files::reveal(&path)
            }),
    );
    command::register(
        Command::new("file.quit", "Quit")
            .category("File")
            .description("Quit Quire, asking to save unsaved documents")
            .keys("mod-q")
            .in_every_window()
            .run_with(move |_| safety::request_quit(ws)),
    );

    // ---- Edit --------------------------------------------------------------
    command::register(
        Command::new("edit.undo", "Undo")
            .category("Edit")
            .description("Undo the last edit to the document")
            .keys("mod-z")
            .yield_to_text_input()
            .enabled_when(move || ws.doc().is_some_and(|d| d.undo.get().is_some()))
            .run_with(move |_| with_doc(ws, |d| d.undo().map(|_| json!(null)))),
    );
    command::register(
        Command::new("edit.redo", "Redo")
            .category("Edit")
            .description("Redo the last undone edit")
            .keys("mod-shift-z")
            .also_keys("mod-y")
            .yield_to_text_input()
            .enabled_when(move || ws.doc().is_some_and(|d| d.redo.get().is_some()))
            .run_with(move |_| with_doc(ws, |d| d.redo().map(|_| json!(null)))),
    );

    command::register(
        Command::new("edit.copy", "Copy")
            .category("Edit")
            .description("Copy the selected text to the clipboard")
            .keys("mod-c")
            .yield_to_text_input()
            .enabled_when(move || ws.doc().is_some_and(selection::has_selection))
            .run_with(move |_| with_doc(ws, selection::copy)),
    );
    command::register(
        Command::new("edit.select-all", "Select All")
            .category("Edit")
            .description("Select all text on the current page")
            .keys("mod-a")
            .yield_to_text_input()
            .enabled_when(move || {
                ws.doc().is_some_and(|doc| !doc.organize.get_untracked() && doc.page_count() > 0)
            })
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    let glyphs = selection::select_all_page(doc)?;
                    Ok(json!({ "page": doc.current.get_untracked() + 1, "glyphs": glyphs }))
                })
            }),
    );

    // ---- Pages -------------------------------------------------------------
    command::register(
        Command::new("pages.rotate-left", "Rotate Left")
            .category("Pages")
            .description("Rotate the selected pages counterclockwise")
            .keys("mod-[")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, |doc| organize::rotate(doc, -90))),
    );
    command::register(
        Command::new("pages.rotate-right", "Rotate Right")
            .category("Pages")
            .description("Rotate the selected pages clockwise")
            .keys("mod-]")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, |doc| organize::rotate(doc, 90))),
    );
    command::register(
        Command::new("pages.delete", "Delete Pages")
            .category("Pages")
            .description("Delete the selected pages, keeping at least one page")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::delete)),
    );
    // The key alone never deletes the page being read: it may have been meant
    // for a comment that wasn't selected after all.
    command::register(
        Command::new("pages.delete-selected", "Delete Selected Pages")
            .category("Pages")
            .keys("delete")
            .yield_to_text_input()
            .hide_from_palette()
            .no_automation()
            .enabled_when(move || {
                doc_editable(ws) && ws.doc().is_some_and(|d| d.selected.with(|s| !s.is_empty()))
            })
            .run_with(move |_| with_doc(ws, organize::delete)),
    );
    command::register(
        Command::new("pages.insert-blank", "Insert Blank Page")
            .category("Pages")
            .description("Insert a blank page after the selection, at the selected page's size")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::insert_blank)),
    );
    command::register(
        Command::new("pages.insert-from-file", "Insert Pages from File…")
            .category("Pages")
            .description("Insert the pages of another PDF after the selected pages")
            .param(Param::new("path", ParamKind::String, "A PDF to insert (asks when left out)").optional())
            .enabled_when(move || doc_editable(ws))
            .run_with(move |args| {
                let path = args.opt::<String>("path")?;
                with_doc(ws, |doc| {
                    if let Some(path) = path {
                        return organize::insert_from_file(doc, std::path::Path::new(&path));
                    }
                    if command::from_automation() {
                        return Err("missing argument `path`: the PDF to insert".to_string());
                    }
                    spawn_local(async move {
                        if let Some(paths) =
                            crate::doc::ask_open(doc, OpenDialog::files().prompt("Insert")).await
                            && let Some(path) = paths.into_iter().next()
                            && let Err(e) = organize::insert_read(doc, path).await
                        {
                            toast::error(e);
                        }
                    })
                    .detach();
                    Ok(json!(null))
                })
            }),
    );
    command::register(
        Command::new("pages.move-earlier", "Move Earlier")
            .category("Pages")
            .description("Move the selected pages one position earlier")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::move_earlier)),
    );
    command::register(
        Command::new("pages.move-later", "Move Later")
            .category("Pages")
            .description("Move the selected pages one position later")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::move_later)),
    );
    command::register(
        Command::new("pages.move-to", "Move to Page…")
            .category("Pages")
            .description("Move the selected pages to a page position")
            .param(Param::new("to", ParamKind::Integer, "The page position to move to, from 1").optional())
            .enabled_when(move || doc_editable(ws))
            .run_with(move |args| {
                let to = args.opt::<i64>("to")?;
                with_doc(ws, |doc| {
                    if let Some(to) = to {
                        organize::move_to(doc, to)
                    } else {
                        organize::prompt_move_to(doc);
                        Ok(json!({ "prompted": true }))
                    }
                })
            }),
    );
    command::register(
        Command::new("pages.duplicate", "Duplicate Pages")
            .category("Pages")
            .description("Insert copies of the selected pages after them")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::duplicate)),
    );
    command::register(
        Command::new("page.duplicate_before", "Duplicate & Insert Before")
            .category("Pages")
            .description("Insert copies of the selected pages before them")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::duplicate_before)),
    );
    command::register(
        Command::new("page.copy", "Copy pages")
            .category("Pages")
            .description("Copy the selected pages to the page clipboard")
            .enabled_when(move || doc_allows_extraction(ws))
            .run_with(move |_| with_doc(ws, |doc| organize::copy_pages(doc, false))),
    );
    command::register(
        Command::new("page.cut", "Cut pages")
            .category("Pages")
            .description("Copy the selected pages to the page clipboard and delete them from the document")
            .enabled_when(move || doc_editable(ws) && doc_allows_extraction(ws))
            .run_with(move |_| with_doc(ws, |doc| organize::copy_pages(doc, true))),
    );
    command::register(
        Command::new("page.paste", "Paste pages")
            .category("Pages")
            .description("Paste pages from the page clipboard after the selected pages")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::paste_pages)),
    );
    command::register(
        Command::new("pages.reverse", "Reverse Pages")
            .category("Pages")
            .description("Reverse the selected pages among themselves, or the whole document")
            .enabled_when(move || doc_editable(ws))
            .run_with(move |_| with_doc(ws, organize::reverse)),
    );
    command::register(
        Command::new("pages.select-all", "Select All Pages")
            .category("Pages")
            .description("Select every page (Ctrl/Cmd+A in the organizer)")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, organize::select_all)),
    );
    command::register(
        Command::new("pages.select", "Select Pages")
            .category("Pages")
            .description("Select pages by their 1-based numbers")
            .param(Param::json("pages", "Page numbers, from 1, as a JSON array"))
            .hide_from_palette()
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let numbers: Vec<usize> = args.get("pages")?;
                with_doc(ws, |doc| {
                    let n = doc.page_count();
                    let mut pages = Vec::with_capacity(numbers.len());
                    for number in numbers {
                        if number == 0 || number > n {
                            return Err(format!("The document has pages 1 to {n}"));
                        }
                        pages.push(number - 1);
                    }
                    organize::select_pages(doc, &pages)
                })
            }),
    );

    command::register(
        Command::new("pages.extract", "Extract Pages…")
            .category("Pages")
            .description("Copy the selected pages into a new unsaved document")
            .keys("mod-shift-e")
            .param(
                Param::json(
                    "pages",
                    "Page numbers to extract, from 1, as a JSON array (defaults to the selection)",
                )
                .optional(),
            )
            .enabled_when(move || doc_allows_extraction(ws))
            .run_with(move |args| {
                let numbers: Option<Vec<usize>> = args.opt("pages")?;
                with_doc(ws, |doc| files::extract(ws, doc, numbers))
            }),
    );

    // ---- Recovery ----------------------------------------------------------
    command::register(
        Command::new("recovery.snapshot", "Write Recovery Snapshot")
            .category("File")
            .description("Write full recovery snapshots of the dirty documents now")
            .hide_from_palette()
            .run_with(move |_| recovery::snapshot(ws)),
    );
    command::register(
        Command::new("recovery.list", "List Recovery Snapshots")
            .category("File")
            .description("List the recovery snapshots offered at startup")
            .hide_from_palette()
            .run_with(move |_| Ok(recovery::list())),
    );
    command::register(
        Command::new("recovery.restore", "Restore Recovered Documents")
            .category("File")
            .description("Restore the offered recovery snapshots as unsaved documents")
            .param(Param::string("password", "The password of protected ones").optional())
            .hide_from_palette()
            .run_with(move |args| recovery::restore(ws, args.opt::<String>("password")?.as_deref())),
    );
    command::register(
        Command::new("recovery.discard", "Discard Recovered Documents")
            .category("File")
            .description("Discard the offered recovery snapshots")
            .hide_from_palette()
            .run_with(move |_| recovery::discard()),
    );

    // ---- Find --------------------------------------------------------------
    command::register(
        Command::new("find.show", "Find")
            .category("Find")
            .description("Find text in the document")
            .keys("mod-f")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    find::show(doc);
                    Ok(json!(null))
                })
            }),
    );
    command::register(
        Command::new("find.next", "Find Next")
            .category("Find")
            .description("Go to the next match")
            .keys("mod-g")
            .also_keys("f3")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    find::next(doc);
                    Ok(json!(null))
                })
            }),
    );
    command::register(
        Command::new("find.previous", "Find Previous")
            .category("Find")
            .description("Go to the previous match")
            .keys("mod-shift-g")
            .also_keys("shift-f3")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    find::previous(doc);
                    Ok(json!(null))
                })
            }),
    );
    command::register(
        Command::new("find.close", "Close Find")
            .category("Find")
            .description("Close the find bar")
            .keys("escape")
            .enabled_when(find::is_open)
            .run(find::close),
    );
    command::register(
        Command::new("find.search", "Search Document")
            .category("Find")
            .description("Find all matches of a query in the shown document")
            .param(Param::string("query", "Text to find"))
            .param(Param::boolean("case_sensitive", "Match case").optional())
            .param(Param::boolean("whole_words", "Match whole words only").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let query: String = args.get("query")?;
                let case_sensitive = args.opt::<bool>("case_sensitive")?.unwrap_or(false);
                let whole_words = args.opt::<bool>("whole_words")?.unwrap_or(false);
                with_doc(ws, |doc| {
                    let matches = find::search_sync(doc, &query, case_sensitive, whole_words)?;
                    let items: Vec<_> =
                        matches.iter().map(|m| json!({ "page": m.page + 1, "text": m.text })).collect();
                    Ok(json!({ "matches": items, "count": matches.len() }))
                })
            }),
    );
    command::register(
        Command::new("find.selection", "Find Selection")
            .category("Find")
            .description("Find the selected text in the document")
            .keys("mod-shift-f")
            .enabled_when(move || ws.doc().is_some_and(selection::has_selection))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    let matches = find::search_selection(doc)?;
                    Ok(json!({ "matches": matches }))
                })
            }),
    );

    // ---- View --------------------------------------------------------------
    command::register(
        Command::new("view.continuous", "Continuous View")
            .category("View")
            .description("Show one page across, scrolling continuously")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                view::set_mode(ViewMode::Continuous);
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.single-page", "Single Page View")
            .category("View")
            .description("Show one page at a time; Page Up/Down flips pages")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                view::set_mode(ViewMode::SinglePage);
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.two-up", "Two-Up View")
            .category("View")
            .description(
                "Show facing pages side by side; continuous or one spread at a time, optionally with the cover page alone",
            )
            .param(
                Param::boolean("continuous", "Scroll continuously (false: one spread at a time)")
                    .optional(),
            )
            .param(Param::boolean("cover", "Show the cover page alone on the right").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let continuous = args.opt::<bool>("continuous")?;
                let cover = args.opt::<bool>("cover")?.or(args.opt::<bool>("cover_page")?);
                let state = view::state();
                if let Some(continuous) = continuous {
                    state.two_up_continuous.set(continuous);
                }
                if let Some(cover) = cover {
                    state.two_up_cover.set(cover);
                }
                view::set_mode(ViewMode::TwoUp);
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.two-up-continuous", "Continuous Two-Up")
            .category("View")
            .description("Toggle continuous scrolling in two-up view")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                let state = view::state();
                // From another layout, it's what the name says.
                let on =
                    state.mode.get_untracked() != ViewMode::TwoUp || !state.two_up_continuous.get_untracked();
                state.two_up_continuous.set(on);
                view::set_mode(ViewMode::TwoUp);
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.two-up-cover", "Cover Page Alone")
            .category("View")
            .description("Show the first page alone on the right in two-up view")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                let state = view::state();
                let on = state.mode.get_untracked() != ViewMode::TwoUp || !state.two_up_cover.get_untracked();
                state.two_up_cover.set(on);
                view::set_mode(ViewMode::TwoUp);
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.rotate-cw", "Rotate View Clockwise")
            .category("View")
            .description("Rotate the view clockwise without changing the document")
            .keys("mod-r")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                view::rotate_view(true);
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.rotate-ccw", "Rotate View Counterclockwise")
            .category("View")
            .description("Rotate the view counterclockwise without changing the document")
            .keys("mod-alt-r")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                view::rotate_view(false);
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.page_gaps", "Show gaps between pages")
            .category("View")
            .description("Show or hide the gaps between pages in the continuous and two-up views")
            .param(Param::boolean("show", "Show gaps (omit to toggle)").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let state = view::state();
                let show = match args.opt::<bool>("show")? {
                    Some(show) => {
                        state.page_gaps.set(show);
                        show
                    }
                    None => view::toggle_page_gaps(),
                };
                if let Some(doc) = ws.doc() {
                    viewer::layout_changed(doc);
                }
                let mut value = view::json(ws.doc());
                if let Some(map) = value.as_object_mut() {
                    map.insert("page_gaps".into(), json!(show));
                }
                Ok(value)
            }),
    );
    command::register(
        Command::new("view.fit_width_scrolling", "Fit to width scrolling")
            .category("View")
            .description("Show one page across at the view's width, scrolling continuously")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                view::set_mode(ViewMode::Continuous);
                if let Some(doc) = ws.doc() {
                    doc.fit.set(Fit::Width);
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.fit_one_page", "Fit one full page")
            .category("View")
            .description("Show one page at a time, zoomed so the whole page fits")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                view::set_mode(ViewMode::SinglePage);
                if let Some(doc) = ws.doc() {
                    doc.fit.set(Fit::Page);
                    viewer::layout_changed(doc);
                }
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.fit_visible", "Fit visible content")
            .category("View")
            .description("Zoom so the non-white content on the current page fills the view")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, viewer::fit_visible)),
    );
    command::register(
        Command::new("view.marquee_zoom", "Marquee zoom")
            .category("View")
            .description("Drag a rectangle on the page to zoom into it")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                annot::cancel_draft();
                view::set_tool(Tool::MarqueeZoom);
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.rulers", "Rulers")
            .category("View")
            .description("Show or hide tick rulers along the page view edges")
            .param(Param::boolean("show", "Show rulers (omit to toggle)").optional())
            .run_with(move |args| {
                let state = view::state();
                let show = match args.opt::<bool>("show")? {
                    Some(show) => {
                        state.rulers.set(show);
                        show
                    }
                    None => view::toggle_rulers(),
                };
                let mut value = view::json(ws.doc());
                if let Some(map) = value.as_object_mut() {
                    map.insert("rulers".into(), json!(show));
                }
                Ok(value)
            }),
    );
    command::register(
        Command::new("view.theme.system", "Use system setting")
            .category("View")
            .description("Follow the system's light or dark appearance")
            .run_with(move |_| {
                view::set_theme_mode(view::ThemeMode::System);
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.theme.light", "Light")
            .category("View")
            .description("Use the light interface theme")
            .run_with(move |_| {
                view::set_theme_mode(view::ThemeMode::Light);
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.theme.dark", "Dark")
            .category("View")
            .description("Use the dark interface theme")
            .run_with(move |_| {
                view::set_theme_mode(view::ThemeMode::Dark);
                Ok(view::json(ws.doc()))
            }),
    );
    for &(id, name, color) in look::ACCENTS {
        command::register(
            Command::new(format!("view.accent.{id}"), name)
                .category("View")
                .description("Use this accent colour in Quire's interface")
                .run_with(move |_| {
                    view::set_accent(ripplet::gpui::rgb(color).into());
                    Ok(view::json(ws.doc()))
                }),
        );
    }
    command::register(
        Command::new("view.next_tab", "Next tab")
            .category("View")
            .description("Switch to the next open document tab, wrapping around")
            .enabled_when(move || ws.docs.with(|d| d.len() > 1))
            .run_with(move |_| {
                let docs = ws.docs.get_untracked();
                let active = ws.active.get_untracked();
                let at = docs.iter().position(|d| Some(d.id) == active);
                let next = match (at, docs.len()) {
                    (Some(i), n) => (i + 1) % n,
                    (None, n) if n > 0 => 0,
                    _ => return Err("No document is open".to_string()),
                };
                let target = docs[next];
                ws.active.set(Some(target.id));
                Ok(json!({
                    "index": next,
                    "count": docs.len(),
                    "name": target.name.get_untracked(),
                }))
            }),
    );
    command::register(
        Command::new("view.previous_tab", "Previous tab")
            .category("View")
            .description("Switch to the previous open document tab, wrapping around")
            .enabled_when(move || ws.docs.with(|d| d.len() > 1))
            .run_with(move |_| {
                let docs = ws.docs.get_untracked();
                let active = ws.active.get_untracked();
                let count = docs.len();
                if count == 0 {
                    return Err("No document is open".to_string());
                }
                let next = match docs.iter().position(|d| Some(d.id) == active) {
                    Some(i) => (i + count - 1) % count,
                    None => count - 1,
                };
                let target = docs[next];
                ws.active.set(Some(target.id));
                Ok(json!({
                    "index": next,
                    "count": count,
                    "name": target.name.get_untracked(),
                }))
            }),
    );
    command::register(
        Command::new("view.previous_view", "Previous view")
            .category("View")
            .description("Go back to the previous page and scroll position visited in this document")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, |doc| Ok(viewer::history_step(doc, false)))),
    );
    command::register(
        Command::new("view.next_view", "Next view")
            .category("View")
            .description("Go forward to the next page and scroll position visited in this document")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, |doc| Ok(viewer::history_step(doc, true)))),
    );
    command::register(
        Command::new("view.focus_page_input", "Go to page…")
            .category("View")
            .description("Open the Go to Page prompt and focus its page number or label field")
            .param(Param::json("page", "Page number from 1 or label to go to directly").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                with_doc(ws, |doc| {
                    if let Some(spec) = args.opt::<serde_json::Value>("page")? {
                        let pages = doc.pages.get_untracked();
                        let page = doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?;
                        viewer::show_page(doc, page);
                        return Ok(json!({ "page": page + 1, "label": doc::page_label(&pages, page) }));
                    }
                    if command::from_automation() {
                        return Err("Pass page (a 1-based number or label) from automation".to_string());
                    }
                    view::open_go_dialog(doc);
                    Ok(json!({ "prompted": true }))
                })
            }),
    );
    command::register(
        Command::new("ui.dock.reset", "Reset side panels")
            .category("View")
            .description("Reset the sidebar panel and its width to their defaults")
            .run_with(move |_| {
                side.reset();
                Ok(json!({
                    "panel": sidebar::THUMBNAILS,
                    "width": side.width.get_untracked(),
                    "thumbnail_percent": side.picture_percent(),
                }))
            }),
    );
    command::register(
        Command::new("app.preferences", "Preferences…")
            .category("View")
            .description(
                "Open Quire's preferences: theme, accent colour, page gaps, rulers, form-field highlighting and read mode",
            )
            .run_with(move |_| {
                if command::from_automation() {
                    return Ok(view::json(ws.doc()));
                }
                view::open_preferences();
                let mut value = view::json(ws.doc());
                if let Some(map) = value.as_object_mut() {
                    map.insert("open".into(), json!(true));
                }
                Ok(value)
            }),
    );
    command::register(
        Command::new("view.toggle-theme", "Toggle Light/Dark Theme")
            .category("View")
            .description("Switch between the dark and the light theme")
            .keys("mod-shift-l")
            .run_with(move |_| {
                view::toggle_theme();
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.full-screen", "Full Screen")
            .category("View")
            .description("Toggle the window's full screen")
            .keys("f11")
            .run_with(move |_| {
                view::toggle_full_screen();
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.read-mode", "Read Mode")
            .category("View")
            .description("Hide the title bar, menus, tabs, status bar and sidebar; Esc exits")
            .keys("mod-shift-r")
            .run_with(move |_| {
                view::toggle_read_mode();
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.exit-read-mode", "Exit Read Mode")
            .category("View")
            .description("Leave read mode")
            .keys("escape")
            .hide_from_palette()
            .enabled_when(move || view::is_read_mode() && !find::is_open() && !safety::prompt_open())
            .run_with(move |_| {
                view::exit_read_mode();
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.organize", "Organize Pages")
            .category("View")
            .description("Show or hide the page organizer grid")
            .keys("mod-shift-o")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, |doc| Ok(json!({ "organize": organize::toggle(doc) })))),
    );
    command::register(
        Command::new("view.all-tools", "All Tools")
            .category("View")
            .description("Browse every registered tool and command grouped by category, and run one")
            .keys("mod-shift-a")
            .run_with(move |_| {
                home::open_catalogue();
                Ok(json!({ "open": true }))
            }),
    );
    command::register(
        Command::new("view.select-tool", "Select Tool")
            .category("View")
            .description("Select text by dragging, double- or triple-clicking, and comments by clicking")
            .keys("v")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                annot::cancel_draft();
                view::set_tool(Tool::Select);
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("view.hand-tool", "Hand Tool")
            .category("View")
            .description("Toggle the hand tool that drags the page view to pan")
            .keys("h")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                annot::cancel_draft();
                view::toggle_hand_tool();
                Ok(view::json(ws.doc()))
            }),
    );
    command::register(
        Command::new("tool.comment", "Comment Tool")
            .category("Comment")
            .description("Show or hide the commenting tools above the page view")
            .keys("c")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                let next = if view::tool() == Tool::Comment { Tool::Select } else { Tool::Comment };
                if next != Tool::Comment {
                    annot::cancel_draft();
                }
                view::set_tool(next);
                let mut value = view::json(ws.doc());
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("tool".into(), json!(next.as_str()));
                    obj.insert("comment_tool".into(), json!(annot::active_tool().as_str()));
                    obj.insert("active".into(), json!(next == Tool::Comment));
                }
                Ok(value)
            }),
    );
    command::register(
        Command::new("view.thumbnail-size", "Thumbnail Size")
            .category("View")
            .description("Set the size of the page pictures in the side panel, and its width with them")
            .param(
                Param::json("percent", "Thumbnail size, 50 to 150 percent (omit to read the current size)")
                    .optional(),
            )
            .param(Param::json("size", "Alias for percent").optional())
            .run_with(move |args| {
                let raw = if let Some(v) = args.opt::<serde_json::Value>("percent")? {
                    Some(v)
                } else {
                    args.opt::<serde_json::Value>("size")?
                };
                let current = side.picture_percent();
                let percent = match raw {
                    None => current,
                    Some(value) => {
                        let mut number = match value {
                            serde_json::Value::Number(n) => n.as_f64().unwrap_or(f64::NAN) as f32,
                            serde_json::Value::String(s) => {
                                s.trim().parse::<f32>().map_err(|_| "percent must be a number")?
                            }
                            _ => return Err("percent must be a number".to_string()),
                        };
                        if !number.is_finite() {
                            return Err("percent must be a number".to_string());
                        }
                        if number > 0. && number < 3. {
                            number *= 100.;
                        }
                        if !(50. ..=150.).contains(&number) {
                            return Err("Thumbnail size must be between 50 and 150 percent".to_string());
                        }
                        side.set_picture_percent(number);
                        side.picture_percent()
                    }
                };
                Ok(json!({ "percent": percent, "scale": percent as f64 / 100.0 }))
            }),
    );
    let zoom = move |up: bool| {
        move || {
            if let Some(doc) = ws.doc() {
                viewer::zoom_to(doc, viewer::step_zoom(doc.zoom.get_untracked(), up), None);
            }
        }
    };
    command::register(
        Command::new("view.zoom-in", "Zoom In")
            .category("View")
            .description("Zoom in one step")
            .keys("mod-=")
            .also_keys("mod-add")
            .also_keys("mod-+")
            .enabled_when(move || doc_ok(ws))
            .run(zoom(true)),
    );
    command::register(
        Command::new("view.zoom-out", "Zoom Out")
            .category("View")
            .description("Zoom out one step")
            .keys("mod--")
            .also_keys("mod-subtract")
            .enabled_when(move || doc_ok(ws))
            .run(zoom(false)),
    );
    let fit = move |fit: Fit| {
        move || {
            if let Some(doc) = ws.doc() {
                doc.fit.set(fit);
                viewer::layout_changed(doc);
            }
        }
    };
    command::register(
        Command::new("view.fit-width", "Fit Width")
            .category("View")
            .description("Zoom so pages fill the view's width")
            .keys("mod-2")
            .enabled_when(move || doc_ok(ws))
            .run(fit(Fit::Width)),
    );
    command::register(
        Command::new("view.fit-page", "Fit Page")
            .category("View")
            .description("Zoom so a whole page fits in the view")
            .keys("mod-1")
            .enabled_when(move || doc_ok(ws))
            .run(fit(Fit::Page)),
    );
    command::register(
        Command::new("view.actual-size", "Actual Size")
            .category("View")
            .description("Zoom to 100%, one point per pixel")
            .keys("mod-0")
            .enabled_when(move || doc_ok(ws))
            .run(move || {
                if let Some(doc) = ws.doc() {
                    viewer::zoom_to(doc, 1.0, None);
                }
            }),
    );
    command::register(
        Command::new("view.zoom", "Set Zoom")
            .category("View")
            .description("Zoom to a percentage")
            .param(Param::new("percent", ParamKind::Number, "Zoom, in percent (100 = actual size)"))
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let percent: f64 = args.get("percent")?;
                with_doc(ws, |doc| {
                    viewer::zoom_to(doc, percent as f32 / 100., None);
                    Ok(json!(null))
                })
            }),
    );
    command::register(
        Command::new("view.sidebar", "Toggle Sidebar")
            .category("View")
            .description("Show or hide the sidebar")
            .keys("mod-b")
            .run(move || side.toggle_sidebar()),
    );
    let panel_command = |id: &'static str,
                         label: &'static str,
                         panel: &'static str,
                         description: &'static str| {
        command::register(
            Command::new(id, label).category("View").description(description).run(move || side.toggle(panel)),
        );
    };
    panel_command("view.thumbnails", "Thumbnails", sidebar::THUMBNAILS, "Show or hide page thumbnails");
    panel_command("view.outline", "Outline", sidebar::OUTLINE, "Show or hide the document outline");
    panel_command("view.comments", "Comments", sidebar::COMMENTS, "Show or hide the comments panel");
    panel_command("view.layers", "Layers", sidebar::LAYERS, "Show or hide the layers panel");
    panel_command(
        "view.attachments",
        "Attachments",
        sidebar::ATTACHMENTS,
        "Show or hide the attachments panel",
    );
    panel_command("view.fields", "Form Fields", sidebar::FIELDS, "Show or hide the form fields panel");
    panel_command("view.properties", "Properties", sidebar::PROPERTIES, "Show or hide document properties");
    panel_command("view.signatures", "Signatures", sidebar::SIGNATURES, "Show or hide the signatures panel");
    command::register(
        Command::new("view.highlight-fields", "Highlight Fields")
            .category("View")
            .description("Show or hide a translucent highlight over form fields on the page")
            .keys("mod-shift-h")
            .run_with(move |_| {
                let state = view::state();
                let on = !state.highlight_fields.get_untracked();
                state.highlight_fields.set(on);
                doc::with_session(|s| s.set_field_highlight(on));
                Ok(view::json(ws.doc()))
            }),
    );

    // ---- Go ----------------------------------------------------------------
    let go = move |to: fn(usize, usize) -> usize| {
        move || {
            if let Some(doc) = ws.doc() {
                let target = to(doc.current.get_untracked(), doc.pages.with_untracked(|p| p.len()));
                viewer::show_page(doc, target);
            }
        }
    };
    let step = move |forward: bool| {
        move || {
            if let Some(doc) = ws.doc() {
                let target = viewer::step_page(doc, forward);
                viewer::show_page(doc, target);
            }
        }
    };
    for (id, title, about, key, forward) in [
        (
            "go.screen-down",
            "Scroll Down a Screen",
            "Scroll down a screen, or to the next page at the end of one",
            "pagedown",
            true,
        ),
        (
            "go.screen-up",
            "Scroll Up a Screen",
            "Scroll up a screen, or to the previous page at the start of one",
            "pageup",
            false,
        ),
    ] {
        command::register(
            Command::new(id, title)
                .category("Go")
                .description(about)
                .keys(key)
                .yield_to_text_input()
                .enabled_when(move || doc_ok(ws))
                .run(move || {
                    if let Some(doc) = ws.doc() {
                        viewer::screen_step(doc, forward);
                    }
                }),
        );
    }
    command::register(
        Command::new("go.next-page", "Next Page")
            .category("Go")
            .description("Go to the next page or spread")
            .keys("mod-pagedown")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(step(true)),
    );
    command::register(
        Command::new("go.previous-page", "Previous Page")
            .category("Go")
            .description("Go to the previous page or spread")
            .keys("mod-pageup")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(step(false)),
    );
    command::register(
        Command::new("go.first-page", "First Page")
            .category("Go")
            .description("Go to the first page")
            .keys("home")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(go(|_, _| 0)),
    );
    command::register(
        Command::new("go.last-page", "Last Page")
            .category("Go")
            .description("Go to the last page")
            .keys("end")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(go(|_, n| n.saturating_sub(1))),
    );
    command::register(
        Command::new("go.page", "Go to Page")
            .category("Go")
            .description("Show a page by number from 1 or by its page label")
            .param(Param::new("page", ParamKind::Json, "The page number from 1, or a page label").optional())
            .param(Param::new("label", ParamKind::String, "A page label (alternative to page)").optional())
            .hide_from_palette()
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let spec = if let Some(value) = args.opt::<serde_json::Value>("page")? {
                    value
                } else if let Some(label) = args.opt::<String>("label")? {
                    json!(label)
                } else {
                    return Err("missing argument `page`".to_string());
                };
                with_doc(ws, |doc| {
                    let pages = doc.pages.get_untracked();
                    let page = doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?;
                    viewer::show_page(doc, page);
                    Ok(json!({ "page": page + 1, "label": doc::page_label(&pages, page) }))
                })
            }),
    );
    command::register(
        Command::new("text.get", "Get Text")
            .category("Text")
            .description("Extract text from a page, a rectangle on the page, or every page of the document")
            .param(
                Param::json("page", "The page number from 1 or label (defaults to the shown page)")
                    .optional(),
            )
            .param(
                Param::json("rect", "Rectangle [x0, y0, x1, y1] in page points to extract within").optional(),
            )
            .param(Param::boolean("all", "Extract every page, joined page by page").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let all = args.opt::<bool>("all")?.unwrap_or(false);
                let spec = if let Some(value) = args.opt::<serde_json::Value>("page")? {
                    Some(value)
                } else {
                    args.opt::<String>("label")?.map(|label| json!(label))
                };
                let rect = parse_rect(args.opt::<serde_json::Value>("rect")?)?;
                with_doc(ws, |doc| {
                    crate::export::ensure_copying(doc)?;
                    let pages = doc.pages.get_untracked();
                    let total = pages.len();
                    if total == 0 {
                        return Err("The document has no pages".to_string());
                    }
                    if all {
                        let numbers: Vec<usize> = (0..total).collect();
                        let mut joined = Vec::new();
                        let mut list = Vec::with_capacity(numbers.len());
                        text::visit_pages(doc, &numbers, |page, page_text| {
                            let extracted = extract_text(page_text, rect);
                            list.push(json!({
                                "page": page + 1,
                                "label": doc::page_label(&pages, page),
                                "text": extracted,
                            }));
                            if !extracted.is_empty() {
                                joined.push(extracted);
                            }
                        })?;
                        return Ok(json!({
                            "text": joined.join("\n"),
                            "pages": list,
                            "count": total,
                        }));
                    }
                    let page = match spec {
                        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
                        None => doc.current.get_untracked().min(total - 1),
                    };
                    let texts = text::ensure_pages_sync(doc, &[page])?;
                    let page_text = &texts[0];
                    let extracted = extract_text(page_text, rect);
                    let mut value = json!({
                        "page": page + 1,
                        "label": doc::page_label(&pages, page),
                        "text": extracted,
                    });
                    if let Some(rect) = rect {
                        value["rect"] = json!(rect);
                    }
                    if page_text.truncated {
                        value["truncated"] = json!(true);
                    }
                    Ok(value)
                })
            }),
    );
    command::register(
        Command::new("document.properties", "Document Properties…")
            .category("Document")
            .description("Show document properties, and edit the description fields")
            .keys("mod-d")
            .param(Param::string("tab", "Tab to show: description, fonts, advanced or security").optional())
            .param(Param::string("title", "Set the document title").optional())
            .param(Param::string("author", "Set the document author").optional())
            .param(Param::string("subject", "Set the document subject").optional())
            .param(Param::string("keywords", "Set the document keywords").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let tab = match args.opt::<String>("tab")? {
                    Some(name) => properties::Tab::parse(&name)
                        .ok_or_else(|| format!("unknown properties tab `{name}`"))?,
                    None => properties::Tab::Description,
                };
                let mut updates = Vec::new();
                for (key, arg) in [
                    ("Title", "title"),
                    ("Author", "author"),
                    ("Subject", "subject"),
                    ("Keywords", "keywords"),
                ] {
                    if let Some(value) = args.opt::<String>(arg)? {
                        updates.push((key, value));
                    }
                }
                with_doc(ws, |doc| {
                    if updates.is_empty() {
                        properties::open(doc, tab);
                        let mut snapshot = properties::snapshot_json(doc);
                        if let Some(map) = snapshot.as_object_mut() {
                            map.insert("open".into(), json!(true));
                            map.insert("tab".into(), json!(tab.as_str()));
                        }
                        Ok(snapshot)
                    } else {
                        properties::apply_description(doc, &updates)?;
                        let mut snapshot = properties::snapshot_json(doc);
                        if let Some(map) = snapshot.as_object_mut() {
                            map.insert("applied".into(), json!(true));
                        }
                        Ok(snapshot)
                    }
                })
            }),
    );
    command::register(
        Command::new("protect.unlock", "Enter Permissions Password…")
            .category("Protect")
            .description("Enter the owner (permissions) password to lift this document's restrictions")
            .param(Param::string("password", "The owner (permissions) password").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.security.get().can_unlock))
            .run_with(move |args| with_doc(ws, |doc| protect_unlock(doc, args))),
    );
    command::register(
        Command::new("protect.password", "Protect with Password…")
            .category("Protect")
            .description(
                "Open the Protect Using Password dialog, or apply open/permissions passwords and permissions from arguments; applied when saved",
            )
            .param(Param::string("open_password", "Password needed to open the document").optional())
            .param(Param::string("user_password", "Alias for open_password").optional())
            .param(
                Param::string(
                    "permissions_password",
                    "Owner password needed to change security and lift restrictions",
                )
                .optional(),
            )
            .param(Param::string("owner_password", "Alias for permissions_password").optional())
            .param(Param::string("printing", "Printing: none, low or high").optional())
            .param(
                Param::string(
                    "changes",
                    "Changes: none, pages, fill-sign, comment-fill-sign or any-except-extract",
                )
                .optional(),
            )
            .param(Param::boolean("copy", "Allow copying text and images").optional())
            .param(Param::boolean("accessibility", "Allow accessibility text access").optional())
            .param(Param::string("algorithm", "Encryption: aes-256, aes-128, rc4-128 or rc4-40").optional())
            .param(Param::string("compatibility", "Alias for algorithm").optional())
            .param(Param::boolean("encrypt_metadata", "Encrypt metadata (default true)").optional())
            .enabled_when(move || {
                ws.doc().is_some_and(|d| {
                    let security = d.security.get();
                    security.allows_security_change || security.can_unlock
                })
            })
            .run_with(move |args| with_doc(ws, |doc| protect_password(doc, args))),
    );
    command::register(
        Command::new("protect.remove", "Remove Security")
            .category("Protect")
            .description("Remove password protection from the document; applied when saved")
            .enabled_when(move || {
                ws.doc().is_some_and(|d| {
                    let security = d.security.get();
                    security.encrypted && (security.allows_security_change || security.can_unlock)
                })
            })
            .run_with(move |_| with_doc(ws, protect_remove)),
    );
    command::register(
        Command::new("protect.properties", "Security Properties…")
            .category("Protect")
            .description(
                "Show the document's Security properties: encryption, permissions and security actions",
            )
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    properties::open(doc, properties::Tab::Security);
                    let mut snapshot = properties::snapshot_json(doc);
                    if let Some(obj) = snapshot.as_object_mut() {
                        obj.insert("open".into(), json!(true));
                        obj.insert("tab".into(), json!("security"));
                    }
                    Ok(snapshot)
                })
            }),
    );
    command::register(
        Command::new("document.unlock", "Unlock with Owner Password…")
            .category("Document")
            .description("Enter the owner (permissions) password to lift this document's restrictions")
            .hide_from_palette()
            .param(Param::string("password", "The owner (permissions) password").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.security.get().can_unlock))
            .run_with(move |args| with_doc(ws, |doc| protect_unlock(doc, args))),
    );
    command::register(
        Command::new("document.protect", "Protect with Password")
            .category("Document")
            .description("Protect the document with an open password and permissions; applied when saved")
            .hide_from_palette()
            .param(Param::string("open_password", "Password needed to open the document").optional())
            .param(
                Param::string(
                    "permissions_password",
                    "Owner password needed to change security and lift restrictions",
                )
                .optional(),
            )
            .param(Param::string("owner_password", "Alias for permissions_password").optional())
            .param(Param::string("printing", "Printing: none, low or high").optional())
            .param(
                Param::string(
                    "changes",
                    "Changes: none, pages, fill-sign, comment-fill-sign or any-except-extract",
                )
                .optional(),
            )
            .param(Param::boolean("copy", "Allow copying text and images").optional())
            .param(Param::boolean("accessibility", "Allow accessibility text access").optional())
            .param(Param::string("algorithm", "Encryption: aes-256, aes-128, rc4-128 or rc4-40").optional())
            .param(Param::string("compatibility", "Alias for algorithm").optional())
            .param(Param::boolean("encrypt_metadata", "Encrypt metadata (default true)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.security.get().allows_security_change))
            .run_with(move |args| with_doc(ws, |doc| security::protect_command(doc, args))),
    );
    command::register(
        Command::new("document.remove-protection", "Remove Security")
            .category("Document")
            .description("Remove password protection from the document; applied when saved")
            .hide_from_palette()
            .enabled_when(move || {
                ws.doc().is_some_and(|d| {
                    let security = d.security.get();
                    security.encrypted && security.allows_security_change
                })
            })
            .run_with(move |_| with_doc(ws, security::remove_protection_command)),
    );
    command::register(
        Command::new("document.info", "Document Info")
            .category("Document")
            .description("The shown document's name, page count, size, properties, fonts and security")
            .hide_from_palette()
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    let description = doc.description.get_untracked();
                    let fonts = doc.fonts.get_untracked();
                    let advanced = doc.advanced.get_untracked();
                    let security = doc.security.get_untracked();
                    let read_only = doc.read_only.get_untracked();
                    Ok(json!({
                        "name": doc.name.get_untracked(),
                        "path": doc.path.get_untracked(),
                        "pages": doc.pages.get_untracked().iter().map(|p| json!({"label": p.label, "width": p.width, "height": p.height})).collect::<Vec<_>>(),
                        "current_page": doc.current.get_untracked() + 1,
                        "selected": doc.selected.get_untracked().iter().map(|p| p + 1).collect::<Vec<_>>(),
                        "organize": doc.organize.get_untracked(),
                        "zoom_percent": (doc.zoom.get_untracked() * 100.).round(),
                        "mode": view::layout_untracked().mode.as_str(),
                        "layout": view::layout_untracked().mode.as_str(),
                        "two_up": view::layout_untracked().mode == ViewMode::TwoUp,
                        "two_up_continuous": view::layout_untracked().two_up_continuous,
                        "two_up_cover": view::layout_untracked().cover,
                        "rotation": view::layout_untracked().rotation,
                        "theme": if view::state().light.get_untracked() { "light" } else { "dark" },
                        "light": view::state().light.get_untracked(),
                        "tool": view::tool().as_str(),
                        "has_selection": doc.selection.get_untracked().is_some(),
                        "selected_text": if doc.selection.get_untracked().is_some()
                            && crate::export::ensure_copying(doc).is_ok()
                        {
                            selection::selected_text(doc)
                        } else {
                            None
                        },
                        "read_mode": view::state().read_mode.get_untracked(),
                        "full_screen": view::state().full_screen.get_untracked(),
                        "dirty": doc.dirty.get_untracked(),
                        "can_undo": doc.undo.get_untracked(),
                        "can_redo": doc.redo.get_untracked(),
                        "read_only": read_only.is_some(),
                        "read_only_reason": read_only,
                        "restricted": security.restricted,
                        "encrypted": security.encrypted,
                        "title": description.title,
                        "author": description.author,
                        "subject": description.subject,
                        "keywords": description.keywords,
                        "creator": description.creator,
                        "producer": description.producer,
                        "pdf_version": advanced.pdf_version,
                        "page_size": advanced.page_size,
                        "page_count": advanced.page_count,
                        "file_size": advanced.file_size,
                        "tagged": advanced.tagged,
                        "linearized": advanced.linearized,
                        "form_fields": advanced.form_fields,
                        "layers": advanced.layers,
                        "attachments": advanced.attachments,
                        "has_javascript": advanced.javascript,
                        "description": description.json(),
                        "fonts": fonts.iter().map(properties::FontEntry::json).collect::<Vec<_>>(),
                        "font_count": fonts.len(),
                        "advanced": advanced.json(),
                        "security": security.json(),
                        "properties": doc.info.get_untracked().iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
                    }))
                })
            }),
    );

    // ---- Forms -------------------------------------------------------------
    forms::register_commands(ws);
    forms_author::register_commands(ws, side);

    // ---- Comments and annotations -----------------------------------------
    annot::register_commands(ws);
    crate::quickbar::register_commands(ws);

    // ---- Fill & Sign and digital signatures --------------------------------
    fillsign::register_commands(ws);
    crate::sign::register_commands(ws, side);
    crate::trust::register_commands(ws);

    // ---- Redaction, sanitize, print and optimize --------------------------
    redact::register_commands(ws);
    sanitize::register_commands(ws);
    crate::print::register_commands(ws);
    optimize::register_commands(ws);

    // ---- Edit text & images ------------------------------------------------
    crate::edit_text::register_commands(ws);

    // ---- Create and export -------------------------------------------------
    crate::create::register_commands(ws);
    crate::export::register_commands(ws);

    // ---- Page decoration, content tools, snapshot/column select, search ----
    crate::marks::register_commands(ws);
    crate::content::register_commands(ws);
    crate::links::register_commands(ws);
    crate::snapshot::register_commands(ws);
    crate::search::register_commands(ws);
    layers::register_commands(ws);
    attachments::register_commands(ws);
    measure::register_commands(ws);
    compare::register_commands(ws);
    crate::carry_dialog::register_commands(ws);
    crate::board::register_commands(ws);
    ocr::register_commands(ws);
    crate::ocr_files::register_commands();
    crate::font_files::register_commands();
    crate::aloud::register_commands(ws);
    crate::a11y::register_commands(ws, side);
    crate::prepress::register_commands(ws);
    crate::standards::register_commands(ws);
    crate::actions::register_commands(ws);
    crate::scripts::register_commands(ws);
    crate::help::register_commands();
    crate::update::updater().register_commands();
    crate::wordcount::register_commands(ws);
    crate::pageops::register_commands(ws);
    crate::bookmarks::register_commands(ws, side);
    // Last, so that its keys come first while a list is open.
    forms::list_shortcuts(ws);
}

/// The `protect.password` command: applies protection from arguments, or
/// prompts for the owner password / opens the Protect Using Password dialog.
fn protect_password(doc: Doc, args: &Args) -> CommandResult {
    let has_args = args.opt::<String>("open_password")?.is_some()
        || args.opt::<String>("user_password")?.is_some()
        || args.opt::<String>("permissions_password")?.is_some()
        || args.opt::<String>("owner_password")?.is_some()
        || args.opt::<String>("printing")?.is_some()
        || args.opt::<String>("changes")?.is_some()
        || args.opt::<bool>("copy")?.is_some()
        || args.opt::<bool>("accessibility")?.is_some()
        || args.opt::<String>("algorithm")?.is_some()
        || args.opt::<String>("compatibility")?.is_some()
        || args.opt::<bool>("encrypt_metadata")?.is_some();
    if has_args {
        return security::protect_command(doc, args);
    }
    if command::from_automation() {
        return Err(
            "pass open_password and/or permissions_password to protect from automation; the dialog only opens interactively"
                .to_string(),
        );
    }
    let security_info = doc.security.get_untracked();
    if security_info.can_unlock {
        security::prompt_unlock_then(doc, Some(security::UnlockThen::Protect));
        return Ok(json!({ "prompted": true, "unlock_required": true }));
    }
    if !security_info.allows_security_change {
        return Err("This document's security settings don't allow changes".to_string());
    }
    security::open_protect(doc);
    let mut snapshot = security::snapshot_json(doc);
    if let Some(obj) = snapshot.as_object_mut() {
        obj.insert("open".into(), json!(true));
        obj.insert("prompted".into(), json!(true));
    }
    Ok(snapshot)
}

/// The `protect.remove` command: asks for the owner password first when the
/// document is restricted, then removes protection.
fn protect_remove(doc: Doc) -> CommandResult {
    let security_info = doc.security.get_untracked();
    if !security_info.encrypted {
        return Err("The document isn't protected".to_string());
    }
    if security_info.can_unlock {
        if command::from_automation() {
            return Err(
                "The document is restricted: unlock it first with protect.unlock and its permissions password"
                    .to_string(),
            );
        }
        security::prompt_unlock_then(doc, Some(security::UnlockThen::Remove));
        return Ok(json!({ "prompted": true, "unlock_required": true }));
    }
    let mut snapshot = security::remove_protection_command(doc)?;
    if let Some(obj) = snapshot.as_object_mut() {
        obj.insert("removed".into(), json!(true));
    }
    toast::success("Security will be removed when you save");
    Ok(snapshot)
}

/// The `protect.unlock` command: with a password unlocks directly, without
/// one shows the owner-password prompt.
fn protect_unlock(doc: Doc, args: &Args) -> CommandResult {
    if let Some(password) = args.opt::<String>("password")? {
        return security::unlock_command(doc, &password);
    }
    if !doc.security.get_untracked().can_unlock {
        return Err("The document is not restricted".to_string());
    }
    if command::from_automation() {
        return Err("pass password to unlock from automation".to_string());
    }
    security::prompt_unlock(doc);
    Ok(json!({ "prompted": true }))
}

/// Parses an optional rectangle argument `[x0, y0, x1, y1]`.
fn parse_rect(value: Option<serde_json::Value>) -> Result<Option<[f32; 4]>, String> {
    let Some(value) = value else { return Ok(None) };
    let items = value.as_array().ok_or_else(|| "rect must be an array [x0, y0, x1, y1]".to_string())?;
    if items.len() != 4 {
        return Err("rect must be an array [x0, y0, x1, y1]".to_string());
    }
    let mut rect = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        rect[i] = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())? as f32;
    }
    Ok(Some(rect))
}

/// Extracts a page's text, optionally only the glyphs inside `rect` (as
/// column select reads them, one row per visual line).
fn extract_text(text: &pdfcraft_render::PageText, rect: Option<[f32; 4]>) -> String {
    match rect {
        Some(rect) => {
            let glyphs = text.glyphs_in(rect);
            if glyphs.is_empty() { String::new() } else { text.column_text(&glyphs) }
        }
        None => text.plain_text(),
    }
}
