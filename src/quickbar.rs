//! Quick actions that float by what you selected on the page.
//!
//! - Over selected text: highlight, underline, strike out, squiggle, add a
//!   comment, copy, mark for redaction and search for it.
//! - Over a selected comment or markup: change its colour, edit its note,
//!   reply, and delete it.
//!
//! Each bar hides while the mouse button is down (selecting or dragging) and
//! shows where the selection ends up. The text actions are also commands
//! (`selection.*`), which the page's right-click menu lists.

use std::cell::RefCell;

use pdfcraft_engine::{Edit, Rgb};
use ripplet::command::{Command, CommandResult};
use ripplet::gpui::{AnyElement, Hsla, Stateful, hsla};
use ripplet::prelude::*;
use ripplet::ui::icon_button;
use serde_json::json;

use crate::annot::{self, AnnotTool};
use crate::doc::{Doc, Workspace};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

thread_local! {
    static PRESSED: RefCell<Option<Signal<bool>>> = const { RefCell::new(None) };
}

/// Creates the bar's state. Call once in the app's setup.
pub fn init() {
    PRESSED.with(|p| *p.borrow_mut() = Some(signal(false)));
}

/// Tells the bars the mouse button went down on the pages (hide) or up (show).
pub fn set_pressed(down: bool) {
    if let Some(p) = PRESSED.with(|p| *p.borrow())
        && p.get_untracked() != down
    {
        p.set(down);
    }
}

fn pressed() -> bool {
    PRESSED.with(|p| *p.borrow()).is_some_and(|p| p.get())
}

/// Colours offered for a selected comment: yellow, green, blue, pink, red.
const SWATCHES: [(&str, [f32; 3]); 5] = [
    ("Yellow", [1.0, 0.85, 0.1]),
    ("Green", [0.3, 0.8, 0.3]),
    ("Blue", [0.25, 0.55, 1.0]),
    ("Pink", [1.0, 0.4, 0.7]),
    ("Red", [0.9, 0.2, 0.2]),
];

const BAR_H: f32 = 36.;

/// The floating bar for the current selection, placed over the page view
/// (which must be `relative`). Empty when there is nothing to act on.
pub fn overlay(doc: Doc, layout: &Layout, scroll: (f32, f32)) -> AnyElement {
    let tool = view::state().tool.get();
    if pressed() || doc.read_only.get().is_some() || view::state().read_mode.get() {
        return div().into_any_element();
    }
    if tool == Tool::Select
        && let Some((x, y)) = text_anchor(doc, layout, scroll)
    {
        return place(text_bar(), x, y, layout).into_any_element();
    }
    if matches!(tool, Tool::Select | Tool::Comment)
        && let Some((key, (x, y))) = annot_anchor(doc, layout, scroll)
    {
        return place(annot_bar(doc, key), x, y, layout).into_any_element();
    }
    div().into_any_element()
}

/// Positions `bar` with its left edge at `x` and its bottom at `y` (above the
/// selection), kept inside the view.
fn place(bar: Div, x: f32, y: f32, layout: &Layout) -> Div {
    let (vw, vh) = layout.viewport;
    let top = if y - BAR_H - 8. >= 4. { y - BAR_H - 8. } else { (y + 12.).min(vh - BAR_H - 4.) };
    div().absolute().left(px(x.clamp(12., (vw - 380.).max(60.)))).top(px(top.max(4.))).child(bar)
}

/// Where the text selection starts on screen: its first line's top-left.
fn text_anchor(doc: Doc, layout: &Layout, scroll: (f32, f32)) -> Option<(f32, f32)> {
    let selection = doc.selection.get()?;
    let (start, end) = selection.ordered();
    if start == end {
        return None;
    }
    let pages = doc.pages.get();
    let info = pages.get(start.page)?;
    let text = crate::text::cached_page(doc, start.page)?;
    let range = selection.range_on(start.page, text.glyphs.len())?;
    let lines = text.line_rects(range);
    let first = *lines.first()?;
    // Scrolled away, it takes the bar along.
    let last = match end.page == start.page {
        true => *lines.last()?,
        false => {
            let info = pages.get(end.page)?;
            [0., 0., info.width, info.height]
        }
    };
    if !in_sight(layout, scroll, start.page, first, end.page, last, &pages) {
        return None;
    }
    let r = viewer::rotate_rect(first, info.width, info.height, layout.rotation);
    let page = layout.rects.get(start.page)?;
    let zoom = layout.zoom;
    Some((page[0] + r[0] * zoom - scroll.0, page[1] + r[1] * zoom - scroll.1))
}

/// Whether anything between the top of `first` and the bottom of `last`, in
/// points of their pages, is in the view.
fn in_sight(
    layout: &Layout,
    scroll: (f32, f32),
    first_page: usize,
    first: [f32; 4],
    last_page: usize,
    last: [f32; 4],
    pages: &[crate::doc::PageInfo],
) -> bool {
    let place = |page: usize, rect: [f32; 4]| {
        let (info, on) = (pages.get(page)?, layout.rects.get(page)?);
        let r = viewer::rotate_rect(rect, info.width, info.height, layout.rotation);
        Some((on[1] + r[1] * layout.zoom - scroll.1, on[1] + r[3] * layout.zoom - scroll.1))
    };
    let (Some(a), Some(b)) = (place(first_page, first), place(last_page, last)) else { return false };
    a.1.max(b.1) > 0. && a.0.min(b.0) < layout.viewport.1
}

/// The selected comment and where its top-left is on screen.
fn annot_anchor(doc: Doc, layout: &Layout, scroll: (f32, f32)) -> Option<((usize, usize), (f32, f32))> {
    let key = doc.selected_annot.get()?;
    let annotations = doc.annotations.get();
    let a = annotations.iter().find(|a| a.key() == key)?;
    let pages = doc.pages.get();
    let info = pages.get(key.0)?;
    let rect = annot::annotation_view_rect(a, info);
    if !in_sight(layout, scroll, key.0, rect, key.0, rect, &pages) {
        return None;
    }
    let r = viewer::rotate_rect(rect, info.width, info.height, layout.rotation);
    let page = layout.rects.get(key.0)?;
    let zoom = layout.zoom;
    Some((key, (page[0] + r[0] * zoom - scroll.0, page[1] + r[1] * zoom - scroll.1)))
}

fn shell(id: &'static str) -> Stateful<Div> {
    let t = use_theme();
    div()
        .id(id)
        .debug_selector(move || id.into())
        .occlude()
        .h(px(BAR_H))
        .flex()
        .items_center()
        .gap_0p5()
        .px_1()
        .rounded_lg()
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .shadow_lg()
}

fn divider() -> Div {
    div().w(px(1.)).h(px(18.)).mx_0p5().bg(use_theme().border)
}

fn with_keys(name: &str, keys: &str) -> String {
    format!("{name} ({})", command::format_keys(keys))
}

fn action(id: &'static str, ic: Icon, tip: &str, cmd: &'static str) -> impl IntoElement + use<> {
    icon_button(id, ic, tip.to_string(), false).on_click(move |_, _, _| command::trigger(cmd, Args::new()))
}

fn text_bar() -> Div {
    div().child(
        shell("quick-text-bar")
            .child(action(
                "quick-highlight",
                Icon::Highlighter,
                &with_keys("Highlight", "mod-alt-h"),
                "selection.highlight",
            ))
            .child(action(
                "quick-underline",
                Icon::Underline,
                &with_keys("Underline", "mod-alt-u"),
                "selection.underline",
            ))
            .child(action(
                "quick-strikeout",
                Icon::Strikethrough,
                &with_keys("Strike out", "mod-alt-s"),
                "selection.strikeout",
            ))
            .child(action("quick-squiggly", Icon::LineSquiggle, "Squiggly underline", "selection.squiggly"))
            .child(divider())
            .child(action(
                "quick-comment",
                Icon::MessageSquare,
                &with_keys("Highlight and comment", "mod-alt-m"),
                "selection.comment",
            ))
            .child(action("quick-copy", Icon::Copy, "Copy", "edit.copy"))
            .child(action("quick-board", Icon::StickyNote, "Add to research board", "board.add"))
            .child(action("quick-redact", Icon::EyeOff, "Mark for redaction", "redact.mark-selection"))
            .child(action("quick-search", Icon::Search, "Find in document", "find.selection")),
    )
}

fn annot_bar(doc: Doc, key: (usize, usize)) -> Div {
    let t = use_theme();
    let id = format!("{}:{}", key.0 + 1, key.1);
    let mut bar = shell("quick-annot-bar");
    for (i, (name, c)) in SWATCHES.iter().copied().enumerate() {
        bar = bar.child(
            div()
                .id(("quick-color", i))
                .debug_selector(move || format!("quick-color-{name}"))
                .size(px(18.))
                .mx_0p5()
                .rounded_full()
                .cursor_pointer()
                .bg(rgb_hsla(c))
                .border_1()
                .border_color(t.border)
                .hover(|s| s.border_2())
                .role(ripplet::gpui::Role::Button)
                .aria_label(name)
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                .tooltip(tooltip(name))
                .on_click(move |_, _, _| {
                    let edit = Edit::StyleAnnotation {
                        page: key.0,
                        index: key.1,
                        color: Some(c.map(f64::from) as Rgb),
                        opacity: None,
                        width: None,
                        endings: None,
                    };
                    if let Err(e) = doc.apply(edit) {
                        toast::error(e);
                    }
                }),
        );
    }
    let (edit_id, reply_id, delete_id) = (id.clone(), id.clone(), id);
    bar =
        bar.child(divider())
            .child(icon_button("quick-annot-edit", Icon::Pencil, "Edit comment", false).on_click(
                move |_, _, _| command::trigger("annot.edit", Args::new().with("id", edit_id.clone())),
            ))
            .child(icon_button("quick-annot-reply", Icon::MessageSquare, "Reply", false).on_click(
                move |_, _, _| command::trigger("annot.reply", Args::new().with("id", reply_id.clone())),
            ))
            .child(icon_button("quick-annot-delete", Icon::Trash2, "Delete (Del)", false).on_click(
                move |_, _, _| command::trigger("annot.delete", Args::new().with("id", delete_id.clone())),
            ));
    div().child(bar)
}

fn rgb_hsla(c: [f32; 3]) -> Hsla {
    let rgba = ripplet::gpui::Rgba { r: c[0], g: c[1], b: c[2], a: 1.0 };
    let h: Hsla = rgba.into();
    if h.a == 0. { hsla(0., 0., 0., 1.) } else { h }
}

/// Marks the selected text with `tool`'s markup, keeping the current tool.
fn mark(ws: Workspace, tool: AnnotTool) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let ids = annot::apply_markup(doc, tool)?;
    Ok(json!({ "applied": ids.len(), "ids": ids }))
}

/// Registers the `selection.*` commands.
pub fn register_commands(ws: Workspace) {
    let has_text = move || {
        ws.doc().is_some_and(|d| {
            d.read_only.get().is_none() && d.selection.get().is_some_and(|s| s.anchor != s.head)
        })
    };
    for (id, title, tool, keys) in [
        ("selection.highlight", "Highlight Selection", AnnotTool::Highlight, Some("mod-alt-h")),
        ("selection.underline", "Underline Selection", AnnotTool::Underline, Some("mod-alt-u")),
        ("selection.strikeout", "Strike Out Selection", AnnotTool::StrikeOut, Some("mod-alt-s")),
        ("selection.squiggly", "Squiggly Underline Selection", AnnotTool::Squiggly, None),
    ] {
        let mut command = Command::new(id, title)
            .category("Comment")
            .description("Mark the selected text, without changing the tool")
            .enabled_when(has_text)
            .run_with(move |_| mark(ws, tool));
        if let Some(keys) = keys {
            command = command.keys(keys);
        }
        command::register(command);
    }
    command::register(
        Command::new("selection.comment", "Comment on Selection")
            .category("Comment")
            .description("Highlight the selected text and write a comment on it")
            .keys("mod-alt-m")
            .enabled_when(has_text)
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let ids = annot::apply_markup(doc, AnnotTool::Highlight)?;
                if let Some(id) = ids.last() {
                    command::trigger("annot.edit", Args::new().with("id", id.clone()));
                }
                Ok(json!({ "applied": ids.len(), "ids": ids }))
            }),
    );
}
