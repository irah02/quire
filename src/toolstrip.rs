//! What floats over the page: a dock at the bottom centre that switches what
//! the pointer does (select, pan, comment, fill & sign, edit text, redact),
//! with undo and redo; the page number at its left; the zoom at its right.
//! They slide out of the way while the page scrolls or is typed on, unless the
//! pointer is on them. They are never see-through: a faint bar over text makes
//! both hard to read.

use std::cell::Cell;
use std::time::Duration;

use ripplet::gpui::Stateful;
use ripplet::prelude::*;
use ripplet::ui::{Theme, icon_button};

use crate::doc::{Doc, Fit};
use crate::view::{self, Tool, use_theme};
use crate::viewer;

/// Room kept free below the last page, so the dock never covers its end.
pub const DOCK_ROOM: f32 = 60.;

/// The room to keep free below the last page in a view of this size.
pub fn dock_room(width: f32, height: f32) -> f32 {
    if two_rows(width, height) { DOCK_ROOM + 54. } else { DOCK_ROOM }
}

/// Whether the pills stand below the dock, for want of width.
fn two_rows(width: f32, height: f32) -> bool {
    width > 0. && width < ONE_ROW && !slim(width, height)
}

/// Whether the view is so low that two rows would hide much of the page (the
/// board is below it, say): one row then, without undo, redo and the pills'
/// buttons.
fn slim(width: f32, height: f32) -> bool {
    (SLIM..ONE_ROW).contains(&width) && height < LOW
}

/// The tools in the dock: element id, icon, name, tooltip, tool, command.
const TOOLS: &[(&str, Icon, &str, &str, Tool, &str)] = &[
    ("strip-select", Icon::MousePointer2, "Select", "Select (V)", Tool::Select, "view.select-tool"),
    ("strip-hand", Icon::Hand, "Hand", "Hand (H)", Tool::Hand, "view.hand-tool"),
    ("strip-comment", Icon::Highlighter, "Comment", "Comment", Tool::Comment, "tool.comment"),
    ("strip-sign", Icon::Signature, "Sign", "Fill & Sign", Tool::FillSign, "sign.fill.text"),
    ("strip-edit-text", Icon::Type, "Edit", "Edit Text & Images (E)", Tool::EditText, "edit.edit_text"),
    ("strip-redact", Icon::Eraser, "Redact", "Redact", Tool::Redact, "tool.redact"),
];

/// Wide enough a page view for every tool's name, and for the chosen one's.
const ALL_NAMES: f32 = 1000.;
const ONE_NAME: f32 = 760.;
/// Narrower than this, the pills leave out their buttons.
const PILL_BUTTONS: f32 = 680.;
/// Narrower than this, the pills stand below the dock.
const ONE_ROW: f32 = 560.;
/// The least width for one row of only the tools and the numbers, and the
/// height below which it is used.
const SLIM: f32 = 440.;
const LOW: f32 = 520.;

const TICK: Duration = Duration::from_millis(16);
/// Ticks without scrolling before the controls come back.
const REST: u32 = 36;
/// The part of the way they move per tick.
const STEP: f32 = 0.09;
/// How far down is out of sight, for one row and for two.
const AWAY: f32 = 88.;
const AWAY_TWO_ROWS: f32 = 140.;

#[derive(Clone, Copy)]
struct State {
    /// 1 when the controls are in place, 0 when they are out of sight.
    shown: Signal<f32>,
    hovered: Signal<bool>,
    /// The page view's width and height.
    room: Signal<f32>,
    height: Signal<f32>,
}

impl State {
    fn two_rows(&self) -> bool {
        two_rows(self.room.get(), self.height.get())
    }

    fn slim(&self) -> bool {
        slim(self.room.get(), self.height.get())
    }
}

thread_local! {
    static STATE: Cell<Option<State>> = const { Cell::new(None) };
    /// Ticks left to stay away; the slide runs while this is above zero or
    /// the controls aren't fully back.
    static LEFT: Cell<u32> = const { Cell::new(0) };
    static SLIDING: Cell<bool> = const { Cell::new(false) };
}

/// Creates the dock's state. Call once in the app's setup.
pub fn init() {
    STATE.set(Some(State {
        shown: signal(1.),
        hovered: signal(false),
        room: signal(0.),
        height: signal(0.),
    }));
    LEFT.set(0);
    SLIDING.set(false);
}

#[cfg(test)]
pub fn shown() -> f32 {
    STATE.get().unwrap().shown.get_untracked()
}

/// The page view has this size now.
pub fn set_room(width: f32, height: f32) {
    if let Some(s) = STATE.get() {
        s.room.set(width);
        s.height.set(height);
    }
}

/// The page is being scrolled or typed on: get out of the way for a moment.
pub fn hush() {
    let Some(s) = STATE.get() else { return };
    // Someone who asked for less motion gets tools that stay where they are.
    if ripplet::reduced_motion() {
        return;
    }
    LEFT.set(REST);
    if SLIDING.replace(true) {
        return;
    }
    spawn_local(async move {
        loop {
            let left = LEFT.get();
            let target = if left > 0 && !s.hovered.get_untracked() { 0. } else { 1. };
            let now = s.shown.get_untracked();
            let next = if now > target { (now - STEP).max(target) } else { (now + STEP).min(target) };
            s.shown.set(next);
            LEFT.set(left.saturating_sub(1));
            if left == 0 && next >= 1. {
                SLIDING.set(false);
                return;
            }
            sleep(TICK).await;
        }
    })
    .detach();
}

/// The dock and the two pills, placed over the page view (which must be
/// `relative`). Only they take the pointer; the page around them stays usable.
pub fn overlay(doc: Doc) -> impl IntoElement {
    let key = doc.id.0 as usize;
    if STATE.get().is_some_and(|s| s.two_rows()) {
        return div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(12.))
            .px(px(8.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .child(dock())
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(page_pill(doc).key(("page-pill", key)))
                    .child(zoom_pill(doc).key(("zoom-pill", key))),
            );
    }
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(16.))
        .px(px(14.))
        .flex()
        .items_center()
        .gap_2()
        .child(div().flex_1().min_w_0().flex().child(page_pill(doc).key(("page-pill", key))))
        .child(dock())
        .child(div().flex_1().min_w_0().flex().justify_end().child(zoom_pill(doc).key(("zoom-pill", key))))
}

/// A floating rounded bar.
fn bar(t: &Theme, id: &'static str, state: State) -> Stateful<Div> {
    let away = 1. - state.shown.get();
    let distance = if state.two_rows() { AWAY_TWO_ROWS } else { AWAY };
    div()
        // Slow near its place, fast near the edge.
        .relative()
        .top(px(distance * away * away))
        .id(id)
        .debug_selector(move || id.into())
        .occlude()
        .flex_none()
        .flex()
        .items_center()
        .gap_0p5()
        .h(px(48.))
        .px(px(6.))
        .rounded(px(18.))
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .shadow_lg()
        .text_size(t.scaled(14.))
        .on_hover(move |on, _, _| {
            state.hovered.set(*on);
            if *on {
                hush();
            }
        })
}

fn divider(t: &Theme) -> Div {
    div().w(px(1.)).h(px(20.)).mx_1().flex_none().bg(t.border)
}

#[track_caller]
fn dock() -> Component {
    component(|| {
        let state = STATE.get().expect("toolstrip::init was not called");
        move |_, _| {
            let t = use_theme();
            let active = view::state().tool.get();
            let room = state.room.get();
            let mut dock = bar(&t, "tool-strip", state);
            for &(id, ic, name, tip, tool, cmd) in TOOLS {
                let on = active == tool;
                let named = room >= ALL_NAMES || (on && room >= ONE_NAME);
                let button = div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .role(ripplet::gpui::Role::Button)
                    .aria_label(tip)
                    .aria_selected(on)
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                    .when(!named, |d| d.tooltip(tooltip(tip)))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(7.))
                    .h(px(36.))
                    .map(|d| if named { d.px(px(11.)) } else { d.w(px(36.)) })
                    .rounded(px(12.))
                    .cursor_pointer()
                    .on_click(move |_, _, _| command::trigger(cmd, Args::new()))
                    .child(icon(ic).size(px(17.)))
                    .when(named, |d| d.child(name));
                dock = dock.child(if on {
                    t.accent_fill(button).font_weight(ripplet::gpui::FontWeight::MEDIUM)
                } else {
                    button.text_color(t.text).hover(move |s| s.bg(t.border.opacity(0.6)))
                });
            }
            if state.slim() {
                return dock;
            }
            // Undo and redo, apart from the tools.
            dock = dock.child(divider(&t));
            for (id, ic, tip, cmd) in [
                ("strip-undo", Icon::Undo2, "Undo", "edit.undo"),
                ("strip-redo", Icon::Redo2, "Redo", "edit.redo"),
            ] {
                let keys = command::format_keys(if id == "strip-undo" { "mod-z" } else { "mod-shift-z" });
                let enabled = command::is_enabled(cmd);
                dock = dock.child(div().when(!enabled, |d| d.opacity(0.4)).child(
                    icon_button(id, ic, format!("{tip} ({keys})"), false).on_click(move |_, _, _| {
                        if command::is_enabled(cmd) {
                            command::trigger(cmd, Args::new());
                        }
                    }),
                ));
            }
            dock
        }
    })
}

/// Whether there is room for the two fits beside the zoom as well.
fn fit_buttons(state: State) -> bool {
    // Half of what the dock leaves, for a dock with all, one or no names.
    let room = state.room.get();
    let dock = if room >= ALL_NAMES {
        560.
    } else if room >= ONE_NAME {
        356.
    } else {
        296.
    };
    state.two_rows() || (pill_buttons(state) && (room - 44. - dock) / 2. >= 196.)
}

/// Whether there is room for a pill's buttons beside its number.
fn pill_buttons(state: State) -> bool {
    !state.slim() && !(ONE_ROW..PILL_BUTTONS).contains(&state.room.get())
}

/// Where you are: previous page, "2 of 6" (click to go to a page), next page.
#[track_caller]
fn page_pill(doc: Doc) -> Component {
    component(move || {
        let state = STATE.get().expect("toolstrip::init was not called");
        move |_, _| {
            let t = use_theme();
            let buttons = pill_buttons(state);
            let pages = doc.pages.get();
            let current = doc.current.get();
            let page = pages.get(current);
            let number = (current + 1).to_string();
            let label = page.map(|p| p.label.clone()).filter(|l| !l.is_empty() && *l != number);
            // A page's own label ("iv") comes first, then its place.
            let (shown, place) = match label {
                Some(label) => (label, format!("({number} of {})", pages.len())),
                None => (number, format!("of {}", pages.len())),
            };
            let size = page.map(|p| format!("{:.0} × {:.0} pt", p.width, p.height)).unwrap_or_default();
            bar(&t, "page-pill", state)
                .children(
                    buttons
                        .then(|| tool("status-prev", Icon::ChevronUp, "Previous page", "go.previous-page")),
                )
                .child(
                    div()
                        .id("status-page")
                        .debug_selector(|| "status-page".into())
                        .role(ripplet::gpui::Role::Button)
                        .aria_label("Go to page")
                        .focusable()
                        .tab_stop(true)
                        .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                        .flex()
                        .gap_1()
                        .px_1()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.border.opacity(0.6)))
                        .tooltip(tooltip(format!("Go to page… · {size}")))
                        .on_click(|_, _, _| command::trigger("view.focus_page_input", Args::new()))
                        .child(shown)
                        .when(!state.slim() || pages.len() < 100, |d| {
                            d.child(div().flex_none().text_color(t.muted).child(place))
                        }),
                )
                .children(
                    buttons.then(|| tool("status-next", Icon::ChevronDown, "Next page", "go.next-page")),
                )
        }
    })
}

/// How big: zoom out, the zoom (click for a slider and the fits), zoom in.
#[track_caller]
fn zoom_pill(doc: Doc) -> Component {
    component(move || {
        let state = STATE.get().expect("toolstrip::init was not called");
        let open = signal(false);
        shortcut_when("escape", move || open.get(), move |_, _| open.set(false));
        move |_, _| {
            let t = use_theme();
            let buttons = pill_buttons(state);
            let zoom = doc.zoom.get();
            let panel = open.get().then(|| zoom_panel(doc, open, &t));
            div()
                .relative()
                .child(
                    bar(&t, "zoom-pill", state)
                        .children(
                            buttons
                                .then(|| tool("status-zoom-out", Icon::Minus, "Zoom out", "view.zoom-out")),
                        )
                        .child(
                            div()
                                .id("status-zoom")
                                .debug_selector(|| "status-zoom".into())
                                .role(ripplet::gpui::Role::Button)
                                .aria_label("Zoom options")
                                .focusable()
                                .tab_stop(true)
                                .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                                .w(px(48.))
                                .text_center()
                                .rounded(px(8.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.border.opacity(0.6)))
                                .when(!open.get(), |d| d.tooltip(tooltip("Zoom options")))
                                .on_click(move |_, _, _| open.update(|o| *o = !*o))
                                .child(format!("{:.0}%", zoom * 100.)),
                        )
                        .children(
                            buttons.then(|| tool("status-zoom-in", Icon::Plus, "Zoom in", "view.zoom-in")),
                        )
                        .when(fit_buttons(state), |d| {
                            let fit = doc.fit.get();
                            d.child(divider(&t))
                                .child(fit_tool(
                                    "status-fit-width",
                                    Icon::ArrowLeftRight,
                                    "Fit width",
                                    fit == Fit::Width,
                                    "view.fit-width",
                                ))
                                .child(fit_tool(
                                    "status-fit-page",
                                    Icon::Maximize,
                                    "Fit page",
                                    fit == Fit::Page,
                                    "view.fit-page",
                                ))
                        }),
                )
                .children(panel)
        }
    })
}

fn zoom_panel(doc: Doc, open: Signal<bool>, t: &Theme) -> impl IntoElement + use<> {
    let t = *t;
    let fit = doc.fit.get();
    let choice = move |id: &'static str, ic: Icon, name: &'static str, on: bool, cmd: &'static str| {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .role(ripplet::gpui::Role::MenuItem)
            .aria_label(name)
            .focusable()
            .tab_stop(true)
            .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
            .flex()
            .items_center()
            .gap_2()
            .h(px(34.))
            .px_2()
            .rounded(px(9.))
            .cursor_pointer()
            .when(on, |d| d.text_color(t.accent))
            .hover(move |s| s.bg(t.border.opacity(0.6)))
            .on_click(move |_, _, _| {
                command::trigger(cmd, Args::new());
                open.set(false);
            })
            .child(icon(ic).size(px(16.)))
            .child(name)
    };
    div()
        .id("zoom-panel")
        .debug_selector(|| "zoom-panel".into())
        .absolute()
        .bottom(px(56.))
        .right_0()
        .w(px(210.))
        .p(px(8.))
        .occlude()
        .rounded(px(16.))
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .shadow_lg()
        .text_size(t.scaled(14.))
        .on_mouse_down_out(move |_, _, _| open.set(false))
        .child(div().px_2().pt_1().pb_2().child(zoom_slider(doc)))
        .child(choice(
            "zoom-fit-width",
            Icon::ArrowLeftRight,
            "Fit width",
            fit == Fit::Width,
            "view.fit-width",
        ))
        .child(choice("zoom-fit-page", Icon::Maximize, "Fit page", fit == Fit::Page, "view.fit-page"))
        .child(choice("status-actual-size", Icon::Search, "Actual size", false, "view.actual-size"))
}

/// The zoom slider. It moves on a log scale (each doubling is the same
/// distance), and is its own component, so dragging re-renders only it and
/// the pages.
#[track_caller]
fn zoom_slider(doc: Doc) -> Component {
    component(move || {
        // `pos` is log2 of the zoom; it follows the document's zoom, and
        // dragging it zooms the document about the view's centre.
        let pos = signal(doc.zoom.get_untracked().max(viewer::MIN_ZOOM).log2());
        watch(move || doc.zoom.get(), move |z, _| pos.set(z.max(viewer::MIN_ZOOM).log2()), false);
        watch(
            move || pos.get(),
            move |&p, _| {
                if (doc.zoom.get_untracked().max(viewer::MIN_ZOOM).log2() - p).abs() > 0.005 {
                    viewer::zoom_to(doc, p.exp2(), None);
                }
            },
            false,
        );
        move |_, _| {
            div().id("status-zoom-slider").debug_selector(|| "status-zoom-slider".into()).w_full().child(
                slider("zoom-slider", pos, viewer::MIN_ZOOM.log2()..=viewer::MAX_ZOOM.log2()).step(0.01),
            )
        }
    })
}

fn fit_tool(id: &'static str, ic: Icon, name: &'static str, on: bool, cmd: &'static str) -> Stateful<Div> {
    let keys = command::format_keys(if cmd == "view.fit-width" { "mod-2" } else { "mod-1" });
    let tip = format!("{name} ({keys})");
    icon_button(id, ic, tip, on).on_click(move |_, _, _| command::trigger(cmd, Args::new()))
}

fn tool(id: &'static str, ic: Icon, tip: &'static str, cmd: &'static str) -> Stateful<Div> {
    icon_button(id, ic, tip, false).on_click(move |_, _, _| command::trigger(cmd, Args::new()))
}
