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

mod a11y;
mod actions;
mod annot;
#[cfg(test)]
mod app_tests;
mod attachments;
mod bench;
mod board;
mod bookmarks;
mod carry;
mod carry_dialog;
mod commands;
mod compare;
mod content;
mod create;
mod doc;
mod edit_text;
mod export;
mod files;
mod fillsign;
mod find;
mod forms;
mod forms_author;
mod help;
mod home;
mod jobs;
mod layers;
mod links;
mod marks;
mod measure;
mod menubar;
mod ocr;
mod optimize;
mod organize;
mod pageops;
mod pages;
mod prepress;
mod print;
mod properties;
mod quickbar;
mod reading;
mod recovery;
mod redact;
mod safety;
mod sanitize;
#[cfg(test)]
mod save_tests;
mod scripts;
mod search;
mod security;
mod selection;
mod sidebar;
mod sign;
mod snapshot;
mod standards;
mod text;
mod toolstrip;
mod update;
mod view;
mod viewer;
mod wordcount;

use std::path::PathBuf;
use std::sync::Arc;

use doc::{Fit, Workspace};
use ripplet::gpui::{ExternalPaths, FontWeight, MouseButton, NavigationDirection, Role};
use ripplet::prelude::*;
use ripplet::ui::{Theme, icon_button};

use crate::view::use_theme;

fn main() {
    bench::launched();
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

/// The per-user folder for recovery files, saved signatures and trusted
/// certificates.
#[cfg(not(test))]
fn data_dir() -> Option<PathBuf> {
    ripplet::data_dir_for("quire")
}

/// Tests never touch the user's own folder: each has the one it chose, or none.
#[cfg(test)]
fn data_dir() -> Option<PathBuf> {
    app_tests::data_dir()
}

/// Asked before printing or starting another program: tests may do neither.
fn outside_the_app() -> Result<(), String> {
    if cfg!(test) { Err("Tests don't leave the app".to_string()) } else { Ok(()) }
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
        let side = sidebar::Sidebar::new();
        pages::init();
        find::init();
        organize::init();
        pageops::init();
        files::init();
        jobs::init();
        marks::init(ws);
        measure::init_with_workspace(ws);
        compare::init(ws);
        carry_dialog::init();
        ocr::init(ws);
        ocr::watch_active(ws);
        content::init();
        reading::init(ws);
        links::init();
        content::watch_active(ws);
        snapshot::init();
        snapshot::watch_active(ws);
        search::init(ws);
        create::init(ws);
        export::init();
        optimize::init();
        recovery::init();
        cx.on_app_quit(move |_| {
            files::take_back_all();
            board::keep_note();
            // Saved state may already have been written: write it again.
            reading::note_all(ws);
            ripplet::persist::flush();
            if let Some(files) = safety::take_restart() {
                update::start_again(&files);
            }
            async {}
        })
        .detach();
        if !cfg!(test) {
            std::thread::spawn(|| files::take_back_old(&std::env::temp_dir()));
        }
        safety::init(cx);
        properties::init();
        properties::watch_active(ws);
        annot::init();
        quickbar::init();
        bookmarks::init();
        annot::watch_active(ws);
        fillsign::init();
        fillsign::watch_active(ws);
        sign::init();
        sign::watch_active(ws);
        edit_text::init();
        edit_text::watch_active(ws);
        redact::init();
        sanitize::init();
        print::init();
        forms::init();
        forms_author::init();
        forms::bind_keys(cx);
        security::init(ws);
        security::watch_active(ws);
        home::init();
        a11y::init(ws, side);
        a11y::watch_active(ws);
        prepress::init(ws);
        prepress::watch_active(ws);
        standards::init(ws);
        standards::watch_active(ws);
        actions::init(ws);
        scripts::init(ws);
        scripts::watch_active(ws);
        help::init();
        update::init();
        find::bind_keys(cx);
        commands::register(ws, side);
        board::init(cx);
        // `--two-paged` wins over the layouts these files had.
        reading::keep_layout(two_paged);
        commands::open_paths(ws, files.iter().cloned());
        reading::keep_layout(false);
        menubar::install(cx, ws);
        recovery::start_autosave(ws);
        window.on_window_should_close(cx, move |_, _| safety::allow_window_close(ws));
        move |_, _| {
            bench::root_render();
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
                None => home::screen(ws).into_any_element(),
            };
            let center = if read_mode { center } else { board::beside(ws, center) };
            let mut root = div()
                .size_full()
                .flex()
                .flex_col()
                .bg(t.background)
                .text_color(t.text)
                .text_size(t.scaled(14.))
                // The mouse's side buttons: back undoes, forward redoes. Like
                // Ctrl+Z, they do nothing when there is nothing to undo.
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), |_, _, _| {
                    side_button("edit.undo")
                })
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), |_, _, _| {
                    side_button("edit.redo")
                })
                .on_drop(move |paths: &ExternalPaths, _, _| home::open_dropped(paths.paths()));
            if !read_mode {
                root = root
                    .child(cached_bar(36., move || title_bar(ws)))
                    .child(document_tabs(ws))
                    .child(security::notice_bar(ws));
            }
            root = root.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .on_drop(move |paths: &ExternalPaths, _, _| home::open_dropped(paths.paths()))
                    .child(center),
            );
            if !read_mode {
                root = root.child(cached_bar(32., move || status_bar(ws)));
            }
            root.child(organize::dialog())
                .child(pageops::dialogs())
                .child(view::dialogs())
                .child(files::dialog(ws))
                .child(recovery::dialog())
                .child(safety::dialog(ws))
                .child(properties::dialog())
                .child(forms_author::dialogs(ws))
                .child(annot::dialog())
                .child(bookmarks::dialogs())
                .child(fillsign::dialog())
                .child(sign::dialogs())
                .child(redact::dialog(ws))
                .child(sanitize::dialog())
                .child(print::dialog(ws))
                .child(security::dialog())
                .child(security::protect_dialog_ui())
                .children(home::dialogs(ws))
                .child(create::dialogs())
                .child(export::dialogs(ws))
                .child(optimize::dialogs(ws))
                .child(marks::dialogs())
                .child(content::dialogs())
                .child(search::dialogs(ws))
                .child(jobs::dialog())
                .child(measure::dialog())
                .child(compare::dialogs())
                .child(carry_dialog::dialog())
                .child(board::overlay())
                .child(ocr::dialogs())
                .child(a11y::dialogs())
                .child(prepress::dialogs())
                .child(standards::dialog())
                .child(actions::dialogs())
                .child(scripts::dialogs())
                .child(help::dialogs())
                .child(update::dialogs(ws))
                .child(command_palette())
                .child(pages::finish())
        }
    })
}

// ===========================================================================
// Chrome
// ===========================================================================

/// Runs a command bound to a mouse side button, if it can run now.
fn side_button(id: &str) {
    if command::is_enabled(id) {
        command::trigger(id, Args::new());
    }
}

/// A full-width bar of a fixed height as its own cached component: it
/// re-renders only when something it reads changes, not on every frame the
/// page view scrolls.
#[track_caller]
fn cached_bar<E: IntoElement>(height: f32, bar: impl Fn() -> E + 'static) -> Component {
    use ripplet::gpui::{StyleRefinement, Styled as _};
    let bar = std::rc::Rc::new(bar);
    component(move || {
        let bar = bar.clone();
        // A cached view's content is laid out on its own: fill the slot, and
        // stretch the bar across it as the window's column would.
        move |_, _| div().size_full().flex().flex_col().child(bar())
    })
    .cached(StyleRefinement::default().w_full().h(px(height)).flex_none())
}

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
                .child(ripplet::gpui::img(home::logo()).size(px(18.)))
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Quire")),
        )
        .child(menubar::bar(ws))
        .child(centered)
        .child(div().flex_1())
        .child(update::badge())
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
                .tooltip(tooltip(format!("Search commands ({})", command::format_keys("mod-shift-p"))))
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
                        icon_button(
                            "docs-open",
                            Icon::Plus,
                            SharedString::from(format!("Open a PDF ({})", command::format_keys("mod-o"))),
                            false,
                        )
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
                .role(Role::Button)
                .aria_label("Close tab")
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                .tooltip(tooltip(format!("Close tab ({})", command::format_keys("mod-w"))))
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

/// The status bar's zoom slider. It moves on a log scale (each doubling
/// is the same distance), and is its own component, so dragging re-renders
/// only it and the pages.
#[track_caller]
fn zoom_slider(ws: Workspace) -> Component {
    component(move || {
        // `pos` is log2 of the zoom; it follows the document's zoom, and
        // dragging it zooms the document about the view's centre.
        let pos = signal(0f32);
        watch(
            move || ws.doc().map(|d| d.zoom.get()),
            move |zoom, _| {
                if let Some(z) = zoom {
                    pos.set(z.max(viewer::MIN_ZOOM).log2());
                }
            },
            true,
        );
        watch(
            move || pos.get(),
            move |&p, _| {
                if let Some(doc) = ws.doc()
                    && (doc.zoom.get_untracked().max(viewer::MIN_ZOOM).log2() - p).abs() > 0.005
                {
                    viewer::zoom_to(doc, p.exp2(), None);
                }
            },
            false,
        );
        move |_, _| {
            div()
                .id("status-zoom-slider")
                .debug_selector(|| "status-zoom-slider".into())
                .w(px(120.))
                .tooltip(tooltip("Zoom"))
                .child(
                    slider("zoom-slider", pos, viewer::MIN_ZOOM.log2()..=viewer::MAX_ZOOM.log2()).step(0.01),
                )
        }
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
    let tool = |id: &'static str, ic: Icon, tip: &'static str, on: bool, cmd: &'static str| {
        icon_button(id, ic, tip, on).on_click(move |_, _, _| command::trigger(cmd, Args::new()))
    };
    let divider = || div().w(px(1.)).h(px(16.)).mx_1().bg(t.border);
    // Left: where you are. Right: how big. The tools float over the page
    // (toolstrip); page layout, view rotation and the theme are in the View
    // menu.
    let left = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_1()
        .child(tool("status-prev", Icon::ChevronUp, "Previous page", false, "go.previous-page"))
        .child(tool("status-next", Icon::ChevronDown, "Next page", false, "go.next-page"))
        .child(
            div()
                .id("status-page")
                .debug_selector(|| "status-page".into())
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .text_color(t.text)
                .hover(move |s| s.bg(t.border.opacity(0.5)))
                .tooltip(tooltip(format!("Go to page… · {size}")))
                .on_click(|_, _, _| command::trigger("go.page", Args::new()))
                .child(page_text),
        )
        .child(divider())
        .child(zoom_slider(ws));
    let right = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .justify_end()
        .gap_1()
        .child(tool(
            "status-fit-width",
            Icon::ArrowLeftRight,
            "Fit width",
            fit == Fit::Width,
            "view.fit-width",
        ))
        .child(tool("status-fit-page", Icon::Maximize, "Fit page", fit == Fit::Page, "view.fit-page"))
        .child(divider())
        .child(tool("status-zoom-out", Icon::ZoomOut, "Zoom out", false, "view.zoom-out"))
        .child(
            div()
                .id("status-zoom")
                .debug_selector(|| "status-zoom".into())
                .w(px(48.))
                .text_center()
                .text_color(t.text)
                .child(format!("{:.0}%", zoom * 100.)),
        )
        .child(tool("status-zoom-in", Icon::ZoomIn, "Zoom in", false, "view.zoom-in"));
    bar.child(left).child(right)
}
