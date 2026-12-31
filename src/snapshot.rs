//! Take a Snapshot and Column Select: drag a rectangle on a page to copy that
//! area as an image to the clipboard, or to select the text inside it.
//!
//! The drag lives in a signal and paints a live rectangle; the image is
//! rendered by the engine's renderer from the page's displayed bytes, encoded
//! as PNG and written to the clipboard. Column selections live on
//! [`Doc::column`] and are copied by the ordinary Copy command.

use std::cell::RefCell;

use pdfcraft_engine::DocId;
use pdfcraft_render::{PageRenderer, RenderRequest, RequestKind, Tile};
use ripplet::command::{Command, Param};
use ripplet::gpui::{Bounds, Hsla, Pixels, Window, fill, point, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, PageInfo, Workspace};
use crate::selection;
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// The longest side of a snapshot, in pixels (the renderer's tile limit).
const SNAPSHOT_MAX_SIDE: f32 = 4095.0;
/// The fewest pixels per point a snapshot is drawn at: 300 ppi.
const SNAPSHOT_MIN_SCALE: f32 = 300.0 / 72.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Draft {
    doc: DocId,
    page: usize,
    start: [f32; 2],
    end: [f32; 2],
}

#[derive(Clone, Copy)]
struct Ui {
    draft: Signal<Option<Draft>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Creates the snapshot tool's signals. Call once in the app's root setup.
pub fn init() {
    let ui = Ui { draft: signal(None) };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("snapshot::init was not called"))
}

/// Read by the page view so draft changes repaint it.
pub fn paint_tick() {
    if let Some(ui) = try_ui() {
        let _ = ui.draft.get();
    }
}

/// Clears any drag preview when another page tool is chosen.
pub fn leave_tool() {
    crate::board::forget_area();
    if let Some(ui) = try_ui() {
        untrack(|| ui.draft.set(None));
    }
}

/// Clears the drag when the active document changes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        if let Some(ui) = try_ui() {
            let stale = ui.draft.get_untracked().is_some_and(|d| Some(d.doc) != active);
            if stale {
                untrack(|| ui.draft.set(None));
            }
        }
    });
}

fn normalized(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

/// Starts a snapshot or column-select drag on `page` at a page view point.
pub fn draft_start(doc: Doc, page: usize, view_pt: [f32; 2]) {
    let ui = ui();
    untrack(|| ui.draft.set(Some(Draft { doc: doc.id, page, start: view_pt, end: view_pt })));
}

/// Extends the current drag to a content point, clamped to the page.
pub fn draft_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    let ui = ui();
    let mut draft = ui.draft.get_untracked();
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
    untrack(|| ui.draft.set(Some(*draft)));
}

/// Cancels any snapshot or column drag in progress.
pub fn cancel_draft() {
    if let Some(ui) = try_ui() {
        untrack(|| ui.draft.set(None));
    }
}

fn take_draft(doc: Doc) -> Option<(usize, [f32; 4])> {
    let ui = try_ui()?;
    let draft = ui.draft.get_untracked()?;
    untrack(|| ui.draft.set(None));
    if draft.doc != doc.id {
        return None;
    }
    let rect = normalized(draft.start, draft.end);
    (rect[2] - rect[0] >= 2.0 && rect[3] - rect[1] >= 2.0).then_some((draft.page, rect))
}

/// Finishes a snapshot drag: renders the rectangle and copies it to the
/// clipboard as a PNG image.
pub fn draft_finish_snapshot(doc: Doc) -> Result<Option<Value>, String> {
    let Some((page, rect)) = take_draft(doc) else { return Ok(None) };
    if crate::board::wants_area() {
        // One at a time: the pointer selects text again.
        view::set_tool(Tool::Select);
        return crate::board::add_area(doc, page, rect).map(Some);
    }
    // As it is seen: a page turned in the view is turned in the picture.
    let turned = viewer::layout(doc).map_or(0, |l| l.rotation);
    let value = copy_area(doc, page, rect, None, None, turned)?;
    toast::success(format!(
        "Copied a {} × {} image to the clipboard",
        value.get("width").and_then(Value::as_u64).unwrap_or(0),
        value.get("height").and_then(Value::as_u64).unwrap_or(0)
    ));
    Ok(Some(value))
}

/// Finishes a column-select drag by setting the document's column selection.
pub fn draft_finish_column(doc: Doc) -> Result<Option<Value>, String> {
    let Some((page, rect)) = take_draft(doc) else { return Ok(None) };
    selection::set_column(doc, page, rect);
    let text = selection::column_text(doc).unwrap_or_default();
    if text.is_empty() {
        toast::info("No selectable text in that rectangle");
    }
    Ok(Some(json!({
        "page": page + 1,
        "rect": rect,
        "text": text,
        "glyphs": selection::column_text(doc).map(|t| t.chars().count()).unwrap_or(0),
    })))
}

/// Paints the active drag, the persistent column selection and any selection
/// rectangle on `page`.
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
    selection_color: Hsla,
) {
    let mut paint = |rect: [f32; 4], fill_color: Hsla, border: Hsla, width: f32| {
        let r = viewer::rotate_rect(rect, info.width, info.height, rotation);
        let (ox, oy) = (f32::from(page_bounds.origin.x), f32::from(page_bounds.origin.y));
        let x = ox + r[0] * zoom;
        let y = oy + r[1] * zoom;
        let w = ((r[2] - r[0]) * zoom).max(1.0);
        let h = ((r[3] - r[1]) * zoom).max(1.0);
        let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        window.paint_quad(fill(bounds, fill_color).border_widths(px(width)).border_color(border));
    };
    if let Some(column) = doc.column.get_untracked()
        && column.page == page
    {
        paint(column.rect, selection_color, accent, 1.0);
    }
    let Some(ui) = try_ui() else { return };
    if let Some(draft) = ui.draft.get_untracked()
        && draft.doc == doc.id
        && draft.page == page
    {
        let r = normalized(draft.start, draft.end);
        let column_tool = view::tool() == Tool::ColumnSelect
            || (view::tool() == Tool::Select && doc.column.get_untracked().is_some());
        if column_tool {
            paint(r, selection_color, accent, 1.0);
        } else {
            let fill_color = Hsla { a: 0.16, ..accent };
            paint(r, fill_color, Hsla { a: 0.95, ..accent }, 1.5);
        }
    }
}

/// Pixels per point to draw a `width` × `height` point area at, given the
/// current on-screen zoom: at least 300 ppi and within the renderer's tile.
fn snapshot_scale(on_screen: f32, width: f32, height: f32) -> f32 {
    on_screen.max(SNAPSHOT_MIN_SCALE).min(SNAPSHOT_MAX_SIDE / width.max(height).max(1.0)).max(0.01)
}

/// Renders `rect` (page view points, top-left origin) to a PNG and returns
/// (png, width_px, height_px, scale).
pub fn render_area_png(
    doc: Doc,
    page: usize,
    rect: [f32; 4],
    scale_override: Option<f32>,
    turned: u16,
) -> Result<(Vec<u8>, u32, u32, f32), String> {
    let pages = doc.pages.get_untracked();
    let info = pages.get(page).ok_or_else(|| "The page no longer exists".to_string())?;
    let x0 = rect[0].clamp(0.0, info.width);
    let y0 = rect[1].clamp(0.0, info.height);
    let x1 = rect[2].clamp(0.0, info.width);
    let y1 = rect[3].clamp(0.0, info.height);
    let w = x1 - x0;
    let h = y1 - y0;
    if w < 0.5 || h < 0.5 {
        return Err("The snapshot area is too small".to_string());
    }
    let on_screen = viewer::layout(doc).map_or(1.0, |l| l.zoom);
    let max_scale = SNAPSHOT_MAX_SIDE / w.max(h).max(1.0);
    let scale = match scale_override {
        Some(s) => s.max(0.01).min(max_scale).min(400.0),
        None => snapshot_scale(on_screen, w, h),
    };
    let tile = Tile {
        x: (x0 * scale).floor().max(0.0) as u32,
        y: (y0 * scale).floor().max(0.0) as u32,
        w: ((w * scale).ceil() as u32).max(1),
        h: ((h * scale).ceil() as u32).max(1),
    };
    if u64::from(tile.w) * u64::from(tile.h) > 64_000_000 {
        return Err("The area is too large at this resolution".to_string());
    }
    let (bytes, config) =
        doc::render_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let mut renderer = PageRenderer::new(bytes, config);
    let out = renderer.render(RenderRequest {
        page,
        kind: RequestKind::Pixels,
        tile: Some(tile),
        scale,
        tag: 0,
        preview: false,
    });
    if let Some(error) = out.error {
        return Err(error);
    }
    let (width, height, rgba) = match turned % 360 {
        0 => (out.width, out.height, out.rgba.to_vec()),
        turned => crate::pages::rotate_rgba(&out.rgba, out.width, out.height, turned),
    };
    let png = pdfcraft_engine::export::encode_png(width, height, &rgba)?;
    Ok((png, width, height, scale))
}

/// Renders `rect` of `page` and copies it to the clipboard; optionally writes
/// the PNG to `path`.
pub fn copy_area(
    doc: Doc,
    page: usize,
    rect: [f32; 4],
    scale: Option<f32>,
    path: Option<&std::path::Path>,
    turned: u16,
) -> Result<Value, String> {
    crate::export::ensure_copying(doc)?;
    let (png, width, height, scale) = render_area_png(doc, page, rect, scale, turned)?;
    let png_len = png.len();
    view::write_image_to_clipboard(png.clone());
    let mut value = json!({
        "page": page + 1,
        "rect": rect,
        "width": width,
        "height": height,
        "scale": scale,
        "png_bytes": png_len,
        "clipboard": true,
    });
    if let Some(path) = path {
        crate::doc::write_atomically(path, &png)?;
        if let Some(map) = value.as_object_mut() {
            map.insert("path".into(), json!(path.display().to_string()));
        }
    }
    Ok(value)
}

pub fn parse_rect_args(args: &Args) -> Result<Option<[f32; 4]>, String> {
    let Some(value) = args.opt::<Value>("rect")? else { return Ok(None) };
    let items = value.as_array().ok_or_else(|| "rect must be [x0, y0, x1, y1] in page points".to_string())?;
    if items.len() != 4 {
        return Err("rect must be [x0, y0, x1, y1] in page points".to_string());
    }
    let mut r = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        r[i] = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())? as f32;
    }
    if !r.iter().all(|v| v.is_finite()) {
        return Err("rect coordinates must be finite numbers".to_string());
    }
    Ok(Some([r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]))
}

pub fn page_from_args(doc: Doc, args: &Args) -> Result<usize, String> {
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec),
        None => Ok(doc.current.get_untracked().min(pages.len() - 1)),
    }
}

/// Registers the snapshot and column-select commands.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("edit.snapshot", "Take a snapshot")
            .category("Edit")
            .description(
                "Drag a rectangle on a page to copy that area to the clipboard as an image; with page and rect renders it directly",
            )
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Area [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .param(Param::number("scale", "Pixels per point (default 300 ppi)").optional())
            .param(Param::number("dpi", "Resolution in dots per inch (alternative to scale)").optional())
            .param(Param::string("path", "Also write the PNG to this path").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let Some(rect) = parse_rect_args(args)? else {
                    crate::board::forget_area();
                    view::set_tool(Tool::Snapshot);
                    toast::info("Drag a rectangle around the area to copy");
                    let mut value = view::json(Some(doc));
                    if let Some(map) = value.as_object_mut() {
                        map.insert("tool".into(), json!("snapshot"));
                    }
                    return Ok(value);
                };
                let page = page_from_args(doc, args)?;
                let scale = match args.opt::<f64>("scale")? {
                    Some(s) if s > 0.0 => Some(s as f32),
                    Some(_) => return Err("scale must be greater than 0".to_string()),
                    None => args.opt::<f64>("dpi")?.map(|dpi| (dpi / 72.0) as f32),
                };
                let path = args.opt::<String>("path")?.map(std::path::PathBuf::from);
                let value = copy_area(doc, page, rect, scale, path.as_deref(), 0)?;
                Ok(value)
            }),
    );
    command::register(
        Command::new("edit.column_select", "Column select")
            .category("Edit")
            .description(
                "Drag a rectangle to select the text inside it (or hold Alt while dragging); with page and rect extracts that column's text",
            )
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Area [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .param(Param::boolean("copy", "Copy the extracted text to the clipboard (default true)").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let Some(rect) = parse_rect_args(args)? else {
                    view::set_tool(Tool::ColumnSelect);
                    let mut value = view::json(Some(doc));
                    if let Some(map) = value.as_object_mut() {
                        map.insert("tool".into(), json!("column-select"));
                    }
                    return Ok(value);
                };
                crate::export::ensure_copying(doc)?;
                let page = page_from_args(doc, args)?;
                let texts = crate::text::ensure_pages_sync(doc, &[page])?;
                let text = &texts[0];
                let glyphs = text.glyphs_in(rect);
                let extracted = if glyphs.is_empty() { String::new() } else { text.column_text(&glyphs) };
                selection::set_column(doc, page, rect);
                let copy = args.opt::<bool>("copy")?.unwrap_or(true);
                if copy && !extracted.is_empty() {
                    view::write_to_clipboard(extracted.clone());
                }
                Ok(json!({
                    "page": page + 1,
                    "rect": rect,
                    "text": extracted,
                    "glyphs": glyphs.len(),
                    "copied": copy && !extracted.is_empty(),
                }))
            }),
    );
}

/// The compact toolbar shown above the page view for Snapshot and Column
/// Select.
pub fn toolbar(doc: Doc) -> impl IntoElement {
    let t = use_theme();
    let tool = view::tool();
    let (label, icon_kind) = match tool {
        Tool::Snapshot if crate::board::wants_area() => {
            ("Drag a rectangle around the area to put on the board", Icon::Crop)
        }
        Tool::Snapshot => ("Drag a rectangle around the area to copy as an image", Icon::Crop),
        _ => ("Drag a rectangle to select its text (Alt-drag also works with Select)", Icon::MousePointer2),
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
        .child(button("snapshot-cancel-tool", "Done", Variant::Ghost).on_click(move |_, _, _| {
            view::set_tool(Tool::Select);
            cancel_draft();
        }))
}
