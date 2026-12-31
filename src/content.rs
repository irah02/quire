//! Adding page content and links: the Add Text tool and dialog, Add Image,
//! the Link tool and Link Properties dialog, Create Links from URLs, Remove
//! Links and Attach a File.
//!
//! Engine edits go through [`Doc::apply`] so they are undoable. The link drag
//! keeps only a preview in a signal and commits one `Edit::AddLink` when the
//! dialog is accepted. URL scanning runs off the UI thread with progress and
//! cancel.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use pdfcraft_engine::{
    AddedText, DocId, Edit, FontFamily, LinkAction, LinkHighlight, LinkStyle, LinkZoom, TextAlign,
};
use ripplet::command::{self, Command, CommandResult, Param};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::gpui::Role;
use ripplet::gpui::{Bounds, Hsla, Pixels, Window, fill, point, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::annot::{hsla_to_rgb, parse_color, rgb_to_hsla};
use crate::doc::{self, Doc, PageInfo, Workspace, with_document};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// The link zooms offered by Link Properties.
const LINK_ZOOMS: [&str; 12] = [
    "Fit Page",
    "Fit Width",
    "Fit Height",
    "Fit Visible",
    "Actual Size",
    "Inherit Zoom",
    "50%",
    "75%",
    "125%",
    "150%",
    "200%",
    "400%",
];

/// The least side a dragged link rectangle needs, in points.
const MIN_LINK_SIDE: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct LinkDraft {
    doc: DocId,
    page: usize,
    start: [f32; 2],
    end: [f32; 2],
}

/// What a press on the page view is drawing right now.
#[derive(Clone, Copy)]
struct Ui {
    doc: Signal<Option<Doc>>,
    text_open: Signal<bool>,
    text_page: Signal<String>,
    text_body: Signal<String>,
    text_x: Signal<String>,
    text_y: Signal<String>,
    text_width: Signal<String>,
    text_font: Signal<usize>,
    text_size: Signal<String>,
    text_bold: Signal<bool>,
    text_italic: Signal<bool>,
    text_color: Signal<Hsla>,
    text_align: Signal<usize>,
    text_char_spacing: Signal<String>,
    text_error: Signal<String>,
    image_open: Signal<bool>,
    image_path: Signal<String>,
    image_page: Signal<String>,
    image_rect: Signal<String>,
    image_error: Signal<String>,
    link_open: Signal<bool>,
    link_page: Signal<usize>,
    link_rect: Signal<[f64; 4]>,
    link_index: Signal<Option<usize>>,
    /// The link being changed, and what the dialog showed when it opened.
    link_was: Signal<Option<(LinkStyle, LinkFields)>>,
    link_web: Signal<bool>,
    link_url: Signal<String>,
    link_target: Signal<String>,
    link_zoom: Signal<usize>,
    link_visible: Signal<bool>,
    link_width: Signal<usize>,
    link_highlight: Signal<usize>,
    link_color: Signal<Hsla>,
    link_error: Signal<String>,
    link_draft: Signal<Option<LinkDraft>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Creates the content dialogs' signals. Call once in the app's root setup.
pub fn init() {
    let ui = Ui {
        doc: signal(None),
        text_open: signal(false),
        text_page: signal(String::new()),
        text_body: signal(String::new()),
        text_x: signal("72".to_string()),
        text_y: signal("72".to_string()),
        text_width: signal("200".to_string()),
        text_font: signal(0usize),
        text_size: signal("12".to_string()),
        text_bold: signal(false),
        text_italic: signal(false),
        text_color: signal(rgb_to_hsla([0.0; 3])),
        text_align: signal(0usize),
        text_char_spacing: signal("0".to_string()),
        text_error: signal(String::new()),
        image_open: signal(false),
        image_path: signal(String::new()),
        image_page: signal(String::new()),
        image_rect: signal(String::new()),
        image_error: signal(String::new()),
        link_open: signal(false),
        link_page: signal(0usize),
        link_rect: signal([0.0; 4]),
        link_index: signal(None),
        link_was: signal(None),
        link_web: signal(true),
        link_url: signal("https://".to_string()),
        link_target: signal("1".to_string()),
        link_zoom: signal(0usize),
        link_visible: signal(false),
        link_width: signal(1usize),
        link_highlight: signal(1usize),
        link_color: signal(rgb_to_hsla([0.0, 0.0, 1.0])),
        link_error: signal(String::new()),
        link_draft: signal(None),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("content::init was not called"))
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// Read by the page view so selection and gesture changes repaint it.
pub fn paint_tick() {
    if let Some(ui) = try_ui() {
        let _ = ui.link_draft.get();
    }
}

/// The compact toolbar shown above the page view for Add Text and Link.
pub fn toolbar(doc: Doc) -> impl IntoElement {
    let t = use_theme();
    let tool = view::tool();
    let (label, icon_kind) = match tool {
        Tool::AddText => ("Click the page to place a text box", Icon::Type),
        _ => ("Drag a rectangle on the page to add a link, or click a link to change it", Icon::Link),
    };
    let _ = doc;
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .h(px(crate::view::TOOL_ROW_HEIGHT))
        .flex_none()
        .bg(t.surface)
        .mx(px(12.))
        .mb_1()
        .rounded(px(16.))
        .border_1()
        .border_color(t.border)
        .child(icon(icon_kind).size(px(14.)))
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(label))
        .child(button("content-cancel-tool", "Done", Variant::Ghost).on_click(move |_, _, _| {
            view::set_tool(Tool::Select);
            cancel_link_draft();
        }))
}

/// Clears transient gesture state when another page tool is chosen.
pub fn leave_tool() {
    if let Some(ui) = try_ui() {
        untrack(|| ui.link_draft.set(None));
    }
}

/// Clears the link draft when the active document changes.
pub fn watch_active(ws: Workspace) {
    crate::doc::close_with_document(
        ws,
        || try_ui().and_then(|ui| ui.doc.get_untracked()).map(|d| d.id),
        || {
            let Some(ui) = try_ui() else { return };
            for open in [ui.text_open, ui.image_open, ui.link_open] {
                open.set(false);
            }
            ui.doc.set(None);
        },
    );
    effect(move || {
        let active = ws.active.get();
        if let Some(ui) = try_ui() {
            let stale = ui.link_draft.get_untracked().is_some_and(|d| Some(d.doc) != active);
            if stale {
                untrack(|| ui.link_draft.set(None));
            }
        }
    });
}

// ===========================================================================
// Link drag and geometry
// ===========================================================================

/// Starts a link-rectangle drag on `page` at a view-space point.
pub fn link_draft_start(doc: Doc, page: usize, view_pt: [f32; 2]) {
    let ui = ui();
    untrack(|| {
        ui.link_draft.set(Some(LinkDraft { doc: doc.id, page, start: view_pt, end: view_pt }));
    });
}

/// Extends the link drag to a content point, clamped to the page.
pub fn link_draft_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    let ui = ui();
    let mut draft = ui.link_draft.get_untracked();
    let Some(draft) = draft.as_mut() else { return };
    if draft.doc != doc.id {
        return;
    }
    let Some(info) = pages.get(draft.page) else { return };
    let Some(mut view_pt) =
        crate::annot::content_to_view_point(layout, draft.page, info, content_x, content_y)
    else {
        return;
    };
    view_pt[0] = view_pt[0].clamp(0.0, info.width);
    view_pt[1] = view_pt[1].clamp(0.0, info.height);
    draft.end = view_pt;
    untrack(|| ui.link_draft.set(Some(*draft)));
}

/// Cancels any link drag in progress.
pub fn cancel_link_draft() {
    if let Some(ui) = try_ui() {
        untrack(|| ui.link_draft.set(None));
    }
}

/// Finishes the link drag and opens Link Properties for the rectangle.
pub fn link_draft_finish(doc: Doc) -> Result<(), String> {
    let ui = ui();
    let Some(draft) = ui.link_draft.get_untracked() else { return Ok(()) };
    untrack(|| ui.link_draft.set(None));
    if draft.doc != doc.id {
        return Ok(());
    }
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    let Some(info) = pages.get(draft.page).cloned() else {
        return Err("The page no longer exists".to_string());
    };
    let r = normalized_rect(draft.start, draft.end);
    if r[2] - r[0] < MIN_LINK_SIDE || r[3] - r[1] < MIN_LINK_SIDE {
        // A click: the link under it, the topmost first.
        let [x, y] = info.view_to_user_f64(f64::from(draft.start[0]), f64::from(draft.start[1]));
        let clicked = with_document(doc.id, |d| {
            let inside = |r: [f64; 4]| {
                r[0].min(r[2]) <= x && x <= r[0].max(r[2]) && r[1].min(r[3]) <= y && y <= r[1].max(r[3])
            };
            d.links().iter().rev().find(|l| l.page == draft.page && inside(l.rect)).map(|l| (l.rect, l.index))
        });
        if let Some((rect, index)) = clicked.flatten() {
            open_link_props(doc, draft.page, rect, Some(index));
        }
        return Ok(());
    }
    let user = view_rect_to_user(&info, r);
    open_link_props(doc, draft.page, user, None);
    Ok(())
}

fn normalized_rect(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

/// A page view-space rectangle (points, top-left origin) as a normalized PDF
/// user-space rectangle.
pub fn view_rect_to_user(info: &PageInfo, r: [f32; 4]) -> [f64; 4] {
    let mut out = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let [ux, uy] = info.view_to_user_f64(f64::from(x), f64::from(y));
        out[0] = out[0].min(ux);
        out[1] = out[1].min(uy);
        out[2] = out[2].max(ux);
        out[3] = out[3].max(uy);
    }
    out
}

/// Paints the live link drag rectangle on `page` when it belongs here.
#[allow(clippy::too_many_arguments)]
pub fn paint_page_overlays(
    window: &mut Window,
    doc: Doc,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    accent: Hsla,
) {
    let Some(ui) = try_ui() else { return };
    let Some(draft) = ui.link_draft.get_untracked() else { return };
    if draft.doc != doc.id || draft.page != page {
        return;
    }
    let r = normalized_rect(draft.start, draft.end);
    let r = viewer::rotate_rect(r, info.width, info.height, rotation);
    let (ox, oy) = (f32::from(page_bounds.origin.x), f32::from(page_bounds.origin.y));
    let rect = Bounds::new(
        point(px(ox + r[0] * zoom), px(oy + r[1] * zoom)),
        size(px((r[2] - r[0]) * zoom), px((r[3] - r[1]) * zoom)),
    );
    window.paint_quad(fill(rect, Hsla { a: 0.12, ..accent }).border_widths(px(1.5)).border_color(accent));
}

// ===========================================================================
// Add Text
// ===========================================================================

fn parse_seq(value: &str) -> Result<Vec<f64>, String> {
    let mut out = Vec::new();
    for part in value.split([',', ' ']).filter(|s| !s.trim().is_empty()) {
        out.push(
            part.trim()
                .parse::<f64>()
                .map_err(|_| "Enter numbers separated by spaces or commas".to_string())?,
        );
    }
    Ok(out)
}

fn parse_font(name: &str) -> Result<FontFamily, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "helvetica" | "sans" | "sans-serif" => Ok(FontFamily::Helvetica),
        "times" | "serif" => Ok(FontFamily::Times),
        "courier" | "mono" | "monospace" => Ok(FontFamily::Courier),
        other => Err(format!("Unknown font `{other}` (use helvetica, times or courier)")),
    }
}

fn parse_align(name: &str) -> Result<TextAlign, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(TextAlign::Left),
        "center" | "centre" => Ok(TextAlign::Center),
        "right" => Ok(TextAlign::Right),
        "justify" => Ok(TextAlign::Justify),
        other => Err(format!("Unknown alignment `{other}` (use left, center, right or justify)")),
    }
}

fn font_from_index(index: usize) -> FontFamily {
    match index {
        1 => FontFamily::Times,
        2 => FontFamily::Courier,
        _ => FontFamily::Helvetica,
    }
}

fn align_from_index(index: usize) -> TextAlign {
    match index {
        1 => TextAlign::Center,
        2 => TextAlign::Right,
        3 => TextAlign::Justify,
        _ => TextAlign::Left,
    }
}

/// Converts a view-space (top-left) rectangle to the display-space rectangle
/// the engine stores added content in.
fn view_to_display(r: [f64; 4], page_height: f64) -> [f64; 4] {
    [r[0].min(r[2]), page_height - r[1].max(r[3]), r[0].max(r[2]), page_height - r[1].min(r[3])]
}

fn display_to_view(r: [f64; 4], page_height: f64) -> [f64; 4] {
    [r[0], page_height - r[3], r[2], page_height - r[1]]
}

fn apply_add_text_edit(doc: Doc, args: &Args) -> Result<Value, String> {
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
    let ph = f64::from(info.height);
    let text_value: String = args.get("text")?;
    if text_value.trim().is_empty() {
        return Err("Type the text to add".to_string());
    }
    let rect_view = if let Some(value) = args.opt::<Value>("rect")? {
        let items =
            value.as_array().ok_or_else(|| "rect must be [x0, y0, x1, y1] in page points".to_string())?;
        if items.len() != 4 {
            return Err("rect must be [x0, y0, x1, y1] in page points".to_string());
        }
        let mut r = [0.0f64; 4];
        for (i, item) in items.iter().enumerate() {
            r[i] = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())?;
        }
        [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
    } else {
        let at: Vec<f64> = match args.opt::<Value>("at")? {
            Some(Value::Array(items)) => items.iter().map(|v| v.as_f64().unwrap_or(f64::NAN)).collect(),
            Some(_) => return Err("at must be [x, y] in page points".to_string()),
            None => vec![72.0, 72.0],
        };
        if at.len() != 2 || at.iter().any(|v| !v.is_finite()) {
            return Err("at must be [x, y] in page points".to_string());
        }
        let width = match args.opt::<Value>("width")? {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(200.0),
            Some(Value::String(s)) => {
                s.trim().parse::<f64>().map_err(|_| "width must be a number".to_string())?
            }
            Some(_) => return Err("width must be a number".to_string()),
            None => 200.0,
        };
        if !width.is_finite() || width <= 0.0 {
            return Err("width must be greater than 0".to_string());
        }
        [at[0], at[1], at[0] + width, at[1] + 12.0]
    };
    let size = match args.opt::<Value>("size")? {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(12.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().map_err(|_| "size must be a number".to_string())?,
        Some(_) => return Err("size must be a number".to_string()),
        None => match args.opt::<Value>("font_size")? {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(12.0),
            Some(Value::String(s)) => {
                s.trim().parse::<f64>().map_err(|_| "font_size must be a number".to_string())?
            }
            _ => 12.0,
        },
    };
    if !(1.0..=500.0).contains(&size) {
        return Err("Font size must be between 1 and 500".to_string());
    }
    let mut text =
        AddedText { rect: view_to_display(rect_view, ph), text: text_value, size, ..AddedText::default() };
    if let Some(font) = args.opt::<String>("font")? {
        text.family = parse_font(&font)?;
    }
    text.bold = args.opt::<bool>("bold")?.unwrap_or(false);
    text.italic = args.opt::<bool>("italic")?.unwrap_or(false);
    if let Some(value) = args.opt::<Value>("color")? {
        text.color = parse_color(&value)?;
    } else if let Some(value) = args.opt::<Value>("colour")? {
        text.color = parse_color(&value)?;
    }
    if let Some(align) = args.opt::<String>("align")? {
        text.align = parse_align(&align)?;
    }
    if let Some(Value::Number(n)) = args.opt::<Value>("char_spacing")? {
        text.char_spacing = n.as_f64().unwrap_or(0.0).clamp(-500.0, 500.0);
    }
    let display_rect = text.rect;
    doc.apply(Edit::AddText { page, text })?;
    let count = with_document(doc.id, |d| d.added().iter().filter(|a| a.page == page).count()).unwrap_or(0);
    let rect = display_to_view(display_rect, ph).map(|v| (v * 100.0).round() / 100.0);
    let value = json!({
        "added": true,
        "kind": "text",
        "page": page + 1,
        "index": count.saturating_sub(1),
        "rect": rect,
    });
    Ok(value)
}

fn open_add_text_dialog(doc: Doc, page: usize, x: f64, y: f64) {
    let ui = ui();
    batch(|| {
        untrack(|| ui.doc.set(Some(doc)));
        ui.text_page.set((page + 1).to_string());
        ui.text_body.set(String::new());
        ui.text_x.set(format!("{x:.1}"));
        ui.text_y.set(format!("{y:.1}"));
        ui.text_width.set("200".to_string());
        ui.text_font.set(0);
        ui.text_size.set("12".to_string());
        ui.text_bold.set(false);
        ui.text_italic.set(false);
        ui.text_color.set(rgb_to_hsla([0.0; 3]));
        ui.text_align.set(0);
        ui.text_char_spacing.set("0".to_string());
        ui.text_error.set(String::new());
        ui.text_open.set(true);
    });
}

/// Opens the Add Text dialog for a click on `page` at a view-space point.
pub fn add_text_clicked(doc: Doc, page: usize, view_pt: [f32; 2]) {
    open_add_text_dialog(doc, page, f64::from(view_pt[0]), f64::from(view_pt[1]));
}

fn apply_text_dialog(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.text_open.set(false);
        return;
    };
    let result = (|| -> Result<(), String> {
        ensure_editable(doc)?;
        let body = ui.text_body.get_untracked();
        if body.trim().is_empty() {
            return Err("Type the text to add".to_string());
        }
        let pages = doc.pages.get_untracked();
        let page_text = ui.text_page.get_untracked();
        let page = parse_page_field(&page_text, &pages, doc.current.get_untracked())?;
        let info = pages.get(page).ok_or_else(|| "The page no longer exists".to_string())?;
        let ph = f64::from(info.height);
        let x = ui
            .text_x
            .get_untracked()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|x| x.is_finite())
            .ok_or("X must be a number")?;
        let y = ui
            .text_y
            .get_untracked()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|y| y.is_finite())
            .ok_or("Y must be a number")?;
        let width = ui
            .text_width
            .get_untracked()
            .trim()
            .parse::<f64>()
            .map_err(|_| "Width must be a number".to_string())?;
        if !width.is_finite() || width <= 0.0 {
            return Err("Width must be greater than 0".to_string());
        }
        let size = ui
            .text_size
            .get_untracked()
            .trim()
            .parse::<f64>()
            .map_err(|_| "Size must be a number".to_string())?;
        if !(1.0..=500.0).contains(&size) {
            return Err("Font size must be between 1 and 500".to_string());
        }
        let char_spacing =
            ui.text_char_spacing.get_untracked().trim().parse::<f64>().unwrap_or(0.0).clamp(-500.0, 500.0);
        let text = AddedText {
            rect: view_to_display([x, y, x + width, y + 12.0], ph),
            text: body,
            family: font_from_index(ui.text_font.get_untracked()),
            bold: ui.text_bold.get_untracked(),
            italic: ui.text_italic.get_untracked(),
            size,
            color: hsla_to_rgb(ui.text_color.get_untracked()),
            ink: None,
            align: align_from_index(ui.text_align.get_untracked()),
            char_spacing,
            font_resource: None,
            aligns: Vec::new(),
        };
        doc.apply(Edit::AddText { page, text })?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            ui.text_open.set(false);
            view::set_tool(Tool::Select);
            toast::success("Text added");
        }
        Err(error) => ui.text_error.set(error),
    }
}

fn parse_page_field(text: &str, pages: &[PageInfo], current: usize) -> Result<usize, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(current.min(pages.len().saturating_sub(1)));
    }
    if let Ok(number) = trimmed.parse::<usize>() {
        if (1..=pages.len()).contains(&number) {
            return Ok(number - 1);
        }
        return Err(format!("The document has pages 1 to {}", pages.len()));
    }
    let spec = Value::String(trimmed.to_string());
    doc::resolve_page(pages, current, &spec)
}

// ===========================================================================
// Add Image
// ===========================================================================

fn apply_add_image_edit(doc: Doc, args: &Args) -> Result<Value, String> {
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
    let path = match args.opt::<String>("path")? {
        Some(path) if !path.trim().is_empty() => std::path::PathBuf::from(path),
        _ => return Err("Choose an image file".to_string()),
    };
    let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let name =
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "image".to_string());
    let rect = match args.opt::<Value>("rect")? {
        Some(Value::Array(items)) => {
            if items.len() != 4 {
                return Err("rect must be [x0, y0, x1, y1] in page points".to_string());
            }
            let mut r = [0.0f64; 4];
            for (i, item) in items.iter().enumerate() {
                r[i] = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())?;
            }
            let view = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
            let display = view_to_display(view, f64::from(info.height));
            Some(display)
        }
        Some(Value::String(text)) if !text.trim().is_empty() => {
            let nums = parse_seq(&text)?;
            if nums.len() != 4 {
                return Err("rect must have four numbers".to_string());
            }
            let view =
                [nums[0].min(nums[2]), nums[1].min(nums[3]), nums[0].max(nums[2]), nums[1].max(nums[3])];
            Some(view_to_display(view, f64::from(info.height)))
        }
        Some(Value::String(_)) | Some(Value::Null) | None => None,
        Some(_) => return Err("rect must be [x0, y0, x1, y1] in page points".to_string()),
    };
    doc.apply(Edit::AddImage { page, rect, name, bytes: Arc::new(bytes) })?;
    let items = with_document(doc.id, |d| {
        d.added().iter().filter(|a| a.page == page).map(|a| a.content.rect()).collect::<Vec<_>>()
    })
    .unwrap_or_default();
    let count = items.len();
    let placed = items
        .last()
        .copied()
        .map(|r| display_to_view(r, f64::from(info.height)).map(|v| (v * 100.0).round() / 100.0));
    Ok(json!({
        "added": true,
        "kind": "image",
        "page": page + 1,
        "index": count.saturating_sub(1),
        "rect": placed,
        "path": path.display().to_string(),
    }))
}

fn open_image_dialog(doc: Doc) {
    let ui = ui();
    batch(|| {
        untrack(|| ui.doc.set(Some(doc)));
        ui.image_path.set(String::new());
        ui.image_page.set((doc.current.get_untracked() + 1).to_string());
        ui.image_rect.set(String::new());
        ui.image_error.set(String::new());
        ui.image_open.set(true);
    });
}

fn apply_image_dialog(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.image_open.set(false);
        return;
    };
    let path = ui.image_path.get_untracked();
    let page = ui.image_page.get_untracked();
    let rect = ui.image_rect.get_untracked();
    let args = Args::new()
        .with("path", path)
        .with(
            "page",
            if page.trim().is_empty() {
                Value::Null
            } else {
                page.parse::<usize>().map(Value::from).unwrap_or(Value::String(page.clone()))
            },
        )
        .with("rect", if rect.trim().is_empty() { Value::Null } else { Value::String(rect) });
    match apply_add_image_edit(doc, &args) {
        Ok(_) => {
            ui.image_open.set(false);
            toast::success("Image added");
        }
        Err(error) => ui.image_error.set(error),
    }
}

// ===========================================================================
// Links
// ===========================================================================

fn zoom_from_index(index: usize) -> LinkZoom {
    match index {
        1 => LinkZoom::FitWidth,
        2 => LinkZoom::FitHeight,
        3 => LinkZoom::FitVisible,
        4 => LinkZoom::Percent(100.0),
        5 => LinkZoom::Inherit,
        6 => LinkZoom::Percent(50.0),
        7 => LinkZoom::Percent(75.0),
        8 => LinkZoom::Percent(125.0),
        9 => LinkZoom::Percent(150.0),
        10 => LinkZoom::Percent(200.0),
        11 => LinkZoom::Percent(400.0),
        _ => LinkZoom::FitPage,
    }
}

fn zoom_index(zoom: LinkZoom) -> usize {
    match zoom {
        LinkZoom::FitPage => 0,
        LinkZoom::FitWidth => 1,
        LinkZoom::FitHeight => 2,
        LinkZoom::FitVisible => 3,
        LinkZoom::Inherit => 5,
        LinkZoom::Percent(p) => {
            let table = [100.0, 50.0, 75.0, 125.0, 150.0, 200.0, 400.0];
            let indices = [4usize, 6, 7, 8, 9, 10, 11];
            table.iter().position(|v| (v - p).abs() < 1e-6).map_or(4, |i| indices[i])
        }
    }
}

fn zoom_json(zoom: LinkZoom) -> Value {
    match zoom {
        LinkZoom::FitPage => json!("fit_page"),
        LinkZoom::FitWidth => json!("fit_width"),
        LinkZoom::FitHeight => json!("fit_height"),
        LinkZoom::FitVisible => json!("fit_visible"),
        LinkZoom::Inherit => json!("inherit"),
        LinkZoom::Percent(p) => json!(p),
    }
}

fn parse_zoom_arg(value: &Value) -> Result<LinkZoom, String> {
    match value {
        Value::Number(n) => {
            let p = n.as_f64().ok_or_else(|| "zoom must be a number".to_string())?;
            if !(p > 0.0 && p.is_finite()) {
                return Err("zoom must be a positive percentage".to_string());
            }
            Ok(LinkZoom::Percent(p.clamp(1.0, 6400.0)))
        }
        Value::String(s) => {
            let trimmed = s.trim().to_ascii_lowercase();
            let p = trimmed.trim_end_matches('%');
            match trimmed.as_str() {
                "fit_page" | "fit-page" | "fit" | "page" => Ok(LinkZoom::FitPage),
                "fit_width" | "fit-width" | "width" => Ok(LinkZoom::FitWidth),
                "fit_height" | "fit-height" | "height" => Ok(LinkZoom::FitHeight),
                "fit_visible" | "fit-visible" | "visible" => Ok(LinkZoom::FitVisible),
                "actual" | "actual_size" | "actual-size" | "100" | "100%" => Ok(LinkZoom::Percent(100.0)),
                "inherit" | "inherit_zoom" | "keep" => Ok(LinkZoom::Inherit),
                _ => {
                    let p = p.parse::<f64>().map_err(|_| format!("Unknown zoom `{s}`"))?;
                    if !(p > 0.0 && p.is_finite()) {
                        return Err("zoom must be a positive percentage".to_string());
                    }
                    Ok(LinkZoom::Percent(p.clamp(1.0, 6400.0)))
                }
            }
        }
        _ => Err("zoom must be a name or a percentage".to_string()),
    }
}

fn highlight_from_arg(name: &str) -> Result<LinkHighlight, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "none" => Ok(LinkHighlight::None),
        "invert" => Ok(LinkHighlight::Invert),
        "outline" => Ok(LinkHighlight::Outline),
        "inset" => Ok(LinkHighlight::Inset),
        other => Err(format!("Unknown highlight `{other}` (none, invert, outline or inset)")),
    }
}

fn highlight_index(highlight: LinkHighlight) -> usize {
    match highlight {
        LinkHighlight::None => 0,
        LinkHighlight::Invert => 1,
        LinkHighlight::Outline => 2,
        LinkHighlight::Inset => 3,
    }
}

fn highlight_from_index(index: usize) -> LinkHighlight {
    match index {
        0 => LinkHighlight::None,
        2 => LinkHighlight::Outline,
        3 => LinkHighlight::Inset,
        _ => LinkHighlight::Invert,
    }
}

fn style_from_args(args: &Args, base: LinkStyle) -> Result<LinkStyle, String> {
    let mut style = base;
    if let Some(visible) = args.opt::<bool>("visible")? {
        style.visible = visible;
    }
    if let Some(value) = args.opt::<Value>("color")?.or(args.opt::<Value>("colour")?) {
        style.color = parse_color(&value)?;
    }
    let width = match args.opt::<Value>("width")? {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(style.width),
        Some(Value::String(s)) => {
            s.trim().parse::<f64>().map_err(|_| "width must be a number".to_string())?
        }
        Some(_) => return Err("width must be a number".to_string()),
        None => style.width,
    };
    if !(1.0..=3.0).contains(&width) && args.opt::<Value>("width")?.is_some() {
        return Err("width must be between 1 and 3".to_string());
    }
    style.width = width;
    if let Some(highlight) = args.opt::<String>("highlight")? {
        style.highlight = highlight_from_arg(&highlight)?;
    }
    style.dashed = args.opt::<bool>("dashed")?.unwrap_or(style.dashed);
    style.underline = args.opt::<bool>("underline")?.unwrap_or(style.underline);
    Ok(style)
}

fn action_from_args(args: &Args, pages: &[PageInfo], current: usize) -> Result<Option<LinkAction>, String> {
    if let Some(url) = args.opt::<String>("url")? {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err("Type the web address".to_string());
        }
        return Ok(Some(LinkAction::Uri(trimmed.to_string())));
    }
    if let Some(value) = args.opt::<Value>("to_page")? {
        let target = doc::resolve_page(pages, current, &value)?;
        let zoom = match args.opt::<Value>("zoom")? {
            Some(v) => parse_zoom_arg(&v)?,
            None => LinkZoom::FitPage,
        };
        return Ok(Some(LinkAction::Page { page: target, zoom }));
    }
    if args.opt::<Value>("zoom")?.is_some() {
        return Err("zoom needs to_page: the page it is for".to_string());
    }
    Ok(None)
}

fn links_json(doc: Doc) -> Vec<Value> {
    let pages = doc.pages.get_untracked();
    with_document(doc.id, |d| {
        d.links()
            .iter()
            .map(|l| {
                let (action, url, to_page, zoom) = match &l.action {
                    LinkAction::Uri(u) => (json!("uri"), Some(u.clone()), None, None),
                    LinkAction::Page { page, zoom } => {
                        (json!("page"), None, Some(*page + 1), Some(zoom_json(*zoom)))
                    }
                    LinkAction::Other(kind) => (json!("other"), None, None, Some(json!(kind))),
                };
                let view_rect = pages.get(l.page).map(|p| {
                    let a = p.user_to_view(l.rect[0] as f32, l.rect[1] as f32);
                    let b = p.user_to_view(l.rect[2] as f32, l.rect[3] as f32);
                    [
                        a[0].min(b[0]) as f64,
                        a[1].min(b[1]) as f64,
                        a[0].max(b[0]) as f64,
                        a[1].max(b[1]) as f64,
                    ]
                });
                json!({
                    "page": l.page + 1,
                    "index": l.index,
                    "rect": view_rect,
                    "rect_user": l.rect,
                    "action": action,
                    "url": url,
                    "to_page": to_page,
                    "zoom": zoom,
                    "visible": l.style.visible,
                    "color": l.style.color,
                    "width": l.style.width,
                    "highlight": l.style.highlight.label(),
                })
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default()
}

/// Where the dialog says a link leads, and how it looks. What isn't changed
/// there stays as it is in the file, also what the dialog can't show.
#[derive(Clone, PartialEq)]
struct LinkFields {
    leads: (bool, String, String, usize),
    visible: bool,
    width: usize,
    highlight: usize,
    color: Hsla,
}

fn link_fields(ui: Ui) -> LinkFields {
    let web = ui.link_web.get_untracked();
    LinkFields {
        leads: if web {
            (true, ui.link_url.get_untracked(), String::new(), 0)
        } else {
            (false, String::new(), ui.link_target.get_untracked(), ui.link_zoom.get_untracked())
        },
        visible: ui.link_visible.get_untracked(),
        width: ui.link_width.get_untracked(),
        highlight: ui.link_highlight.get_untracked(),
        color: ui.link_color.get_untracked(),
    }
}

fn open_link_props(doc: Doc, page: usize, rect: [f64; 4], index: Option<usize>) {
    let ui = ui();
    let existing = index.and_then(|i| {
        with_document(doc.id, |d| d.links().iter().find(|l| l.page == page && l.index == i).cloned())
            .flatten()
    });
    let style = existing.as_ref().map(|l| l.style).unwrap_or_default();
    let (web, url, target, zoom_idx) = match existing.as_ref().map(|l| &l.action) {
        Some(LinkAction::Uri(u)) => (true, u.clone(), 1usize, 0usize),
        Some(LinkAction::Page { page, zoom }) => {
            (false, "https://".to_string(), *page + 1, zoom_index(*zoom))
        }
        _ => (true, "https://".to_string(), 1, 0),
    };
    batch(|| {
        untrack(|| ui.doc.set(Some(doc)));
        ui.link_page.set(page);
        ui.link_rect.set(rect);
        ui.link_index.set(index);
        ui.link_web.set(web);
        ui.link_url.set(url);
        ui.link_target.set(target.to_string());
        ui.link_zoom.set(zoom_idx);
        ui.link_visible.set(style.visible);
        ui.link_width.set(if style.width <= 1.5 {
            0
        } else if style.width <= 2.5 {
            1
        } else {
            2
        });
        ui.link_highlight.set(highlight_index(style.highlight));
        ui.link_color.set(rgb_to_hsla(style.color));
        ui.link_error.set(String::new());
        ui.link_open.set(true);
    });
    ui.link_was.set(existing.map(|l| (l.style, link_fields(ui))));
}

fn delete_link_dialog(ui: Ui) {
    let (Some(doc), Some(index)) = (ui.doc.get_untracked(), ui.link_index.get_untracked()) else { return };
    let edit = Edit::DeleteLink { page: ui.link_page.get_untracked(), index };
    match ensure_editable(doc).and_then(|()| doc.apply(edit)) {
        Ok(()) => {
            ui.link_open.set(false);
            toast::success("Link deleted");
        }
        Err(error) => ui.link_error.set(error),
    }
}

fn apply_link_dialog(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.link_open.set(false);
        return;
    };
    let result = (|| -> Result<(), String> {
        ensure_editable(doc)?;
        let pages = doc.pages.get_untracked();
        let page = ui.link_page.get_untracked();
        if page >= pages.len() {
            return Err("The page no longer exists".to_string());
        }
        let was = ui.link_was.get_untracked();
        let now = link_fields(ui);
        let same_target = was.as_ref().is_some_and(|(_, was)| was.leads == now.leads);
        let web = ui.link_web.get_untracked();
        let action = if same_target {
            None
        } else if web {
            let url = ui.link_url.get_untracked().trim().to_string();
            if matches!(url.as_str(), "" | "https://" | "http://") {
                return Err("Type the web address".to_string());
            }
            Some(LinkAction::Uri(url))
        } else {
            let target = ui
                .link_target
                .get_untracked()
                .trim()
                .parse::<usize>()
                .map_err(|_| "Enter a target page number".to_string())?;
            if target == 0 || target > pages.len() {
                return Err(format!("The document has pages 1 to {}", pages.len()));
            }
            Some(LinkAction::Page { page: target - 1, zoom: zoom_from_index(now.leads.3) })
        };
        let mut style = was.as_ref().map(|(style, _)| *style).unwrap_or_default();
        if was.as_ref().is_none_or(|(_, was)| was.width != now.width) {
            style.width = [1.0, 2.0, 3.0][now.width.min(2)];
        }
        style.visible = now.visible;
        style.highlight = highlight_from_index(now.highlight);
        style.color = hsla_to_rgb(now.color);
        let rect = ui.link_rect.get_untracked();
        let edit = match ui.link_index.get_untracked() {
            Some(index) => {
                let same_look =
                    was.is_some_and(|(_, was)| LinkFields { leads: now.leads.clone(), ..was } == now);
                let style = (!same_look).then_some(style);
                if action.is_none() && style.is_none() {
                    return Ok(());
                }
                Edit::SetLink { page, index, rect: None, action, style }
            }
            None => {
                let action = action.ok_or("Say where the link leads")?;
                Edit::AddLink { page, rect, action, style }
            }
        };
        doc.apply(edit)?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            ui.link_open.set(false);
            view::set_tool(Tool::Select);
            toast::success("Link applied");
        }
        Err(error) => ui.link_error.set(error),
    }
}

// ===========================================================================
// Attach
// ===========================================================================

fn attachment_keys(doc: Doc) -> Vec<String> {
    with_document(doc.id, |d| {
        d.info
            .attachments
            .iter()
            .filter_map(|a| match &a.source {
                pdfcraft_render::AttachmentSource::Document { key } => Some(key.clone()),
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default()
}

fn attach_path(
    doc: Doc,
    path: &std::path::Path,
    name: Option<&str>,
    description: Option<&str>,
) -> Result<Value, String> {
    ensure_editable(doc)?;
    let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let default_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let name = name.filter(|n| !n.trim().is_empty()).map(str::to_string).unwrap_or(default_name);
    let mime = pdfcraft_engine::mime_for_name(&name).map(str::to_string);
    let before = attachment_keys(doc);
    let size = bytes.len();
    doc.apply(Edit::AddAttachment {
        name: name.clone(),
        bytes,
        description: description.map(str::to_string),
        mime,
    })?;
    let after = attachment_keys(doc);
    let key = after.into_iter().find(|k| !before.contains(k)).unwrap_or_default();
    toast::success(format!("Attached {name}"));
    Ok(json!({
        "attached": true,
        "name": name,
        "key": key,
        "bytes": size,
        "attachments": attachments_json(doc),
    }))
}

fn attachments_json(doc: Doc) -> Vec<Value> {
    with_document(doc.id, |d| {
        d.info
            .attachments
            .iter()
            .map(|a| {
                let key = match &a.source {
                    pdfcraft_render::AttachmentSource::Document { key } => Some(key.clone()),
                    _ => None,
                };
                json!({
                    "name": a.name,
                    "key": key,
                    "description": a.description,
                    "size": a.size,
                    "page": match &a.source {
                        pdfcraft_render::AttachmentSource::Annotation { page, .. } => Some(page + 1),
                        _ => None,
                    },
                })
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default()
}

// ===========================================================================
// Create links from URLs (off the UI thread)
// ===========================================================================

type UrlList = Vec<(usize, Vec<[f64; 4]>, String)>;

fn start_links_from_urls(ws: Workspace, doc: Doc) -> CommandResult {
    ensure_editable(doc)?;
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let before = doc::WorkerCopy::of(doc.id)?;
    let slot: Arc<Mutex<Option<UrlList>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Finding web addresses…",
        move |ctx| {
            ctx.progress(0.05);
            let mut session = crate::doc::worker_session();
            let id = session
                .open("links.pdf".to_string(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let (render_bytes, config, pages, existing) = {
                let doc = session.get(id).ok_or_else(|| "The document closed".to_string())?;
                let config =
                    session.render_config(id).ok_or_else(|| "Couldn't prepare rendering".to_string())?;
                let pages = doc.info.pages.clone();
                let existing: Vec<(usize, [f64; 4])> = doc.links().iter().map(|l| (l.page, l.rect)).collect();
                (doc.bytes.clone(), config, pages, existing)
            };
            let total = pages.len().max(1);
            let mut renderer = pdfcraft_render::PageRenderer::new(render_bytes, config);
            let mut found: UrlList = Vec::new();
            for (page, page_info) in pages.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                ctx.progress(0.05 + 0.9 * page as f32 / total as f32);
                let rendered = renderer.render(pdfcraft_render::RenderRequest {
                    page,
                    kind: pdfcraft_render::RequestKind::Text,
                    scale: 1.0,
                    ..Default::default()
                });
                let Some(text) = rendered.text else { continue };
                let hits: std::cell::RefCell<Vec<(std::ops::Range<usize>, String)>> = Default::default();
                let ranges = text.find_with(|chars| {
                    let urls = pdfcraft_annot::links::find_urls(chars);
                    let ranges = urls.iter().map(|u| u.0.clone()).collect();
                    *hits.borrow_mut() = urls;
                    ranges
                });
                for (glyphs, (_, uri)) in ranges.into_iter().zip(hits.into_inner()) {
                    let rects: Vec<[f64; 4]> = text
                        .line_rects(glyphs)
                        .into_iter()
                        .map(|v| {
                            let r = page_info.view_rect_to_user(v);
                            [f64::from(r[0]), f64::from(r[1]), f64::from(r[2]), f64::from(r[3])]
                        })
                        .filter(|r| r.iter().all(|v| v.is_finite()))
                        .filter(|r| {
                            !existing.iter().any(|(lp, lr)| {
                                *lp == page && lr[0] < r[2] && r[0] < lr[2] && lr[1] < r[3] && r[1] < lr[3]
                            })
                        })
                        .collect();
                    if !rects.is_empty() {
                        found.push((page, rects, uri));
                    }
                }
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.97);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
            Ok(Outcome::toast("", json!({})))
        },
        move |result| {
            let outcome = jobs::finish(ws, result)?;
            let _ = outcome;
            let found = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            if found.is_empty() {
                toast::info("No unlinked web addresses were found in the text");
                return Ok(json!({ "created": [], "count": 0 }));
            }
            // Page numbers and places are those of the document that was read.
            if !doc::WorkerCopy::of(doc.id)?.same_content(&before) {
                return Err("The document changed in the meantime: run Create links from URLs again".into());
            }
            let count = found.len();
            let urls: Vec<String> = found.iter().map(|f| f.2.clone()).collect();
            let links = found.clone();
            doc.apply(Edit::AddLinks { links, style: LinkStyle::default() })?;
            toast::success(format!("Created {count} link{}", if count == 1 { "" } else { "s" }));
            Ok(json!({
                "created": urls,
                "count": count,
                "links": links_json(doc),
            }))
        },
    )
}

// ===========================================================================
// Commands
// ===========================================================================

/// Registers the content and link commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("edit.text", "Add text")
            .category("Edit")
            .keys("t")
            .description(
                "Add a text box as page content (not a comment); with no arguments activates the Add Text tool, and with text/page/at/rect adds it directly",
            )
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::string("text", "Text to add; omit to open the dialog").optional())
            .param(Param::json("at", "Top-left [x, y] in page points from the top-left of the displayed page").optional())
            .param(Param::number("width", "Wrap width in points (default 200)").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .param(Param::string("font", "helvetica, times or courier").optional())
            .param(Param::number("size", "Font size in points, 1 to 500").optional())
            .param(Param::boolean("bold", "Use bold").optional())
            .param(Param::boolean("italic", "Use italic").optional())
            .param(Param::json("color", "Text colour as #rrggbb or [r, g, b]").optional())
            .param(Param::string("align", "left, center, right or justify").optional())
            .param(Param::number("char_spacing", "Extra space after each character in points").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                if args.opt::<String>("text")?.is_some_and(|t| !t.trim().is_empty()) || args.opt::<Value>("rect")?.is_some() {
                    return apply_add_text_edit(doc, args);
                }
                if args.opt::<Value>("at")?.is_some() && args.opt::<String>("text")?.is_some() {
                    return apply_add_text_edit(doc, args);
                }
                if command::from_automation() && args.opt::<String>("text")?.is_some() {
                    return apply_add_text_edit(doc, args);
                }
                if !command::from_automation() {
                    view::set_tool(Tool::AddText);
                    toast::info("Click the page to place a text box");
                    return Ok(json!({ "tool": "add-text" }));
                }
                Err("Give the text to add".to_string())
            }),
    );
    command::register(
        Command::new("edit.image", "Add image…")
            .category("Edit")
            .description(
                "Place an image file (PNG, JPEG, TIFF, GIF, BMP) on a page, centred at its natural size or in a rectangle",
            )
            .param(Param::string("path", "Image file; omit to open the dialog").optional())
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                if args.opt::<String>("path")?.is_some() {
                    return apply_add_image_edit(doc, args);
                }
                if command::from_automation() {
                    return Err("Give the path of an image file".to_string());
                }
                open_image_dialog(doc);
                Ok(json!({ "prompted": true }))
            }),
    );
    command::register(
        Command::new("edit.link", "Add or edit links")
            .category("Edit")
            .keys("l")
            .description(
                "Add a link over a rectangle to a URL or a page, or edit/list/delete links; with no arguments activates the Link tool to drag a rectangle",
            )
            .param(Param::string("action", "add (default), list, edit, delete or tool").optional())
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("index", "0-based link index from action list/edit/delete").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .param(Param::string("url", "Web address").optional())
            .param(Param::json("to_page", "Target page number from 1 or label").optional())
            .param(Param::json("zoom", "fit_page, fit_width, fit_height, fit_visible, actual, inherit or a percentage").optional())
            .param(Param::boolean("visible", "Show the link rectangle").optional())
            .param(Param::json("color", "Link colour as #rrggbb or [r, g, b]").optional())
            .param(Param::number("width", "Border width 1 to 3").optional())
            .param(Param::string("highlight", "Highlight style: none, invert, outline or inset").optional())
            .param(Param::boolean("dashed", "Dashed border").optional())
            .param(Param::boolean("underline", "Underline border").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_link(ws, args)),
    );
    command::register(
        Command::new("edit.links_from_urls", "Create links from URLs")
            .category("Edit")
            .description("Find web addresses (http://, https://, www.) in the text of every page and make them clickable links")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                start_links_from_urls(ws, doc)
            }),
    );
    command::register(
        Command::new("edit.remove_links", "Remove all links")
            .category("Edit")
            .description("Remove every link (or the links on the given pages) from the document")
            .param(
                Param::json("pages", "Pages whose links to remove as a range or JSON array (default all)")
                    .optional(),
            )
            .param(Param::string("range", "Alias for pages").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                let pages = if let Some(value) = args.opt::<Value>("pages")? {
                    let info = doc.pages.get_untracked();
                    Some(doc::parse_page_selection(&info, doc.current.get_untracked(), &value)?)
                } else if let Some(range) = args.opt::<String>("range")? {
                    let info = doc.pages.get_untracked();
                    Some(doc::parse_page_range_text(&info, &range)?)
                } else {
                    None
                };
                let before = with_document(doc.id, |d| {
                    d.links().iter().filter(|l| pages.as_ref().is_none_or(|p| p.contains(&l.page))).count()
                })
                .unwrap_or(0);
                if before == 0 {
                    toast::info("There are no links to remove");
                    return Ok(json!({ "removed": 0 }));
                }
                doc.apply(Edit::RemoveLinks { pages })?;
                toast::success(format!("Removed {before} link{}", if before == 1 { "" } else { "s" }));
                Ok(json!({ "removed": before, "links_remaining": links_json(doc).len() }))
            }),
    );
    command::register(
        Command::new("edit.attach", "Attach a file…")
            .category("Edit")
            .description("Attach a file to the document (document-level attachment; undoable)")
            .param(Param::string("path", "The file to attach (asks when left out)").optional())
            .param(Param::string("name", "Attachment name (defaults to the file's name)").optional())
            .param(Param::string("description", "Attachment description").optional())
            .param(Param::string("action", "add (default) or list").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                if args.opt::<String>("action")?.as_deref() == Some("list") {
                    return Ok(json!({ "attachments": attachments_json(doc) }));
                }
                if let Some(path) = args.opt::<String>("path")? {
                    let name = args.opt::<String>("name")?;
                    let description = args.opt::<String>("description")?;
                    return attach_path(
                        doc,
                        std::path::Path::new(&path),
                        name.as_deref(),
                        description.as_deref(),
                    );
                }
                if command::from_automation() {
                    return Err("pass path to attach a file from automation".to_string());
                }
                let name = args.opt::<String>("name")?;
                let description = args.opt::<String>("description")?;
                spawn_local(async move {
                    if let Some(paths) = crate::doc::ask_open(doc, OpenDialog::files().prompt("Attach")).await
                    {
                        for path in paths {
                            if let Err(error) =
                                attach_path(doc, &path, name.as_deref(), description.as_deref())
                            {
                                toast::error(error);
                            }
                        }
                    }
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );
}

fn command_link(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let action = args.opt::<String>("action")?.unwrap_or_default();
    if action == "list" {
        return Ok(json!({ "links": links_json(doc) }));
    }
    ensure_editable(doc)?;
    let pages_info = doc.pages.get_untracked();
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages_info, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages_info.len().saturating_sub(1)),
    };
    match action.as_str() {
        "delete" => {
            let index = match args.opt::<Value>("index")? {
                Some(Value::Number(n)) => n
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or_else(|| "index must be 0-based".to_string())?,
                Some(Value::String(s)) => {
                    s.trim().parse::<usize>().map_err(|_| "index must be 0-based".to_string())?
                }
                _ => return Err("Pass index (0-based) to delete".to_string()),
            };
            doc.apply(Edit::DeleteLink { page, index })?;
            toast::success("Link deleted");
            return Ok(
                json!({ "deleted": true, "page": page + 1, "index": index, "links": links_json(doc) }),
            );
        }
        "edit" => {
            let index = match args.opt::<Value>("index")? {
                Some(Value::Number(n)) => n
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or_else(|| "index must be 0-based".to_string())?,
                Some(Value::String(s)) => {
                    s.trim().parse::<usize>().map_err(|_| "index must be 0-based".to_string())?
                }
                _ => return Err("Pass index (0-based) to edit a link".to_string()),
            };
            let style = args.opt::<Value>("visible")?.is_some()
                || args.opt::<Value>("color")?.is_some()
                || args.opt::<Value>("width")?.is_some()
                || args.opt::<Value>("highlight")?.is_some()
                || args.opt::<Value>("dashed")?.is_some()
                || args.opt::<Value>("underline")?.is_some();
            let new_style = if style {
                // What isn't given stays as it is.
                let now = with_document(doc.id, |d| {
                    d.links().iter().find(|l| l.page == page && l.index == index).map(|l| l.style)
                });
                Some(style_from_args(args, now.flatten().unwrap_or_default())?)
            } else {
                None
            };
            let rect = match args.opt::<Value>("rect")? {
                Some(value) => {
                    let r = value.as_array().ok_or_else(|| "rect must be [x0, y0, x1, y1]".to_string())?;
                    if r.len() != 4 {
                        return Err("rect must be [x0, y0, x1, y1]".to_string());
                    }
                    let mut arr = [0f32; 4];
                    for (i, item) in r.iter().enumerate() {
                        arr[i] =
                            item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())?
                                as f32;
                    }
                    let info = pages_info.get(page).ok_or_else(|| "The page no longer exists".to_string())?;
                    Some(view_rect_to_user(info, arr))
                }
                None => None,
            };
            let new_action = action_from_args(args, &pages_info, doc.current.get_untracked())?;
            doc.apply(Edit::SetLink { page, index, rect, action: new_action, style: new_style })?;
            toast::success("Link updated");
            return Ok(
                json!({ "updated": true, "page": page + 1, "index": index, "links": links_json(doc) }),
            );
        }
        _ => {}
    }
    let has_args = args.opt::<Value>("rect")?.is_some()
        || args.opt::<Value>("url")?.is_some()
        || args.opt::<Value>("to_page")?.is_some();
    if !has_args {
        view::set_tool(Tool::Link);
        let mut value = view::json(Some(doc));
        if let Some(map) = value.as_object_mut() {
            map.insert("tool".into(), json!("link"));
        }
        return Ok(value);
    }
    let rect_value =
        args.opt::<Value>("rect")?.ok_or_else(|| "rect is required to add a link".to_string())?;
    let items = rect_value.as_array().ok_or_else(|| "rect must be [x0, y0, x1, y1]".to_string())?;
    if items.len() != 4 {
        return Err("rect must be [x0, y0, x1, y1]".to_string());
    }
    let mut r = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        r[i] = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())? as f32;
    }
    if !r.iter().all(|v| v.is_finite()) {
        return Err("rect coordinates must be finite numbers".to_string());
    }
    let view_rect = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
    let info = pages_info.get(page).ok_or_else(|| "The page no longer exists".to_string())?;
    let user_rect = view_rect_to_user(info, view_rect);
    if let Some(link_action) = action_from_args(args, &pages_info, doc.current.get_untracked())? {
        let style = style_from_args(args, LinkStyle::default())?;
        doc.apply(Edit::AddLink { page, rect: user_rect, action: link_action, style })?;
        toast::success("Link added");
        return Ok(json!({ "added": true, "page": page + 1, "rect": view_rect, "links": links_json(doc) }));
    }
    if command::from_automation() {
        return Err("pass url or to_page to add a link".to_string());
    }
    open_link_props(doc, page, user_rect, None);
    Ok(json!({ "prompted": true, "page": page + 1 }))
}

// ===========================================================================
// Dialogs
// ===========================================================================

/// The app-wide Add Text, Add Image and Link Properties modals.
pub fn dialogs() -> AnyElement {
    if try_ui().is_none() {
        return div().into_any_element();
    }
    let ui = ui();
    div()
        .child(crate::view::dialog(ui.text_open, "Add Text", move || text_body(ui)))
        .child(crate::view::dialog(ui.image_open, "Add Image", move || image_body(ui)))
        .child(crate::view::dialog(ui.link_open, "Link Properties", move || link_body(ui)))
        .into_any_element()
}

fn label_row(label: &str, control: impl IntoElement) -> Div {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(104.))
                .flex_none()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child(label.to_string()),
        )
        .child(div().flex_1().min_w_0().child(ripplet::labelled(label.to_string(), control)))
}

fn text_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.text_error.get();
    let options: Vec<(usize, SharedString)> = ["Left", "Center", "Right", "Justify"]
        .iter()
        .enumerate()
        .map(|(i, s)| (i, SharedString::from(*s)))
        .collect();
    let ui_browse = ui;
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_2()
        .child(div().h(px(110.)).child(
            text_area(ui.text_body).key("add-text-body").autofocus().placeholder("Type the text to add"),
        ))
        .child(label_row(
            "Page",
            div()
                .flex()
                .gap_2()
                .child(
                    div().w(px(80.)).child(
                        text_input(ui.text_page)
                            .key("add-text-page")
                            .text_size(t.scaled(12.))
                            .placeholder("Current"),
                    ),
                )
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("X"))
                .child(
                    div().w(px(64.)).child(
                        text_input(ui.text_x).aria_label("X").key("add-text-x").text_size(t.scaled(12.)),
                    ),
                )
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Y"))
                .child(
                    div().w(px(64.)).child(
                        text_input(ui.text_y).aria_label("Y").key("add-text-y").text_size(t.scaled(12.)),
                    ),
                )
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("W"))
                .child(
                    div().w(px(64.)).child(
                        text_input(ui.text_width)
                            .aria_label("Width")
                            .key("add-text-width")
                            .text_size(t.scaled(12.)),
                    ),
                ),
        ))
        .child(label_row(
            "Style",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(106.)).child(select(
                    "add-text-font",
                    ui.text_font,
                    (0..3).map(|i| (i, SharedString::from(["Helvetica", "Times", "Courier"][i]))).collect(),
                )))
                .child(div().w(px(64.)).child(
                    text_input(ui.text_size).key("add-text-size").text_size(t.scaled(12.)).placeholder("12"),
                ))
                .child(checkbox("add-text-bold", ui.text_bold, "Bold"))
                .child(checkbox("add-text-italic", ui.text_italic, "Italic")),
        ))
        .child(label_row(
            "Align",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(110.)).child(select("add-text-align", ui.text_align, options)))
                .child(div().w(px(210.)).child(color_picker("add-text-color", ui.text_color).no_alpha())),
        ))
        .child(label_row(
            "Char spacing",
            text_input(ui.text_char_spacing)
                .key("add-text-spacing")
                .text_size(t.scaled(12.))
                .placeholder("0"),
        ))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("add-text-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.text_open.set(false)),
                )
                .child(
                    button("add-text-apply", "Add", Variant::Primary)
                        .on_click(move |_, _, _| apply_text_dialog(ui_browse)),
                ),
        )
}

fn image_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.image_error.get();
    let ui_browse = ui;
    let browse = button("add-image-browse", "Browse…", Variant::Ghost).on_click(move |_, _, _| {
        let ui = ui_browse;
        spawn_local(async move {
            if let Some(paths) = dialogs::open(OpenDialog::files().prompt("Choose image")).await
                && let Some(path) = paths.first()
            {
                ui.image_path.set(path.display().to_string());
            }
        })
        .detach();
    });
    let file_control = div()
        .flex()
        .gap_2()
        .child(
            div().flex_1().child(
                text_input(ui.image_path)
                    .key("add-image-path")
                    .text_size(t.scaled(12.))
                    .placeholder("Path to an image file"),
            ),
        )
        .child(browse);
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row("Image file", file_control))
        .child(label_row(
            "Page",
            text_input(ui.image_page).key("add-image-page").text_size(t.scaled(12.)).placeholder("Current"),
        ))
        .child(label_row(
            "Rectangle",
            text_input(ui.image_rect)
                .key("add-image-rect")
                .text_size(t.scaled(12.))
                .placeholder("Optional: x0 y0 x1 y1 (centred when empty)"),
        ))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("add-image-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.image_open.set(false)),
                )
                .child(
                    button("add-image-apply", "Add", Variant::Primary)
                        .on_click(move |_, _, _| apply_image_dialog(ui_browse)),
                ),
        )
}

fn link_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.link_error.get();
    let web = ui.link_web.get();
    let visible = ui.link_visible.get();
    let zoom_options: Vec<(usize, SharedString)> =
        LINK_ZOOMS.iter().enumerate().map(|(i, s)| (i, SharedString::from(*s))).collect();
    let highlights: Vec<(usize, SharedString)> = ["None", "Invert", "Outline", "Inset"]
        .iter()
        .enumerate()
        .map(|(i, s)| (i, SharedString::from(*s)))
        .collect();
    let highlights_visible = highlights.clone();
    let highlights_hidden = highlights;
    let widths: Vec<(usize, SharedString)> =
        ["Thin", "Medium", "Thick"].iter().enumerate().map(|(i, s)| (i, SharedString::from(*s))).collect();
    let ui_link = ui;
    let mut body = div().w(px(480.)).flex().flex_col().gap_2().child(
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("link-kind-web")
                    .debug_selector(|| "link-kind-web".into())
                    .focusable()
                    .tab_stop(true)
                    .role(Role::Button)
                    .aria_selected(web)
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(web, |d| d.bg(t.accent).text_color(t.accent_text))
                    .when(!web, |d| d.hover(move |s| s.bg(t.border)))
                    .on_click(move |_, _, _| ui_link.link_web.set(true))
                    .child("Open a web page"),
            )
            .child(
                div()
                    .id("link-kind-page")
                    .debug_selector(|| "link-kind-page".into())
                    .focusable()
                    .tab_stop(true)
                    .role(Role::Button)
                    .aria_selected(!web)
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(!web, |d| d.bg(t.accent).text_color(t.accent_text))
                    .when(web, |d| d.hover(move |s| s.bg(t.border)))
                    .on_click(move |_, _, _| ui.link_web.set(false))
                    .child("Go to a page view"),
            ),
    );
    if web {
        body = body.child(label_row(
            "Link URL",
            text_input(ui.link_url)
                .key("link-url")
                .text_size(t.scaled(12.))
                .placeholder("https://example.org"),
        ));
    } else {
        body = body
            .child(label_row(
                "Target page",
                text_input(ui.link_target).key("link-target").text_size(t.scaled(12.)).placeholder("1"),
            ))
            .child(label_row("Zoom", select("link-zoom", ui.link_zoom, zoom_options)));
    }
    body = body
        .child(label_row("Appearance", checkbox("link-visible", ui.link_visible, "Visible rectangle")))
        .when(visible, |d| {
            d.child(label_row(
                "Border",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(100.)).child(select("link-width", ui.link_width, widths)))
                    .child(div().w(px(110.)).child(select(
                        "link-highlight",
                        ui.link_highlight,
                        highlights_visible,
                    )))
                    .child(div().w(px(170.)).child(color_picker("link-color", ui.link_color).no_alpha())),
            ))
        })
        .when(!visible, |d| {
            d.child(label_row(
                "Highlight",
                div().w(px(130.)).child(select("link-highlight", ui.link_highlight, highlights_hidden)),
            ))
        })
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .when(ui.link_index.get().is_some(), |d| {
                    d.child(
                        button("link-delete", "Delete Link", Variant::Danger)
                            .on_click(move |_, _, _| delete_link_dialog(ui)),
                    )
                })
                .child(
                    button("link-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.link_open.set(false)),
                )
                .child(
                    button("link-apply", "OK", Variant::Primary)
                        .on_click(move |_, _, _| apply_link_dialog(ui_link)),
                ),
        );
    body
}
