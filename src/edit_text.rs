//! Edit text & images: boxes around the existing paragraphs and images on a
//! page, an in-place text editor, and image move/resize/replace/delete.
//!
//! The engine owns every edit: text changes go through `Edit::EditTextBlock`
//! (which rewrites the paragraph in its own font when possible and falls back
//! to the engine's substitute fonts otherwise) and image changes through
//! `Edit::EditPageImage`. Both go through [`Doc::apply`], so they are
//! undoable, and all state shown by the UI is mirrored in signals.
//!
//! Page inventories (text blocks and images) are cached per page and
//! generation, and only the visible pages are read while painting. Drag
//! gestures live in a signal and commit one engine edit when the pointer is
//! released; moving the pointer never touches the engine.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use pdfcraft_engine::{
    ArrangeOrder, BlockStyle, DocId, Edit, FontFamily, ImageEdit, ObjectKind, ObjectTarget, PageImage,
    TextAlign, TextBlock,
};
use pdfcraft_render::RenderedPage;
use ripplet::command::{Command, CommandResult, Param};
use ripplet::dialogs::OpenDialog;
use ripplet::gpui::{
    Bounds, Corners, CursorStyle, FontStyle, FontWeight, Hsla, Pixels, RenderImage, TextRun, Window, fill,
    hsla, point, px, size,
};
use ripplet::paint::PixelBuffer;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::annot::{hsla_to_rgb, parse_color, rgb_to_hsla};
use crate::doc::{self, Doc, PageInfo, Workspace, with_document};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// The most faint outlines drawn per page per frame; CAD pages can hold
/// thousands of tiny images. Hit testing still sees all of them.
const MAX_OUTLINES: usize = 250;
/// Size of a resize handle in logical pixels.
const HANDLE: f32 = 8.0;
/// How close a press must be to a handle or edge, in logical pixels.
const HIT: f32 = 8.0;
/// Pointer travel before a press becomes a drag rather than a click.
const DRAG_PX: f32 = 3.0;
/// Smallest image side a resize leaves, in user-space points.
const MIN_IMAGE_SIDE: f64 = 2.0;
/// Most pixels of the page drawn beneath an open paragraph.
const MAX_BENEATH: f32 = 24_000_000.0;
/// Most pages whose inventories are cached; visible pages are only a handful.
const MAX_CACHE_PAGES: usize = 64;

// ===========================================================================
// Mirrored UI state
// ===========================================================================

/// What text block the in-place editor has open.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Editing {
    doc: DocId,
    page: usize,
    block: usize,
}

/// The selected page image.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SelectedImage {
    doc: DocId,
    page: usize,
    index: usize,
}

/// How a drag on the page is changing an object.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GestureKind {
    /// A press on a text block: a release without travel opens the editor, a
    /// drag moves the paragraph.
    Text { block: usize, start_view: [f32; 2], start_user: [f64; 2], original: [f64; 4], moved: bool },
    /// A press inside an image moves it.
    ImageMove { start_user: [f64; 2], original: [f64; 4], moved: bool },
    /// A press on a selected image's corner resizes it, keeping the opposite
    /// corner fixed; the two booleans say which user-space side moves.
    ImageResize { x_high: bool, y_high: bool, start_user: [f64; 2], original: [f64; 4], moved: bool },
}

/// A drag in progress. Its preview is in PDF user space and updated in a
/// signal on every move; the engine is only edited on release.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Gesture {
    doc: DocId,
    page: usize,
    index: Option<usize>,
    kind: GestureKind,
    preview: [f64; 4],
}

/// The original style of the block open in the editor, so only the fields the
/// user changed are sent to the engine.
#[derive(Clone, Debug)]
struct OriginStyle {
    doc: DocId,
    page: usize,
    block: usize,
    text: String,
    size: f64,
    color: [f64; 3],
    bold: bool,
    italic: bool,
    family: FontFamily,
    /// Where its lines are on the page; `None` for turned text.
    fit: Option<Fit>,
}

/// Where a paragraph's lines are drawn, in the page's view space (points from
/// the top left, before the view's own rotation), so the editor can put its
/// text in the same place.
#[derive(Clone, Debug)]
struct Fit {
    /// Left edge of the paragraph and its first line's baseline.
    left: f32,
    baseline: f32,
    /// From one baseline to the next.
    lead: f32,
    /// Each line's text and how wide the page draws it.
    rows: Vec<(String, f32)>,
    /// How wide the text may get before it wraps.
    width: f32,
    /// The font's name in the PDF, without its subset tag.
    font: String,
}

/// The page without the paragraph being edited, to draw the draft on.
#[derive(Clone, PartialEq)]
struct Beneath {
    serial: u64,
    /// Device pixels per point, as bits.
    scale: u32,
    /// `None` while it is drawn, or if it couldn't be.
    image: Option<Arc<RenderImage>>,
}

#[derive(Clone, Copy)]
struct Ui {
    editing: Signal<Option<Editing>>,
    draft: Signal<String>,
    serial: Signal<u64>,
    size: Signal<f32>,
    color: Signal<Hsla>,
    bold: Signal<bool>,
    italic: Signal<bool>,
    family: Signal<u8>,
    align: Signal<u8>,
    color_open: Signal<bool>,
    beneath: Signal<Option<Beneath>>,
    image: Signal<Option<SelectedImage>>,
    gesture: Signal<Option<Gesture>>,
}

/// A cached page inventory and the document look it was read from.
type Cached<T> = (usize, Arc<Vec<T>>);

#[derive(Default)]
struct Cache {
    blocks: HashMap<(DocId, usize), Cached<TextBlock>>,
    images: HashMap<(DocId, usize), Cached<PageImage>>,
}

thread_local! {
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    static ORIGIN: RefCell<Option<OriginStyle>> = const { RefCell::new(None) };
    /// Pictures that may still be in graphics memory.
    static DRAWN: RefCell<Vec<Arc<RenderImage>>> = const { RefCell::new(Vec::new()) };
    static ACTIVE_DOC: RefCell<Option<Doc>> = const { RefCell::new(None) };
}

/// Creates the Edit text tool signals. Call once in the app's root setup.
pub fn init() {
    let ui = Ui {
        editing: signal(None),
        draft: signal(String::new()),
        serial: signal(0u64),
        size: signal(12.0),
        color: signal(hsla(0.0, 0.0, 0.0, 1.0)),
        bold: signal(false),
        italic: signal(false),
        family: signal(0u8),
        align: signal(0u8),
        color_open: signal(false),
        beneath: signal(None),
        image: signal(None),
        gesture: signal(None),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("edit_text::init was not called"))
}

/// Drops a closed document's cached page inventories and transient state.
pub fn forget(id: DocId) {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.blocks.retain(|(doc, _), _| *doc != id);
        cache.images.retain(|(doc, _), _| *doc != id);
    });
    if let Some(ui) = try_ui() {
        if ui.editing.get_untracked().is_some_and(|e| e.doc == id) {
            clear_editing_state(Some(ui));
        }
        if ui.image.get_untracked().is_some_and(|s| s.doc == id) {
            untrack(|| ui.image.set(None));
        }
        if ui.gesture.get_untracked().is_some_and(|g| g.doc == id) {
            untrack(|| ui.gesture.set(None));
        }
    }
    ORIGIN.with(|origin| {
        if origin.borrow().as_ref().is_some_and(|o| o.doc == id) {
            *origin.borrow_mut() = None;
        }
    });
    ACTIVE_DOC.with(|doc| {
        if doc.borrow().is_some_and(|d| d.id == id) {
            *doc.borrow_mut() = None;
        }
    });
}

/// The document changed (an edit, undo, redo or reload): drop page caches
/// and stale selection/editor state. Called from `Doc::sync`.
pub fn on_document_changed(doc: Doc) {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.blocks.retain(|(id, _), _| *id != doc.id);
        cache.images.retain(|(id, _), _| *id != doc.id);
    });
    if let Some(ui) = try_ui() {
        // What is being typed stays while its paragraph does: turning the page
        // or hiding a layer leaves it as it was.
        if ui.editing.get_untracked().is_some_and(|e| e.doc == doc.id) && !still_there(doc) {
            clear_editing_state(Some(ui));
        }
        if ui.image.get_untracked().is_some_and(|s| s.doc == doc.id) {
            untrack(|| ui.image.set(None));
        }
        if ui.gesture.get_untracked().is_some_and(|g| g.doc == doc.id) {
            untrack(|| ui.gesture.set(None));
        }
    }
}

/// Whether the open paragraph is still in the changed document, unchanged. Its
/// place on the page is then read again.
fn still_there(doc: Doc) -> bool {
    ORIGIN.with(|origin| {
        let mut origin = origin.borrow_mut();
        let Some(origin) = origin.as_mut().filter(|o| o.doc == doc.id) else { return false };
        let pages = doc.pages.get_untracked();
        let blocks = blocks_for(doc, doc.look.get_untracked(), origin.page);
        let (Some(info), Some(block)) = (pages.get(origin.page), blocks.get(origin.block)) else {
            return false;
        };
        if block.editor_text != origin.text {
            return false;
        }
        origin.fit = fit_of(doc, origin.page, info, block);
        true
    })
}

fn clear_editing_state(ui: Option<Ui>) {
    if let Some(ui) = ui {
        untrack(|| {
            ui.editing.set(None);
            ui.draft.set(String::new());
            ui.color_open.set(false);
            ui.beneath.set(None);
        });
    }
    ORIGIN.with(|origin| *origin.borrow_mut() = None);
    ACTIVE_DOC.with(|doc| *doc.borrow_mut() = None);
}

/// Commits or drops transient state when the active document changes.
pub fn watch_active(ws: Workspace) {
    WORKSPACE.with(|w| *w.borrow_mut() = Some(ws));
    effect(move || {
        let active = ws.active.get();
        let editing_doc = try_ui().and_then(|ui| ui.editing.get_untracked()).map(|e| e.doc);
        if let Some(editing_doc) = editing_doc
            && Some(editing_doc) != active
        {
            let open = ws.docs.with_untracked(|docs| docs.iter().any(|d| d.id == editing_doc));
            let refused = ACTIVE_DOC.with(|doc| *doc.borrow()).and_then(|doc| commit_text(doc).err());
            match refused {
                // What was typed waits in its document.
                Some(err) if open => _ = toast::error(err),
                _ => clear_editing_state(try_ui()),
            }
        }
        if let Some(ui) = try_ui() {
            if ui.image.get_untracked().is_some_and(|s| Some(s.doc) != active) {
                untrack(|| ui.image.set(None));
            }
            if ui.gesture.get_untracked().is_some_and(|g| Some(g.doc) != active) {
                untrack(|| ui.gesture.set(None));
            }
        }
    });
}

/// Drops selection, drag preview and any open editor when another page tool
/// takes over. An open paragraph is applied first, as clicking away does; if
/// it can't be, the other tool must wait: returns false. One in a document
/// that isn't shown stays there.
pub fn leave_tool() -> bool {
    let shown = WORKSPACE.with(|w| *w.borrow()).and_then(|ws| ws.active.get_untracked());
    let editing = try_ui().and_then(|ui| ui.editing.get_untracked()).map(|e| e.doc);
    if editing.is_some() && editing != shown {
        return true;
    }
    let was_editing = try_ui().is_some_and(|ui| ui.editing.get_untracked().is_some());
    if was_editing
        && let Some(doc) = ACTIVE_DOC.with(|doc| *doc.borrow())
        && let Err(err) = commit_text(doc)
    {
        toast::error(format!("{err}. The text is still open; Escape drops it."));
        return false;
    }
    if let Some(ui) = try_ui() {
        untrack(|| {
            ui.gesture.set(None);
            ui.image.set(None);
            ui.color_open.set(false);
        });
    }
    clear_editing_state(try_ui());
    true
}

/// Read by the page view so selection and gesture changes repaint it.
pub fn paint_tick() {
    if let Some(ui) = try_ui() {
        let _ = ui.editing.get();
        let _ = ui.image.get();
        let _ = ui.gesture.get();
    }
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// Whether the open editor belongs to `doc` and holds a change that isn't
/// applied yet (its text is tracked).
pub fn has_open_edit(doc: Doc) -> bool {
    let Some(ui) = try_ui() else { return false };
    let Some(editing) = ui.editing.get().filter(|e| e.doc == doc.id) else { return false };
    let draft = ui.draft.get();
    ORIGIN.with(|origin| {
        origin.borrow().as_ref().is_some_and(|o| {
            o.doc == editing.doc
                && o.page == editing.page
                && o.block == editing.block
                && (draft != o.text || style_from_signals(ui, o) != BlockStyle::default())
        })
    })
}

/// What applying the open editor would do to `doc`, for a backup.
pub fn draft_edit(doc: Doc) -> Option<Edit> {
    let ui = try_ui()?;
    let editing = ui.editing.get_untracked().filter(|_| untrack(|| has_open_edit(doc)))?;
    let style = ORIGIN.with(|o| o.borrow().as_ref().map(|o| style_from_signals(ui, o)))?;
    let text = ui.draft.get_untracked();
    let style = kept_on_page(doc, editing.page, editing.block, &text, style);
    Some(Edit::EditTextBlock { page: editing.page, block: editing.block, text, style })
}

/// Applies the open editor when it belongs to `doc`, returning whether an
/// edit was made (a no-change editor is closed without an edit). Called before
/// saving so a draft is not left out of the file.
pub fn commit_open(doc: Doc) -> Result<bool, String> {
    let Some(ui) = try_ui() else { return Ok(false) };
    if ui.editing.get_untracked().is_none_or(|e| e.doc != doc.id) {
        return Ok(false);
    }
    Ok(commit_text(doc)?.is_some())
}

/// Whether a text block is open in the in-place editor.
pub fn is_editing() -> bool {
    try_ui().is_some_and(|ui| ui.editing.get_untracked().is_some())
}

/// Whether an image is selected with the Edit text tool.
pub fn has_image_selection() -> bool {
    try_ui().is_some_and(|ui| ui.image.get_untracked().is_some())
}

// ===========================================================================
// Page inventories, derived only for pages actually shown
// ===========================================================================

/// The text blocks of `page`, from the cache, reading the page once per edit
/// generation. Only visible pages are ever asked for.
fn blocks_for(doc: Doc, look: usize, page: usize) -> Arc<Vec<TextBlock>> {
    let key = (doc.id, page);
    if let Some(blocks) = CACHE.with(|cache| {
        cache
            .borrow()
            .blocks
            .get(&key)
            .filter(|(cached_look, _)| *cached_look == look)
            .map(|(_, blocks)| blocks.clone())
    }) {
        return blocks;
    }
    let blocks = with_document(doc.id, |d| d.text_blocks(page)).unwrap_or_default();
    let blocks = Arc::new(blocks);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.blocks.len() >= MAX_CACHE_PAGES {
            cache.blocks.clear();
        }
        cache.blocks.insert(key, (look, blocks.clone()));
    });
    blocks
}

/// The page images (including grouped Form artwork) of `page`, cached like
/// [`blocks_for`].
fn images_for(doc: Doc, look: usize, page: usize) -> Arc<Vec<PageImage>> {
    let key = (doc.id, page);
    if let Some(images) = CACHE.with(|cache| {
        cache
            .borrow()
            .images
            .get(&key)
            .filter(|(cached_look, _)| *cached_look == look)
            .map(|(_, images)| images.clone())
    }) {
        return images;
    }
    let images = with_document(doc.id, |d| d.page_images(page)).unwrap_or_default();
    let images = Arc::new(images);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.images.len() >= MAX_CACHE_PAGES {
            cache.images.clear();
        }
        cache.images.insert(key, (look, images.clone()));
    });
    images
}

// ===========================================================================
// Geometry helpers
// ===========================================================================

/// A user-space rectangle normalized to increasing sides.
fn normalize_rect(r: [f64; 4]) -> [f64; 4] {
    [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
}

/// A user-space rectangle as a rectangle in the page's displayed orientation
/// (points, top-left origin, after the page's `/Rotate`, before view rotation).
fn user_rect_view(info: &PageInfo, r: [f64; 4]) -> [f32; 4] {
    let r = normalize_rect(r);
    let corners = [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]];
    let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for [x, y] in corners {
        let [vx, vy] = info.user_to_view(x as f32, y as f32);
        out[0] = out[0].min(vx);
        out[1] = out[1].min(vy);
        out[2] = out[2].max(vx);
        out[3] = out[3].max(vy);
    }
    out
}

/// A rectangle in the page's view orientation (after view rotation).
fn view_rect_rotated(info: &PageInfo, r: [f32; 4], rotation: u16) -> [f32; 4] {
    viewer::rotate_rect(r, info.width, info.height, rotation)
}

/// A user-space point in the view's final orientation (after page and view
/// rotation).
fn user_point_view(info: &PageInfo, x: f64, y: f64, rotation: u16) -> [f32; 2] {
    let [vx, vy] = info.user_to_view(x as f32, y as f32);
    let (rx, ry) = viewer::rotate_point(vx, vy, info.width, info.height, rotation);
    [rx, ry]
}

/// A user-space rectangle as screen coordinates relative to the page view
/// (after the view's rotation, zoom and scroll).
fn user_rect_screen(
    layout: &Layout,
    page: usize,
    info: &PageInfo,
    r: [f64; 4],
    scroll: (f32, f32),
) -> Option<[f32; 4]> {
    let page_rect = *layout.rects.get(page)?;
    let rotated = view_rect_rotated(info, user_rect_view(info, r), layout.rotation);
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    Some([
        page_rect[0] + rotated[0] * zoom - scroll.0,
        page_rect[1] + rotated[1] * zoom - scroll.1,
        page_rect[0] + rotated[2] * zoom - scroll.0,
        page_rect[1] + rotated[3] * zoom - scroll.1,
    ])
}

/// A user-space rectangle in screen coordinates on a painted page.
fn user_rect_painted(
    info: &PageInfo,
    r: [f64; 4],
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
) -> [f32; 4] {
    let rotated = view_rect_rotated(info, user_rect_view(info, r), rotation);
    let ox = f32::from(page_bounds.origin.x);
    let oy = f32::from(page_bounds.origin.y);
    [ox + rotated[0] * zoom, oy + rotated[1] * zoom, ox + rotated[2] * zoom, oy + rotated[3] * zoom]
}

/// Source family guessed from a PDF font name, as PdfCraft's editor does.
fn source_family(base_font: &str) -> FontFamily {
    let name = base_font.to_ascii_lowercase();
    if ["courier", "mono", "consolas", "menlo", "monaco", "lucida console"].iter().any(|s| name.contains(s)) {
        FontFamily::Courier
    } else if !name.contains("sans")
        && ["times", "serif", "roman", "cambria", "georgia", "palatino", "garamond"]
            .iter()
            .any(|s| name.contains(s))
    {
        FontFamily::Times
    } else {
        FontFamily::Helvetica
    }
}

fn parse_family(name: &str) -> Result<FontFamily, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "helvetica" | "sans" | "arial" => Ok(FontFamily::Helvetica),
        "times" | "serif" | "roman" => Ok(FontFamily::Times),
        "courier" | "mono" | "monospace" => Ok(FontFamily::Courier),
        _ => Err(format!("unknown font family `{name}` (use helvetica, times or courier)")),
    }
}

fn family_label(family: FontFamily) -> &'static str {
    match family {
        FontFamily::Helvetica => "helvetica",
        FontFamily::Times => "times",
        FontFamily::Courier => "courier",
    }
}

fn parse_align(name: &str) -> Result<TextAlign, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(TextAlign::Left),
        "center" | "centre" => Ok(TextAlign::Center),
        "right" => Ok(TextAlign::Right),
        "justify" | "justified" => Ok(TextAlign::Justify),
        _ => Err(format!("unknown alignment `{name}` (use left, center, right or justify)")),
    }
}

fn align_label(align: TextAlign) -> &'static str {
    match align {
        TextAlign::Left => "left",
        TextAlign::Center => "center",
        TextAlign::Right => "right",
        TextAlign::Justify => "justify",
    }
}

fn color_json(color: [f64; 3]) -> Value {
    json!(color)
}

fn rect_json(r: [f64; 4]) -> Value {
    json!(r)
}

fn block_json(index: usize, block: &TextBlock, info: Option<&PageInfo>) -> Value {
    let mut value = json!({
        "index": index,
        "text": block.text,
        "editor_text": block.editor_text,
        "rect": rect_json(block.rect),
        "font": block.base_font,
        "family": family_label(source_family(&block.base_font)),
        "size": block.size,
        "bold": block.bold,
        "italic": block.italic,
        "color": color_json(block.color),
        "rotation": block.rotation,
        "lines": block.lines.len(),
        "rows": block.rows.len(),
        "invisible": block.invisible,
        "clips": block.clips,
        "editable": !block.clips,
    });
    if let Some(info) = info
        && let Value::Object(map) = &mut value
    {
        map.insert("view_rect".into(), json!(user_rect_view(info, block.rect)));
    }
    value
}

fn image_json(index: usize, image: &PageImage, info: Option<&PageInfo>) -> Value {
    let mut value = json!({
        "index": index,
        "rect": rect_json(image.rect),
        "visible_rect": image.visible_rect.map(rect_json),
        "matrix": image.matrix,
        "name": image.name,
        "width": image.width,
        "height": image.height,
        "is_form": image.is_form,
        "kind": if image.is_form { "form" } else { "image" },
        "cropped": image.has_editor_crop(),
    });
    if let Some(info) = info
        && let Value::Object(map) = &mut value
    {
        map.insert("view_rect".into(), json!(user_rect_view(info, image.visible_rect.unwrap_or(image.rect))));
    }
    value
}

/// The page and its facts for a command's optional `page` argument.
fn page_arg(doc: Doc, args: &Args) -> Result<(usize, PageInfo), String> {
    let pages = doc.pages.get_untracked();
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len().saturating_sub(1)),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The document has no pages".to_string())?;
    Ok((page, info))
}

fn parse_index(value: Option<Value>, what: &str) -> Result<Option<usize>, String> {
    let Some(value) = value else { return Ok(None) };
    let n = match value {
        Value::Number(number) => number
            .as_u64()
            .map(|n| n as usize)
            .or_else(|| number.as_i64().filter(|n| *n >= 0).map(|n| n as usize)),
        Value::String(text) => text.trim().parse::<usize>().ok(),
        _ => None,
    };
    n.map(Some).ok_or_else(|| format!("{what} must be a non-negative whole-number index"))
}

fn parse_rect_user(value: &Value, what: &str) -> Result<[f64; 4], String> {
    let items = value.as_array().ok_or_else(|| format!("{what} must be [x0, y0, x1, y1] in page points"))?;
    if items.len() != 4 {
        return Err(format!("{what} must be [x0, y0, x1, y1] in page points"));
    }
    let mut r = [0.0f64; 4];
    for (i, item) in items.iter().enumerate() {
        r[i] = item.as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))?;
    }
    if !r.iter().all(|v| v.is_finite()) {
        return Err(format!("{what} coordinates must be finite"));
    }
    let r = normalize_rect(r);
    if r[2] - r[0] < 0.5 || r[3] - r[1] < 0.5 {
        return Err(format!("{what} is too small"));
    }
    Ok(r)
}

fn parse_point_user(value: &Value, what: &str) -> Result<[f64; 2], String> {
    let items = value.as_array().ok_or_else(|| format!("{what} must be [x, y] in page points"))?;
    if items.len() != 2 {
        return Err(format!("{what} must be [x, y] in page points"));
    }
    let x = items[0].as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))?;
    let y = items[1].as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))?;
    if !x.is_finite() || !y.is_finite() {
        return Err(format!("{what} coordinates must be finite"));
    }
    Ok([x, y])
}

/// A user-space point inside an image's visible area.
fn image_contains(image: &PageImage, point: [f64; 2]) -> bool {
    if image.contains(point) {
        return true;
    }
    image.visible_rect.is_none() && {
        let r = image.rect;
        point[0] >= r[0] && point[0] <= r[2] && point[1] >= r[1] && point[1] <= r[3]
    }
}

/// The view-space corners of a user-space rectangle, top-left clockwise after
/// the view's rotation.
fn rect_view_corners(info: &PageInfo, rect: [f64; 4], rotation: u16) -> [[f32; 2]; 4] {
    let r = normalize_rect(rect);
    [
        user_point_view(info, r[0], r[3], rotation),
        user_point_view(info, r[2], r[3], rotation),
        user_point_view(info, r[2], r[1], rotation),
        user_point_view(info, r[0], r[1], rotation),
    ]
}

/// Which corner of `rect` is at final-view point `at`, if near it.
fn image_corner_at(
    info: &PageInfo,
    rect: [f64; 4],
    rotation: u16,
    at: [f32; 2],
    radius: f32,
) -> Option<usize> {
    rect_view_corners(info, rect, rotation)
        .iter()
        .enumerate()
        .filter(|(_, c)| (c[0] - at[0]).hypot(c[1] - at[1]) <= radius)
        .min_by(|a, b| {
            let da = (a.1[0] - at[0]).hypot(a.1[1] - at[1]);
            let db = (b.1[0] - at[0]).hypot(b.1[1] - at[1]);
            da.total_cmp(&db)
        })
        .map(|(i, _)| i)
}

/// For a corner index in [`rect_view_corners`] order (user top-left, top-right,
/// bottom-right, bottom-left), whether that corner is on the high side of the
/// user-space rectangle's x and y.
fn corner_sides(corner: usize) -> (bool, bool) {
    match corner {
        0 => (false, true),
        1 => (true, true),
        2 => (true, false),
        _ => (false, false),
    }
}

// ===========================================================================
// Painting boxes, frames and drag previews
// ===========================================================================

fn paint_outline(window: &mut Window, x: f32, y: f32, w: f32, h: f32, color: Hsla, line: f32) {
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return;
    }
    let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    window.paint_quad(fill(bounds, Hsla { a: 0.0, ..color }).border_widths(px(line)).border_color(color));
}

fn paint_handles(window: &mut Window, r: [f32; 4], color: Hsla) {
    let white = hsla(0.0, 0.0, 1.0, 0.96);
    for (cx, cy) in [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])] {
        let b =
            Bounds::new(point(px(cx - HANDLE / 2.0), px(cy - HANDLE / 2.0)), size(px(HANDLE), px(HANDLE)));
        window.paint_quad(fill(b, white).border_widths(px(1.5)).border_color(color));
    }
}

/// Paints the edit boxes on one painted page: faint outlines for every
/// editable paragraph and image, the selected image's frame and handles, the
/// open paragraph's frame, and a live drag preview.
#[allow(clippy::too_many_arguments)]
pub fn paint_page(
    window: &mut Window,
    doc: Doc,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    accent: Hsla,
    active: bool,
) {
    if !active {
        return;
    }
    let Some(ui) = try_ui() else { return };
    let look = doc.look.get_untracked();
    let editing = ui.editing.get_untracked().filter(|e| e.doc == doc.id && e.page == page);
    let selected = ui.image.get_untracked().filter(|s| s.doc == doc.id && s.page == page);
    let gesture = ui.gesture.get_untracked().filter(|g| g.doc == doc.id && g.page == page);

    let blocks = blocks_for(doc, look, page);
    let open_block = editing.map(|e| e.block);
    let mut drawn = 0usize;
    for (index, block) in blocks.iter().enumerate() {
        if Some(index) == open_block {
            continue;
        }
        if drawn >= MAX_OUTLINES {
            break;
        }
        drawn += 1;
        let r = user_rect_painted(info, block.rect, page_bounds, zoom, rotation);
        if block.clips {
            paint_outline(window, r[0], r[1], r[2] - r[0], r[3] - r[1], Hsla { a: 0.25, ..accent }, 1.0);
        } else {
            paint_outline(window, r[0], r[1], r[2] - r[0], r[3] - r[1], Hsla { a: 0.55, ..accent }, 1.0);
        }
    }
    let images = images_for(doc, look, page);
    let mut drawn = 0usize;
    for (index, image) in images.iter().enumerate() {
        if selected.is_some_and(|s| s.index == index) {
            continue;
        }
        if drawn >= MAX_OUTLINES {
            break;
        }
        drawn += 1;
        let r = user_rect_painted(info, image.rect, page_bounds, zoom, rotation);
        paint_outline(window, r[0], r[1], r[2] - r[0], r[3] - r[1], Hsla { a: 0.45, ..accent }, 1.0);
    }

    let frame = if let Some(gesture) = gesture {
        match gesture.kind {
            GestureKind::Text { .. } => {
                let preview = user_rect_painted(info, gesture.preview, page_bounds, zoom, rotation);
                paint_outline(
                    window,
                    preview[0],
                    preview[1],
                    preview[2] - preview[0],
                    preview[3] - preview[1],
                    accent,
                    2.0,
                );
                None
            }
            GestureKind::ImageMove { .. } | GestureKind::ImageResize { .. } => {
                let preview = user_rect_painted(info, gesture.preview, page_bounds, zoom, rotation);
                paint_outline(
                    window,
                    preview[0],
                    preview[1],
                    preview[2] - preview[0],
                    preview[3] - preview[1],
                    accent,
                    2.0,
                );
                Some(preview)
            }
        }
    } else if let Some(sel) = selected
        && let Some(image) = images.get(sel.index)
    {
        let r = user_rect_painted(info, image.rect, page_bounds, zoom, rotation);
        paint_outline(window, r[0], r[1], r[2] - r[0], r[3] - r[1], accent, 2.0);
        Some(r)
    } else {
        None
    };
    if let Some(r) = frame {
        paint_handles(window, r, accent);
    }
}

// ===========================================================================
// On-page text editor overlay
// ===========================================================================

/// Where `block`'s lines are, for text that runs left to right on the page as
/// it is shown; turned text has no fit.
fn fit_of(doc: Doc, page: usize, info: &PageInfo, block: &TextBlock) -> Option<Fit> {
    let lines = with_document(doc.id, |d| d.text_lines(page))?;
    let first = lines.get(*block.rows.first()?.first()?)?;
    let to_view = |p: [f64; 2]| info.user_to_view(p[0] as f32, p[1] as f32);
    // One point along the baseline must go one point to the right.
    let (sin, cos) = block.rotation.to_radians().sin_cos();
    let (a, b) = (to_view(first.baseline()), to_view([first.baseline()[0] + cos, first.baseline()[1] + sin]));
    if b[0] - a[0] < 0.99 {
        return None;
    }
    let rects: Vec<[f32; 4]> = block
        .rows
        .iter()
        .filter_map(|row| {
            let rects = row.iter().filter_map(|&i| Some(user_rect_view(info, lines.get(i)?.rect)));
            rects.reduce(|a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])])
        })
        .collect();
    let (top, bottom) = (rects.first()?, rects.last()?);
    let middle = |r: &[f32; 4]| (r[1] + r[3]) / 2.0;
    let lead = if rects.len() > 1 {
        (middle(bottom) - middle(top)) / (rects.len() - 1) as f32
    } else {
        first.wrap_leading() as f32
    };
    let whole = user_rect_view(info, block.rect);
    let rows = block.editor_text.split('\n').zip(&rects).map(|(text, r)| (text.to_string(), r[2] - r[0]));
    let width = match block.rows.len() {
        1 => room(doc, page, info) - whole[0],
        _ => 0.0,
    };
    Some(Fit {
        left: whole[0],
        baseline: a[1],
        lead: if lead > 1.0 { lead } else { block.size as f32 * 1.2 },
        rows: rows.collect(),
        width: width.max(whole[2] - whole[0]),
        font: block.base_font.split_once('+').map_or(block.base_font.as_str(), |(_, name)| name).to_string(),
    })
}

/// How far right text may go on `page`, in view space: as far as its other
/// text does, or up to a margin as wide as the left one. Pages printed from a
/// browser cut off whatever is drawn beyond their margins.
fn room(doc: Doc, page: usize, info: &PageInfo) -> f32 {
    let blocks = blocks_for(doc, doc.look.get_untracked(), page);
    let rects =
        blocks.iter().map(|b| user_rect_view(info, b.rect)).filter(|r| r[2] > 0.0 && r[0] < info.width);
    let (left, right) = rects.fold((info.width, 0.0f32), |(l, r), b| (l.min(b[0]), r.max(b[2])));
    right.max(info.width - left.max(0.0)).min(info.width)
}

/// `style` with a width when one line of text would otherwise run past the
/// page's margin: it wraps there instead.
fn kept_on_page(doc: Doc, page: usize, index: usize, text: &str, style: BlockStyle) -> BlockStyle {
    let pages = doc.pages.get_untracked();
    let blocks = blocks_for(doc, doc.look.get_untracked(), page);
    let (Some(info), Some(block)) = (pages.get(page), blocks.get(index)) else { return style };
    if style.width.is_some() || block.rows.len() != 1 || fit_of(doc, page, info, block).is_none() {
        return style;
    }
    let Some(drawn) = drawn_at(doc, page, index, text, &style) else { return style };
    let (before, drawn) = (user_rect_view(info, block.rect), user_rect_view(info, drawn));
    let left = before[0] + style.offset.map_or(0.0, |_| drawn[0] - before[0]);
    let width = room(doc, page, info) - left;
    // What is seen may be larger than the page's own units.
    let unit = crate::measure::user_unit(doc, page) as f32;
    // Centred and right-aligned text grows to the left as well: that is the engine's to place.
    if drawn[2] - left <= width + 0.5 || drawn[0] < left - 0.5 || width < block.size as f32 * unit * 2.0 {
        return style;
    }
    BlockStyle { width: Some(f64::from(width / unit)), ..style }
}

/// Where a paragraph would be drawn with this text and style, in user space.
fn drawn_at(doc: Doc, page: usize, index: usize, text: &str, style: &BlockStyle) -> Option<[f64; 4]> {
    with_document(doc.id, |d| d.text_edit_layout(page, index, text, style))?.ok()?.draft_rect
}

/// Rewrites one paragraph, keeping it on the page, and says so if it then
/// covers text it didn't cover before. Returns the style used.
fn apply_text(
    doc: Doc,
    page: usize,
    index: usize,
    text: &str,
    style: BlockStyle,
) -> Result<BlockStyle, String> {
    let style = kept_on_page(doc, page, index, text, style);
    let blocks = blocks_for(doc, doc.look.get_untracked(), page);
    let after = drawn_at(doc, page, index, text, &style).filter(|_| !text.trim().is_empty());
    let covering = after.zip(blocks.get(index)).is_some_and(|(after, block)| {
        let others = blocks.iter().enumerate().filter(|(i, _)| *i != index);
        others.into_iter().any(|(_, o)| covers(after, o.rect) && !covers(block.rect, o.rect))
    });
    doc.apply(Edit::EditTextBlock { page, block: index, text: text.to_string(), style: style.clone() })?;
    if covering {
        toast::info("The text now covers other text. Drag it, or make it smaller.");
    }
    Ok(style)
}

/// Whether two paragraphs' boxes overlap by more than a touch.
fn covers(a: [f64; 4], b: [f64; 4]) -> bool {
    a[2].min(b[2]) - a[0].max(b[0]) > 1.0 && a[3].min(b[3]) - a[1].max(b[1]) > 2.0
}

/// The installed font closest to a PDF font's name: the same one if it is
/// there, otherwise one drawn to the same widths.
fn installed_font(name: &str, class: FontFamily, window: &Window) -> SharedString {
    thread_local! {
        static FOUND: RefCell<HashMap<(String, &'static str), SharedString>> = RefCell::default();
    }
    let key = (name.to_string(), family_label(class));
    if let Some(found) = FOUND.with(|f| f.borrow().get(&key).cloned()) {
        return found;
    }
    let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let mut wanted = Vec::new();
    if !name.is_empty() {
        let family = plain(name.split(['-', ',']).next().unwrap_or(name));
        wanted.push(family.trim_end_matches("mt").trim_end_matches("ps").to_string());
        wanted.push(family);
    }
    wanted.extend(
        match class {
            FontFamily::Helvetica => ["arial", "liberationsans", "helvetica", "arimo"],
            FontFamily::Times => ["timesnewroman", "liberationserif", "times", "tinos"],
            FontFamily::Courier => ["couriernew", "liberationmono", "courier", "cousine"],
        }
        .map(String::from),
    );
    let names = window.text_system().all_font_names();
    let found = wanted.iter().find_map(|w| names.iter().find(|n| plain(n) == *w)).cloned();
    let found = SharedString::from(found.unwrap_or_else(|| ".SystemUIFont".into()));
    FOUND.with(|f| f.borrow_mut().insert(key, found.clone()));
    found
}

/// The weight a PDF font's name tells, for bold text.
fn weight_of(name: &str, bold: bool) -> FontWeight {
    let name = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    match bold {
        true if has(&["black", "heavy"]) => FontWeight::BLACK,
        true if has(&["extrabold", "ultrabold"]) => FontWeight::EXTRA_BOLD,
        true if has(&["semibold", "demi"]) => FontWeight::SEMIBOLD,
        true => FontWeight::BOLD,
        false if has(&["medium"]) => FontWeight::MEDIUM,
        false if has(&["light"]) => FontWeight::LIGHT,
        false => FontWeight::NORMAL,
    }
}

/// Frees the graphics memory of pictures that aren't shown any more.
fn drop_unused(ui: Ui, window: &mut Window) {
    let used = ui.beneath.with_untracked(|b| b.as_ref().and_then(|b| b.image.clone()));
    let is_used = |i: &Arc<RenderImage>| used.as_ref().is_some_and(|u| Arc::ptr_eq(u, i));
    DRAWN.with(|d| {
        d.borrow_mut().retain(|image| {
            let keep = is_used(image);
            if !keep {
                let _ = window.drop_image(image.clone());
            }
            keep
        })
    });
}

/// The picture to paint, remembered for [`drop_unused`].
fn shown(pixels: PixelBuffer) -> Arc<RenderImage> {
    let image = pixels.into_image();
    DRAWN.with(|d| d.borrow_mut().push(image.clone()));
    image
}

/// Draws the page without the open paragraph, off the UI thread, unless that
/// is done or under way at this scale.
fn prepare_beneath(doc: Doc, editing: Editing, scale: f32) {
    let ui = ui();
    let serial = ui.serial.get_untracked();
    let had = ui.beneath.get_untracked().filter(|b| b.serial == serial);
    if had.as_ref().is_some_and(|b| b.scale == scale.to_bits()) {
        return;
    }
    // The picture at the old zoom stands in until the new one is there.
    let image = had.and_then(|b| b.image);
    spawn_local(async move {
        let wanted = |b: &Beneath| b.serial == serial && b.scale == scale.to_bits();
        if ui.editing.get_untracked() != Some(editing)
            || ui.serial.get_untracked() != serial
            || ui.beneath.get_untracked().as_ref().is_some_and(wanted)
        {
            return;
        }
        ui.beneath.set(Some(Beneath { serial, scale: scale.to_bits(), image }));
        let made = with_document(doc.id, |d| d.text_edit_preview(editing.page, editing.block));
        let Some(Ok(made)) = made else { return };
        let page = spawn_background(async move { made.render_background(scale) }).await;
        let Ok(RenderedPage { width, height, rgba, .. }) = page else { return };
        let Some(pixels) = PixelBuffer::from_rgba(width, height, rgba.to_vec()) else { return };
        if ui.beneath.get_untracked().as_ref().is_some_and(wanted) {
            ui.beneath.set(Some(Beneath { serial, scale: scale.to_bits(), image: Some(shown(pixels)) }));
        }
    })
    .detach();
}

/// The in-place editor over the text block open for editing. Until something
/// is changed the page's own text stays in view, with only a cursor added;
/// then the paragraph is lifted off the page and the draft is drawn in its
/// place, on the same baseline.
pub fn overlay(doc: Doc, layout: &Layout, scroll: (f32, f32), window: &mut Window) -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    drop_unused(ui, window);
    let Some(editing) = ui.editing.get() else { return div().into_any_element() };
    if editing.doc != doc.id {
        return div().into_any_element();
    }
    let look = doc.look.get();
    let pages = doc.pages.get();
    let Some(info) = pages.get(editing.page) else { return div().into_any_element() };
    let blocks = blocks_for(doc, look, editing.page);
    let Some(block) = blocks.get(editing.block) else { return div().into_any_element() };
    let Some(rect) = user_rect_screen(layout, editing.page, info, block.rect, scroll) else {
        return div().into_any_element();
    };
    let Some(origin) = ORIGIN.with(|o| o.borrow().clone()) else { return div().into_any_element() };
    match origin.fit.clone().filter(|_| layout.rotation == 0) {
        Some(fit) => in_place(doc, ui, editing, &origin, &fit, layout, rect, scroll, window),
        None => {
            boxed(ui, crate::measure::user_unit(doc, editing.page) as f32, layout, rect, block.rows.len() > 1)
        }
    }
}

/// The editor for upright text: the draft exactly where the page has it.
#[allow(clippy::too_many_arguments)]
fn in_place(
    doc: Doc,
    ui: Ui,
    editing: Editing,
    origin: &OriginStyle,
    fit: &Fit,
    layout: &Layout,
    rect: [f32; 4],
    scroll: (f32, f32),
    window: &mut Window,
) -> AnyElement {
    let t = use_theme();
    let serial = ui.serial.get();
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let page = layout.rects[editing.page];
    let (page_x, page_y) = (page[0] - scroll.0, page[1] - scroll.1);
    let draft = ui.draft.get();
    let (points, bold, italic, family) = (ui.size.get(), ui.bold.get(), ui.italic.get(), ui.family.get());
    let (color, align) = (ui.color.get(), ui.align.get());
    let changed = draft != origin.text || style_from_signals(ui, origin) != BlockStyle::default();
    // Sharp up to a size that is safe to draw whole; softer beyond.
    let most = (MAX_BENEATH / (page[2] * page[3]).max(1.0)).sqrt() * zoom;
    prepare_beneath(doc, editing, (zoom * window.scale_factor()).min(most));

    // The page's font, or the nearest there is, set as wide as the page sets it.
    let own = family == 0 && italic == origin.italic;
    let font = ripplet::gpui::Font {
        weight: weight_of(&fit.font, bold),
        style: if italic { FontStyle::Italic } else { FontStyle::Normal },
        ..ripplet::gpui::font(match family_choice(family) {
            Some(class) => installed_font("", class, window),
            None => installed_font(if own { &fit.font } else { "" }, origin.family, window),
        })
    };
    let run = |len| TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let text_system = window.text_system().clone();
    let unit = crate::measure::user_unit(doc, editing.page) as f32;
    let mut font_px = points.max(1.0) * unit * zoom;
    if own && bold == origin.bold {
        let measure = px(origin.size as f32 * unit);
        // Justified lines are stretched: the least stretched one tells.
        let wider =
            fit.rows.iter().filter(|(text, _)| text.trim().chars().count() > 2).map(|(text, drawn)| {
                let text = SharedString::from(text.trim().to_string());
                let width = text_system.shape_line(text.clone(), measure, &[run(text.len())], None).width();
                drawn / f32::from(width).max(1.0)
            });
        let wider = wider.fold(f32::INFINITY, f32::min);
        if wider.is_finite() {
            font_px *= wider.clamp(0.85, 1.15);
        }
    }
    // GPUI sets lines a whole number of pixels apart.
    let lead = (fit.lead * points / (origin.size as f32).max(1.0) * zoom).round().max(1.0);
    let to_baseline = f32::from(ripplet::first_baseline(&font, px(font_px), px(lead), window));
    // Half an em over, so that lines the page has whole don't wrap here.
    let width = fit.width * zoom + if fit.rows.len() > 1 { font_px * 0.5 } else { 1.0 };
    let (left, top) = (page_x + fit.left * zoom, page_y + fit.baseline * zoom - to_baseline);

    let beneath = ui.beneath.get().filter(|b| b.serial == serial).and_then(|b| b.image);
    let shown = changed && beneath.is_some();
    let backing = beneath.filter(|_| changed).map(|image| {
        // Only the paragraph's own place, a little over for what sticks out of its box.
        let over = font_px * 0.3;
        let (x, y) = (rect[0] - over, rect[1] - over);
        let (w, h) = (rect[2] - rect[0] + over * 2.0, rect[3] - rect[1] + over * 2.0);
        let whole = (page[2], page[3]);
        div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h)).overflow_hidden().child(
            ripplet::gpui::canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let at = bounds.origin + point(px(page_x - x), px(page_y - y));
                    let page = Bounds::new(at, size(px(whole.0), px(whole.1)));
                    let _ = window.paint_image(page, page, Corners::default(), image, 0, false);
                },
            )
            .size_full(),
        )
    });
    let selector = format!("edit-text-editor-{serial}");
    let text = div()
        .id(("edit-text-editor-wrap", serial as usize))
        .debug_selector(move || selector.clone())
        .occlude()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .child(
            text_area(ui.draft)
                .key(SharedString::from(format!("edit-text-input-{serial}")))
                .autofocus()
                .in_place()
                .font(font)
                .text_size(px(font_px))
                .line_height(px(lead))
                // Until something changes, the page's own text is what is seen.
                .text_color(if shown { color } else { Hsla { a: 0.0, ..color } })
                .text_align(match align {
                    2 => ripplet::gpui::TextAlign::Center,
                    3 => ripplet::gpui::TextAlign::Right,
                    _ => ripplet::gpui::TextAlign::Left,
                })
                .on_submit(move |_| command::trigger("edit.edit-text.apply", Args::new())),
        );
    div()
        .absolute()
        .inset_0()
        .children(backing)
        .child(
            // What is being edited, marked beside the text rather than around it.
            div()
                .absolute()
                .left(px(left - 6.0))
                .top(px(rect[1]))
                .w(px(2.0))
                .h(px((rect[3] - rect[1]).max(lead * 0.8)))
                .rounded(px(1.0))
                .bg(t.accent),
        )
        .child(text)
        .into_any_element()
}

/// The editor for text that is turned, as a plain box over it.
fn boxed(ui: Ui, unit: f32, layout: &Layout, rect: [f32; 4], multiline: bool) -> AnyElement {
    let t = use_theme();
    let serial = ui.serial.get();
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let font_px = (ui.size.get().max(1.0) * unit * zoom).clamp(6.0, 300.0);
    let w = (rect[2] - rect[0]).max(font_px * 4.0).max(120.0);
    let h = (rect[3] - rect[1]).max(font_px * 1.2 + 8.0).max(28.0);
    let selector = format!("edit-text-editor-{serial}");
    div()
        .id(("edit-text-editor-wrap", serial as usize))
        .debug_selector(move || selector.clone())
        .occlude()
        .absolute()
        .left(px(rect[0]))
        .top(px(rect[1]))
        .w(px(w))
        .min_h(px(h))
        .p(px(2.0))
        .flex()
        .flex_col()
        .rounded(px(2.0))
        .border_1()
        .border_color(t.accent)
        .bg(t.surface)
        .shadow_sm()
        .child(
            text_area(ui.draft)
                .key(SharedString::from(format!("edit-text-input-{serial}")))
                .autofocus()
                .bare()
                .rows(if multiline { 2 } else { 1 }, 24)
                .text_size(px(font_px))
                .placeholder("Edit text")
                .on_submit(move |_| command::trigger("edit.edit-text.apply", Args::new())),
        )
        .into_any_element()
}

// ===========================================================================
// Open / commit text editing
// ===========================================================================

fn origin_look(block: &TextBlock) -> (f64, [f64; 3], bool, bool, FontFamily) {
    let family = source_family(&block.base_font);
    let name = block.base_font.to_ascii_lowercase();
    let bold = block.bold || ["bold", "black", "heavy", "semibold", "demi"].iter().any(|s| name.contains(s));
    let italic = block.italic || ["italic", "oblique", "slanted"].iter().any(|s| name.contains(s));
    (block.size, block.color, bold, italic, family)
}

/// Opens the in-place editor on `block` of `page`.
fn open_editor(doc: Doc, page: usize, block_index: usize) -> Result<Value, String> {
    ensure_editable(doc)?;
    let look = doc.look.get_untracked();
    let blocks = blocks_for(doc, look, page);
    let block = blocks.get(block_index).ok_or_else(|| "The text block no longer exists".to_string())?;
    if block.clips {
        return Err("This text is drawn as a clipping mask for the artwork behind it, so it can't be edited"
            .to_string());
    }
    view::set_tool(Tool::EditText);
    let (size, color, bold, italic, family) = origin_look(block);
    let ui = ui();
    let text = block.editor_text.clone();
    let fit = doc.pages.get_untracked().get(page).and_then(|info| fit_of(doc, page, info, block));
    if ui.editing.get_untracked().is_some_and(|open| open.doc != doc.id) {
        return Err(waits_elsewhere());
    }
    ORIGIN.with(|origin| {
        *origin.borrow_mut() = Some(OriginStyle {
            doc: doc.id,
            page,
            block: block_index,
            text: text.clone(),
            size,
            color,
            bold,
            italic,
            family,
            fit,
        });
    });
    ACTIVE_DOC.with(|active| *active.borrow_mut() = Some(doc));
    untrack(|| {
        ui.editing.set(Some(Editing { doc: doc.id, page, block: block_index }));
        ui.draft.set(text);
        ui.size.set(size.clamp(1.0, 500.0) as f32);
        ui.color.set(rgb_to_hsla(color));
        ui.bold.set(bold);
        ui.italic.set(italic);
        ui.family.set(0);
        ui.align.set(0);
        ui.color_open.set(false);
        ui.beneath.set(None);
        ui.image.set(None);
        ui.gesture.set(None);
        ui.serial.update(|n| *n += 1);
    });
    Ok(json!({
        "editing": true,
        "page": page + 1,
        "block": block_index,
        "text": block.text,
        "size": size,
        "color": color,
        "bold": bold,
        "italic": italic,
        "family": family_label(family),
    }))
}

fn family_choice(code: u8) -> Option<FontFamily> {
    match code {
        1 => Some(FontFamily::Helvetica),
        2 => Some(FontFamily::Times),
        3 => Some(FontFamily::Courier),
        _ => None,
    }
}

/// Builds the style for the open editor from its signals and original look.
fn style_from_signals(ui: Ui, origin: &OriginStyle) -> BlockStyle {
    let mut style = BlockStyle::default();
    let size = f64::from(ui.size.get_untracked()).clamp(1.0, 500.0);
    // The field holds 1 to 500: larger text left alone keeps its size.
    if (size - origin.size.clamp(1.0, 500.0)).abs() > 0.01 {
        style.size = Some(size);
    }
    let color = hsla_to_rgb(ui.color.get_untracked());
    if color.iter().zip(origin.color).any(|(a, b)| (a - b).abs() > 0.002) {
        style.color = Some(color);
    }
    let bold = ui.bold.get_untracked();
    let italic = ui.italic.get_untracked();
    if let Some(family) = family_choice(ui.family.get_untracked()) {
        style.family = Some((family, bold, italic));
    } else {
        if bold != origin.bold {
            style.bold = Some(bold);
        }
        if italic != origin.italic {
            style.family = Some((origin.family, bold, italic));
        }
    }
    match ui.align.get_untracked() {
        1 => style.align = Some(TextAlign::Left),
        2 => style.align = Some(TextAlign::Center),
        3 => style.align = Some(TextAlign::Right),
        4 => style.align = Some(TextAlign::Justify),
        _ => {}
    }
    style
}

/// Applies the open paragraph: one undoable `Edit::EditTextBlock` (or no edit
/// when nothing changed). On a refusal the draft stays open.
fn commit_text(doc: Doc) -> Result<Option<Value>, String> {
    let Some(ui) = try_ui() else { return Ok(None) };
    let Some(editing) = ui.editing.get_untracked() else { return Ok(None) };
    if editing.doc != doc.id {
        return Ok(None);
    }
    ensure_editable(doc)?;
    let Some(origin) = ORIGIN
        .with(|o| o.borrow().clone())
        .filter(|o| o.doc == editing.doc && o.page == editing.page && o.block == editing.block)
    else {
        clear_editing_state(Some(ui));
        return Err("The text block no longer exists".to_string());
    };
    let text = ui.draft.get_untracked();
    let style = style_from_signals(ui, &origin);
    if text == origin.text && style == BlockStyle::default() {
        clear_editing_state(Some(ui));
        return Ok(None);
    }
    let style = apply_text(doc, editing.page, editing.block, &text, style)?;
    clear_editing_state(Some(ui));
    Ok(Some(json!({
        "edited": true,
        "page": editing.page + 1,
        "block": editing.block,
        "text": text,
        "size": style.size,
        "color": style.color,
        "family": style.family.map(|(f, b, i)| json!({
            "family": family_label(f), "bold": b, "italic": i
        })),
        "bold": style.bold,
        "align": style.align.map(align_label),
        "dirty": doc.dirty.get_untracked(),
        "can_undo": doc.undo.get_untracked(),
    })))
}

/// Text typed in another document that couldn't be applied stays there.
fn waits_elsewhere() -> String {
    "Text you typed in another document is still open there: finish it first".to_string()
}

/// Discards the open editor without changing the document.
fn cancel_edit() {
    clear_editing_state(try_ui());
}

// ===========================================================================
// Pointer gestures: selection, move and resize
// ===========================================================================

fn clear_image_selection(ui: Ui) {
    if ui.image.get_untracked().is_some() {
        untrack(|| ui.image.set(None));
    }
}

fn selected_image_on(ui: Ui, doc: Doc, page: usize) -> Option<SelectedImage> {
    ui.image.get_untracked().filter(|s| s.doc == doc.id && s.page == page)
}

/// Handles a primary press on the page with the Edit text tool: commits an
/// open paragraph, then selects a text block or image (or starts a drag).
pub fn pointer_down(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content: (f32, f32),
) -> Result<(), String> {
    ensure_editable(doc)?;
    let Some(ui) = try_ui() else { return Ok(()) };
    if ui.gesture.get_untracked().is_some() {
        untrack(|| ui.gesture.set(None));
    }
    if let Some(editing) = ui.editing.get_untracked() {
        if editing.doc != doc.id {
            return Err(waits_elsewhere());
        }
        commit_text(doc)?;
    }
    let Some(page) = layout.page_at_point(content.0, content.1) else {
        clear_image_selection(ui);
        return Ok(());
    };
    let info = pages.get(page).ok_or_else(|| "The page no longer exists".to_string())?;
    let Some(view_pt) = crate::annot::content_to_view_point(layout, page, info, content.0, content.1) else {
        return Ok(());
    };
    let look = doc.look.get_untracked();
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);

    // A corner handle of the selected image resizes it.
    if let Some(sel) = selected_image_on(ui, doc, page) {
        let images = images_for(doc, look, page);
        if let Some(image) = images.get(sel.index) {
            let view_point = {
                let (rx, ry) =
                    viewer::rotate_point(view_pt[0], view_pt[1], info.width, info.height, layout.rotation);
                [rx, ry]
            };
            if let Some(corner) =
                image_corner_at(info, image.rect, layout.rotation, view_point, HIT / zoom.max(0.05))
            {
                let (x_high, y_high) = corner_sides(corner);
                untrack(|| {
                    ui.gesture.set(Some(Gesture {
                        doc: doc.id,
                        page,
                        index: Some(sel.index),
                        kind: GestureKind::ImageResize {
                            x_high,
                            y_high,
                            start_user: info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1])),
                            original: image.rect,
                            moved: false,
                        },
                        preview: image.rect,
                    }));
                });
                return Ok(());
            }
        }
    }

    // Text blocks sit over images, as PdfCraft's edit tool takes them.
    let blocks = blocks_for(doc, look, page);
    if let Some((block_index, block)) =
        blocks.iter().enumerate().rev().filter(|(_, block)| !block.clips).find(|(_, block)| {
            let r = user_rect_view(info, block.rect);
            view_pt[0] >= r[0] - 2.0
                && view_pt[0] <= r[2] + 2.0
                && view_pt[1] >= r[1] - 2.0
                && view_pt[1] <= r[3] + 2.0
        })
    {
        let start_user = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
        clear_image_selection(ui);
        untrack(|| {
            ui.gesture.set(Some(Gesture {
                doc: doc.id,
                page,
                index: None,
                kind: GestureKind::Text {
                    block: block_index,
                    start_view: view_pt,
                    start_user,
                    original: block.rect,
                    moved: false,
                },
                preview: block.rect,
            }));
        });
        return Ok(());
    }

    // Then images, topmost first.
    let images = images_for(doc, look, page);
    let user_pt = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
    if let Some((index, image)) =
        images.iter().enumerate().rev().find(|(_, image)| image_contains(image, user_pt))
    {
        let start_user = user_pt;
        untrack(|| {
            ui.image.set(Some(SelectedImage { doc: doc.id, page, index }));
            ui.gesture.set(Some(Gesture {
                doc: doc.id,
                page,
                index: Some(index),
                kind: GestureKind::ImageMove { start_user, original: image.rect, moved: false },
                preview: image.rect,
            }));
        });
        return Ok(());
    }
    clear_image_selection(ui);
    Ok(())
}

/// Extends the active drag: updates the preview signal only, never the
/// document.
pub fn pointer_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content: (f32, f32)) {
    let Some(ui) = try_ui() else { return };
    let Some(mut gesture) = ui.gesture.get_untracked() else { return };
    if gesture.doc != doc.id {
        return;
    }
    let Some(info) = pages.get(gesture.page) else { return };
    let Some(view_pt) = crate::annot::content_to_view_point(layout, gesture.page, info, content.0, content.1)
    else {
        return;
    };
    let user_pt = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    // A hand that shakes while it clicks doesn't move the picture.
    let far = |from: [f64; 2]| {
        (user_pt[0] - from[0]).hypot(user_pt[1] - from[1]) * f64::from(zoom) > f64::from(DRAG_PX)
    };
    match &mut gesture.kind {
        GestureKind::Text { start_view, start_user, original, moved, .. } => {
            let travel = (view_pt[0] - start_view[0]).hypot(view_pt[1] - start_view[1]) * zoom;
            if !*moved && travel > DRAG_PX {
                *moved = true;
            }
            if *moved {
                let (dx, dy) = (user_pt[0] - start_user[0], user_pt[1] - start_user[1]);
                gesture.preview = [original[0] + dx, original[1] + dy, original[2] + dx, original[3] + dy];
            }
        }
        GestureKind::ImageMove { start_user, original, moved } => {
            *moved |= far(*start_user);
            if !*moved {
                return;
            }
            let (dx, dy) = (user_pt[0] - start_user[0], user_pt[1] - start_user[1]);
            gesture.preview = [original[0] + dx, original[1] + dy, original[2] + dx, original[3] + dy];
        }
        GestureKind::ImageResize { x_high, y_high, start_user, original, moved } => {
            *moved |= far(*start_user);
            if !*moved {
                return;
            }
            let mut r = *original;
            if *x_high {
                r[2] = user_pt[0].max(r[0] + MIN_IMAGE_SIDE);
            } else {
                r[0] = user_pt[0].min(r[2] - MIN_IMAGE_SIDE);
            }
            if *y_high {
                r[3] = user_pt[1].max(r[1] + MIN_IMAGE_SIDE);
            } else {
                r[1] = user_pt[1].min(r[3] - MIN_IMAGE_SIDE);
            }
            gesture.preview = r;
        }
    }
    if ui.gesture.get_untracked() != Some(gesture) {
        ui.gesture.set(Some(gesture));
    }
}

/// Ends the active drag, committing one engine edit for a move/resize, or
/// opening the editor for a click on a text block.
pub fn pointer_up(doc: Doc) -> Result<(), String> {
    let Some(ui) = try_ui() else { return Ok(()) };
    let Some(gesture) = ui.gesture.get_untracked() else { return Ok(()) };
    untrack(|| ui.gesture.set(None));
    if gesture.doc != doc.id {
        return Ok(());
    }
    match gesture.kind {
        GestureKind::Text { block, original, moved, .. } => {
            if !moved {
                open_editor(doc, gesture.page, block)?;
                return Ok(());
            }
            let offset = [gesture.preview[0] - original[0], gesture.preview[1] - original[1]];
            if offset[0].abs() < 1e-4 && offset[1].abs() < 1e-4 {
                return Ok(());
            }
            ensure_editable(doc)?;
            doc.apply(Edit::MoveObjects {
                page: gesture.page,
                objects: vec![ObjectTarget { kind: ObjectKind::Text, index: block }],
                offset,
            })?;
        }
        GestureKind::ImageMove { original, .. } | GestureKind::ImageResize { original, .. } => {
            let Some(index) = gesture.index else { return Ok(()) };
            if gesture.preview.iter().zip(original).all(|(a, b)| (a - b).abs() < 1e-4) {
                return Ok(());
            }
            ensure_editable(doc)?;
            apply_image_change(doc, gesture.page, index, ImageEdit::Move(gesture.preview), "move", true)?;
        }
    }
    Ok(())
}

/// The cursor over the page with the Edit text tool.
pub fn cursor_at(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
) -> CursorStyle {
    let Some(ui) = try_ui() else { return CursorStyle::Arrow };
    if ui.gesture.get_untracked().is_some() {
        return CursorStyle::ClosedHand;
    }
    let Some(page) = layout.page_at_point(content_x, content_y) else { return CursorStyle::Arrow };
    let Some(info) = pages.get(page) else { return CursorStyle::Arrow };
    let Some(view_pt) = crate::annot::content_to_view_point(layout, page, info, content_x, content_y) else {
        return CursorStyle::Arrow;
    };
    let look = doc.look.get_untracked();
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    if let Some(sel) = selected_image_on(ui, doc, page) {
        let images = images_for(doc, look, page);
        if let Some(image) = images.get(sel.index) {
            let view_point = {
                let (rx, ry) =
                    viewer::rotate_point(view_pt[0], view_pt[1], info.width, info.height, layout.rotation);
                [rx, ry]
            };
            if let Some(corner) =
                image_corner_at(info, image.rect, layout.rotation, view_point, HIT / zoom.max(0.05))
            {
                let corners = rect_view_corners(info, image.rect, layout.rotation);
                let at = corners.get(corner).copied().unwrap_or([0.0, 0.0]);
                let cx = corners.iter().map(|p| p[0]).sum::<f32>() / 4.0;
                let cy = corners.iter().map(|p| p[1]).sum::<f32>() / 4.0;
                return if (at[0] - cx) * (at[1] - cy) > 0.0 {
                    CursorStyle::ResizeUpLeftDownRight
                } else {
                    CursorStyle::ResizeUpRightDownLeft
                };
            }
        }
    }
    let blocks = blocks_for(doc, look, page);
    if blocks.iter().any(|block| {
        !block.clips && {
            let r = user_rect_view(info, block.rect);
            view_pt[0] >= r[0] - 2.0
                && view_pt[0] <= r[2] + 2.0
                && view_pt[1] >= r[1] - 2.0
                && view_pt[1] <= r[3] + 2.0
        }
    }) {
        return CursorStyle::IBeam;
    }
    let images = images_for(doc, look, page);
    let user_pt = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
    if images.iter().any(|image| image_contains(image, user_pt)) {
        return if selected_image_on(ui, doc, page).is_some() {
            CursorStyle::OpenHand
        } else {
            CursorStyle::PointingHand
        };
    }
    CursorStyle::Arrow
}

// ===========================================================================
// Image edits
// ===========================================================================

/// Applies one image edit through [`Doc::apply`]. `keep_selection` keeps the
/// image selected after the edit (for moves and style changes); operations
/// that change the page's image indexes clear it.
fn apply_image_change(
    doc: Doc,
    page: usize,
    index: usize,
    change: ImageEdit,
    action: &str,
    keep_selection: bool,
) -> Result<Value, String> {
    ensure_editable(doc)?;
    doc.apply(Edit::EditPageImage { page, index, change })?;
    let ui = ui();
    if keep_selection && ui.editing.get_untracked().is_none() {
        untrack(|| ui.image.set(Some(SelectedImage { doc: doc.id, page, index })));
    } else if !keep_selection {
        untrack(|| {
            ui.image.set(None);
            ui.gesture.set(None);
        });
    }
    Ok(json!({
        "edited": true,
        "page": page + 1,
        "index": index,
        "action": action,
        "dirty": doc.dirty.get_untracked(),
        "can_undo": doc.undo.get_untracked(),
    }))
}

fn resolve_image_index(ui: Ui, doc: Doc, page: usize, args: &Args) -> Result<usize, String> {
    if let Some(index) = parse_index(args.opt::<Value>("index")?, "index")? {
        return Ok(index);
    }
    if let Some(sel) = selected_image_on(ui, doc, page) {
        return Ok(sel.index);
    }
    Err("Pass index (0-based) or select an image first".to_string())
}

/// How far a page is turned on the screen: by itself, and by the view.
fn seen_turned(doc: Doc, info: &PageInfo) -> u16 {
    info.rotation + crate::viewer::layout_of(doc.id).map_or(0, |l| l.rotation)
}

fn parse_image_action(args: &Args, default: Option<&str>) -> Result<String, String> {
    // What the caller made of the arguments comes first: `action` may only
    // have said that it is about an image.
    let raw = if let Some(action) = default {
        action.to_string()
    } else if let Some(action) = args.opt::<String>("action")? {
        action
    } else if let Some(action) = args.opt::<String>("image_action")? {
        action
    } else {
        "list".to_string()
    };
    Ok(raw.trim().to_ascii_lowercase().replace('_', "-"))
}

fn image_action_command(
    doc: Doc,
    args: &Args,
    forced_page: Option<usize>,
    forced_index: Option<usize>,
    forced_action: Option<&str>,
) -> Result<Value, String> {
    let ui = ui();
    let (page, info) = match forced_page {
        Some(page) => {
            let pages = doc.pages.get_untracked();
            let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
            (page, info)
        }
        None => page_arg(doc, args)?,
    };
    let action = parse_image_action(args, forced_action)?;
    let look = doc.look.get_untracked();
    let images = images_for(doc, look, page);

    if action == "list" {
        return Ok(json!({
            "page": page + 1,
            "images": images.iter().enumerate().map(|(i, image)| image_json(i, image, Some(&info))).collect::<Vec<_>>(),
            "count": images.len(),
        }));
    }
    let index = forced_index.map(Ok).unwrap_or_else(|| resolve_image_index(ui, doc, page, args))?;
    if action == "select" {
        let image =
            images.get(index).ok_or_else(|| format!("page {} has no image {}", page + 1, index + 1))?;
        untrack(|| ui.image.set(Some(SelectedImage { doc: doc.id, page, index })));
        return Ok(json!({
            "selected": true,
            "page": page + 1,
            "index": index,
            "image": image_json(index, image, Some(&info)),
        }));
    }
    let image =
        images.get(index).ok_or_else(|| format!("page {} has no image {}", page + 1, index + 1))?.clone();
    ensure_editable(doc)?;
    match action.as_str() {
        "move" | "resize" => {
            let rect = if let Some(value) = args.opt::<Value>("rect")? {
                parse_rect_user(&value, "rect")?
            } else if let (Some(dx), Some(dy)) = (args.opt::<f64>("dx")?, args.opt::<f64>("dy")?) {
                if !dx.is_finite() || !dy.is_finite() {
                    return Err("dx and dy must be finite numbers".to_string());
                }
                let r = image.rect;
                [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
            } else if action == "resize" {
                return Err("resize needs rect [x0, y0, x1, y1] in page points".to_string());
            } else {
                return Err("move needs rect [x0, y0, x1, y1] or dx and dy in page points".to_string());
            };
            apply_image_change(doc, page, index, ImageEdit::Move(rect), &action, true)
        }
        "move-by" => {
            let dx = args.opt::<f64>("dx")?.ok_or_else(|| "move-by needs dx".to_string())?;
            let dy = args.opt::<f64>("dy")?.ok_or_else(|| "move-by needs dy".to_string())?;
            if !dx.is_finite() || !dy.is_finite() {
                return Err("dx and dy must be finite numbers".to_string());
            }
            let r = image.rect;
            let rect = [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy];
            apply_image_change(doc, page, index, ImageEdit::Move(rect), "move", true)
        }
        "delete" | "remove" => apply_image_change(doc, page, index, ImageEdit::Delete, "delete", false),
        "replace" => {
            let path = args.opt::<String>("path")?;
            let Some(path) = path else {
                if command::from_automation() {
                    return Err("replace needs path to an image file".to_string());
                }
                prompt_replace_image(doc, page, index);
                return Ok(
                    json!({ "prompted": true, "page": page + 1, "index": index, "action": "replace" }),
                );
            };
            replace_image_file(doc, page, index, Path::new(&path))
        }
        "rotate-cw" => apply_image_change(doc, page, index, ImageEdit::Rotate(1), "rotate-cw", true),
        "rotate-ccw" => apply_image_change(doc, page, index, ImageEdit::Rotate(3), "rotate-ccw", true),
        "rotate-180" => apply_image_change(doc, page, index, ImageEdit::Rotate(2), "rotate-180", true),
        "rotate" => {
            let degrees = args.opt::<f64>("degrees")?.unwrap_or(90.0);
            if !degrees.is_finite() {
                return Err("degrees must be a finite number".to_string());
            }
            apply_image_change(doc, page, index, ImageEdit::RotateBy(degrees), "rotate", true)
        }
        "flip-horizontal" | "flip-h" => {
            let horizontal = seen_turned(doc, &info).is_multiple_of(180);
            apply_image_change(doc, page, index, ImageEdit::Flip { horizontal }, "flip-horizontal", true)
        }
        "flip-vertical" | "flip-v" => {
            let horizontal = !seen_turned(doc, &info).is_multiple_of(180);
            apply_image_change(doc, page, index, ImageEdit::Flip { horizontal }, "flip-vertical", true)
        }
        "arrange" => {
            let order = args
                .opt::<String>("order")?
                .ok_or_else(|| "arrange needs order: front, back, forward or backward".to_string())?;
            let order = match order.trim().to_ascii_lowercase().replace('_', "-").as_str() {
                "front" | "bring-front" | "bring-to-front" => ArrangeOrder::BringToFront,
                "back" | "send-back" | "send-to-back" => ArrangeOrder::SendToBack,
                "forward" | "bring-forward" => ArrangeOrder::BringForward,
                "backward" | "send-backward" => ArrangeOrder::SendBackward,
                other => {
                    return Err(format!("unknown order `{other}` (use front, back, forward or backward)"));
                }
            };
            apply_image_change(doc, page, index, ImageEdit::Arrange(order), "arrange", false)
        }
        "ungroup" => apply_image_change(doc, page, index, ImageEdit::Ungroup, "ungroup", false),
        "crop" => {
            let value = args
                .opt::<Value>("rect")?
                .ok_or_else(|| "crop needs rect [x0, y0, x1, y1] in page points".to_string())?;
            let keep = parse_rect_user(&value, "rect")?;
            apply_image_change(doc, page, index, ImageEdit::Crop(keep), "crop", true)
        }
        "remove-crop" | "reset-crop" => {
            apply_image_change(doc, page, index, ImageEdit::RemoveCrop, "remove-crop", true)
        }
        "opacity" => {
            let opacity =
                args.opt::<f64>("opacity")?.ok_or_else(|| "opacity needs opacity from 0 to 1".to_string())?;
            if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
                return Err("opacity must be between 0 and 1".to_string());
            }
            apply_image_change(doc, page, index, ImageEdit::Opacity(opacity), "opacity", true)
        }
        "save" => {
            let path = args.opt::<String>("path")?;
            let Some(path) = path else {
                return Err("save needs path".to_string());
            };
            crate::export::ensure_copying(doc)?;
            let (ext, bytes) = with_document(doc.id, |d| d.page_image_file(page, index))
                .ok_or_else(|| "The document is no longer open".to_string())??;
            let path = if path.ends_with('.') {
                Path::new(&path).with_extension(ext)
            } else {
                std::path::PathBuf::from(path)
            };
            crate::doc::write_atomically(&path, &bytes)?;
            Ok(json!({
                "saved": true,
                "path": path.display().to_string(),
                "extension": ext,
                "bytes": bytes.len(),
                "page": page + 1,
                "index": index,
            }))
        }
        other => Err(format!(
            "unknown image action `{other}` (use list, move, resize, delete, replace, rotate-cw, rotate-ccw, rotate, flip-horizontal, flip-vertical, arrange, ungroup, crop, remove-crop, opacity, save or select)"
        )),
    }
}

fn replace_image_file(doc: Doc, page: usize, index: usize, path: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let name =
        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    apply_image_change(doc, page, index, ImageEdit::Replace { name, bytes: Arc::new(bytes) }, "replace", true)
}

fn prompt_replace_image(doc: Doc, page: usize, index: usize) {
    let look = doc.look.get_untracked();
    spawn_local(async move {
        if let Some(paths) = crate::doc::ask_open(doc, OpenDialog::files().prompt("Replace Image")).await
            && let Some(path) = paths.first()
        {
            // The image is known by its place, which may be another's now.
            let result = if doc.look.get_untracked() == look {
                replace_image_file(doc, page, index, path).map(|_| ())
            } else {
                Err("The document changed in the meantime; try again".to_string())
            };
            if let Err(err) = result {
                toast::error(err);
            }
        }
    })
    .detach();
}

/// Deletes the selected image (Delete/Backspace or the toolbar button).
fn delete_selected_image(doc: Doc) -> CommandResult {
    let ui = ui();
    let sel = ui
        .image
        .get_untracked()
        .filter(|s| s.doc == doc.id)
        .ok_or_else(|| "Select an image first".to_string())?;
    apply_image_change(doc, sel.page, sel.index, ImageEdit::Delete, "delete", false)
}

// ===========================================================================
// Automation: listing and editing text blocks
// ===========================================================================

fn list_page(doc: Doc, page: usize, info: &PageInfo) -> Value {
    let look = doc.look.get_untracked();
    let blocks = blocks_for(doc, look, page);
    let images = images_for(doc, look, page);
    json!({
        "page": page + 1,
        "label": info.label,
        "width": info.width,
        "height": info.height,
        "rotation": info.rotation,
        "blocks": blocks.iter().enumerate().map(|(i, b)| block_json(i, b, Some(info))).collect::<Vec<_>>(),
        "images": images.iter().enumerate().map(|(i, im)| image_json(i, im, Some(info))).collect::<Vec<_>>(),
        "block_count": blocks.len(),
        "image_count": images.len(),
    })
}

fn command_list(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let (page, info) = page_arg(doc, args)?;
    Ok(list_page(doc, page, &info))
}

/// The `edit.edit-block` command: edits text and/or style of one block
/// directly, as one undoable engine edit.
fn command_edit_block(doc: Doc, args: &Args) -> CommandResult {
    ensure_editable(doc)?;
    let (page, info) = page_arg(doc, args)?;
    let look = doc.look.get_untracked();
    let blocks = blocks_for(doc, look, page);
    let block_index = if let Some(index) = args.opt::<Value>("block")? {
        parse_index(Some(index), "block")?.unwrap_or(0)
    } else if let Some(index) = args.opt::<Value>("index")? {
        parse_index(Some(index), "index")?.unwrap_or(0)
    } else {
        let ui = ui();
        ui.editing
            .get_untracked()
            .filter(|e| e.doc == doc.id && e.page == page)
            .map(|e| e.block)
            .ok_or_else(|| "Pass block (0-based) from edit.text-blocks".to_string())?
    };
    let block = blocks
        .get(block_index)
        .ok_or_else(|| format!("page {} has no text block {}", page + 1, block_index))?;
    if block.clips {
        return Err("This text is drawn as a clipping mask for the artwork behind it, so it can't be edited"
            .to_string());
    }
    let delete = args.opt::<bool>("delete")?.unwrap_or(false);
    let text = if delete {
        String::new()
    } else {
        args.opt::<String>("text")?.unwrap_or_else(|| block.editor_text.clone())
    };
    let mut style = BlockStyle::default();
    let size = match args.opt::<f64>("size")? {
        Some(size) => Some(size),
        None => args.opt::<f64>("font_size")?,
    };
    if let Some(size) = size {
        if !size.is_finite() || !(1.0..=500.0).contains(&size) {
            return Err("size must be from 1 to 500 pt".to_string());
        }
        style.size = Some(size);
    }
    let color = match args.opt::<Value>("color")? {
        Some(color) => Some(color),
        None => args.opt::<Value>("colour")?,
    };
    if let Some(value) = color {
        style.color = Some(parse_color(&value)?);
    }
    let bold = args.opt::<bool>("bold")?;
    let italic = args.opt::<bool>("italic")?;
    let family = args.opt::<String>("family")?.map(|name| parse_family(&name)).transpose()?;
    if let Some(family) = family {
        style.family = Some((family, bold.unwrap_or(block.bold), italic.unwrap_or(block.italic)));
    } else {
        if let Some(bold) = bold {
            style.bold = Some(bold);
        }
        if let Some(italic) = italic
            && italic != block.italic
        {
            style.family = Some((source_family(&block.base_font), bold.unwrap_or(block.bold), italic));
        }
    }
    if let Some(name) = args.opt::<String>("align")? {
        style.align = Some(parse_align(&name)?);
    }
    if let Some(width) = args.opt::<f64>("width")? {
        if !width.is_finite() || width <= 0.0 {
            return Err("width must be a positive number of points".to_string());
        }
        style.width = Some(width);
    }
    if let Some(value) = args.opt::<Value>("offset")? {
        style.offset = Some(parse_point_user(&value, "offset")?);
    }
    if text == block.editor_text && style == BlockStyle::default() {
        return Err("No changes: pass text and/or style changes".to_string());
    }
    let style = apply_text(doc, page, block_index, &text, style)?;
    Ok(json!({
        "edited": true,
        "page": page + 1,
        "block": block_index,
        "text": text,
        "deleted": text.is_empty(),
        "size": style.size,
        "color": style.color,
        "family": style.family.map(|(f, b, i)| json!({
            "family": family_label(f), "bold": b, "italic": i
        })),
        "bold": style.bold,
        "align": style.align.map(align_label),
        "width": style.width,
        "offset": style.offset,
        "view_rect": user_rect_view(&info, block.rect),
        "dirty": doc.dirty.get_untracked(),
        "can_undo": doc.undo.get_untracked(),
    }))
}

// ===========================================================================
// Toolbar
// ===========================================================================

/// The Edit text & images toolbar shown above the page view.
pub fn toolbar(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let ui = ui();
            let editing = ui.editing.get().filter(|e| e.doc == doc.id);
            let image = ui.image.get().filter(|s| s.doc == doc.id);
            let color = ui.color.get();
            let bold = ui.bold.get();
            let italic = ui.italic.get();
            let color_open = ui.color_open.get();
            // One row like the other tools' bars: opening a paragraph must not
            // push the page down under the pointer.
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_2()
                .min_h(px(crate::view::TOOL_ROW_HEIGHT))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .text_size(t.scaled(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(icon(Icon::Type).size(px(14.)))
                        // Open, the paragraph itself shows what the controls are for.
                        .when(editing.is_none(), |d| d.child("Edit Text & Images")),
                );
            let mut panel = None;
            if editing.is_none() && image.is_none() {
                row = row.child(
                    div()
                        .ml_2()
                        .min_w_0()
                        .truncate()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child("Click a text block to edit it, or an image to move, resize or replace it"),
                );
            }
            if editing.is_some() {
                let family_options: Vec<(u8, SharedString)> = vec![
                    (0, "Source font".into()),
                    (1, "Helvetica".into()),
                    (2, "Times".into()),
                    (3, "Courier".into()),
                ];
                let align_options: Vec<(u8, SharedString)> = vec![
                    (0, "Auto".into()),
                    (1, "Left".into()),
                    (2, "Center".into()),
                    (3, "Right".into()),
                    (4, "Justify".into()),
                ];
                row = row
                        .child(
                            div().w(px(130.)).flex_none().child(
                                number_field("edit-text-size", ui.size)
                                    .label("Size")
                                    .range(1.0, 500.0)
                                    .step(1.0)
                                    .precision(1)
                                    .suffix("pt"),
                            ),
                        )
                        .child(div().flex_none().child(select("edit-text-family", ui.family, family_options)))
                        .child(div().flex_none().child(select("edit-text-align", ui.align, align_options)))
                        .child(
                            icon_button("edit-text-bold", Icon::Bold, "Bold", bold)
                                .on_click(move |_, _, _| ui.bold.update(|v| *v = !*v)),
                        )
                        .child(
                            icon_button("edit-text-italic", Icon::Italic, "Italic", italic)
                                .on_click(move |_, _, _| ui.italic.update(|v| *v = !*v)),
                        )
                        .child(
                            div()
                                .id("edit-text-color-toggle")
                                .debug_selector(|| "edit-text-color-toggle".into())
                                .focusable()
                                .tab_stop(true)
                                .role(ripplet::gpui::Role::Button)
                                .aria_label("Text colour")
                                .tooltip(tooltip("Text colour"))
                                .size(t.scaled(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .map(|d| {
                                    if color_open {
                                        d.bg(t.accent.opacity(0.22))
                                    } else {
                                        d.hover(move |s| s.bg(t.border.opacity(0.7)))
                                    }
                                })
                                .on_click(move |_, _, _| ui.color_open.update(|v| *v = !*v))
                                .child(
                                    div()
                                        .size(px(14.))
                                        .rounded_sm()
                                        .bg(Hsla { a: 1.0, ..color })
                                        .border_1()
                                        .border_color(t.border),
                                ),
                        )
                        .child(div().flex_1())
                        .child(
                            button("edit-text-apply", "Apply", Variant::Primary)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.apply", Args::new())),
                        )
                        .child(
                            button("edit-text-cancel", "Cancel", Variant::Ghost)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.cancel", Args::new())),
                        );
                if color_open {
                    panel = Some(
                        div()
                            .id("edit-text-style-panel")
                            .debug_selector(|| "edit-text-style-panel".into())
                            .flex()
                            .items_start()
                            .gap_4()
                            .px_3()
                            .pb_3()
                            .pt_1()
                            .border_t_1()
                            .border_color(t.border)
                            .child(div().w(px(240.)).flex_none().child(color_picker("edit-text-color", ui.color).no_alpha()))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .text_size(t.scaled(11.))
                                    .text_color(t.muted)
                                    .child(format!(
                                        "Changes apply to the whole paragraph when you press Apply or {}.",
                                        command::format_keys("mod-enter")
                                    ))
                                    .child("Font and bold/italic changes use the standard faces; other text keeps its source font.")
                                    .child("Right-to-left and complex-script formatting limits are checked by the engine."),
                            ),
                    );
                }
            } else if let Some(sel) = image {
                row = row
                        .child(
                            div()
                                .text_size(t.scaled(11.))
                                .text_color(t.muted)
                                .child(format!("Image {} on page {} · drag to move, corners to resize", sel.index + 1, sel.page + 1)),
                        )
                        .child(
                            button("edit-image-replace", "Replace…", Variant::Ghost)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.replace", Args::new())),
                        )
                        .child(
                            icon_button("edit-image-rotate-ccw", Icon::RotateCcw, "Rotate image counterclockwise", false)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.rotate-ccw", Args::new())),
                        )
                        .child(
                            icon_button("edit-image-rotate-cw", Icon::RotateCw, "Rotate image clockwise", false)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.rotate-cw", Args::new())),
                        )
                        .child(
                            icon_button("edit-image-flip-h", Icon::FlipHorizontal, "Flip image horizontally", false)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.flip-horizontal", Args::new())),
                        )
                        .child(
                            icon_button("edit-image-flip-v", Icon::FlipVertical, "Flip image vertically", false)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.flip-vertical", Args::new())),
                        )
                        .child(div().flex_1())
                        .child(
                            button("edit-image-delete", "Delete", Variant::Danger)
                                .on_click(|_, _, _| command::trigger("edit.edit-text.delete", Args::new())),
                        );
            }
            div()
                .id("edit-text-toolbar")
                .debug_selector(|| "edit-text-toolbar".into())
                .flex_none()
                .flex()
                .flex_col()
                .bg(t.surface)
                .mx(px(12.))
.mb_1()
.rounded(px(16.))
.border_1()
                .border_color(t.border)
                .child(row)
                .children(panel)
        }
    })
    .key(("edit-text-toolbar", doc.id.0 as usize))
}

// ===========================================================================
// Commands
// ===========================================================================

fn command_tool(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    let page = if let Some(spec) = args.opt::<Value>("page")? {
        let page = doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?;
        viewer::show_page(doc, page);
        page
    } else {
        doc.current.get_untracked().min(pages.len().saturating_sub(1))
    };
    view::set_tool(Tool::EditText);
    let mut value = match pages.get(page) {
        Some(info) => list_page(doc, page, info),
        None => json!({}),
    };
    if let Some(map) = value.as_object_mut() {
        map.insert("active".into(), json!(true));
        map.insert("tool".into(), json!(Tool::EditText.as_str()));
    }
    Ok(value)
}

fn image_command_from_main(doc: Doc, args: &Args, action: Option<&str>) -> CommandResult {
    image_action_command(doc, args, None, None, action)
}

fn command_edit_text(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let map = args.as_map();
    let has = |name: &str| map.get(name).is_some_and(|v| !v.is_null());
    let action = args.opt::<String>("action")?.map(|a| a.trim().to_ascii_lowercase().replace('_', "-"));
    let has_image = has("image_action")
        || has("rect")
        || has("path")
        || has("degrees")
        || has("order")
        || has("opacity")
        || has("dx")
        || has("dy");
    let has_text_edit = has("block")
        || has("index")
        || has("text")
        || has("size")
        || has("font_size")
        || has("color")
        || has("colour")
        || has("bold")
        || has("italic")
        || has("family")
        || has("align")
        || has("delete")
        || has("width")
        || has("offset");
    let action = action.as_deref().unwrap_or(if has_image {
        "image"
    } else if has_text_edit {
        "edit-text"
    } else {
        "tool"
    });
    match action {
        "tool" | "activate" => command_tool(ws, args),
        "list" | "blocks" | "inspect" => command_list(ws, args),
        "edit-text" | "edit-block" | "apply-text" => {
            let has_change = has("text")
                || has("size")
                || has("font_size")
                || has("color")
                || has("colour")
                || has("bold")
                || has("italic")
                || has("family")
                || has("align")
                || has("delete")
                || has("width")
                || has("offset");
            if !has_change {
                let (page, _) = page_arg(doc, args)?;
                let look = doc.look.get_untracked();
                let blocks = blocks_for(doc, look, page);
                let index = match parse_index(args.opt::<Value>("block")?, "block")? {
                    Some(index) => index,
                    None => parse_index(args.opt::<Value>("index")?, "index")?
                        .ok_or_else(|| "Pass block (0-based) to edit, or use action \"apply\"".to_string())?,
                };
                let block = blocks
                    .get(index)
                    .ok_or_else(|| format!("page {} has no text block {}", page + 1, index))?;
                open_editor(doc, page, index)?;
                return Ok(json!({
                    "editing": true,
                    "page": page + 1,
                    "block": index,
                    "text": block.text,
                    "editor_text": block.editor_text,
                }));
            }
            command_edit_block(doc, args)
        }
        "image" | "images" | "edit-image" => {
            let explicit = args.opt::<String>("image_action")?;
            let inferred = if has("rect") {
                "move"
            } else if has("path") {
                "replace"
            } else if has("degrees") {
                "rotate"
            } else if has("order") {
                "arrange"
            } else if has("opacity") {
                "opacity"
            } else if has("dx") && has("dy") {
                "move"
            } else {
                "list"
            };
            image_command_from_main(doc, args, Some(explicit.as_deref().unwrap_or(inferred)))
        }
        "delete-image" | "remove-image" => image_command_from_main(doc, args, Some("delete")),
        "move-image" => image_command_from_main(doc, args, Some("move")),
        "resize-image" => image_command_from_main(doc, args, Some("resize")),
        "replace-image" => image_command_from_main(doc, args, Some("replace")),
        "rotate-image" => image_command_from_main(
            doc,
            args,
            Some(if args.opt::<f64>("degrees")?.is_some() { "rotate" } else { "rotate-cw" }),
        ),
        "flip-image" | "flip-horizontal-image" => image_command_from_main(doc, args, Some("flip-horizontal")),
        "flip-vertical-image" => image_command_from_main(doc, args, Some("flip-vertical")),
        "open" => {
            let (page, _) = page_arg(doc, args)?;
            let index = match parse_index(args.opt::<Value>("block")?, "block")? {
                Some(index) => index,
                None => parse_index(args.opt::<Value>("index")?, "index")?
                    .ok_or_else(|| "Pass block (0-based) to open".to_string())?,
            };
            open_editor(doc, page, index)
        }
        "prepare-text" => command_prepare_text(ws, args),
        "apply" | "commit" => {
            if !is_editing() {
                return Err("No text block is being edited".to_string());
            }
            Ok(commit_text(doc)?.unwrap_or_else(|| json!({ "edited": false })))
        }
        "cancel" | "escape" => {
            cancel_edit();
            if let Some(ui) = try_ui() {
                untrack(|| {
                    ui.image.set(None);
                    ui.gesture.set(None);
                });
            }
            let mut value = view::json(Some(doc));
            if let Some(map) = value.as_object_mut() {
                map.insert("cancelled".into(), json!(true));
                map.insert("editing".into(), json!(false));
            }
            Ok(value)
        }
        "leave" | "done" => {
            view::set_tool(Tool::Select);
            Ok(view::json(Some(doc)))
        }
        other => Err(format!("unknown edit.edit_text action `{other}`")),
    }
}

/// Makes grouped Form artwork text on `page` editable, one undoable edit.
fn command_prepare_text(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let (page, info) = page_arg(doc, args)?;
    doc.apply(Edit::PrepareText { page })?;
    let look = doc.look.get_untracked();
    let blocks = blocks_for(doc, look, page);
    Ok(json!({
        "prepared": true,
        "page": page + 1,
        "block_count": blocks.len(),
        "blocks": blocks.iter().enumerate().map(|(i, b)| block_json(i, b, Some(&info))).collect::<Vec<_>>(),
        "dirty": doc.dirty.get_untracked(),
        "can_undo": doc.undo.get_untracked(),
    }))
}

/// Selects the Edit text & images tool (or toggles back to Select). Toolbar
/// close button; also used by the status bar.
fn command_apply(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if !is_editing() {
        return Err("No text block is being edited".to_string());
    }
    Ok(commit_text(doc)?.unwrap_or_else(|| json!({ "edited": false })))
}

fn command_cancel(ws: Workspace) -> CommandResult {
    let doc = ws.doc();
    let ui = ui();
    let had_editing = ui.editing.get_untracked().is_some_and(|e| doc.is_some_and(|d| d.id == e.doc));
    let had_image = ui.image.get_untracked().is_some();
    let had_gesture = ui.gesture.get_untracked().is_some();
    if had_editing || had_image || had_gesture {
        if had_editing {
            cancel_edit();
        }
        untrack(|| {
            ui.image.set(None);
            ui.gesture.set(None);
        });
        let mut value = view::json(doc);
        if let Some(map) = value.as_object_mut() {
            map.insert("cancelled".into(), json!(true));
            map.insert("active".into(), json!(view::tool() == Tool::EditText));
        }
        return Ok(value);
    }
    clear_editing_state(Some(ui));
    untrack(|| {
        ui.image.set(None);
        ui.gesture.set(None);
    });
    view::set_tool(Tool::Select);
    let mut value = view::json(doc);
    if let Some(map) = value.as_object_mut() {
        map.insert("closed_text".into(), json!(false));
        map.insert("active".into(), json!(false));
    }
    Ok(value)
}

fn command_image(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let map = args.as_map();
    let has = |name: &str| map.get(name).is_some_and(|v| !v.is_null());
    if !has("action") && !has("image_action") && !has("index") {
        let (page, info) = page_arg(doc, args)?;
        return Ok(json!({
            "page": page + 1,
            "blocks": blocks_for(doc, doc.look.get_untracked(), page).iter().enumerate()
                .map(|(i, b)| block_json(i, b, Some(&info))).collect::<Vec<_>>(),
            "images": images_for(doc, doc.look.get_untracked(), page).iter().enumerate()
                .map(|(i, im)| image_json(i, im, Some(&info))).collect::<Vec<_>>(),
        }));
    }
    image_action_command(doc, args, None, None, None)
}

/// The image a toolbar or automation command targets: `page` and `index`
/// when given, otherwise the current image selection.
fn image_target(ws: Workspace, args: &Args) -> Result<(Doc, usize, usize), String> {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let map = args.as_map();
    let has = |name: &str| map.get(name).is_some_and(|v| !v.is_null());
    if has("page") || has("index") {
        let (page, _) = page_arg(doc, args)?;
        let ui = ui();
        let index = resolve_image_index(ui, doc, page, args)?;
        return Ok((doc, page, index));
    }
    let sel = ui()
        .image
        .get_untracked()
        .filter(|s| s.doc == doc.id)
        .ok_or_else(|| "Select an image first".to_string())?;
    Ok((doc, sel.page, sel.index))
}

/// Registers the Edit text & images commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("edit.edit_text", "Edit text & images")
            .category("Edit")
            .description(
                "Show editable text blocks and images as boxes; edit text in place (font size, colour, bold, italic, family, alignment) and move, resize, replace or delete images. With no arguments activates the tool; `action` can be list, edit-text, open, image, apply, cancel or leave.",
            )
            .keys("e")
            .param(Param::string("action", "tool (default), list, edit-text, open, image, apply, cancel or leave").optional())
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("block", "Text block index, 0-based, from edit.text-blocks").optional())
            .param(Param::json("index", "Image index, 0-based (alias for block on text edits)").optional())
            .param(Param::string("text", "Replacement text for the block").optional())
            .param(Param::number("size", "Font size in points, 1 to 500").optional())
            .param(Param::number("font_size", "Alias for size").optional())
            .param(Param::json("color", "Text colour as #rrggbb or [r, g, b]").optional())
            .param(Param::json("colour", "Alias for color").optional())
            .param(Param::boolean("bold", "Use the bold face").optional())
            .param(Param::boolean("italic", "Use the italic face").optional())
            .param(Param::string("family", "Standard font family: helvetica, times or courier").optional())
            .param(Param::string("align", "Paragraph alignment: left, center, right or justify").optional())
            .param(Param::number("width", "Rewrap width in points").optional())
            .param(Param::json("offset", "Move the paragraph by [dx, dy] in page points").optional())
            .param(Param::boolean("delete", "Delete the text block (empty text)").optional())
            .param(Param::string("image_action", "Image action: list, select, move, resize, delete, replace, rotate-cw, rotate-ccw, rotate, flip-horizontal, flip-vertical, arrange, ungroup, crop, remove-crop, opacity or save").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points for an image move/resize/crop").optional())
            .param(Param::string("path", "Image file path for image replace or save").optional())
            .param(Param::number("degrees", "Clockwise rotation angle in degrees for image rotate").optional())
            .param(Param::string("order", "Image arrange order: front, back, forward or backward").optional())
            .param(Param::number("opacity", "Image opacity, 0 to 1").optional())
            .param(Param::number("dx", "Horizontal image move in page points").optional())
            .param(Param::number("dy", "Vertical image move in page points").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_edit_text(ws, args)),
    );
    command::register(
        Command::new("edit.text-blocks", "List Editable Text and Images")
            .category("Edit")
            .description("List the text blocks and images on a page with geometry, font and style facts")
            .hide_from_palette()
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .run_with(move |args| command_list(ws, args)),
    );
    command::register(
        Command::new("edit.edit-block", "Edit Text Block")
            .category("Edit")
            .description("Edit a text block's text and/or style as one undoable engine edit")
            .hide_from_palette()
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("block", "Text block index, 0-based, from edit.text-blocks").optional())
            .param(Param::json("index", "Alias for block").optional())
            .param(
                Param::string("text", "Replacement text (defaults to the block's current text)").optional(),
            )
            .param(Param::number("size", "Font size in points, 1 to 500").optional())
            .param(Param::number("font_size", "Alias for size").optional())
            .param(Param::json("color", "Text colour as #rrggbb or [r, g, b]").optional())
            .param(Param::json("colour", "Alias for color").optional())
            .param(Param::boolean("bold", "Use the bold face").optional())
            .param(Param::boolean("italic", "Use the italic face").optional())
            .param(Param::string("family", "Standard font family: helvetica, times or courier").optional())
            .param(Param::string("align", "Paragraph alignment: left, center, right or justify").optional())
            .param(Param::number("width", "Rewrap width in points").optional())
            .param(Param::json("offset", "Move the paragraph by [dx, dy] in page points").optional())
            .param(Param::boolean("delete", "Delete the text block by clearing its text").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                command_edit_block(doc, args)
            }),
    );
    command::register(
        Command::new("edit.prepare-text", "Prepare Grouped Text")
            .category("Edit")
            .description("Make grouped Form artwork text on a page editable as one undoable engine edit")
            .hide_from_palette()
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_prepare_text(ws, args)),
    );
    command::register(
        Command::new("edit.edit-image", "Edit Image")
            .category("Edit")
            .description("Select, move, resize, replace, rotate, flip, crop, arrange, save or delete a page image")
            .hide_from_palette()
            .param(Param::string("action", "list, select, move, resize, delete, replace, rotate-cw, rotate-ccw, rotate, flip-horizontal, flip-vertical, arrange, ungroup, crop, remove-crop, opacity or save").optional())
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("index", "Image index, 0-based (defaults to the selected image)").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points for move/resize/crop").optional())
            .param(Param::string("path", "Image file path for replace or save").optional())
            .param(Param::number("degrees", "Clockwise rotation angle in degrees for rotate").optional())
            .param(Param::string("order", "Arrange order: front, back, forward or backward").optional())
            .param(Param::number("opacity", "Opacity, 0 to 1").optional())
            .param(Param::number("dx", "Horizontal move in page points").optional())
            .param(Param::number("dy", "Vertical move in page points").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_image(ws, args)),
    );
    command::register(
        Command::new("edit.edit-text.apply", "Apply Text Edit")
            .category("Edit")
            .description("Apply the text paragraph open in the in-place editor (one undoable edit)")
            .keys("mod-enter")
            .enabled_when(move || try_ui().is_some_and(|ui| ui.editing.get_untracked().is_some()))
            .run_with(move |_| command_apply(ws)),
    );
    command::register(
        Command::new("edit.edit-text.cancel", "Cancel Edit Text")
            .category("Edit")
            .description(
                "Discard the open text editor or clear the image selection; with neither, leave the tool",
            )
            .keys("escape")
            .hide_from_palette()
            .enabled_when(move || {
                view::tool() == Tool::EditText
                    && ws.doc().is_some()
                    && !crate::safety::prompt_open()
                    && !view::is_read_mode()
            })
            .run_with(move |_| command_cancel(ws)),
    );
    command::register(
        Command::new("edit.edit-text.delete", "Delete Selected Image")
            .category("Edit")
            .description("Delete the selected image from the page")
            .keys("delete")
            .yield_to_text_input()
            .param(
                Param::json("page", "Page number from 1 or label (defaults to the selected image's page)")
                    .optional(),
            )
            .param(Param::json("index", "Image index, 0-based").optional())
            .enabled_when(move || {
                ws.doc().is_some_and(|doc| {
                    doc.read_only.get().is_none()
                        && (command::from_automation()
                            || (view::tool() == Tool::EditText
                                && try_ui().is_some_and(|ui| {
                                    ui.editing.get_untracked().is_none()
                                        && ui.image.get_untracked().is_some_and(|s| s.doc == doc.id)
                                })))
                })
            })
            .run_with(move |args| {
                let map = args.as_map();
                let has = |name: &str| map.get(name).is_some_and(|v| !v.is_null());
                if has("page") || has("index") {
                    let (doc, page, index) = image_target(ws, args)?;
                    image_action_command(doc, args, Some(page), Some(index), Some("delete"))
                } else {
                    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                    delete_selected_image(doc)
                }
            }),
    );
    command::register(
        Command::new("edit.edit-text.replace", "Replace Image…")
            .category("Edit")
            .description(
                "Replace the selected image with another image file (asks for the file unless path is given)",
            )
            .param(
                Param::json("page", "Page number from 1 or label (defaults to the selected image's page)")
                    .optional(),
            )
            .param(Param::json("index", "Image index, 0-based").optional())
            .param(Param::string("path", "Image file to draw in its place").optional())
            .enabled_when(move || {
                ws.doc().is_some_and(|doc| {
                    doc.read_only.get().is_none()
                        && (command::from_automation()
                            || try_ui()
                                .is_some_and(|ui| ui.image.get_untracked().is_some_and(|s| s.doc == doc.id)))
                })
            })
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let (page, index) = {
                    let page = if let Some(spec) = args.opt::<Value>("page")? {
                        let pages = doc.pages.get_untracked();
                        doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?
                    } else {
                        ui().image
                            .get_untracked()
                            .filter(|s| s.doc == doc.id)
                            .map(|s| s.page)
                            .ok_or_else(|| "Select an image first".to_string())?
                    };
                    let index = if let Some(index) = parse_index(args.opt::<Value>("index")?, "index")? {
                        index
                    } else {
                        ui().image
                            .get_untracked()
                            .filter(|s| s.doc == doc.id && s.page == page)
                            .map(|s| s.index)
                            .ok_or_else(|| "Pass index (0-based) or select an image first".to_string())?
                    };
                    (page, index)
                };
                if let Some(path) = args.opt::<String>("path")? {
                    ensure_editable(doc)?;
                    replace_image_file(doc, page, index, Path::new(&path))
                } else {
                    if command::from_automation() {
                        return Err("replace needs path to an image file".to_string());
                    }
                    ensure_editable(doc)?;
                    prompt_replace_image(doc, page, index);
                    Ok(json!({ "prompted": true, "page": page + 1, "index": index }))
                }
            }),
    );
    for (id, label, action) in [
        ("edit.edit-text.rotate-cw", "Rotate Image Clockwise", "rotate-cw"),
        ("edit.edit-text.rotate-ccw", "Rotate Image Counterclockwise", "rotate-ccw"),
        ("edit.edit-text.flip-horizontal", "Flip Image Horizontally", "flip-horizontal"),
        ("edit.edit-text.flip-vertical", "Flip Image Vertically", "flip-vertical"),
        ("edit.edit-text.ungroup", "Ungroup Image Artwork", "ungroup"),
    ] {
        command::register(
            Command::new(id, label)
                .category("Edit")
                .description(format!("{label} for the selected image"))
                .param(
                    Param::json(
                        "page",
                        "Page number from 1 or label (defaults to the selected image's page)",
                    )
                    .optional(),
                )
                .param(Param::json("index", "Image index, 0-based").optional())
                .enabled_when(move || {
                    ws.doc().is_some_and(|doc| {
                        doc.read_only.get().is_none()
                            && (command::from_automation()
                                || try_ui().is_some_and(|ui| {
                                    ui.image.get_untracked().is_some_and(|s| s.doc == doc.id)
                                }))
                    })
                })
                .run_with(move |args| {
                    let (doc, page, index) = image_target(ws, args)?;
                    image_action_command(doc, args, Some(page), Some(index), Some(action))
                }),
        );
    }
}
