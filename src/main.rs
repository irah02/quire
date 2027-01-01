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
mod aloud;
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
mod covers;
mod create;
mod doc;
mod edit_text;
mod export;
mod files;
mod fillsign;
mod find;
mod font_files;
mod forms;
mod forms_author;
mod help;
mod home;
mod jobs;
mod layers;
mod links;
mod look;
mod marks;
mod measure;
mod memory;
mod menubar;
mod ocr;
mod ocr_files;
mod optimize;
mod organize;
mod overwrite;
mod pageops;
mod pages;
mod panes;
mod prepress;
mod print;
mod properties;
mod quickbar;
mod reader;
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
mod shared;
mod sidebar;
mod sign;
mod snapshot;
mod standards;
mod text;
mod toolstrip;
mod trust;
mod update;
mod view;
mod viewer;
mod wordcount;
mod work;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use doc::Workspace;
use ripplet::gpui::{
    ExternalPaths, FontWeight, MouseButton, NavigationDirection, Role, linear_color_stop, linear_gradient,
};
use ripplet::prelude::*;
use ripplet::ui::icon_button;

use crate::view::use_theme;

/// Task managers show this name. In an AppImage it would be "AppRun", the file
/// every AppImage starts.
#[cfg(target_os = "linux")]
fn name_the_process() {
    // Only a name: Quire runs just as well without it.
    let _ = std::fs::write("/proc/self/comm", "quire");
}

fn main() {
    bench::launched();
    // Before any thread is started, as they take over the name.
    #[cfg(target_os = "linux")]
    name_the_process();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let two_paged = args.iter().any(|arg| arg == "--two-paged");
    let files: Arc<Vec<PathBuf>> =
        Arc::new(pdf_args(args.into_iter()).into_iter().map(PathBuf::from).collect());
    let early = files.clone();
    App::new("Quire")
        .app_id("dev.ripplet.Quire")
        .size(1320., 900.)
        .theme(look::theme(false, look::default_accent()))
        .font(include_bytes!("../assets/fonts/InstrumentSans-Regular.ttf"))
        .font(include_bytes!("../assets/fonts/InstrumentSans-Medium.ttf"))
        .font(include_bytes!("../assets/fonts/InstrumentSans-SemiBold.ttf"))
        .font(include_bytes!("../assets/fonts/InstrumentSans-Bold.ttf"))
        .font_family("Instrument Sans")
        .automation(true)
        .on_start(move |_, _| {
            bench::stage("GPUI is up, fonts added");
            security::read_ahead(&early);
        })
        .on_open_files(|files| {
            for file in files {
                command::trigger("file.open", Args::new().with("path", file));
            }
        })
        .remember_window()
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
fn pdf_args(args: impl Iterator<Item = OsString>) -> Vec<OsString> {
    let mut files = Vec::new();
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        if arg == "--run" {
            args.next();
            if args.peek().is_some_and(|a| a.to_string_lossy().trim_start().starts_with('{')) {
                args.next();
            }
        } else if !arg.to_string_lossy().starts_with("--") {
            files.push(arg);
        }
    }
    files
}

fn app(ws: Workspace, two_paged: bool, files: Arc<Vec<PathBuf>>) -> Component {
    component_with(move |window, cx| {
        bench::stage("window open");
        if let Some(dir) = data_dir()
            && let Err(error) = files::create_private_dir(&dir)
        {
            eprintln!("{error}");
        }
        work::init();
        view::init(ws, window, cx);
        if two_paged {
            view::apply_two_paged();
        }
        viewer::init(cx);
        let side = sidebar::Sidebar::new();
        pages::init();
        find::init();
        organize::init();
        organize::watch_active(ws);
        pageops::init();
        pageops::watch_active(ws);
        files::init(ws);
        jobs::init();
        marks::init(ws);
        marks::watch_active(ws);
        measure::init_with_workspace(ws);
        compare::init(ws);
        carry_dialog::init();
        carry_dialog::watch_active(ws);
        ocr::init(ws);
        font_files::init(ws);
        ocr::watch_active(ws);
        content::init();
        reading::init(ws);
        aloud::init(ws);
        links::init();
        content::watch_active(ws);
        links::watch_active(ws);
        snapshot::init();
        snapshot::watch_active(ws);
        search::init(ws);
        create::init(ws);
        export::init();
        export::watch_active(ws);
        optimize::init();
        optimize::watch_active(ws);
        recovery::init();
        if !cfg!(test) {
            std::thread::spawn(|| files::take_back_old(&std::env::temp_dir()));
        }
        safety::init(ws);
        overwrite::init();
        trust::init(ws);
        properties::init();
        properties::watch_active(ws);
        annot::init();
        quickbar::init();
        toolstrip::init();
        bookmarks::init();
        bookmarks::watch_active(ws);
        annot::watch_active(ws);
        fillsign::init();
        fillsign::watch_active(ws);
        sign::init();
        sign::watch_active(ws);
        edit_text::init();
        edit_text::watch_active(ws);
        redact::init();
        redact::watch_active(ws);
        sanitize::init();
        sanitize::watch_active(ws);
        print::init();
        print::watch_active(ws);
        forms::init();
        forms_author::init();
        forms_author::watch_active(ws);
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
        update::init(ws, cx);
        find::bind_keys(cx);
        commands::register(ws, side);
        board::init(cx);
        reader::init(ws);
        panes::init(ws, side);
        bench::stage("parts set up");
        // `--two-paged` wins over the layouts these files had.
        reading::keep_layout(two_paged);
        for file in files.iter() {
            security::open_path_now(ws, file);
        }
        reading::keep_layout(false);
        bench::stage("files opening");
        menubar::install(cx, ws);
        recovery::start_autosave(ws);
        safety::watch(window, cx);
        // Last here, so that it comes before the other clean-ups.
        on_exit(move || {
            board::keep_note();
            // Saved state may already have been written: write it again.
            reading::note_all(ws);
        });
        cx.on_app_quit(|_| {
            files::take_back_all();
            async {}
        })
        .detach();
        move |_, _| {
            bench::root_render();
            bench::stage("window drawn");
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
                .relative()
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
                // A little of the accent colour falls on the top of the window.
                let glow = |strength: f32| {
                    t.accent.opacity(if t.background.l < 0.5 { strength } else { strength * 0.5 })
                };
                root = root
                    .child(div().absolute().top_0().left_0().right_0().h(px(420.)).bg(linear_gradient(
                        180.,
                        linear_color_stop(glow(0.17), 0.),
                        linear_color_stop(glow(0.), 1.),
                    )))
                    .child(cached_bar(BAR_HEIGHT, move || title_bar(ws)))
                    .child(security::notice_bar(ws));
            }
            root = root.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .on_drop(move |paths: &ExternalPaths, _, _| home::open_dropped(paths.paths()))
                    .child(center),
            );
            root.child(organize::dialog())
                .child(pageops::dialogs())
                .child(view::dialogs())
                .child(files::dialog(ws))
                .child(recovery::dialog())
                .child(safety::unsaved().dialog())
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
                .child(jobs::dialogs())
                .child(measure::dialog())
                .child(compare::dialogs())
                .child(carry_dialog::dialog())
                .child(board::overlay())
                .child(ocr::dialogs())
                .child(font_files::dialog())
                .child(a11y::dialogs())
                .child(prepress::dialogs())
                .child(standards::dialog())
                .child(actions::dialogs())
                .child(scripts::dialogs())
                .child(help::dialogs())
                .child(update::updater().dialogs())
                .child(overwrite::dialog())
                .child(links::dialog())
                .child(trust::dialogs())
                .child(command_palette())
                .child(pages::finish())
        }
    })
}

// ===========================================================================
// Chrome
// ===========================================================================

/// The top bar's height.
pub const BAR_HEIGHT: f32 = 52.;
/// Windows narrower than this fold the menus into one button.
pub const NARROW: f32 = 1040.;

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

/// The one bar at the top: the menus, the open documents and command search.
/// In a narrow window the menus fold into one button and the search box into
/// its icon.
fn title_bar(ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let narrow = window_size().0 < NARROW;
    let search_tip = format!("Search commands ({})", command::format_keys("mod-shift-p"));
    let search = div()
        .id("search")
        .debug_selector(|| "search".into())
        .role(Role::Button)
        .aria_label("Search commands")
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .h(px(34.))
        .map(|d| if narrow { d.w(px(34.)).justify_center() } else { d.w(px(230.)).px(px(13.)) })
        .rounded_full()
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .text_color(t.muted)
        .text_size(t.scaled(14.))
        .cursor_pointer()
        .hover(move |s| s.border_color(t.accent.opacity(0.7)).text_color(t.text))
        .tooltip(tooltip(search_tip))
        .on_click(|_, _, _| command::trigger("palette.open", Args::new()))
        .child(icon(Icon::Search).size(px(15.)))
        .when(!narrow, |d| {
            d.child(div().flex_1().child("Find a command"))
                .child(div().text_size(t.scaled(12.)).child(command::format_keys("mod-shift-p")))
        });
    div()
        .h(px(BAR_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .px(px(12.))
        .gap_2()
        .child(ripplet::gpui::img(home::logo()).size(px(24.)).flex_none())
        .child(menubar::bar(ws))
        .child(document_tabs(ws))
        .child(update::updater().badge())
        .child(board_button(narrow))
        .child(search)
}

/// Shows or hides the research board, from every screen.
fn board_button(narrow: bool) -> impl IntoElement {
    let t = use_theme();
    let open = board::is_open();
    div()
        .id("board-toggle")
        .debug_selector(|| "board-toggle".into())
        .role(Role::Button)
        .aria_label("Research board")
        .aria_selected(open)
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(7.))
        .h(px(34.))
        .map(|d| if narrow { d.w(px(34.)) } else { d.px(px(13.)) })
        .rounded_full()
        .border_1()
        .text_size(t.scaled(14.))
        .cursor_pointer()
        .map(|d| {
            if open {
                d.bg(t.accent.opacity(0.18)).border_color(t.accent.opacity(0.5)).text_color(t.text)
            } else {
                d.bg(t.surface).border_color(t.border).text_color(t.muted)
            }
        })
        .hover(move |s| s.border_color(t.accent.opacity(0.7)).text_color(t.text))
        .tooltip(tooltip(format!("Research board ({})", command::format_keys("mod-shift-b"))))
        .on_click(|_, _, _| command::trigger("view.board", Args::new()))
        .child(icon(Icon::Grid2x2).size(px(15.)))
        .when(!narrow, |d| d.child("Board"))
}

/// Document tabs, each with a close button and a context menu (Close,
/// Close others, Reopen closed tab, Reveal in File Manager). Dirty
/// documents show a dot after their name.
fn document_tabs(ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let docs = ws.docs.get();
    let active = ws.active.get();
    let ids: Vec<pdfcraft_engine::DocId> = docs.iter().map(|d| d.id).collect();
    div().flex_1().min_w_0().h_full().flex().items_center().justify_center().when(!docs.is_empty(), |d| {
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
                .items_center()
                .gap_1()
                .min_w_0()
                .overflow_x_scroll()
                .children(
                    docs.iter().enumerate().map(|(i, doc)| document_tab(ws, *doc, i, active == Some(doc.id))),
                )
                .child(
                    div().flex_none().child(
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
        .aria_label(if dirty { format!("{name}, unsaved") } else { name.clone() })
        .aria_selected(on)
        .flex()
        .items_center()
        .gap_2()
        .flex_none()
        .h(px(34.))
        .pl(px(14.))
        .pr(px(8.))
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .text_size(t.scaled(14.))
        .when(on, |d| {
            d.text_color(t.text).font_weight(FontWeight::MEDIUM).bg(t.surface).border_color(t.border)
        })
        .when(!on, |d| {
            d.text_color(t.muted)
                .border_color(ripplet::gpui::transparent_black())
                .hover(move |s| s.text_color(t.text).bg(t.border.opacity(0.4)))
        })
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
                .rounded_full()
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
