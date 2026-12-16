//! Every action is a command: menus, shortcuts, the command palette and
//! automation (`quire --mcp`) all run these.

use std::path::PathBuf;

use ripplet::command::{self, Command, CommandResult, Param, ParamKind};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::prelude::*;
use serde_json::json;

use crate::doc::{Doc, Fit, Workspace};
use crate::find;
use crate::organize;
use crate::sidebar::{self, Sidebar};
use crate::view::{self, ViewMode};
use crate::viewer;
use crate::{files, recovery, safety};

/// Opens files, reporting failures as toasts.
pub fn open_paths(ws: Workspace, paths: impl IntoIterator<Item = PathBuf>) {
    for path in paths {
        if let Err(e) = ws.open_path(&path) {
            toast::error(e);
        }
    }
}

fn doc_ok(ws: Workspace) -> bool {
    ws.doc().is_some()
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
            .run_with(move |args| {
                if let Ok(path) = args.get::<String>("path") {
                    let doc = ws.open_path(std::path::Path::new(&path))?;
                    return Ok(json!({ "pages": doc.pages.get_untracked().len() }));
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
            .enabled_when(move || ws.doc().is_some_and(|d| d.dirty.get()))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    if doc.path.get_untracked().is_none() {
                        command::trigger("file.save-as", Args::new());
                        return Ok(json!(null));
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
                    if let Ok(path) = args.get::<String>("path") {
                        let path = doc.save(Some(std::path::Path::new(&path)))?;
                        return Ok(json!({ "path": path }));
                    }
                    let dir = doc
                        .path
                        .get_untracked()
                        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                        .or_else(dirs_home)
                        .unwrap_or_else(|| PathBuf::from("."));
                    let name = doc.name.get_untracked();
                    spawn_local(async move {
                        if let Some(path) = dialogs::save(dir, Some(&name)).await {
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
            .enabled_when(move || doc_ok(ws))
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
                        files::split_to_dir(doc, by, std::path::Path::new(&dir))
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
            .keys("mod-w")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| {
                with_doc(ws, |doc| {
                    let dirty = doc.dirty.get_untracked();
                    safety::request_close(ws, doc.id);
                    Ok(json!({ "closed": !dirty, "prompted": dirty }))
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
                    let dirty =
                        ws.docs.get_untracked().iter().any(|d| d.id != doc.id && d.dirty.get_untracked());
                    safety::request_close_others(ws, doc.id);
                    Ok(json!({ "prompted": dirty }))
                })
            }),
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
            .run_with(move |_| safety::request_quit(ws)),
    );

    // ---- Edit --------------------------------------------------------------
    command::register(
        Command::new("edit.undo", "Undo")
            .category("Edit")
            .keys("mod-z")
            .yield_to_text_input()
            .enabled_when(move || ws.doc().is_some_and(|d| d.undo.get().is_some()))
            .run_with(move |_| with_doc(ws, |d| d.undo().map(|_| json!(null)))),
    );
    command::register(
        Command::new("edit.redo", "Redo")
            .category("Edit")
            .keys("mod-shift-z")
            .yield_to_text_input()
            .enabled_when(move || ws.doc().is_some_and(|d| d.redo.get().is_some()))
            .run_with(move |_| with_doc(ws, |d| d.redo().map(|_| json!(null)))),
    );

    // ---- Pages -------------------------------------------------------------
    command::register(
        Command::new("pages.rotate-left", "Rotate Left")
            .category("Pages")
            .description("Rotate the selected pages counterclockwise")
            .keys("mod-[")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, |doc| organize::rotate(doc, -90))),
    );
    command::register(
        Command::new("pages.rotate-right", "Rotate Right")
            .category("Pages")
            .description("Rotate the selected pages clockwise")
            .keys("mod-]")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, |doc| organize::rotate(doc, 90))),
    );
    command::register(
        Command::new("pages.delete", "Delete Pages")
            .category("Pages")
            .description("Delete the selected pages, keeping at least one page")
            .keys("delete")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, organize::delete)),
    );
    command::register(
        Command::new("pages.insert-blank", "Insert Blank Page")
            .category("Pages")
            .description("Insert a blank page after the selection, at the selected page's size")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, organize::insert_blank)),
    );
    command::register(
        Command::new("pages.insert-from-file", "Insert Pages from File…")
            .category("Pages")
            .description("Insert the pages of another PDF after the selected pages")
            .param(Param::new("path", ParamKind::String, "A PDF to insert (asks when left out)").optional())
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let path = args.opt::<String>("path")?;
                with_doc(ws, |doc| {
                    if let Some(path) = path {
                        return organize::insert_from_file(doc, std::path::Path::new(&path));
                    }
                    spawn_local(async move {
                        if let Some(paths) = dialogs::open(OpenDialog::files().prompt("Insert")).await
                            && let Some(path) = paths.first()
                            && let Err(e) = organize::insert_from_file(doc, path)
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
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, organize::move_earlier)),
    );
    command::register(
        Command::new("pages.move-later", "Move Later")
            .category("Pages")
            .description("Move the selected pages one position later")
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, organize::move_later)),
    );
    command::register(
        Command::new("pages.move-to", "Move to Page…")
            .category("Pages")
            .description("Move the selected pages to a page position")
            .param(Param::new("to", ParamKind::Integer, "The page position to move to, from 1").optional())
            .enabled_when(move || doc_ok(ws))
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
            .enabled_when(move || doc_ok(ws))
            .run_with(move |_| with_doc(ws, organize::duplicate)),
    );
    command::register(
        Command::new("pages.reverse", "Reverse Pages")
            .category("Pages")
            .description("Reverse the selected pages among themselves, or the whole document")
            .enabled_when(move || doc_ok(ws))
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
            .enabled_when(move || doc_ok(ws))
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
            .hide_from_palette()
            .run_with(move |_| recovery::restore(ws)),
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
    shortcut_when("f3", move || doc_ok(ws), move |_, _| command::trigger("find.next", Args::new()));
    shortcut_when("shift-f3", move || doc_ok(ws), move |_, _| command::trigger("find.previous", Args::new()));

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
                let on = !state.two_up_continuous.get_untracked();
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
                let on = !state.two_up_cover.get_untracked();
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
        Command::new("view.toggle-theme", "Toggle Light/Dark Theme")
            .category("View")
            .description("Switch between Quire's dark studio theme and its light theme")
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
            .keys("mod-=")
            .enabled_when(move || doc_ok(ws))
            .run(zoom(true)),
    );
    command::register(
        Command::new("view.zoom-out", "Zoom Out")
            .category("View")
            .keys("mod--")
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
    panel_command("view.properties", "Properties", sidebar::PROPERTIES, "Show or hide document properties");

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
    command::register(
        Command::new("go.next-page", "Next Page")
            .category("Go")
            .keys("pagedown")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(step(true)),
    );
    command::register(
        Command::new("go.previous-page", "Previous Page")
            .category("Go")
            .keys("pageup")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(step(false)),
    );
    command::register(
        Command::new("go.first-page", "First Page")
            .category("Go")
            .keys("home")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(go(|_, _| 0)),
    );
    command::register(
        Command::new("go.last-page", "Last Page")
            .category("Go")
            .keys("end")
            .yield_to_text_input()
            .enabled_when(move || doc_ok(ws))
            .run(go(|_, n| n.saturating_sub(1))),
    );
    command::register(
        Command::new("go.page", "Go to Page")
            .category("Go")
            .description("Show a page, numbered from 1")
            .param(Param::new("page", ParamKind::Number, "The page number, from 1"))
            .enabled_when(move || doc_ok(ws))
            .run_with(move |args| {
                let page: f64 = args.get("page")?;
                with_doc(ws, |doc| {
                    let n = doc.pages.get_untracked().len();
                    let page = page as usize;
                    if page == 0 || page > n {
                        return Err(format!("The document has pages 1 to {n}"));
                    }
                    viewer::show_page(doc, page - 1);
                    Ok(json!(null))
                })
            }),
    );
    command::register(
        Command::new("document.info", "Document Info")
            .category("Document")
            .description("The shown document's name, page count, size and properties")
            .hide_from_palette()
            .run_with(move |_| {
                with_doc(ws, |doc| {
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
                        "read_mode": view::state().read_mode.get_untracked(),
                        "full_screen": view::state().full_screen.get_untracked(),
                        "dirty": doc.dirty.get_untracked(),
                        "can_undo": doc.undo.get_untracked(),
                        "can_redo": doc.redo.get_untracked(),
                        "properties": doc.info.get_untracked().iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
                    }))
                })
            }),
    );
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}
