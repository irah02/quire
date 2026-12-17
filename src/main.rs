//! Quire: a PDF workbench built with Ripplet, on the PdfCraft engine.
//!
//! The engine (PdfCraft's, MIT OR Apache-2.0) parses, renders, edits and
//! saves; everything you see is Ripplet:
//! - a custom-painted, continuously scrolling page view that renders only
//!   the pages in view, on the engine's thread pool, at the exact device
//!   resolution, showing the nearest render while a sharper one arrives;
//! - per-document view state and history in signals, so switching tabs,
//!   zooming or editing re-renders only what changed;
//! - every action as a command: menus, shortcuts, the palette, and MCP
//!   tools so an AI agent can read and organise PDFs (`quire --mcp`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![recursion_limit = "256"]

mod annot;
mod commands;
mod doc;
mod files;
mod find;
mod forms;
mod optimize;
mod organize;
mod pages;
mod print;
mod properties;
mod recovery;
mod redact;
mod safety;
mod sanitize;
mod security;
mod selection;
mod sidebar;
mod text;
mod view;
mod viewer;

use std::path::PathBuf;
use std::sync::Arc;

use doc::{Fit, Workspace};
use ripplet::gpui::{FontWeight, MouseButton, Role};
use ripplet::prelude::*;
use ripplet::ui::{Theme, Variant, button, icon_button};

use crate::view::{ViewMode, use_theme};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let two_paged = args.iter().any(|arg| arg == "--two-paged");
    let files: Arc<Vec<PathBuf>> =
        Arc::new(pdf_args(args.into_iter()).into_iter().map(PathBuf::from).collect());
    App::new("Quire")
        .app_id("dev.ripplet.Quire")
        .size(1320., 900.)
        .theme(Theme::studio())
        .automation(true)
        .run(move || {
            let files = files.clone();
            component(move || {
                let ws = Workspace::new();
                let files = files.clone();
                move |_, _| app(ws, two_paged, files.clone())
            })
        });
}

/// The files to open: arguments that aren't automation flags (or a `--run`
/// command and its JSON arguments).
fn pdf_args(args: impl Iterator<Item = String>) -> Vec<String> {
    let mut files = Vec::new();
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        if arg == "--run" {
            args.next();
            if args.peek().is_some_and(|a| a.trim_start().starts_with('{')) {
                args.next();
            }
        } else if !arg.starts_with("--") {
            files.push(arg);
        }
    }
    files
}

fn app(ws: Workspace, two_paged: bool, files: Arc<Vec<PathBuf>>) -> Component {
    component_with(move |window, cx| {
        view::init(window, cx);
        if two_paged {
            view::apply_two_paged();
        }
        viewer::init(cx);
        pages::init();
        text::init();
        find::init();
        organize::init();
        files::init();
        recovery::init();
        safety::init(cx);
        properties::init();
        properties::watch_active(ws);
        annot::init();
        annot::watch_active(ws);
        redact::init();
        sanitize::init();
        print::init();
        forms::init();
        forms::bind_keys(cx);
        security::init(ws);
        find::bind_keys(cx);
        let side = sidebar::Sidebar::new();
        commands::register(ws, side);
        commands::open_paths(ws, files.iter().cloned());
        app_menus(cx, move || menus(ws));
        recovery::start_autosave(ws);
        window.on_window_should_close(cx, move |_, _| safety::allow_window_close(ws));
        move |_, _| {
            let t = use_theme();
            provide_context(t);
            let read_mode = view::state().read_mode.get();
            let center = match ws.doc() {
                Some(doc) => {
                    let page: AnyElement = if doc.organize.get() {
                        organize::view(doc).into_any_element()
                    } else {
                        viewer::page_view(doc).into_any_element()
                    };
                    if read_mode { page } else { sidebar::sidebar(doc, side, page).into_any_element() }
                }
                None => welcome().into_any_element(),
            };
            let mut root = div()
                .size_full()
                .flex()
                .flex_col()
                .bg(t.background)
                .text_color(t.text)
                .text_size(t.scaled(14.));
            if !read_mode {
                root = root.child(title_bar(ws)).child(document_tabs(ws)).child(security::notice_bar(ws));
            }
            root = root.child(div().flex_1().min_h_0().child(center));
            if !read_mode {
                root = root.child(status_bar(ws));
            }
            root.child(organize::dialog())
                .child(files::dialog())
                .child(recovery::dialog())
                .child(safety::dialog(ws))
                .child(properties::dialog())
                .child(annot::dialog())
                .child(redact::dialog())
                .child(sanitize::dialog())
                .child(print::dialog())
                .child(security::dialog())
                .child(command_palette())
                .child(pages::finish())
        }
    })
}

fn menus(ws: Workspace) -> Vec<AppMenu> {
    let items = |ids: &[&str]| -> Vec<MenuItem> {
        ids.iter().map(|id| if *id == "-" { MenuItem::separator() } else { command::menu_item(id) }).collect()
    };
    let undo_label = ws.doc().and_then(|d| d.undo.get());
    let redo_label = ws.doc().and_then(|d| d.redo.get());
    let undo = MenuItem::new(
        undo_label.as_ref().map_or_else(|| "Undo".to_string(), |label| format!("Undo {label}")),
        || command::trigger("edit.undo", Args::new()),
    )
    .hint(command::format_keys("mod-z"))
    .disabled(undo_label.is_none());
    let redo = MenuItem::new(
        redo_label.as_ref().map_or_else(|| "Redo".to_string(), |label| format!("Redo {label}")),
        || command::trigger("edit.redo", Args::new()),
    )
    .hint(command::format_keys("mod-shift-z"))
    .disabled(redo_label.is_none());
    let file = items(&[
        "file.open",
        "-",
        "file.combine",
        "-",
        "file.save",
        "file.save-as",
        "-",
        "file.print",
        "-",
        "document.properties",
        "document.sanitize",
        "document.optimize",
        "-",
        "file.split",
        "-",
        "file.close",
        "file.close-others",
        "file.reopen-closed",
        "file.reveal",
        "-",
        "file.quit",
    ]);
    vec![
        AppMenu::new("File", file),
        AppMenu::new(
            "Edit",
            vec![
                undo,
                redo,
                MenuItem::separator(),
                command::menu_item("edit.copy"),
                command::menu_item("edit.select-all"),
                command::menu_item("find.selection"),
                MenuItem::separator(),
                command::menu_item("find.show"),
                MenuItem::separator(),
                command::menu_item("palette.open"),
            ],
        ),
        AppMenu::new(
            "View",
            items(&[
                "view.continuous",
                "view.single-page",
                "view.two-up",
                "view.two-up-continuous",
                "view.two-up-cover",
                "-",
                "view.select-tool",
                "view.hand-tool",
                "tool.comment",
                "tool.redact",
                "-",
                "view.rotate-cw",
                "view.rotate-ccw",
                "-",
                "view.zoom-in",
                "view.zoom-out",
                "-",
                "view.fit-width",
                "view.fit-page",
                "view.actual-size",
                "-",
                "view.toggle-theme",
                "-",
                "view.full-screen",
                "view.read-mode",
                "-",
                "view.organize",
                "-",
                "view.sidebar",
                "-",
                "view.thumbnails",
                "view.outline",
                "view.comments",
                "view.fields",
                "view.properties",
                "-",
                "view.highlight-fields",
            ]),
        ),
        AppMenu::new("Forms", items(&["view.fields", "view.highlight-fields", "-", "form.reset"])),
        AppMenu::new(
            "Comment",
            items(&[
                "tool.comment",
                "view.comments",
                "-",
                "annot.note",
                "annot.highlight",
                "annot.underline",
                "annot.strikeout",
                "-",
                "annot.rectangle",
                "annot.ellipse",
                "annot.line",
                "annot.arrow",
                "annot.ink",
                "annot.freetext",
                "-",
                "annot.edit",
                "annot.delete",
            ]),
        ),
        AppMenu::new(
            "Redact",
            items(&[
                "tool.redact",
                "-",
                "redact.mark-selection",
                "redact.mark-matches",
                "-",
                "redact.apply",
                "redact.clear",
            ]),
        ),
        AppMenu::new(
            "Pages",
            items(&[
                "view.organize",
                "-",
                "pages.rotate-left",
                "pages.rotate-right",
                "-",
                "pages.move-earlier",
                "pages.move-later",
                "pages.move-to",
                "-",
                "pages.insert-blank",
                "pages.insert-from-file",
                "pages.duplicate",
                "-",
                "pages.delete",
                "pages.reverse",
                "-",
                "pages.select-all",
                "-",
                "pages.extract",
            ]),
        ),
        AppMenu::new(
            "Go",
            items(&["go.previous-page", "go.next-page", "-", "go.first-page", "go.last-page"]),
        ),
    ]
}

// ===========================================================================
// Chrome
// ===========================================================================

fn title_bar(ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let title = ws.doc().map(|d| (d.name.get(), d.dirty.get()));
    let centered =
        div().absolute().inset_0().flex().items_center().justify_center().text_color(t.muted).children(
            title.map(|(name, dirty)| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(name)
                    .when(dirty, |d| d.child(div().size(px(6.)).rounded_full().bg(t.accent)))
            }),
        );
    div()
        .relative()
        .h(px(36.))
        .flex_none()
        .flex()
        .items_center()
        .px_2()
        .gap_2()
        .bg(t.surface)
        .border_b_1()
        .border_color(t.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .pr_2()
                .child(div().text_color(t.accent).child(icon(Icon::Book)))
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Quire")),
        )
        .child(menu_bar())
        .child(centered)
        .child(div().flex_1())
        .child(
            div()
                .id("search")
                .relative()
                .flex()
                .items_center()
                .gap_2()
                .w(px(240.))
                .h(px(26.))
                .px_2()
                .rounded_md()
                .bg(t.background)
                .border_1()
                .border_color(t.border)
                .text_color(t.muted)
                .text_xs()
                .cursor_pointer()
                .hover(|s| s.border_color(t.accent.opacity(0.6)))
                .on_click(|_, _, _| command::trigger("palette.open", Args::new()))
                .child(icon(Icon::Search).size(px(13.)))
                .child(div().flex_1().child("Search commands"))
                .child(command::format_keys("mod-shift-p")),
        )
}

/// Document tabs, each with a close button and a context menu (Close,
/// Close others, Reopen closed tab, Reveal in File Manager). Dirty
/// documents show a dot after their name.
fn document_tabs(ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let docs = ws.docs.get();
    let active = ws.active.get();
    let ids: Vec<pdfcraft_engine::DocId> = docs.iter().map(|d| d.id).collect();
    div().flex_none().bg(t.surface).when(!docs.is_empty(), |d| {
        d.child(
            div()
                .id("docs")
                .debug_selector(|| "docs".into())
                .role(Role::TabList)
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                .on_key_down(move |e: &ripplet::gpui::KeyDownEvent, window, cx| {
                    let at = ids.iter().position(|id| Some(*id) == ws.active.get_untracked());
                    let next = match (e.keystroke.key.as_str(), at) {
                        ("right", Some(i)) => (i + 1) % ids.len(),
                        ("left", Some(i)) => (i + ids.len() - 1) % ids.len(),
                        ("home", _) => 0,
                        ("end", _) => ids.len().saturating_sub(1),
                        _ => return,
                    };
                    if let Some(id) = ids.get(next) {
                        ws.active.set(Some(*id));
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .flex()
                .items_end()
                .flex_none()
                .h(t.scaled(34.))
                .bg(t.background)
                .border_b_1()
                .border_color(t.border)
                .children(
                    docs.iter().enumerate().map(|(i, doc)| document_tab(ws, *doc, i, active == Some(doc.id))),
                )
                .child(div().flex_1())
                .child(
                    div().h_full().flex().items_center().px_2().child(
                        icon_button("docs-open", Icon::Plus, "Open a PDF", false)
                            .on_click(|_, _, _| command::trigger("file.open", Args::new())),
                    ),
                ),
        )
    })
}

fn document_tab(ws: Workspace, doc: doc::Doc, index: usize, on: bool) -> impl IntoElement {
    let t = use_theme();
    let id = doc.id;
    let name = doc.name.get();
    let dirty = doc.dirty.get();
    let path = doc.path.get();
    let selector = format!("docs-tab-{index}");
    let close_selector = format!("docs-close-{index}");
    let label = format!("{name}{}", if dirty { " •" } else { "" });
    let tab = div()
        .id(("doc-tab", id.0 as usize))
        .debug_selector(move || selector.clone())
        .role(Role::Tab)
        .aria_selected(on)
        .flex()
        .items_center()
        .gap_2()
        .h(t.scaled(34.))
        .px_3()
        .cursor_pointer()
        .text_sm()
        .when(on, |d| d.text_color(t.text).font_weight(FontWeight::MEDIUM))
        .when(!on, |d| d.text_color(t.muted).hover(move |s| s.text_color(t.text)))
        .border_r_1()
        .border_color(t.border)
        .when(on, |d| d.bg(t.surface).border_t_2().border_color(t.accent))
        .on_click(move |_, _, _| ws.active.set(Some(id)))
        .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
            cx.stop_propagation();
            safety::request_close(ws, id);
        })
        .child(div().truncate().max_w(px(220.)).child(label))
        .child(
            div()
                .id(("doc-close", id.0 as usize))
                .debug_selector(move || close_selector.clone())
                .flex()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded_sm()
                .text_color(t.muted)
                .hover(move |s| s.bg(t.border).text_color(t.text))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    safety::request_close(ws, id);
                })
                .child(icon(Icon::X).size(px(12.))),
        );
    let has_path = path.is_some();
    let reveal_path = path;
    let others = ws.docs.with_untracked(|d| d.len() > 1);
    context_menu(("doc-tab-menu", id.0 as usize), tab, move || {
        let reveal_path = reveal_path.clone();
        let reveal = MenuItem::new("Reveal in File Manager", move || {
            let args = match &reveal_path {
                Some(path) => Args::new().with("path", path.display().to_string()),
                None => Args::new(),
            };
            command::trigger("file.reveal", args);
        })
        .disabled(!has_path);
        vec![
            MenuItem::new("Close", move || safety::request_close(ws, id)).hint(command::format_keys("mod-w")),
            MenuItem::new("Close others", move || safety::request_close_others(ws, id)).disabled(!others),
            MenuItem::separator(),
            command::menu_item("file.reopen-closed"),
            reveal,
        ]
    })
}

fn status_bar(ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let bar = div()
        .h(px(32.))
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .bg(t.surface)
        .border_t_1()
        .border_color(t.border)
        .text_xs()
        .text_color(t.muted);
    let Some(doc) = ws.doc() else { return bar.child("No document") };
    let pages = doc.pages.get();
    let current = doc.current.get();
    let label = pages.get(current).map(|p| p.label.clone()).unwrap_or_default();
    let number = (current + 1).to_string();
    let page_text = if label.is_empty() || label == number {
        format!("Page {number} of {}", pages.len())
    } else {
        format!("{label} ({number} of {})", pages.len())
    };
    let size = pages.get(current).map(|p| format!("{:.0} × {:.0} pt", p.width, p.height)).unwrap_or_default();
    let fit = doc.fit.get();
    let zoom = doc.zoom.get();
    let state = view::state();
    let mode = state.mode.get();
    let light = state.light.get();
    let active_tool = state.tool.get();
    let tool = |id: &'static str, ic: Icon, tip: &'static str, on: bool, cmd: &'static str| {
        icon_button(id, ic, tip, on).on_click(move |_, _, _| command::trigger(cmd, Args::new()))
    };
    bar.child(tool("status-prev", Icon::ChevronUp, "Previous page", false, "go.previous-page"))
        .child(tool("status-next", Icon::ChevronDown, "Next page", false, "go.next-page"))
        .child(
            div()
                .id("status-page")
                .debug_selector(|| "status-page".into())
                .text_color(t.text)
                .child(page_text),
        )
        .child(div().pl_3().border_l_1().border_color(t.border).child(size))
        .child(div().w(px(1.)).h(px(16.)).bg(t.border))
        .child(tool(
            "status-select-tool",
            Icon::MousePointer2,
            "Select tool (V)",
            active_tool == view::Tool::Select,
            "view.select-tool",
        ))
        .child(tool(
            "status-hand-tool",
            Icon::Hand,
            "Hand tool (H)",
            active_tool == view::Tool::Hand,
            "view.hand-tool",
        ))
        .child(tool(
            "status-redact-tool",
            Icon::Eraser,
            "Redact tool",
            active_tool == view::Tool::Redact,
            "tool.redact",
        ))
        .child(div().w(px(1.)).h(px(16.)).bg(t.border))
        .child(tool(
            "status-continuous",
            Icon::Menu,
            "Continuous view",
            mode == ViewMode::Continuous,
            "view.continuous",
        ))
        .child(tool(
            "status-single-page",
            Icon::Square,
            "Single page view",
            mode == ViewMode::SinglePage,
            "view.single-page",
        ))
        .child(tool("status-two-up", Icon::Images, "Two-up view", mode == ViewMode::TwoUp, "view.two-up"))
        .child(tool(
            "status-rotate-ccw",
            Icon::RotateCcw,
            "Rotate view counterclockwise",
            false,
            "view.rotate-ccw",
        ))
        .child(tool("status-rotate-cw", Icon::RotateCw, "Rotate view clockwise", false, "view.rotate-cw"))
        .child(div().w(px(1.)).h(px(16.)).bg(t.border))
        .child(tool("status-theme", Icon::SunMoon, "Toggle light/dark theme", light, "view.toggle-theme"))
        .child(div().flex_1())
        .child(tool(
            "status-fit-width",
            Icon::ArrowLeftRight,
            "Fit width",
            fit == Fit::Width,
            "view.fit-width",
        ))
        .child(tool("status-fit-page", Icon::Maximize, "Fit page", fit == Fit::Page, "view.fit-page"))
        .child(div().w(px(1.)).h(px(16.)).bg(t.border))
        .child(tool("status-zoom-out", Icon::ZoomOut, "Zoom out", false, "view.zoom-out"))
        .child(
            div()
                .id("status-zoom")
                .debug_selector(|| "status-zoom".into())
                .w(px(52.))
                .text_center()
                .text_color(t.text)
                .child(format!("{:.0}%", zoom * 100.)),
        )
        .child(tool("status-zoom-in", Icon::ZoomIn, "Zoom in", false, "view.zoom-in"))
}

fn welcome() -> impl IntoElement {
    let t = use_theme();
    div().size_full().flex().items_center().justify_center().child(
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_4()
            .p_8()
            .child(div().text_color(t.accent).child(icon(Icon::Book).size(px(44.))))
            .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).child("Quire"))
            .child(div().text_color(t.muted).child("Read, organise and save PDFs."))
            .child(
                button("welcome-open", "Open a PDF…", Variant::Primary)
                    .on_click(|_, _, _| command::trigger("file.open", Args::new())),
            )
            .child(div().text_xs().text_color(t.muted).child(format!(
                "{} to open · {} for every command",
                command::format_keys("mod-o"),
                command::format_keys("mod-shift-p")
            ))),
    )
}
