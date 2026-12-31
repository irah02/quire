//! Text selection on the page view: reading-order glyph positions, word and
//! line selection, cross-page text and painting the selected glyphs.
//!
//! A selection is stored in [`crate::doc::Doc::selection`] as its anchor
//! (where the press began) and head (where the pointer is), both glyph
//! positions on pages. The text itself comes from the shared
//! [`crate::text`] cache, keyed by the document's `look`.

use std::ops::Range;

use pdfcraft_render::PageText;
use ripplet::gpui::{Bounds, Hsla, Pixels, Window, fill, point, px, size};
use serde_json::{Value, json};

use crate::doc::{Doc, PageInfo};
use crate::viewer::Layout;
use crate::{text, view, viewer};

/// A glyph position in reading order: a page and a glyph index on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct GlyphPos {
    pub page: usize,
    pub glyph: usize,
}

/// What the user selected: where the drag began and where it ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: GlyphPos,
    pub head: GlyphPos,
}

/// A rectangular (column) selection on one page, in page view-space points
/// (top-left origin, after the page's `/Rotate`, before the view's rotation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnSelection {
    pub page: usize,
    pub rect: [f32; 4],
}

impl Selection {
    /// A selection from `anchor` to `head`, in either reading order.
    pub fn new(anchor: GlyphPos, head: GlyphPos) -> Self {
        Selection { anchor, head }
    }

    /// The anchor and head in reading order (earlier, later).
    pub fn ordered(&self) -> (GlyphPos, GlyphPos) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    /// The selected glyphs on `page`, which has `glyph_count` glyphs.
    pub fn range_on(&self, page: usize, glyph_count: usize) -> Option<Range<usize>> {
        if glyph_count == 0 {
            return None;
        }
        let (start, end) = self.ordered();
        if page < start.page || page > end.page {
            return None;
        }
        if start.page == end.page {
            let from = start.glyph.min(glyph_count - 1);
            let to = end.glyph.min(glyph_count - 1);
            return (from <= to).then_some(from..to + 1);
        }
        let from = if page == start.page { start.glyph.min(glyph_count) } else { 0 };
        let to = if page == end.page { (end.glyph + 1).min(glyph_count) } else { glyph_count };
        (from < to).then_some(from..to)
    }
}

/// Whether `doc` currently has a text selection (reading order or column).
pub fn has_selection(doc: Doc) -> bool {
    doc.selection.get().is_some() || doc.column.get().is_some()
}

/// Clears the selection (both reading-order and column).
pub fn clear(doc: Doc) {
    if doc.selection.with_untracked(|s| s.is_some()) {
        doc.selection.set(None);
    }
    clear_column(doc);
}

/// Clears the column selection, if any.
pub fn clear_column(doc: Doc) {
    if doc.column.with_untracked(|c| c.is_some()) {
        doc.column.set(None);
    }
}

/// Replaces the selection with `anchor`..`head`, clearing any column selection.
pub fn set(doc: Doc, anchor: GlyphPos, head: GlyphPos) {
    clear_column(doc);
    let selection = Selection::new(anchor, head);
    if doc.selection.with_untracked(|s| s.as_ref() != Some(&selection)) {
        doc.selection.set(Some(selection));
    }
}

/// Selects the text inside a rectangular page area, clearing any reading-order selection.
pub fn set_column(doc: Doc, page: usize, mut rect: [f32; 4]) {
    if doc.selection.with_untracked(|s| s.is_some()) {
        doc.selection.set(None);
    }
    rect = [rect[0].min(rect[2]), rect[1].min(rect[3]), rect[0].max(rect[2]), rect[1].max(rect[3])];
    let column = ColumnSelection { page, rect };
    if doc.column.with_untracked(|c| *c != Some(column)) {
        doc.column.set(Some(column));
    }
}

/// The column selection's text, if the document has one with selectable text.
pub fn column_text(doc: Doc) -> Option<String> {
    let column = doc.column.get_untracked()?;
    let text = page_text(doc, column.page)?;
    let glyphs = text.glyphs_in(column.rect);
    let out = if glyphs.is_empty() { String::new() } else { text.column_text(&glyphs) };
    (!out.is_empty()).then_some(out)
}

/// Extends the selection to `head`, keeping its anchor.
pub fn extend_to(doc: Doc, head: GlyphPos) {
    if let Some(selection) = doc.selection.get_untracked() {
        set(doc, selection.anchor, head);
    }
}

/// Extends a selection that began with the whole word or line `first..last`
/// (two or three clicks) by whole words or lines, as far as `head`.
pub fn extend_by(doc: Doc, (first, last): (GlyphPos, GlyphPos), head: GlyphPos, lines: bool) {
    let unit = page_text(doc, head.page)
        .and_then(|text| if lines { text.line_at(head.glyph) } else { text.word_at(head.glyph) })
        .unwrap_or((head.glyph, head.glyph));
    let at = |glyph| GlyphPos { page: head.page, glyph };
    if (head.page, head.glyph) < (first.page, first.glyph) {
        set(doc, last, at(unit.0));
    } else {
        let end = at(unit.1);
        let end = if (end.page, end.glyph) < (last.page, last.glyph) { last } else { end };
        set(doc, first, end);
    }
}

/// A page's text from the cache, extracting it synchronously if it isn't
/// cached yet.
fn page_text(doc: Doc, page: usize) -> Option<std::sync::Arc<PageText>> {
    if let Some(text) = text::cached_page(doc, page) {
        return Some(text);
    }
    text::ensure_pages_sync(doc, &[page]).ok()?.into_iter().next()
}

/// Selects the word around the glyph at `pos`.
pub fn select_word(doc: Doc, pos: GlyphPos) -> bool {
    let Some(text) = page_text(doc, pos.page) else {
        clear(doc);
        return false;
    };
    let Some((first, last)) = text.word_at(pos.glyph) else {
        clear(doc);
        return false;
    };
    set(doc, GlyphPos { page: pos.page, glyph: first }, GlyphPos { page: pos.page, glyph: last });
    true
}

/// Selects the line around the glyph at `pos`.
pub fn select_line(doc: Doc, pos: GlyphPos) -> bool {
    let Some(text) = page_text(doc, pos.page) else {
        clear(doc);
        return false;
    };
    let Some((first, last)) = text.line_at(pos.glyph) else {
        clear(doc);
        return false;
    };
    set(doc, GlyphPos { page: pos.page, glyph: first }, GlyphPos { page: pos.page, glyph: last });
    true
}

/// Selects all text on the current page, returning the glyph count.
pub fn select_all_page(doc: Doc) -> Result<usize, String> {
    let count = doc.page_count();
    if count == 0 {
        return Err("The document has no pages".to_string());
    }
    let page = doc.current.get_untracked().min(count - 1);
    let texts = text::ensure_pages_sync(doc, &[page])?;
    let glyphs = texts.first().map_or(0, |t| t.glyphs.len());
    if glyphs == 0 {
        clear(doc);
        return Err("This page has no selectable text".to_string());
    }
    set(doc, GlyphPos { page, glyph: 0 }, GlyphPos { page, glyph: glyphs - 1 });
    Ok(glyphs)
}

/// The selected text, pages in reading order, each page on its own line.
/// Returns `None` when nothing is selected or the selection has no text.
pub fn selected_text(doc: Doc) -> Option<String> {
    if let Some(text) = column_text(doc) {
        return Some(text);
    }
    let selection = doc.selection.get_untracked()?;
    let count = doc.pages.with_untracked(|p| p.len());
    if count == 0 {
        return None;
    }
    let (start, end) = selection.ordered();
    let last = end.page.min(count - 1);
    if start.page > last {
        return None;
    }
    let pages: Vec<usize> = (start.page..=last).collect();
    let texts = text::ensure_pages_sync(doc, &pages).ok()?;
    let mut parts = Vec::new();
    for (page, text) in pages.iter().zip(texts.iter()) {
        if let Some(range) = selection.range_on(*page, text.glyphs.len()) {
            let part = text.text_of(range);
            if !part.is_empty() {
                parts.push(part);
            }
        }
    }
    let out = parts.join("\n");
    (!out.is_empty()).then_some(out)
}

/// Copies the selected text to the clipboard, returning it as JSON.
pub fn copy(doc: Doc) -> Result<Value, String> {
    crate::export::ensure_copying(doc)?;
    let text = selected_text(doc).ok_or_else(|| "Nothing is selected".to_string())?;
    view::write_to_clipboard(text.clone());
    Ok(json!({ "text": text, "copied": true }))
}

/// Maps a point in the rotated page view (points from the page's top-left)
/// back to page view space (the text layer's coordinates).
pub(crate) fn unrotate_point(vx: f32, vy: f32, page_w: f32, page_h: f32, rotation: u16) -> (f32, f32) {
    match rotation % 360 {
        90 => (vy, page_h - vx),
        180 => (page_w - vx, page_h - vy),
        270 => (page_w - vy, vx),
        _ => (vx, vy),
    }
}

/// The page at a point in content coordinates, or the nearest page when the
/// point is in the gap between pages.
fn page_near(layout: &Layout, x: f32, y: f32) -> Option<usize> {
    if let Some(page) = layout.page_at_point(x, y) {
        return Some(page);
    }
    let mut best: Option<(f32, usize)> = None;
    for (i, r) in layout.rects.iter().enumerate() {
        if r[2] <= 0. || r[3] <= 0. {
            continue;
        }
        let dx = if x < r[0] {
            r[0] - x
        } else if x > r[0] + r[2] {
            x - (r[0] + r[2])
        } else {
            0.
        };
        let dy = if y < r[1] {
            r[1] - y
        } else if y > r[1] + r[3] {
            y - (r[1] + r[3])
        } else {
            0.
        };
        let d = dx * dx + dy * dy;
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        }
    }
    best.map(|(_, i)| i)
}

/// The glyph nearest a point in content coordinates, on the page under it.
/// When `sync` is true, a page whose text isn't cached yet is extracted now.
pub fn hit_test(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
    sync: bool,
) -> Option<GlyphPos> {
    let page = page_near(layout, content_x, content_y)?;
    let info = pages.get(page)?;
    let r = layout.rects.get(page).copied()?;
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let (vx, vy) = ((content_x - r[0]) / zoom, (content_y - r[1]) / zoom);
    let (x, y) = unrotate_point(vx, vy, info.width, info.height, layout.rotation);
    let text = if sync { page_text(doc, page)? } else { text::cached_page(doc, page)? };
    let glyph = text.nearest(x, y)?;
    Some(GlyphPos { page, glyph })
}

/// The glyph whose box holds a point in content coordinates (for starting
/// a click or drag; unlike [`hit_test`], blank areas select nothing).
pub fn glyph_box_at(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
) -> Option<GlyphPos> {
    let page = layout.page_at_point(content_x, content_y)?;
    let info = pages.get(page)?;
    let r = layout.rects.get(page).copied()?;
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let (vx, vy) = ((content_x - r[0]) / zoom, (content_y - r[1]) / zoom);
    let (x, y) = unrotate_point(vx, vy, info.width, info.height, layout.rotation);
    let text = page_text(doc, page)?;
    let glyph = text.glyph_at(x, y)?;
    Some(GlyphPos { page, glyph })
}

/// Whether a point in content coordinates lies over a glyph box.
pub fn over_text(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) -> bool {
    let Some(page) = layout.page_at_point(content_x, content_y) else { return false };
    let Some(info) = pages.get(page) else { return false };
    let Some(r) = layout.rects.get(page).copied() else { return false };
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let (vx, vy) = ((content_x - r[0]) / zoom, (content_y - r[1]) / zoom);
    let (x, y) = unrotate_point(vx, vy, info.width, info.height, layout.rotation);
    let Some(text) = text::cached_page(doc, page) else { return false };
    text.glyph_at(x, y).is_some()
}

/// Paints the selected glyphs of `text` on a page in the translucent accent.
#[allow(clippy::too_many_arguments)]
pub fn paint_on_page(
    window: &mut Window,
    text: &PageText,
    range: Range<usize>,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    page_size: (f32, f32),
    color: Hsla,
) {
    let origin = page_bounds.origin;
    for rect in text.line_rects(range) {
        let rect = viewer::rotate_rect(rect, page_size.0, page_size.1, rotation);
        let w = (rect[2] - rect[0]) * zoom;
        let h = (rect[3] - rect[1]) * zoom;
        if w <= 0. || h <= 0. {
            continue;
        }
        let x = f32::from(origin.x) + rect[0] * zoom;
        let y = f32::from(origin.y) + rect[1] * zoom;
        let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        window.paint_quad(fill(bounds, color));
    }
}
