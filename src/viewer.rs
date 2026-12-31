//! The page view: pages laid out continuously, one at a time, or as facing
//! two-up spreads, at a zoom and a view-only rotation.
//!
//! It is one canvas element, painted directly: no element per page, so a
//! thousand-page document costs the same per frame as a one-page one. Only
//! the pages in (or near) view are requested from the renderer, at the
//! view's exact device resolution; until a render arrives, the page shows
//! the nearest render it has, scaled. Pages too large for one image are
//! painted from visible tiles.

use std::cell::RefCell;
use std::collections::HashMap;

use pdfcraft_engine::DocId;
use ripplet::gpui::{
    Bounds, ContentMask, CursorStyle, FocusHandle, Hsla, KeyDownEvent, KeyUpEvent, MouseButton, Pixels,
    ScrollEvent, Window, canvas, fill, hsla, point, px, size,
};
use ripplet::prelude::*;

use crate::annot::{self, AnnotInfo};
use crate::doc::{Doc, Fit, PageInfo};
use crate::pages;
use crate::selection::{self, Selection};
use crate::view::{self, Tool, ViewLayout, ViewMode, use_theme};

/// Space around the pages, and between pages and rows.
const PAD: f32 = 28.;
const GAP: f32 = 18.;
pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 16.;
/// Zoom steps for zoom in/out.
pub const ZOOM_STEPS: &[f32] = &[
    0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 6.0, 8.0, 12.0,
    16.0,
];

/// A page's size in points after the view's rotation (a quarter turn swaps
/// its sides).
pub fn displayed_size(page: &PageInfo, rotation: u16) -> (f32, f32) {
    let (w, h) = (page.width.max(1.), page.height.max(1.));
    if rotation % 180 == 90 { (h, w) } else { (w, h) }
}

/// The visual rows of a layout: one page each, or facing pairs. With the
/// cover option the first page is alone, followed by (1, 2), (3, 4)…
fn page_rows(count: usize, view: &ViewLayout) -> Vec<(usize, usize)> {
    if count == 0 {
        return Vec::new();
    }
    match view.mode {
        ViewMode::Continuous | ViewMode::SinglePage => (0..count).map(|i| (i, i + 1)).collect(),
        ViewMode::TwoUp => {
            let mut rows = Vec::new();
            let mut i = 0;
            if view.cover {
                rows.push((0, 1));
                i = 1;
            }
            while i < count {
                let end = (i + 2).min(count);
                rows.push((i, end));
                i = end;
            }
            rows
        }
    }
}

/// Where each page goes at a zoom, in content coordinates (logical pixels).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub zoom: f32,
    pub viewport: (f32, f32),
    pub content: (f32, f32),
    /// Each page's rectangle: x, y, width, height.
    pub rects: Vec<[f32; 4]>,
    /// Page ranges of the visual rows, in reading order.
    pub rows: Vec<(usize, usize)>,
    /// Vertical extent (top, bottom) of each row in content coordinates.
    pub row_bounds: Vec<(f32, f32)>,
    /// Scroll offset that brings each row to the top of the view.
    pub row_scroll: Vec<f32>,
    pub mode: ViewMode,
    /// Whether the layout scrolls continuously.
    pub continuous: bool,
    /// Two-up view: the cover page is alone.
    pub cover: bool,
    /// View-only rotation in degrees clockwise.
    pub rotation: u16,
    /// Whether pages show gaps between them.
    pub page_gaps: bool,
    /// Whether the last page keeps clear of the floating dock.
    pub tool_strip: bool,
}

/// What the dock takes of a view this high; nothing of a very low one.
fn dock_room(shown: bool, width: f32, height: f32) -> f32 {
    let room = crate::toolstrip::dock_room(width, height);
    if shown && height > 4. * room { room } else { 0. }
}

impl Layout {
    /// The continuous, unrotated layout Quire has always used.
    #[allow(dead_code)]
    pub fn new(pages: &[PageInfo], zoom: f32, viewport: (f32, f32)) -> Layout {
        Layout::new_with(pages, zoom, viewport, ViewLayout::default())
    }

    /// Lays out `pages` for the chosen view mode, cover option and rotation.
    pub fn new_with(pages: &[PageInfo], zoom: f32, viewport: (f32, f32), view: ViewLayout) -> Layout {
        let (vw, vh) = (viewport.0.max(0.), viewport.1.max(0.));
        // The dock floats over the bottom of the view: pages shown one at a
        // time stay above it, and scrolling ends with the last page above it.
        let dock = dock_room(view.tool_strip, vw, vh);
        let room = vh - dock;
        let rotation = view::normalize_rotation(view.rotation);
        let mode = view.mode;
        let vgap = if view.page_gaps { GAP } else { 0. };
        let continuous = match mode {
            ViewMode::Continuous => true,
            ViewMode::SinglePage => false,
            ViewMode::TwoUp => view.two_up_continuous,
        };
        let rows = page_rows(pages.len(), &view);
        let dims: Vec<(f32, f32)> = pages
            .iter()
            .map(|p| {
                let (w, h) = displayed_size(p, rotation);
                (w * zoom, h * zoom)
            })
            .collect();
        let widest = dims.iter().map(|d| d.0).fold(0f32, f32::max);
        let max_row_w = rows
            .iter()
            .map(|&(start, end)| {
                dims[start..end].iter().map(|d| d.0).sum::<f32>()
                    + GAP * (end - start).saturating_sub(1) as f32
            })
            .fold(0f32, f32::max);
        let content_w = if mode == ViewMode::TwoUp {
            (max_row_w + 2. * PAD).max(vw)
        } else {
            (widest + 2. * PAD).max(vw)
        };
        let mut rects = vec![[0f32; 4]; pages.len()];
        let mut row_bounds = Vec::with_capacity(rows.len());
        let mut row_scroll = Vec::with_capacity(rows.len());
        let content_h;
        match mode {
            ViewMode::Continuous => {
                let mut y = PAD;
                for (i, (w, h)) in dims.iter().copied().enumerate() {
                    rects[i] = [(content_w - w) / 2., y, w, h];
                    row_bounds.push((y, y + h));
                    row_scroll.push(y - PAD / 2.);
                    y += h + vgap;
                }
                content_h = if pages.is_empty() { vh } else { (y - vgap + PAD + dock).max(vh) };
            }
            ViewMode::SinglePage => {
                let mut slot_top = 0f32;
                for &(start, _end) in &rows {
                    let i = start;
                    let (w, h) = dims[i];
                    let fits = h + 2. * PAD <= room;
                    let slot_h = if fits { vh } else { h + 2. * PAD + dock };
                    let base_y = if fits { slot_top + (room - h) / 2. } else { slot_top + PAD };
                    rects[i] = [(content_w - w) / 2., base_y, w, h];
                    row_bounds.push((slot_top, slot_top + slot_h));
                    row_scroll.push(slot_top);
                    slot_top += slot_h;
                }
                content_h = slot_top.max(vh);
            }
            ViewMode::TwoUp => {
                let paged = !view.two_up_continuous;
                if paged {
                    let mut slot_top = 0f32;
                    for (row_idx, &(start, end)) in rows.iter().enumerate() {
                        let row: Vec<usize> = (start..end).collect();
                        let row_w = row.iter().map(|&i| dims[i].0).sum::<f32>()
                            + GAP * row.len().saturating_sub(1) as f32;
                        let row_h = row.iter().map(|&i| dims[i].1).fold(0f32, f32::max);
                        let fits = row_h + 2. * PAD <= room;
                        let slot_h = if fits { vh } else { row_h + 2. * PAD + dock };
                        let base_y = if fits { slot_top + (room - row_h) / 2. } else { slot_top + PAD };
                        let start_x = if view.cover && row_idx == 0 && rows.len() > 1 {
                            (content_w - PAD - row_w).max(PAD)
                        } else {
                            ((content_w - row_w) / 2.).max(PAD)
                        };
                        let mut x = start_x;
                        for &i in &row {
                            let (w, h) = dims[i];
                            rects[i] = [x, base_y + (row_h - h) / 2., w, h];
                            x += w + GAP;
                        }
                        row_bounds.push((slot_top, slot_top + slot_h));
                        row_scroll.push(slot_top);
                        slot_top += slot_h;
                    }
                    content_h = slot_top.max(vh);
                } else {
                    let mut y = PAD;
                    for (row_idx, &(start, end)) in rows.iter().enumerate() {
                        let row: Vec<usize> = (start..end).collect();
                        let row_w = row.iter().map(|&i| dims[i].0).sum::<f32>()
                            + GAP * row.len().saturating_sub(1) as f32;
                        let row_h = row.iter().map(|&i| dims[i].1).fold(0f32, f32::max);
                        let start_x = if view.cover && row_idx == 0 && rows.len() > 1 {
                            (content_w - PAD - row_w).max(PAD)
                        } else {
                            ((content_w - row_w) / 2.).max(PAD)
                        };
                        let mut x = start_x;
                        for &i in &row {
                            let (w, h) = dims[i];
                            rects[i] = [x, y + (row_h - h) / 2., w, h];
                            x += w + GAP;
                        }
                        row_bounds.push((y, y + row_h));
                        row_scroll.push(y - PAD / 2.);
                        y += row_h + vgap;
                    }
                    content_h = if pages.is_empty() { vh } else { (y - vgap + PAD + dock).max(vh) };
                }
            }
        }
        let mut layout = Layout {
            zoom,
            viewport: (vw, vh),
            content: (content_w, content_h),
            rects,
            rows,
            row_bounds,
            row_scroll,
            mode,
            continuous,
            cover: view.cover,
            rotation,
            page_gaps: view.page_gaps,
            tool_strip: view.tool_strip,
        };
        let max_y = layout.max_scroll().1;
        for scroll in &mut layout.row_scroll {
            *scroll = scroll.clamp(0., max_y);
        }
        layout
    }

    /// The layout choices this layout was built with.
    pub fn view_layout(&self) -> ViewLayout {
        ViewLayout {
            mode: self.mode,
            two_up_continuous: self.continuous,
            cover: self.cover,
            rotation: self.rotation,
            page_gaps: self.page_gaps,
            tool_strip: self.tool_strip,
        }
    }

    /// The zoom a fit mode comes to for the continuous, unrotated view.
    #[allow(dead_code)]
    pub fn zoom_for(fit: Fit, pages: &[PageInfo], current: usize, viewport: (f32, f32)) -> f32 {
        Layout::zoom_for_view(fit, pages, current, viewport, &ViewLayout::default())
    }

    /// The zoom a fit mode comes to for this view, respecting two-up rows
    /// and the view rotation.
    pub fn zoom_for_view(
        fit: Fit,
        pages: &[PageInfo],
        current: usize,
        viewport: (f32, f32),
        view: &ViewLayout,
    ) -> f32 {
        let rotation = view::normalize_rotation(view.rotation);
        let room = (viewport.1 - dock_room(view.tool_strip, viewport.0, viewport.1)).max(1.);
        let dims: Vec<(f32, f32)> = pages.iter().map(|p| displayed_size(p, rotation)).collect();
        let rows = page_rows(pages.len(), view);
        let zoom = match fit {
            Fit::Zoom(z) => z,
            Fit::Auto => {
                Self::zoom_for_view(Fit::Width, pages, current, viewport, view).min(crate::doc::AUTO_MAX_ZOOM)
            }
            Fit::Width => match view.mode {
                ViewMode::TwoUp => {
                    let mut min = f32::INFINITY;
                    for &(start, end) in &rows {
                        let n = (end - start).max(1) as f32;
                        let sum_w: f32 = dims[start..end].iter().map(|d| d.0).sum::<f32>().max(1.);
                        let avail = (viewport.0 - 2. * PAD - GAP * (n - 1.)).max(1.);
                        min = min.min(avail / sum_w);
                    }
                    if min.is_finite() { min } else { 1. }
                }
                _ => {
                    let widest = dims.iter().map(|d| d.0).fold(1f32, f32::max);
                    (viewport.0 - 2. * PAD) / widest
                }
            },
            Fit::Page => match view.mode {
                ViewMode::TwoUp => {
                    let current = current.min(pages.len().saturating_sub(1));
                    let range = rows
                        .iter()
                        .copied()
                        .find(|(start, end)| current >= *start && current < *end)
                        .or_else(|| rows.first().copied());
                    match range {
                        Some((start, end)) if start < end => {
                            let n = (end - start) as f32;
                            let sum_w: f32 = dims[start..end].iter().map(|d| d.0).sum::<f32>().max(1.);
                            let max_h: f32 =
                                dims[start..end].iter().map(|d| d.1).fold(0f32, f32::max).max(1.);
                            let by_w = (viewport.0 - 2. * PAD - GAP * (n - 1.)).max(1.) / sum_w;
                            let by_h = (room - 2. * PAD).max(1.) / max_h;
                            by_w.min(by_h)
                        }
                        _ => 1.,
                    }
                }
                _ => {
                    let page = pages.get(current).or(pages.first());
                    let (w, h) = page.map_or((612., 792.), |p| displayed_size(p, rotation));
                    ((viewport.0 - 2. * PAD) / w).min((room - 2. * PAD) / h)
                }
            },
        };
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    }

    /// The farthest the view can scroll.
    pub fn max_scroll(&self) -> (f32, f32) {
        ((self.content.0 - self.viewport.0).max(0.), (self.content.1 - self.viewport.1).max(0.))
    }

    /// How far a row shown on its own scrolls: its first and last offset.
    /// `None` where pages follow each other.
    fn row_range(&self, row: usize) -> Option<(f32, f32)> {
        let (top, bottom) = *self.row_bounds.get(row).filter(|_| !self.continuous)?;
        let max = self.max_scroll().1;
        Some((top.min(max), (bottom - self.viewport.1).max(top).min(max)))
    }

    /// The offset nearest `y` that doesn't show halves of two rows, where
    /// they are shown one at a time.
    fn whole_row(&self, y: f32) -> f32 {
        let ranges = (0..self.rows.len()).filter_map(|row| self.row_range(row));
        let nearest = ranges.map(|(top, end)| y.clamp(top, end));
        nearest.min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs())).unwrap_or(y)
    }

    /// The visual row containing `page`.
    pub fn row_of(&self, page: usize) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        let page = page.min(self.rects.len().saturating_sub(1));
        self.rows.iter().position(|(start, end)| page >= *start && page < *end).unwrap_or(self.rows.len() - 1)
    }

    /// The page under the middle of the view at this scroll: the first page
    /// of the row for two-up spreads.
    pub fn page_at(&self, scroll_y: f32) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        let middle = scroll_y + self.viewport.1 / 2.;
        if self.mode == ViewMode::SinglePage || (self.mode == ViewMode::TwoUp && !self.continuous) {
            let row = self
                .row_bounds
                .iter()
                .position(|(top, bottom)| middle >= *top && middle < *bottom)
                .unwrap_or_else(|| {
                    self.row_bounds.partition_point(|(_, bottom)| *bottom <= middle).min(self.rows.len() - 1)
                });
            return self.rows.get(row).map_or(0, |r| r.0);
        }
        let gap = if self.page_gaps { GAP } else { 0. };
        let row = self.row_bounds.partition_point(|(_, bottom)| *bottom + gap / 2. < middle);
        let row = row.min(self.rows.len() - 1);
        self.rows.get(row).map_or(0, |r| r.0)
    }

    /// The page at a point in content coordinates, if any (two-up aware).
    pub fn page_at_point(&self, x: f32, y: f32) -> Option<usize> {
        page_at_point_fast(self, x, y)
    }

    /// The scroll that puts the top of `page` (its whole row in two-up near
    /// the top of the view; the exact row slot when paged).
    pub fn scroll_to(&self, page: usize) -> f32 {
        let row = self.row_of(page);
        let max = self.max_scroll().1;
        let target = self
            .row_scroll
            .get(row)
            .copied()
            .unwrap_or_else(|| self.rects.get(page).map_or(0., |r| r[1] - PAD / 2.));
        target.clamp(0., max)
    }

    /// The first page of the next (`forward`) or previous row from `current`.
    pub fn step(&self, current: usize, forward: bool) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        let row = self.row_of(current);
        let next = if forward { (row + 1).min(self.rows.len() - 1) } else { row.saturating_sub(1) };
        self.rows.get(next).map_or(0, |r| r.0)
    }
}

/// The page at a content point, using the sorted row bounds so a hover on a
/// thousand-page document costs a binary search rather than a scan of every page.
pub(crate) fn page_at_point_fast(layout: &Layout, x: f32, y: f32) -> Option<usize> {
    if layout.rows.is_empty() {
        return None;
    }
    let row = layout.row_bounds.partition_point(|(_, bottom)| *bottom < y);
    let mut candidates = Vec::new();
    if row < layout.rows.len() {
        candidates.push(row);
    }
    if row > 0 {
        candidates.push(row - 1);
    }
    if row + 1 < layout.rows.len() {
        candidates.push(row + 1);
    }
    for row in candidates {
        let Some(&(start, end)) = layout.rows.get(row) else { continue };
        for page in start..end {
            if let Some(r) = layout.rects.get(page)
                && x >= r[0]
                && x <= r[0] + r[2]
                && y >= r[1]
                && y <= r[1] + r[3]
            {
                return Some(page);
            }
        }
    }
    None
}

/// What a pointer drag on the page view is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    None,
    Select,
    /// A press on the selection: dragging takes it to the board
    /// ([`crate::board`]), a click starts a new selection.
    Passage,
    /// A press on blank space with the Select tool: dragging from it selects
    /// from the nearest glyph ([`BLANK_ANCHOR`]), as Acrobat does.
    SelectFromBlank,
    Word,
    Line,
    Pan,
    AnnotMarkup,
    AnnotDraw,
    RedactMark,
    /// Moving or resizing an annotation ([`annot::gesture_start`]).
    AnnotMove,
    EditText,
    Link,
    Snapshot,
    ColumnSelect,
    FormPrepare,
    CameraCorner,
    Sign,
    MarqueeZoom,
}

thread_local! {
    /// Each document's last layout, for commands that scroll by pages.
    static LAYOUTS: RefCell<HashMap<DocId, Layout>> = RefCell::new(HashMap::new());
    /// The page asked for, and the scroll it was shown at: it stays the
    /// current one until the view is scrolled, also when a row is so short
    /// that the middle of the view is on the next.
    static ASKED: RefCell<HashMap<DocId, (usize, f32)>> = RefCell::new(HashMap::new());
    static TURN: std::cell::Cell<Turn> = const { std::cell::Cell::new(Turn { far: 0., done: false, last: None }) };
    /// The word or line a selection by words or lines began with.
    static UNIT: std::cell::Cell<Option<(selection::GlyphPos, selection::GlyphPos)>> =
        const { std::cell::Cell::new(None) };
    /// How far a selection is dragged past the view, and the pointer in it.
    static BEYOND: std::cell::Cell<Option<(f32, (f32, f32))>> = const { std::cell::Cell::new(None) };
    /// Whether Space is held in the page view.
    static SPACE: std::cell::Cell<Option<Signal<bool>>> = const { std::cell::Cell::new(None) };
    /// The document the running drag began in.
    static DRAGGED: std::cell::Cell<Option<DocId>> = const { std::cell::Cell::new(None) };
    /// Where the view sits in the window, for pointer-anchored zoom.
    static ORIGIN: RefCell<(f32, f32)> = const { RefCell::new((0., 0.)) };
    /// The page view's focus handle, for space-drag and keyboard focus.
    static PAGE_FOCUS: RefCell<Option<FocusHandle>> = const { RefCell::new(None) };
    /// The drag currently in progress on the page view.
    static DRAG_MODE: RefCell<DragMode> = const { RefCell::new(DragMode::None) };
    /// The marquee-zoom rectangle in view-local pixels while dragging.
    static MARQUEE: RefCell<Option<[f32; 4]>> = const { RefCell::new(None) };
    /// Per-document view navigation history.
    static HISTORY: RefCell<HashMap<DocId, ViewHistory>> = RefCell::new(HashMap::new());
    /// Set while restoring a history entry so it is not recorded again.
    static RESTORING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One spot in a document's view history.
#[derive(Clone, Copy, Debug)]
struct ViewSpot {
    page: usize,
    scroll: (f32, f32),
    zoom: f32,
}

/// Page/scroll spots visited in a document.
#[derive(Clone, Debug, Default)]
struct ViewHistory {
    spots: Vec<ViewSpot>,
    at: usize,
}

/// Creates the page view's focus handle. Call once in the app's setup.
pub fn init(cx: &mut ripplet::gpui::App) {
    let focus = cx.focus_handle().tab_stop(true);
    PAGE_FOCUS.with(|f| *f.borrow_mut() = Some(focus));
}

fn page_focus() -> FocusHandle {
    PAGE_FOCUS.with(|f| f.borrow().clone().expect("viewer::init was not called"))
}

/// Gives keyboard focus to the page view, so page keys and form field
/// navigation reach it.
pub fn focus_page(window: &mut Window, cx: &mut ripplet::gpui::App) {
    let focus = page_focus();
    window.focus(&focus, cx);
}

fn drag_mode() -> DragMode {
    DRAG_MODE.with(|d| *d.borrow())
}

thread_local! {
    /// [`DragMode::SelectFromBlank`]: the glyph nearest the press, and where
    /// the press was (content coordinates).
    static BLANK_ANCHOR: std::cell::Cell<Option<(selection::GlyphPos, (f32, f32))>> =
        const { std::cell::Cell::new(None) };
}

fn set_drag_mode(mode: DragMode) {
    DRAG_MODE.with(|d| *d.borrow_mut() = mode);
}

/// The document's last layout, if it was shown.
pub fn layout(doc: Doc) -> Option<Layout> {
    LAYOUTS.with(|l| l.borrow().get(&doc.id).cloned())
}

/// Runs `f` with the document's last layout, without cloning its per-page vectors.
fn with_layout<R>(id: DocId, f: impl FnOnce(&Layout) -> R) -> Option<R> {
    LAYOUTS.with(|l| l.borrow().get(&id).map(f))
}

/// Scrolls so `page` is at the top of the view.
pub fn show_page(doc: Doc, page: usize) {
    show_place(doc, page, None);
}

/// Scrolls so the place `top` points down `page` (as displayed) is near the
/// top of the view; `None`, or a view that flips pages: the page's top.
pub fn show_place(doc: Doc, page: usize, top: Option<f32>) {
    match layout(doc) {
        Some(l) => {
            let page = page.min(l.rects.len().saturating_sub(1));
            let target = match (top, l.rects.get(page)) {
                (Some(top), Some(rect)) if l.continuous && l.rotation == 0 => {
                    (rect[1] + top * l.zoom - PAD).clamp(0., l.max_scroll().1)
                }
                _ => l.scroll_to(page),
            };
            if !RESTORING.with(|r| r.get()) {
                // Where the reader is now, which scrolling may have changed
                // since the last jump: Previous View comes back here.
                let prev = doc.current.get_untracked().min(l.rects.len().saturating_sub(1));
                record_spot(doc, ViewSpot { page: prev, scroll: doc.scroll.get_untracked(), zoom: l.zoom });
            }
            doc.scroll.update(|s| s.1 = target);
            doc.current.set(page);
            asked_for(doc, page);
            if !RESTORING.with(|r| r.get()) {
                record_spot(
                    doc,
                    ViewSpot { page, scroll: (doc.scroll.get_untracked().0, target), zoom: l.zoom },
                );
            }
        }
        None => doc.go_to.set(Some(page)),
    }
}

thread_local! {
    /// How far down its `go_to` page a document just opened should start.
    static OPEN_AT: RefCell<HashMap<DocId, (usize, f32)>> = RefCell::new(HashMap::new());
}

/// Shows a document that hasn't been laid out yet from `down` (a share of the
/// page's height) on `page`.
pub fn open_at(doc: Doc, page: usize, down: f32) {
    OPEN_AT.with(|o| o.borrow_mut().insert(doc.id, (page, down)));
    doc.go_to.set(Some(page));
}

/// Where the pages' area is in the window.
pub fn origin() -> (f32, f32) {
    ORIGIN.with(|o| *o.borrow())
}

/// The pages any part of which is on screen.
pub fn pages_in_view(layout: &Layout, scroll: (f32, f32)) -> Vec<usize> {
    let (w, h) = layout.viewport;
    let on = |r: &[f32; 4]| {
        let (x, y) = (r[0] - scroll.0, r[1] - scroll.1);
        x < w && y < h && x + r[2] > 0. && y + r[3] > 0.
    };
    (0..layout.rects.len()).filter(|p| on(&layout.rects[*p])).collect()
}

/// The page at the top of the view and how far down it that is, as a share of
/// its height; `None` before the document has been shown.
pub fn place(doc: Doc) -> Option<(usize, f32)> {
    let l = layout(doc)?;
    if !l.continuous || l.rects.is_empty() {
        return Some((doc.current.get_untracked(), 0.));
    }
    let y = doc.scroll.with_untracked(|s| s.1);
    let page = l.rects.partition_point(|r| r[1] + r[3] < y).min(l.rects.len() - 1);
    let r = l.rects[page];
    Some((page, ((y - r[1]) / r[3].max(1.)).min(1.)))
}

/// Records `spot` in a document's view history, dropping anything after the
/// current position and capping the list.
fn record_spot(doc: Doc, spot: ViewSpot) {
    HISTORY.with(|h| {
        let mut guard = h.borrow_mut();
        let history = guard.entry(doc.id).or_default();
        if history.spots.get(history.at).is_some_and(|s| {
            s.page == spot.page
                && (s.scroll.1 - spot.scroll.1).abs() < 1.0
                && (s.zoom - spot.zoom).abs() < 1e-3
        }) {
            return;
        }
        history.spots.truncate(history.at + 1);
        history.spots.push(spot);
        if history.spots.len() > 80 {
            history.spots.remove(0);
        }
        history.at = history.spots.len().saturating_sub(1);
    });
}

/// Steps through a document's view history (`forward`: next view).
pub fn history_step(doc: Doc, forward: bool) -> serde_json::Value {
    let Some(spot) = HISTORY.with(|h| {
        let mut map = h.borrow_mut();
        let history = map.entry(doc.id).or_default();
        if history.spots.is_empty() {
            return None;
        }
        let next = if forward { history.at + 1 } else { history.at.saturating_sub(1) };
        if next == history.at || next >= history.spots.len() {
            return None;
        }
        history.at = next;
        Some(history.spots[next])
    }) else {
        return serde_json::json!({ "moved": false, "current_page": doc.current.get_untracked() + 1 });
    };
    RESTORING.with(|r| r.set(true));
    untrack(|| {
        if let Some(l) = layout(doc) {
            let pages = doc.pages.get_untracked();
            let view = view::layout_untracked();
            let new = Layout::new_with(&pages, spot.zoom, l.viewport, view);
            let max = new.max_scroll();
            LAYOUTS.with(|layouts| layouts.borrow_mut().insert(doc.id, new));
            doc.fit.set(Fit::Zoom(spot.zoom));
            doc.zoom.set(spot.zoom);
            doc.scroll.set((spot.scroll.0.clamp(0., max.0), spot.scroll.1.clamp(0., max.1)));
            doc.current.set(spot.page);
        } else {
            doc.go_to.set(Some(spot.page));
        }
    });
    RESTORING.with(|r| r.set(false));
    serde_json::json!({
        "moved": true,
        "current_page": doc.current.get_untracked() + 1,
        "page_count": doc.page_count(),
    })
}

/// Drops a closed document's layout and view history.
pub fn forget(id: DocId) {
    OPEN_AT.with(|o| {
        o.borrow_mut().remove(&id);
    });
    LAYOUTS.with(|l| {
        l.borrow_mut().remove(&id);
    });
    ASKED.with(|a| {
        a.borrow_mut().remove(&id);
    });
    HISTORY.with(|h| {
        h.borrow_mut().remove(&id);
    });
}

/// The scroll offset that centres `rect` (page points) of a page laid out at
/// `page_rect`.
fn centre_on(
    page_rect: [f32; 4],
    rect: [f32; 4],
    zoom: f32,
    viewport: (f32, f32),
    max: (f32, f32),
) -> (f32, f32) {
    (
        (page_rect[0] + (rect[0] + rect[2]) * zoom / 2. - viewport.0 / 2.).clamp(0., max.0),
        (page_rect[1] + (rect[1] + rect[3]) * zoom / 2. - viewport.1 / 2.).clamp(0., max.1),
    )
}

/// Zooms so the non-white content on the current page fills the view.
pub fn fit_visible(doc: Doc) -> Result<serde_json::Value, String> {
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let current = doc.current.get_untracked().min(pages.len() - 1);
    let info = pages.get(current).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
    let Some(l) = layout(doc) else { return Err("The page view is not laid out yet".to_string()) };
    let (bytes, config) =
        crate::doc::render_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let mut renderer = pdfcraft_render::PageRenderer::new(bytes, config);
    let long_side = info.width.max(info.height).max(1.0);
    let scale = (600.0 / long_side).clamp(0.05, 4.0);
    let out = renderer.render(pdfcraft_render::RenderRequest {
        page: current,
        kind: pdfcraft_render::RequestKind::Pixels,
        scale,
        ..Default::default()
    });
    if let Some(error) = out.error {
        return Err(error);
    }
    let (rw, rh) = (out.width as usize, out.height as usize);
    let mut min_x = rw;
    let mut min_y = rh;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for y in 0..rh {
        for x in 0..rw {
            let i = (y * rw + x) * 4;
            let Some(px) = out.rgba.get(i..i + 4) else { continue };
            let ink = px[3] > 8 && (px[0] < 244 || px[1] < 244 || px[2] < 244);
            if ink {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let rect = if min_x <= max_x && min_y <= max_y {
        let pad = 4.0;
        let r = [
            (min_x as f32 / scale - pad).max(0.0),
            (min_y as f32 / scale - pad).max(0.0),
            ((max_x + 1) as f32 / scale + pad).min(info.width),
            ((max_y + 1) as f32 / scale + pad).min(info.height),
        ];
        rotate_rect(r, info.width, info.height, l.rotation)
    } else {
        rotate_rect([0.0, 0.0, info.width, info.height], info.width, info.height, l.rotation)
    };
    // Above the dock, not under it.
    let (vw, vh) = (l.viewport.0, l.viewport.1 - dock_room(l.tool_strip, l.viewport.0, l.viewport.1));
    if vw <= 0. || vh <= 0. {
        return Err("The page view is not laid out yet".to_string());
    }
    let rw = (rect[2] - rect[0]).max(1.0);
    let rh = (rect[3] - rect[1]).max(1.0);
    let zoom = (((vw - 2. * PAD) / rw).min((vh - 2. * PAD) / rh)).clamp(MIN_ZOOM, MAX_ZOOM);
    let view = view::layout_untracked();
    let new = Layout::new_with(&pages, zoom, l.viewport, view);
    let Some(page_rect) = new.rects.get(current).copied() else {
        return Err("The page no longer exists".to_string());
    };
    let max = new.max_scroll();
    let (sx, sy) = centre_on(page_rect, rect, zoom, (vw, vh), max);
    LAYOUTS.with(|layouts| layouts.borrow_mut().insert(doc.id, new));
    untrack(|| {
        doc.fit.set(Fit::Zoom(zoom));
        doc.zoom.set(zoom);
        doc.scroll.set((sx, sy));
    });
    Ok(serde_json::json!({
        "fitted": true,
        "page": current + 1,
        "rect": rect,
        "zoom_percent": (zoom * 100.0).round(),
    }))
}

/// Zooms to a rectangle in view-local pixels (Marquee zoom).
fn zoom_to_view_rect(doc: Doc, rect: [f32; 4]) {
    let Some(old) = layout(doc) else { return };
    let (vw, vh) = old.viewport;
    let rw = (rect[2] - rect[0]).abs();
    let rh = (rect[3] - rect[1]).abs();
    if rw < 4. || rh < 4. || vw <= 0. || vh <= 0. {
        return;
    }
    let zoom = (old.zoom * (vw / rw).min(vh / rh)).clamp(MIN_ZOOM, MAX_ZOOM);
    let (sx, sy) = doc.scroll.get_untracked();
    let local_center = ((rect[0] + rect[2]) / 2., (rect[1] + rect[3]) / 2.);
    let content_center = (sx + local_center.0, sy + local_center.1);
    let page = old
        .page_at_point(content_center.0, content_center.1)
        .unwrap_or_else(|| old.page_at(content_center.1 - vh / 2.));
    let r = old.rects.get(page).copied().unwrap_or([0., 0., 1., 1.]);
    let on_page = ((content_center.0 - r[0]) / old.zoom, (content_center.1 - r[1]) / old.zoom);
    let pages = doc.pages.get_untracked();
    let new = Layout::new_with(&pages, zoom, old.viewport, old.view_layout());
    let nr = new.rects.get(page).copied().unwrap_or([0., 0., 1., 1.]);
    let target = (nr[0] + on_page.0 * zoom - vw / 2., nr[1] + on_page.1 * zoom - vh / 2.);
    let max = new.max_scroll();
    LAYOUTS.with(|layouts| layouts.borrow_mut().insert(doc.id, new));
    untrack(|| {
        doc.fit.set(Fit::Zoom(zoom));
        doc.zoom.set(zoom);
        doc.scroll.set((target.0.clamp(0., max.0), target.1.clamp(0., max.1)));
        doc.current.set(page);
    });
}

/// The page the next or previous page command should show, stepping by a
/// whole row in two-up view and by a page otherwise.
pub fn step_page(doc: Doc, forward: bool) -> usize {
    let n = doc.page_count();
    if n == 0 {
        return 0;
    }
    let current = doc.current.get_untracked().min(n - 1);
    match layout(doc) {
        Some(l) => l.step(current, forward),
        None if forward => (current + 1).min(n - 1),
        None => current.saturating_sub(1),
    }
}

/// Relays the view out after a mode, rotation, cover or fit change, keeping
/// the current page in view. Updates the cached layout, zoom and scroll
/// immediately so commands run in sequence see the new geometry.
pub fn layout_changed(doc: Doc) {
    let current = doc.current.get_untracked();
    let Some(old) = layout(doc) else {
        doc.go_to.set(Some(current));
        return;
    };
    let (vw, vh) = old.viewport;
    if vw <= 0. || vh <= 0. {
        doc.go_to.set(Some(current));
        return;
    }
    let pages = doc.pages.get_untracked();
    let view = view::layout_untracked();
    let fit = doc.fit.get_untracked();
    let zoom = Layout::zoom_for_view(fit, &pages, current, (vw, vh), &view);
    let layout = Layout::new_with(&pages, zoom, (vw, vh), view);
    let page = current.min(layout.rects.len().saturating_sub(1));
    let max = layout.max_scroll();
    let (sx, _) = doc.scroll.get_untracked();
    let sy = layout.scroll_to(page);
    LAYOUTS.with(|l| l.borrow_mut().insert(doc.id, layout));
    untrack(|| {
        doc.go_to.set(None);
        doc.zoom.set(zoom);
        doc.scroll.set((sx.clamp(0., max.0), sy));
    });
    asked_for(doc, page);
}

/// Zooms to `zoom`, keeping the content point under `anchor` (a point in the
/// view, logical pixels) where it is.
pub fn zoom_to(doc: Doc, zoom: f32, anchor: Option<(f32, f32)>) {
    let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    crate::pages::zoom_changed();
    let Some(old) = layout(doc) else {
        untrack(|| {
            doc.fit.set(Fit::Zoom(zoom));
            doc.zoom.set(zoom);
        });
        return;
    };
    let (ax, ay) = anchor.unwrap_or((old.viewport.0 / 2., old.viewport.1 / 2.));
    let (sx, sy) = doc.scroll.get_untracked();
    // Anchor in page terms: which page (hit-tested, so two-up picks the
    // page actually under the pointer), and where on it (in points).
    let content = (sx + ax, sy + ay);
    let page = old
        .page_at_point(content.0, content.1)
        .unwrap_or_else(|| old.page_at(content.1 - old.viewport.1 / 2.));
    let r = old.rects.get(page).copied().unwrap_or([0., 0., 1., 1.]);
    let on_page = ((content.0 - r[0]) / old.zoom, (content.1 - r[1]) / old.zoom);
    let pages = doc.pages.get_untracked();
    let new = Layout::new_with(&pages, zoom, old.viewport, old.view_layout());
    let nr = new.rects.get(page).copied().unwrap_or([0., 0., 1., 1.]);
    let target = (nr[0] + on_page.0 * zoom - ax, nr[1] + on_page.1 * zoom - ay);
    let max = new.max_scroll();
    let mut scroll = (target.0.clamp(0., max.0), target.1.clamp(0., max.1));
    if let Some((top, end)) = new.row_range(new.row_of(page)) {
        scroll.1 = scroll.1.clamp(top, end);
    }
    LAYOUTS.with(|l| l.borrow_mut().insert(doc.id, new));
    untrack(|| {
        doc.fit.set(Fit::Zoom(zoom));
        doc.zoom.set(zoom);
        doc.scroll.set(scroll);
    });
}

/// Maps a point in page points (document displayed orientation, top-left
/// origin) into view points after the view rotation (clockwise).
pub(crate) fn rotate_point(x: f32, y: f32, page_w: f32, page_h: f32, rotation: u16) -> (f32, f32) {
    match rotation % 360 {
        90 => (page_h - y, x),
        180 => (page_w - x, page_h - y),
        270 => (y, page_w - x),
        _ => (x, y),
    }
}

/// Maps a rectangle in page points into the rotated view's page points.
pub(crate) fn rotate_rect(rect: [f32; 4], page_w: f32, page_h: f32, rotation: u16) -> [f32; 4] {
    if rotation.is_multiple_of(360) {
        return rect;
    }
    let (x0, y0) = rotate_point(rect[0], rect[1], page_w, page_h, rotation);
    let (x1, y1) = rotate_point(rect[2], rect[3], page_w, page_h, rotation);
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

/// Whether `rect_in_points` on `page` can be seen.
pub fn in_view(doc: Doc, page: usize, rect_in_points: [f32; 4]) -> bool {
    let Some((l, [x0, y0, x1, y1])) = place_of(doc, page, rect_in_points) else { return false };
    let (sx, sy) = doc.scroll.get_untracked();
    let (vw, vh) = l.viewport;
    x0 >= sx && x1 <= sx + vw && y0 >= sy && y1 <= sy + vh
}

/// The layout, and where in it `rect_in_points` on `page` is.
fn place_of(doc: Doc, page: usize, rect_in_points: [f32; 4]) -> Option<(Layout, [f32; 4])> {
    let l = layout(doc)?;
    let r = l.rects.get(page).copied()?;
    let rect = doc
        .pages
        .with_untracked(|pages| {
            pages.get(page).map(|p| rotate_rect(rect_in_points, p.width, p.height, l.rotation))
        })
        .unwrap_or(rect_in_points);
    let zoom = l.zoom;
    let at = [r[0] + rect[0] * zoom, r[1] + rect[1] * zoom, r[0] + rect[2] * zoom, r[1] + rect[3] * zoom];
    Some((l, at))
}

/// Scrolls minimally so `rect_in_points` on `page` is in view, centring it
/// vertically when it was outside the view.
pub fn reveal(doc: Doc, page: usize, rect_in_points: [f32; 4]) {
    if layout(doc).is_none() {
        doc.go_to.set(Some(page));
        // Just opened: once it is laid out, to the place itself.
        spawn_local(async move {
            for _ in 0..40 {
                sleep(std::time::Duration::from_millis(50)).await;
                if !doc.scroll.is_alive() {
                    return;
                }
                if layout(doc).is_some() {
                    return reveal(doc, page, rect_in_points);
                }
            }
        })
        .detach();
        return;
    }
    let Some((l, [x0, y0, x1, y1])) = place_of(doc, page, rect_in_points) else { return };
    let (sx, _) = doc.scroll.get_untracked();
    let (vw, vh) = l.viewport;
    if !in_view(doc, page, rect_in_points) {
        let max = l.max_scroll();
        let ny = ((y0 + y1) / 2. - vh / 2.).clamp(0., max.1);
        let nx = if x0 < sx || x1 > sx + vw {
            ((x0 + x1) / 2. - vw / 2.).clamp(0., max.0)
        } else {
            sx.clamp(0., max.0)
        };
        doc.scroll.set((nx, ny));
    }
    if doc.current.get_untracked() != page {
        doc.current.set(page);
    }
    asked_for(doc, page);
}

/// The next zoom step above (or below) `zoom`.
pub fn step_zoom(zoom: f32, up: bool) -> f32 {
    if up {
        ZOOM_STEPS.iter().copied().find(|&z| z > zoom * 1.01).unwrap_or(MAX_ZOOM)
    } else {
        ZOOM_STEPS.iter().rev().copied().find(|&z| z < zoom * 0.99).unwrap_or(MIN_ZOOM)
    }
}

/// How far an arrow key scrolls.
const SCROLL_STEP: f32 = 60.;

/// Remembers that `page` was asked for, now that the scroll shows it.
fn asked_for(doc: Doc, page: usize) {
    let at = doc.scroll.get_untracked().1;
    ASKED.with(|a| a.borrow_mut().insert(doc.id, (page, at)));
}

/// The page asked for, if the view is still where that put it.
fn asked_page(doc: Doc, scroll_y: f32) -> Option<usize> {
    ASKED.with(|a| a.borrow().get(&doc.id).filter(|(_, at)| (at - scroll_y).abs() < 0.5).map(|(p, _)| *p))
}

/// One screen up or down: within a page taller than the view first, then to
/// the next one.
pub fn screen_step(doc: Doc, forward: bool) {
    let Some(l) = layout(doc) else { return show_page(doc, step_page(doc, forward)) };
    let y = doc.scroll.get_untracked().1;
    let row = l.row_of(doc.current.get_untracked());
    let Some(&(_, bottom)) = l.row_bounds.get(row) else { return };
    let height = l.viewport.1;
    // Some of what was read stays in view.
    let screen = (height * 0.9).max(1.);
    // A row shown on its own has its margin within.
    let pad = if l.continuous { PAD } else { 0. };
    let end = (bottom + pad - height).min(l.max_scroll().1);
    let start = l.scroll_to(l.rows[row].0);
    if forward && y + 1. < end {
        scroll_by(doc, 0., (y + screen).min(end) - y);
    } else if !forward && y > start + 1. {
        scroll_by(doc, 0., (y - screen).max(start) - y);
    } else {
        let page = step_page(doc, forward);
        show_page(doc, page);
        // Backwards, a tall page is entered at its end.
        if !forward && l.row_of(page) != row {
            let Some(&(_, bottom)) = l.row_bounds.get(l.row_of(page)) else { return };
            let end = (bottom + pad - height).min(l.max_scroll().1);
            let now = doc.scroll.get_untracked().1;
            if end > now {
                scroll_by(doc, 0., end - now);
                asked_for(doc, page);
            }
        }
    }
}

/// Scrolls by so much, as far as the pages go.
pub fn scroll_by(doc: Doc, dx: f32, dy: f32) {
    let Some(l) = layout(doc) else { return };
    let max = l.max_scroll();
    let (x, y) = doc.scroll.get_untracked();
    let (top, end) = l.row_range(l.row_of(doc.current.get_untracked())).unwrap_or((0., max.1));
    doc.scroll.set(((x + dx).clamp(0., max.0), (y + dy).clamp(top, end)));
}

/// The wheel where rows are shown one at a time: through the row, and at its
/// end on to the next.
fn scroll_rows(doc: Doc, l: &Layout, dx: f32, dy: f32, wheel: bool) {
    let row = l.row_of(doc.current.get_untracked());
    let Some((top, end)) = l.row_range(row) else { return };
    let y = doc.scroll.get_untracked().1.clamp(top, end);
    let now = std::time::Instant::now();
    let mut turn = TURN.get();
    // A flick of a touchpad goes on for a second: that is one page, not ten.
    let going_on = turn.last.is_some_and(|last| now.duration_since(last).as_millis() < 120);
    if !going_on || (turn.far > 0.) != (dy > 0.) {
        turn.far = 0.;
        turn.done = turn.done && going_on;
    }
    turn.last = Some(now);
    let over = (y - dy) - (y - dy).clamp(top, end);
    if over == 0. || dy == 0. {
        turn.far = 0.;
        TURN.set(turn);
        return scroll_by(doc, -dx, -dy);
    }
    scroll_by(doc, -dx, -dy);
    turn.far += dy;
    if turn.far.abs() >= 30. && (wheel || !turn.done) {
        turn = Turn { far: 0., done: true, last: turn.last };
        let page = step_page(doc, dy < 0.);
        if l.row_of(page) != row {
            show_page(doc, page);
            // Backwards, a tall page is entered at its end.
            if dy > 0.
                && let Some((_, end)) = layout(doc).and_then(|l| l.row_range(l.row_of(page)))
            {
                scroll_by(doc, 0., end - doc.scroll.get_untracked().1);
                asked_for(doc, page);
            }
        }
    }
    TURN.set(turn);
}

/// How far the wheel went on at the end of a row ([`scroll_rows`]).
#[derive(Clone, Copy, Default)]
struct Turn {
    far: f32,
    /// This movement has turned the page already.
    done: bool,
    last: Option<std::time::Instant>,
}

/// Extends the selection of a running drag to a point in content coordinates.
fn select_to(doc: Doc, l: &Layout, at: (f32, f32)) {
    let Some(head) = selection::hit_test(doc, l, &doc.pages.get_untracked(), at.0, at.1, true) else {
        return;
    };
    match (drag_mode(), UNIT.get()) {
        (mode @ (DragMode::Word | DragMode::Line), Some(unit)) => {
            selection::extend_by(doc, unit, head, mode == DragMode::Line);
        }
        _ => selection::extend_to(doc, head),
    }
}

fn is_selecting() -> bool {
    matches!(drag_mode(), DragMode::Select | DragMode::Word | DragMode::Line | DragMode::AnnotMarkup)
}

/// Scrolls on while a selection is dragged past the view's top or bottom:
/// the further, the faster.
fn scroll_along(doc: Doc, l: &Layout, local: (f32, f32)) {
    let over = local.1.min(0.) + (local.1 - l.viewport.1).max(0.);
    let running = BEYOND.replace((over != 0.).then_some((over, local))).is_some();
    if over == 0. || running {
        return;
    }
    spawn_local(async move {
        loop {
            sleep(std::time::Duration::from_millis(16)).await;
            let going = is_selecting() && DRAGGED.get() == Some(doc.id) && doc.scroll.is_alive();
            let Some((over, local)) = BEYOND.get().filter(|_| going) else {
                BEYOND.set(None);
                return;
            };
            let Some(l) = layout(doc) else { continue };
            scroll_by(doc, 0., (over * 0.3).clamp(-60., 60.));
            let (sx, sy) = doc.scroll.get_untracked();
            select_to(doc, &l, (local.0 + sx, local.1.clamp(0., l.viewport.1) + sy));
        }
    })
    .detach();
}

/// Space, held to pan, is no longer held.
pub fn let_go_of_space() {
    if let Some(space) = SPACE.get().filter(|s| s.is_alive() && s.get_untracked()) {
        space.set(false);
    }
}

/// The page view of the shown document.
pub fn page_view(doc: Doc) -> Component {
    component_props(doc, |doc| {
        // The view's size, learned when it lays out.
        let viewport = signal((0f32, 0f32));
        let space = signal(false);
        let panning = signal(false);
        SPACE.set(Some(space));
        // From the preferences too, the page being read stays.
        let mut first = true;
        effect(move || {
            view::state().page_gaps.track();
            if !std::mem::take(&mut first) {
                untrack(|| layout_changed(doc.get()));
            }
        });
        move |window, _| render(doc.get(), viewport, space, panning, window)
    })
}

fn render(
    doc: Doc,
    viewport: Signal<(f32, f32)>,
    space: Signal<bool>,
    panning: Signal<bool>,
    window: &mut Window,
) -> impl IntoElement + use<> {
    let t = use_theme();
    let _ = pages::tick();
    let _ = crate::find::tick();
    crate::edit_text::paint_tick();
    crate::content::paint_tick();
    crate::snapshot::paint_tick();
    crate::measure::paint_tick();
    crate::ocr::paint_tick();
    crate::sign::paint_tick();
    crate::a11y::flash_tick();
    let _ = doc.column.get();
    let pages_info = doc.pages.get();
    let look = doc.look.get();
    let (vw, vh) = viewport.get();
    let fit = doc.fit.get();
    let current = doc.current.get_untracked();
    let view = view::layout();
    let tool = view::state().tool.get();
    let _rulers = view::state().rulers.get();
    let selection = doc.selection.get();
    let spoken = crate::aloud::spot(doc);
    let annotations = doc.annotations.get();
    let selected_annot = doc.selected_annot.get();
    let fields = doc.forms.get();
    let highlight_fields = view::state().highlight_fields.get();
    let focused_field = crate::forms::focused_widget(doc);
    let space_down = space.get();
    let panning_now = panning.get();
    let zoom = if vw > 0. { Layout::zoom_for_view(fit, &pages_info, current, (vw, vh), &view) } else { 1. };
    let layout = Layout::new_with(&pages_info, zoom, (vw, vh), view);
    let max = layout.max_scroll();
    let (mut sx, mut sy) = doc.scroll.get();
    if vw > 0. {
        // A zoom that came to be here (the view was resized, a page was turned
        // or Fit Page came to a page of another size) keeps the same spot of
        // the same page in view; a raw pixel offset would land somewhere else.
        if let Some(prev) = layout_of(doc.id)
            && prev.viewport.0 > 0.
            && (prev.zoom - zoom).abs() > 1e-4
            && prev.rects.len() == layout.rects.len()
            && !layout.rects.is_empty()
        {
            let asked = asked_page(doc, sy);
            // The top of the view stays, or its middle, which says what page
            // is the current one, if only that changed.
            let (page, down) = match asked {
                Some(page) => (page.min(prev.rects.len() - 1), 0.),
                None if prev.viewport != (vw, vh) => {
                    (prev.rects.partition_point(|r| r[1] + r[3] < sy).min(prev.rects.len() - 1), 0.)
                }
                None => (prev.page_at(sy), vh / 2.),
            };
            let (old, new) = (prev.rects[page], layout.rects[page]);
            let within = ((sy + down - old[1]) / old[3].max(1.)).clamp(-0.5, 1.);
            sy = (new[1] + within * new[3] - down).clamp(0., max.1);
            sx *= zoom / prev.zoom;
            untrack(|| doc.scroll.set((sx, sy)));
            asked_for(doc, asked.unwrap_or(if down > 0. { current } else { layout.page_at(sy) }));
        }
        if let Some(page) = doc.go_to.get() {
            let at = OPEN_AT.with(|o| o.borrow_mut().remove(&doc.id));
            sy = match (at, layout.rects.get(page)) {
                (Some((for_page, down)), Some(r)) if for_page == page && layout.continuous => {
                    r[1] + down * r[3]
                }
                _ => layout.scroll_to(page),
            };
            untrack(|| {
                doc.go_to.set(None);
                doc.scroll.set((sx, sy.clamp(0., max.1)));
            });
            asked_for(doc, page.min(layout.rects.len().saturating_sub(1)));
        }
        sx = sx.clamp(0., max.0);
        sy = sy.clamp(0., max.1);
        let page =
            asked_page(doc, sy).filter(|p| *p < layout.rects.len()).unwrap_or_else(|| layout.page_at(sy));
        untrack(|| {
            // What is pressed is found by it: it must be what is drawn.
            if doc.scroll.get() != (sx, sy) {
                doc.scroll.set((sx, sy));
            }
            if doc.current.get() != page {
                doc.current.set(page);
            }
            if doc.zoom.get() != zoom {
                doc.zoom.set(zoom);
            }
        });
        LAYOUTS.with(|l| l.borrow_mut().insert(doc.id, layout.clone()));
        crate::text::warm(doc, &pages_in_view(&layout, (sx, sy)));
    }
    let id = doc.id;
    let content = layout.content;
    let paper_edge: Hsla = t.border;
    let selection_color = t.accent.opacity(0.32);
    let accent = t.accent;
    let focus = page_focus();

    let on_drag = move |e: &DragEvent, window: &mut Window, cx: &mut ripplet::gpui::App| {
        if e.button != MouseButton::Left {
            // The menu that opens is about the comment under the pointer.
            if e.button == MouseButton::Right
                && matches!(e.phase, DragPhase::Start)
                && let Some(l) = layout_of(doc.id)
            {
                let (sx, sy) = doc.scroll.get_untracked();
                let at = (f32::from(e.local.x) + sx, f32::from(e.local.y) + sy);
                let under = annot::annotation_at(doc, &l, &doc.pages.get_untracked(), at.0, at.1);
                if doc.selected_annot.get_untracked() != under {
                    doc.selected_annot.set(under);
                }
            }
            return;
        }
        // A drag belongs to the document it began in: the next tab's
        // shortcut can bring another to the front meanwhile.
        match e.phase {
            DragPhase::Start => DRAGGED.set(Some(doc.id)),
            _ if DRAGGED.get() != Some(doc.id) => {
                set_drag_mode(DragMode::None);
                annot::cancel_gesture();
                MARQUEE.with(|m| *m.borrow_mut() = None);
                panning.set(false);
                crate::quickbar::set_pressed(false);
                return;
            }
            _ => {}
        }
        // The quick-action bar hides while the button is down.
        match e.phase {
            DragPhase::Start => crate::quickbar::set_pressed(true),
            DragPhase::End => crate::quickbar::set_pressed(false),
            _ => {}
        }
        let Some(l) = layout_of(doc.id) else { return };
        let local = (f32::from(e.local.x), f32::from(e.local.y));
        let (sx, sy) = doc.scroll.get_untracked();
        let content_pos = (local.0 + sx, local.1 + sy);
        let tool_now = view::state().tool.get_untracked();
        let pan = tool_now == view::Tool::Hand || space.get_untracked();
        match e.phase {
            DragPhase::Start => {
                // A page gone to by its thumbnail is no longer meant when
                // reading goes on: Delete would take it, out of sight.
                if doc.selected.with_untracked(|s| s.len() == 1) {
                    doc.selected.set(Default::default());
                }
                let plain = e.click_count < 2 && !e.modifiers.modified() && !space.get_untracked();
                if plain && matches!(tool_now, view::Tool::Select | view::Tool::Hand) {
                    crate::links::pressed(doc, &l, &doc.pages.get_untracked(), content_pos);
                } else {
                    crate::links::unpress();
                }
                if pan {
                    set_drag_mode(DragMode::Pan);
                    panning.set(true);
                    window.refresh();
                    return;
                }
                let pages = doc.pages.get_untracked();
                // Grab an annotation: any one with Select or Fill & Sign (so a
                // placed signature moves instead of getting a twin), only the
                // selected one with the commenting tools. A double click
                // still opens it for editing.
                let grab_any = matches!(tool_now, view::Tool::Select | view::Tool::FillSign);
                if e.click_count < 2
                    && matches!(tool_now, view::Tool::Select | view::Tool::FillSign | view::Tool::Comment)
                    && annot::gesture_start(doc, &l, &pages, content_pos.0, content_pos.1, grab_any)
                {
                    set_drag_mode(DragMode::AnnotMove);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::MarqueeZoom {
                    MARQUEE.with(|m| *m.borrow_mut() = Some([local.0, local.1, local.0, local.1]));
                    set_drag_mode(DragMode::MarqueeZoom);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Measure {
                    if let Err(err) = crate::measure::pointer_click(
                        doc,
                        &l,
                        &pages,
                        content_pos.0,
                        content_pos.1,
                        e.click_count,
                    ) {
                        toast::error(err);
                    }
                    set_drag_mode(DragMode::None);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Camera {
                    let dragging =
                        crate::ocr::camera_pointer_down(doc, &l, &pages, content_pos.0, content_pos.1);
                    set_drag_mode(if dragging { DragMode::CameraCorner } else { DragMode::None });
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::PrepareForm {
                    if let Err(err) =
                        crate::forms_author::pointer_down(doc, &l, &pages, content_pos, e.click_count)
                    {
                        toast::error(err);
                    }
                    set_drag_mode(DragMode::FormPrepare);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::AddText {
                    if let Some(page) = l.page_at_point(content_pos.0, content_pos.1)
                        && let Some(info) = pages.get(page)
                        && let Some(view_pt) =
                            annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    {
                        crate::content::add_text_clicked(doc, page, view_pt);
                    }
                    set_drag_mode(DragMode::None);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Link {
                    if let Some(reason) = doc.read_only.get_untracked() {
                        toast::error(reason);
                        set_drag_mode(DragMode::None);
                        return;
                    }
                    let Some(page) = l.page_at_point(content_pos.0, content_pos.1) else {
                        set_drag_mode(DragMode::None);
                        return;
                    };
                    let Some(info) = pages.get(page) else { return };
                    let Some(view_pt) =
                        annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    else {
                        return;
                    };
                    crate::content::link_draft_start(doc, page, view_pt);
                    set_drag_mode(DragMode::Link);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Snapshot || tool_now == view::Tool::ColumnSelect {
                    let Some(page) = l.page_at_point(content_pos.0, content_pos.1) else {
                        set_drag_mode(DragMode::None);
                        return;
                    };
                    let Some(info) = pages.get(page) else { return };
                    let Some(view_pt) =
                        annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    else {
                        return;
                    };
                    crate::snapshot::draft_start(doc, page, view_pt);
                    set_drag_mode(if tool_now == view::Tool::Snapshot {
                        DragMode::Snapshot
                    } else {
                        DragMode::ColumnSelect
                    });
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::EditText {
                    if let Err(err) = crate::edit_text::pointer_down(doc, &l, &pages, content_pos) {
                        toast::error(err);
                    }
                    set_drag_mode(DragMode::EditText);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Sign {
                    let Some(page) = l.page_at_point(content_pos.0, content_pos.1) else {
                        set_drag_mode(DragMode::None);
                        return;
                    };
                    let Some(info) = pages.get(page) else { return };
                    let Some(view_pt) =
                        annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    else {
                        return;
                    };
                    crate::sign::draft_start(doc, page, view_pt);
                    set_drag_mode(DragMode::Sign);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Redact {
                    if let Some(reason) = doc.read_only.get_untracked() {
                        toast::error(reason);
                        set_drag_mode(DragMode::None);
                        return;
                    }
                    let Some(page) = l.page_at_point(content_pos.0, content_pos.1) else {
                        set_drag_mode(DragMode::None);
                        return;
                    };
                    let Some(info) = pages.get(page) else { return };
                    let Some(view_pt) =
                        annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    else {
                        return;
                    };
                    crate::redact::draft_start(doc, page, view_pt);
                    set_drag_mode(DragMode::RedactMark);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::FillSign {
                    let Some(page) = l.page_at_point(content_pos.0, content_pos.1) else {
                        if let Err(err) = crate::fillsign::click_off_page(doc) {
                            toast::error(err);
                        }
                        set_drag_mode(DragMode::None);
                        window.refresh();
                        return;
                    };
                    let Some(info) = pages.get(page) else { return };
                    let Some(view_pt) =
                        annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    else {
                        return;
                    };
                    if let Err(err) = crate::fillsign::page_clicked(doc, page, info, view_pt) {
                        toast::error(err);
                    }
                    set_drag_mode(DragMode::None);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Comment {
                    if let Some(reason) = doc.read_only.get_untracked() {
                        toast::error(reason);
                        set_drag_mode(DragMode::None);
                        return;
                    }
                    let Some(page) = l.page_at_point(content_pos.0, content_pos.1) else {
                        set_drag_mode(DragMode::None);
                        return;
                    };
                    let Some(info) = pages.get(page) else { return };
                    let Some(view_pt) =
                        annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    else {
                        return;
                    };
                    let active = annot::active_tool();
                    if active.markup_kind().is_some() {
                        let Some(pos) =
                            selection::glyph_box_at(doc, &l, &pages, content_pos.0, content_pos.1)
                        else {
                            set_drag_mode(DragMode::None);
                            return;
                        };
                        if e.click_count >= 3 {
                            selection::select_line(doc, pos);
                        } else if e.click_count == 2 {
                            selection::select_word(doc, pos);
                        } else {
                            selection::set(doc, pos, pos);
                        }
                        set_drag_mode(DragMode::AnnotMarkup);
                    } else {
                        if active.has_corners() {
                            if let Err(err) =
                                annot::corner_pressed(doc, page, active, view_pt, e.click_count, l.zoom)
                            {
                                toast::error(err);
                            }
                        } else {
                            annot::draft_start(doc, page, active, view_pt);
                        }
                        set_drag_mode(DragMode::AnnotDraw);
                        window.refresh();
                    }
                    return;
                }
                if tool_now == view::Tool::Select && e.modifiers.alt {
                    let Some(page) = l.page_at_point(content_pos.0, content_pos.1) else {
                        set_drag_mode(DragMode::None);
                        return;
                    };
                    let Some(info) = pages.get(page) else { return };
                    let Some(view_pt) =
                        annot::content_to_view_point(&l, page, info, content_pos.0, content_pos.1)
                    else {
                        return;
                    };
                    crate::snapshot::draft_start(doc, page, view_pt);
                    set_drag_mode(DragMode::ColumnSelect);
                    window.refresh();
                    return;
                }
                if let Some((field, widget)) =
                    crate::forms::widget_at(doc, &l, &pages, content_pos.0, content_pos.1)
                {
                    if let Err(err) = crate::forms::press_widget(doc, field, widget, window, cx) {
                        toast::error(err);
                    }
                    set_drag_mode(DragMode::None);
                    window.refresh();
                    return;
                }
                crate::forms::page_clicked(doc);
                if tool_now == view::Tool::Select
                    && let Some(key) = annot::annotation_at(doc, &l, &pages, content_pos.0, content_pos.1)
                {
                    if e.click_count >= 2 {
                        if let Err(err) = annot::open_edit(doc, key.0, key.1) {
                            toast::error(err);
                        }
                    } else {
                        doc.selected_annot.set(Some(key));
                        if doc.current.get_untracked() != key.0 {
                            doc.current.set(key.0);
                        }
                    }
                    set_drag_mode(DragMode::None);
                    window.refresh();
                    return;
                }
                if tool_now == view::Tool::Select && doc.selected_annot.get_untracked().is_some() {
                    doc.selected_annot.set(None);
                }
                let Some(pos) = selection::glyph_box_at(doc, &l, &pages, content_pos.0, content_pos.1) else {
                    selection::clear(doc);
                    // A drag that starts in the margin or between lines still
                    // selects, from the glyph nearest the press.
                    let anchor = (tool_now == view::Tool::Select && e.click_count < 2)
                        .then(|| selection::hit_test(doc, &l, &pages, content_pos.0, content_pos.1, true))
                        .flatten();
                    BLANK_ANCHOR.with(|a| a.set(anchor.map(|g| (g, content_pos))));
                    set_drag_mode(if anchor.is_some() { DragMode::SelectFromBlank } else { DragMode::None });
                    return;
                };
                if e.click_count >= 3 {
                    selection::select_line(doc, pos);
                    set_drag_mode(DragMode::Line);
                    UNIT.set(doc.selection.get_untracked().map(|s| s.ordered()));
                } else if e.click_count == 2 {
                    selection::select_word(doc, pos);
                    set_drag_mode(DragMode::Word);
                    UNIT.set(doc.selection.get_untracked().map(|s| s.ordered()));
                } else if plain && tool_now == view::Tool::Select && crate::board::takes(doc, pos) {
                    set_drag_mode(DragMode::Passage);
                } else {
                    selection::set(doc, pos, pos);
                    set_drag_mode(DragMode::Select);
                }
            }
            DragPhase::Move => match drag_mode() {
                DragMode::Pan => {
                    let max = l.max_scroll();
                    let (dx, dy) = (f32::from(e.delta.x), f32::from(e.delta.y));
                    doc.scroll.update(|s| {
                        s.0 = (s.0 - dx).clamp(0., max.0);
                        s.1 = (s.1 - dy).clamp(0., max.1);
                    });
                }
                DragMode::MarqueeZoom => {
                    let local = (f32::from(e.local.x), f32::from(e.local.y));
                    MARQUEE.with(|m| {
                        if let Some(r) = m.borrow_mut().as_mut() {
                            r[2] = local.0;
                            r[3] = local.1;
                        }
                    });
                    window.refresh();
                }
                DragMode::Passage => crate::board::carry(doc, e.position, e.total()),
                DragMode::SelectFromBlank => {
                    // Start selecting once the pointer has really moved.
                    if let Some((anchor, start)) = BLANK_ANCHOR.with(|a| a.get())
                        && (content_pos.0 - start.0).hypot(content_pos.1 - start.1) > 4.
                    {
                        BLANK_ANCHOR.with(|a| a.set(None));
                        selection::set(doc, anchor, anchor);
                        set_drag_mode(DragMode::Select);
                        let pages = doc.pages.get_untracked();
                        if let Some(pos) =
                            selection::hit_test(doc, &l, &pages, content_pos.0, content_pos.1, true)
                        {
                            selection::extend_to(doc, pos);
                        }
                    }
                }
                DragMode::Select | DragMode::AnnotMarkup | DragMode::Word | DragMode::Line => {
                    // A hand that shook during two clicks stays at the word.
                    if f32::from(e.total().x).hypot(f32::from(e.total().y)) > 2. {
                        select_to(doc, &l, content_pos);
                        scroll_along(doc, &l, local);
                    }
                    if drag_mode() == DragMode::AnnotMarkup {
                        window.refresh();
                    }
                }
                DragMode::AnnotDraw => {
                    let pages = doc.pages.get_untracked();
                    annot::draft_move(doc, &l, &pages, content_pos.0, content_pos.1);
                    window.refresh();
                }
                DragMode::RedactMark => {
                    let pages = doc.pages.get_untracked();
                    crate::redact::draft_move(doc, &l, &pages, content_pos.0, content_pos.1);
                    window.refresh();
                }
                DragMode::AnnotMove => {
                    let pages = doc.pages.get_untracked();
                    annot::gesture_move(&l, &pages, content_pos.0, content_pos.1);
                    window.refresh();
                }
                DragMode::EditText => {
                    let pages = doc.pages.get_untracked();
                    crate::edit_text::pointer_move(doc, &l, &pages, content_pos);
                    window.refresh();
                }
                DragMode::Link => {
                    let pages = doc.pages.get_untracked();
                    crate::content::link_draft_move(doc, &l, &pages, content_pos.0, content_pos.1);
                    window.refresh();
                }
                DragMode::Snapshot | DragMode::ColumnSelect => {
                    let pages = doc.pages.get_untracked();
                    crate::snapshot::draft_move(doc, &l, &pages, content_pos.0, content_pos.1);
                    window.refresh();
                }
                DragMode::FormPrepare => {
                    let pages = doc.pages.get_untracked();
                    crate::forms_author::pointer_move(doc, &l, &pages, content_pos);
                    window.refresh();
                }
                DragMode::CameraCorner => {
                    let pages = doc.pages.get_untracked();
                    crate::ocr::camera_drag_move(doc, &l, &pages, content_pos.0, content_pos.1);
                    window.refresh();
                }
                DragMode::Sign => {
                    let pages = doc.pages.get_untracked();
                    crate::sign::draft_move(doc, &l, &pages, content_pos.0, content_pos.1);
                    window.refresh();
                }
                _ => {}
            },
            DragPhase::End => {
                let mode = drag_mode();
                set_drag_mode(DragMode::None);
                if mode == DragMode::Passage && !crate::board::drop_at(doc, e.position) {
                    selection::clear(doc);
                }
                // A click, not a drag: read on from that word.
                if mode == DragMode::Select
                    && tool_now == view::Tool::Select
                    && crate::aloud::is_open(doc)
                    && let Some(s) = doc.selection.get_untracked()
                    && s.anchor == s.head
                {
                    crate::aloud::jump(s.anchor);
                }
                if mode == DragMode::MarqueeZoom {
                    let rect = MARQUEE.with(|m| m.borrow_mut().take());
                    if let Some(mut r) = rect {
                        r = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
                        zoom_to_view_rect(doc, r);
                    }
                }
                if mode == DragMode::AnnotMarkup {
                    let active = annot::active_tool();
                    // A click without a drag marks nothing.
                    if doc.selection.get_untracked().is_some_and(|s| s.anchor == s.head) && e.click_count < 2
                    {
                        selection::clear(doc);
                    }
                    if doc.selection.get_untracked().is_some()
                        && let Err(err) = annot::apply_markup(doc, active)
                    {
                        toast::error(err);
                    }
                } else if mode == DragMode::AnnotDraw
                    && let Err(err) = annot::draft_finish(doc)
                {
                    toast::error(err);
                }
                if mode == DragMode::RedactMark
                    && let Err(err) = crate::redact::draft_finish(doc)
                {
                    toast::error(err);
                }
                if mode == DragMode::AnnotMove
                    && let Err(err) = annot::gesture_end(doc)
                {
                    toast::error(err);
                }
                if mode == DragMode::EditText
                    && let Err(err) = crate::edit_text::pointer_up(doc)
                {
                    toast::error(err);
                }
                if mode == DragMode::Link
                    && let Err(err) = crate::content::link_draft_finish(doc)
                {
                    toast::error(err);
                }
                if mode == DragMode::Snapshot
                    && let Err(err) = crate::snapshot::draft_finish_snapshot(doc)
                {
                    toast::error(err);
                }
                if mode == DragMode::ColumnSelect
                    && let Err(err) = crate::snapshot::draft_finish_column(doc)
                {
                    toast::error(err);
                }
                if mode == DragMode::FormPrepare
                    && let Err(err) = crate::forms_author::pointer_up(doc, &l)
                {
                    toast::error(err);
                }
                if mode == DragMode::CameraCorner {
                    crate::ocr::camera_drag_end();
                }
                if mode == DragMode::Sign
                    && let Err(err) = crate::sign::draft_finish(doc)
                {
                    toast::error(err);
                }
                if panning.get_untracked() {
                    panning.set(false);
                }
                crate::links::released(doc, &l, content_pos);
                window.refresh();
            }
            _ => {}
        }
    };

    let on_scroll = move |e: &ScrollEvent, window: &mut Window, _: &mut ripplet::gpui::App| {
        let Some(l) = layout_of(id) else { return };
        crate::toolstrip::hush();
        crate::links::pointer_moved(doc, &l, None);
        let delta = e.delta.pixel_delta(px(16.));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if e.modifiers.platform || e.modifiers.control {
            let origin = ORIGIN.with(|o| *o.borrow());
            let anchor = (f32::from(e.position.x) - origin.0, f32::from(e.position.y) - origin.1);
            let factor = (dy / 400.).exp();
            zoom_to(doc, l.zoom * factor, Some(anchor));
        } else {
            let (dx, dy) = if e.modifiers.shift && dx == 0. { (dy, 0.) } else { (dx, dy) };
            if l.continuous {
                scroll_by(doc, -dx, -dy);
            } else {
                scroll_rows(doc, &l, dx, dy, !e.delta.precise());
            }
        }
        window.refresh();
    };

    let canvas_layout = layout.clone();
    let area = drag_area("page-view-drag", on_drag)
        .debug_selector(|| "page-view".into())
        .role(ripplet::gpui::Role::Document)
        .a11y_synthetic_children(crate::reader::describe(doc, &layout, (sx, sy), window))
        .key_context("PageView")
        .track_focus(&focus)
        .size_full()
        .on_scroll(on_scroll)
        // Touchpad pinch zooms about the pinch's centre, like Ctrl+scroll.
        .on_pinch(move |e: &ripplet::gpui::PinchEvent, _, _| {
            let Some(l) = layout_of(id) else { return };
            let origin = ORIGIN.with(|o| *o.borrow());
            let anchor = (f32::from(e.position.x) - origin.0, f32::from(e.position.y) - origin.1);
            zoom_to(doc, l.zoom * (1. + e.delta).max(0.05), Some(anchor));
        })
        .on_drop(move |paths: &ripplet::gpui::ExternalPaths, _, _| {
            crate::home::open_dropped(paths.paths());
        })
        .on_mouse_move(move |e: &ripplet::gpui::MouseMoveEvent, window, _| {
            if let Some(l) = layout_of(id) {
                let (ox, oy) = ORIGIN.with(|o| *o.borrow());
                let (sx, sy) = doc.scroll.get_untracked();
                let at = (f32::from(e.position.x) - ox + sx, f32::from(e.position.y) - oy + sy);
                let looking = matches!(view::state().tool.get_untracked(), Tool::Select | Tool::Hand);
                crate::links::pointer_moved(doc, &l, (looking && e.pressed_button.is_none()).then_some(at));
            }
            if annot::placing_corners(doc)
                && e.pressed_button.is_none()
                && let Some(l) = layout_of(id)
            {
                let (ox, oy) = ORIGIN.with(|o| *o.borrow());
                let (sx, sy) = doc.scroll.get_untracked();
                let at = (f32::from(e.position.x) - ox + sx, f32::from(e.position.y) - oy + sy);
                annot::draft_move(doc, &l, &doc.pages.get_untracked(), at.0, at.1);
            }
            if view::state().tool.get_untracked() == Tool::Measure {
                let (ox, oy) = ORIGIN.with(|o| *o.borrow());
                let (sx, sy) = doc.scroll.get_untracked();
                let content = (f32::from(e.position.x) - ox + sx, f32::from(e.position.y) - oy + sy);
                let pages = doc.pages.get_untracked();
                let _ = with_layout(doc.id, |l| {
                    crate::measure::pointer_move(doc, l, &pages, content.0, content.1);
                });
            }
            window.refresh();
        })
        .on_action(move |_: &crate::forms::FormTab, window, cx| {
            crate::forms::tab_move(doc, true, window, cx);
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_action(move |_: &crate::forms::FormBackTab, window, cx| {
            crate::forms::tab_move(doc, false, window, cx);
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_key_down(move |e: &KeyDownEvent, window, cx| {
            let key = e.keystroke.key.as_str();
            let form_key = if is_space_key(key) {
                "space"
            } else if key.eq_ignore_ascii_case("enter") || key.eq_ignore_ascii_case("return") {
                "enter"
            } else if key.eq_ignore_ascii_case("escape") {
                "escape"
            } else {
                ""
            };
            let plain = !e.keystroke.modifiers.modified();
            let list_key = if form_key.is_empty() { key } else { form_key };
            if plain && crate::forms::list_key(doc, list_key) {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !form_key.is_empty() && crate::forms::key_pressed(doc, form_key) {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if view::state().tool.get_untracked() == view::Tool::PrepareForm {
                let lower = key.to_lowercase();
                let prepare_key = if lower == "backspace" {
                    "backspace"
                } else if lower == "delete" {
                    "delete"
                } else if lower == "escape" {
                    "escape"
                } else if lower == "enter" || lower == "return" {
                    "enter"
                } else {
                    ""
                };
                if !prepare_key.is_empty() {
                    match crate::forms_author::key_pressed(doc, prepare_key) {
                        Ok(true) => {
                            window.refresh();
                            window.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                        Ok(false) => {}
                        Err(err) => {
                            toast::error(err);
                            window.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                    }
                }
            }
            if view::state().tool.get_untracked() == view::Tool::EditText
                && key.eq_ignore_ascii_case("backspace")
                && !crate::edit_text::is_editing()
                && crate::edit_text::has_image_selection()
            {
                command::trigger("edit.edit-text.delete", Args::new());
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if annot::placing_corners(doc) {
                let done = match key {
                    "escape" => {
                        annot::cancel_corners();
                        true
                    }
                    "enter" | "return" => {
                        if let Err(err) = annot::finish_corners(doc) {
                            toast::error(err);
                        }
                        true
                    }
                    "backspace" | "delete" => annot::undo_corner(doc),
                    _ => false,
                };
                if done {
                    window.refresh();
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
            }
            if view::state().tool.get_untracked() == view::Tool::Measure {
                match key {
                    "escape" => {
                        crate::measure::cancel_draft();
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    "enter" | "return" => {
                        if let Err(err) = crate::measure::finish_draft(doc) {
                            toast::error(err);
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    "backspace" | "delete" if crate::measure::undo_vertex() => {
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
            if view::state().tool.get_untracked() == view::Tool::Camera {
                match key {
                    "escape" => {
                        view::set_tool(view::Tool::Select);
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    "enter" | "return" => {
                        crate::ocr::enhance_current_camera();
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
            let step = match key {
                "up" => Some((0., -SCROLL_STEP)),
                "down" => Some((0., SCROLL_STEP)),
                "left" => Some((-SCROLL_STEP, 0.)),
                "right" => Some((SCROLL_STEP, 0.)),
                _ => None,
            };
            if let Some((dx, dy)) = step.filter(|_| plain) {
                scroll_by(doc, dx, dy);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if is_space_key(key) {
                if !space.get_untracked() {
                    space.set(true);
                }
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .on_key_up(move |e: &KeyUpEvent, window, _| {
            if is_space_key(&e.keystroke.key) {
                if space.get_untracked() {
                    space.set(false);
                }
                window.prevent_default();
            }
        })
        .child(
            canvas(
                move |bounds, window, _| {
                    let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    ORIGIN
                        .with(|o| *o.borrow_mut() = (f32::from(bounds.origin.x), f32::from(bounds.origin.y)));
                    if viewport.get_untracked() != size {
                        viewport.set(size);
                        crate::toolstrip::set_room(size.0, size.1);
                    }
                    // The page cursor applies only where the pages are the
                    // topmost thing: the dock and popups over them keep
                    // their own.
                    window.insert_hitbox(bounds, ripplet::gpui::HitboxBehavior::Normal)
                },
                move |_, hitbox: ripplet::gpui::Hitbox, window: &mut Window, cx: &mut ripplet::gpui::App| {
                    let bounds = hitbox.bounds;
                    let started = std::time::Instant::now();
                    pages::take_blank();
                    paint_pages(
                        window,
                        cx,
                        bounds,
                        doc,
                        look,
                        &pages_info,
                        &canvas_layout,
                        (sx, sy),
                        paper_edge,
                        selection.as_ref(),
                        selection_color,
                        &annotations,
                        selected_annot,
                        accent,
                        &fields,
                        highlight_fields,
                        focused_field,
                        tool == view::Tool::EditText,
                        spoken.clone(),
                    );
                    update_cursor(
                        window,
                        &hitbox,
                        doc,
                        &pages_info,
                        &canvas_layout,
                        (sx, sy),
                        tool,
                        space_down,
                        panning_now,
                    );
                    if crate::bench::active() {
                        crate::bench::frame(doc, window, started.elapsed(), pages::take_blank());
                    }
                },
            )
            .size_full(),
        )
        .child(scrollbar(doc, (vw, vh), content, sy));

    let menu = context_menu("page-view-menu", area, || {
        vec![
            command::menu_item("selection.highlight"),
            command::menu_item("selection.underline"),
            command::menu_item("selection.strikeout"),
            command::menu_item("selection.comment"),
            command::menu_item("redact.mark-selection"),
            MenuItem::separator(),
            command::menu_item("annot.edit"),
            command::menu_item("annot.reply"),
            command::menu_item("annot.delete"),
            MenuItem::separator(),
            command::menu_item("edit.undo"),
            command::menu_item("edit.redo"),
            MenuItem::separator(),
            command::menu_item("edit.copy"),
            command::menu_item("edit.select-all"),
            command::menu_item("find.selection"),
            command::menu_item("aloud.selection"),
        ]
    })
    .fill();
    let shell = div()
        .id("page-view-shell")
        .capture_key_down(|_, _, _| {
            if crate::edit_text::is_editing() {
                crate::toolstrip::hush();
            }
        })
        .relative()
        .size_full()
        .child(menu)
        .child(crate::forms::overlay(doc, &layout, (sx, sy)))
        .child(crate::fillsign::overlay(doc, &layout, (sx, sy)))
        .child(crate::edit_text::overlay(doc, &layout, (sx, sy), window))
        .child(crate::find::bar(doc))
        .child(crate::aloud::bar(doc))
        .child(crate::quickbar::overlay(doc, &layout, (sx, sy)))
        .child(crate::links::overlay(doc, &layout, (sx, sy)))
        .when(!view::state().read_mode.get(), |d| d.child(crate::toolstrip::overlay(doc)));
    let mut root = div().size_full().flex().flex_col().min_h_0();
    if tool == view::Tool::Comment {
        root = root.child(annot::toolbar(doc));
    } else if tool == view::Tool::Redact {
        root = root.child(crate::redact::toolbar(doc));
    } else if tool == view::Tool::FillSign {
        root = root.child(crate::fillsign::toolbar(doc));
    } else if tool == view::Tool::EditText {
        root = root.child(crate::edit_text::toolbar(doc));
    } else if tool == view::Tool::AddText || tool == view::Tool::Link {
        root = root.child(crate::content::toolbar(doc));
    } else if tool == view::Tool::Snapshot || tool == view::Tool::ColumnSelect {
        root = root.child(crate::snapshot::toolbar(doc));
    } else if tool == view::Tool::PrepareForm {
        root = root.child(crate::forms_author::toolbar(doc));
    } else if tool == view::Tool::Measure {
        root = root.child(crate::measure::toolbar(doc));
    } else if tool == view::Tool::Camera {
        root = root.child(crate::ocr::camera_toolbar(doc));
    } else if tool == view::Tool::Sign {
        root = root.child(crate::sign::toolbar(doc));
    }
    root.child(div().flex_1().min_h_0().relative().child(shell))
}

fn is_space_key(key: &str) -> bool {
    let key = key.to_lowercase();
    key == " " || key == "space"
}

/// Sets the mouse cursor where the pages are topmost: hands and resize arrows
/// over annotations a press would move or resize, the tool's own cursor
/// (crosshair, I-beam), an I-beam over text, or the hands while panning.
#[allow(clippy::too_many_arguments)]
fn update_cursor(
    window: &mut Window,
    hitbox: &ripplet::gpui::Hitbox,
    doc: Doc,
    pages: &[PageInfo],
    layout: &Layout,
    scroll: (f32, f32),
    tool: view::Tool,
    space_down: bool,
    panning: bool,
) {
    let mouse = window.mouse_position();
    let mut set = |style: CursorStyle| window.set_cursor_style(style, hitbox);
    let mx = f32::from(mouse.x);
    let my = f32::from(mouse.y);
    let bounds = hitbox.bounds;
    let origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    if mx < origin.0
        || my < origin.1
        || mx > origin.0 + f32::from(bounds.size.width)
        || my > origin.1 + f32::from(bounds.size.height)
    {
        return;
    }
    let on_link = matches!(tool, view::Tool::Select | view::Tool::Hand)
        && !space_down
        && !panning
        && crate::links::clickable(doc, layout, pages, (mx - origin.0 + scroll.0, my - origin.1 + scroll.1));
    if on_link {
        set(CursorStyle::PointingHand);
        return;
    }
    if tool == view::Tool::Hand || space_down || panning {
        let style = if panning { CursorStyle::ClosedHand } else { CursorStyle::OpenHand };
        set(style);
        return;
    }
    let cx = mx - origin.0 + scroll.0;
    let cy = my - origin.1 + scroll.1;
    // Annotations that a press would move or resize: hands and arrows.
    let drag_any = match tool {
        view::Tool::Select | view::Tool::FillSign => Some(true),
        view::Tool::Comment => Some(false),
        _ => None,
    };
    if let Some(any) = drag_any
        && let Some(style) = annot::drag_cursor(doc, layout, pages, cx, cy, any)
    {
        set(style);
        return;
    }
    if tool == view::Tool::PrepareForm {
        set(crate::forms_author::cursor_at(doc, layout, pages, cx, cy));
        return;
    }
    if tool == view::Tool::EditText {
        set(crate::edit_text::cursor_at(doc, layout, pages, cx, cy));
        return;
    }
    if tool == view::Tool::MarqueeZoom {
        set(CursorStyle::Crosshair);
        return;
    }
    if tool == view::Tool::Redact || tool == view::Tool::Measure || tool == view::Tool::Camera {
        set(CursorStyle::Crosshair);
        return;
    }
    if tool == view::Tool::FillSign {
        let style = if matches!(crate::fillsign::active_tool(), crate::fillsign::FillTool::Text) {
            CursorStyle::IBeam
        } else {
            CursorStyle::Crosshair
        };
        set(style);
        return;
    }
    if tool == view::Tool::Comment {
        let active = annot::active_tool();
        let style = if active.markup_kind().is_some() && selection::over_text(doc, layout, pages, cx, cy) {
            CursorStyle::IBeam
        } else {
            CursorStyle::Crosshair
        };
        set(style);
        return;
    }
    if tool == view::Tool::AddText {
        set(CursorStyle::IBeam);
        return;
    }
    if tool == view::Tool::Sign {
        set(CursorStyle::Crosshair);
        return;
    }
    if tool == view::Tool::Link || tool == view::Tool::Snapshot {
        set(CursorStyle::Crosshair);
        return;
    }
    if tool == view::Tool::ColumnSelect {
        set(CursorStyle::IBeam);
        return;
    }
    if tool == view::Tool::Select && annot::annotation_at(doc, layout, pages, cx, cy).is_some() {
        // Locked annotations: still clickable to select.
        set(CursorStyle::PointingHand);
        return;
    }
    if selection::over_text(doc, layout, pages, cx, cy) {
        set(CursorStyle::IBeam);
    }
}

pub fn layout_of(id: DocId) -> Option<Layout> {
    LAYOUTS.with(|l| l.borrow().get(&id).cloned())
}

#[allow(clippy::too_many_arguments)]
fn paint_pages(
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
    bounds: Bounds<Pixels>,
    doc: Doc,
    look: usize,
    pages_info: &[PageInfo],
    layout: &Layout,
    scroll: (f32, f32),
    edge: Hsla,
    selection: Option<&Selection>,
    selection_color: Hsla,
    annotations: &[AnnotInfo],
    selected_annot: Option<(usize, usize)>,
    accent: Hsla,
    fields: &[crate::forms::FormFieldInfo],
    highlight_fields: bool,
    focused_field: Option<(usize, usize)>,
    edit_text_active: bool,
    spoken: Option<crate::aloud::Spot>,
) {
    let id = doc.id;
    let device = window.scale_factor();
    let (ox, oy) = (f32::from(bounds.origin.x) - scroll.0, f32::from(bounds.origin.y) - scroll.1);
    let view_top = scroll.1;
    let view_bottom = scroll.1 + layout.viewport.1;
    // Render a little beyond the view, so scrolling finds pages ready.
    let margin = layout.viewport.1;
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for (i, r) in layout.rects.iter().enumerate() {
            let (top, bottom) = (r[1], r[1] + r[3]);
            if bottom < view_top - margin || top > view_bottom + margin {
                continue;
            }
            let info = &pages_info[i];
            if bottom < view_top || top > view_bottom {
                // Near the view: render ahead, at the size it will be shown
                // (whole pages only; deep-zoom tiles wait until visible).
                pages::want_at(id, look, i, (info.width, info.height), (r[2], r[3]), layout.rotation, device);
                continue;
            }
            let page = Bounds::new(point(px(ox + r[0]), px(oy + r[1])), size(px(r[2]), px(r[3])));
            let painted = pages::paint_page_rotated(
                window,
                id,
                look,
                i,
                (info.width, info.height),
                page,
                edge,
                true,
                layout.rotation,
            );
            crate::measure::paint_overlay(
                window,
                cx,
                doc,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                accent,
            );
            crate::ocr::paint_camera_overlay(
                window,
                doc,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                accent,
            );
            crate::a11y::paint_overlay(window, doc, i, painted, layout.zoom, layout.rotation, info, accent);
            paint_highlights(window, id, i, painted, layout.zoom, layout.rotation, (info.width, info.height));
            if let Some(selection) = selection
                && let Some(text) = crate::text::cached_page(doc, i)
                && let Some(range) = selection.range_on(i, text.glyphs.len())
            {
                selection::paint_on_page(
                    window,
                    &text,
                    range,
                    painted,
                    layout.zoom,
                    layout.rotation,
                    (info.width, info.height),
                    selection_color,
                );
            }
            if let Some(spot) = &spoken {
                let size = (info.width, info.height);
                crate::aloud::paint(
                    window,
                    doc,
                    spot,
                    i,
                    painted,
                    layout.zoom,
                    layout.rotation,
                    size,
                    accent,
                );
            }
            annot::paint_selection(
                window,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                annotations,
                selected_annot,
                accent,
            );
            crate::redact::paint_marks(window, i, painted, layout.zoom, layout.rotation, info, annotations);
            annot::paint_draft(window, doc, i, painted, layout.zoom, layout.rotation, info);
            crate::redact::paint_draft(window, doc, i, painted, layout.zoom, layout.rotation, info);
            crate::forms::paint_fields(
                window,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                fields,
                highlight_fields,
                focused_field,
                accent,
            );
            crate::forms_author::paint_overlay(
                window,
                cx,
                doc,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                fields,
                accent,
            );
            crate::edit_text::paint_page(
                window,
                doc,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                accent,
                edit_text_active,
            );
            crate::content::paint_page_overlays(
                window,
                doc,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                accent,
            );
            crate::snapshot::paint_page_overlays(
                window,
                doc,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                accent,
                selection_color,
            );
            crate::sign::paint_page_overlays(
                window,
                doc,
                i,
                painted,
                layout.zoom,
                layout.rotation,
                info,
                accent,
            );
        }
        paint_marquee(window, bounds);
        if view::state().rulers.get_untracked() {
            paint_rulers(window, cx, bounds, layout, doc.current.get_untracked(), scroll, edge);
        }
    });
}

/// Paints the live marquee-zoom rectangle in view-local coordinates.
fn paint_marquee(window: &mut Window, bounds: Bounds<Pixels>) {
    let rect = MARQUEE.with(|m| *m.borrow());
    let Some(r) = rect else { return };
    let r = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
    let w = r[2] - r[0];
    let h = r[3] - r[1];
    if w < 1. || h < 1. {
        return;
    }
    let x = f32::from(bounds.origin.x) + r[0];
    let y = f32::from(bounds.origin.y) + r[1];
    let b = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let color = hsla(217. / 360., 0.91, 0.55, 0.95);
    window.paint_quad(fill(b, Hsla { a: 0.12, ..color }).border_widths(px(1.5)).border_color(color));
}

/// Paints rulers along the top and left edges of the view, in points from the
/// top left corner of `page`.
fn paint_rulers(
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
    bounds: Bounds<Pixels>,
    layout: &Layout,
    page: usize,
    scroll: (f32, f32),
    edge: Hsla,
) {
    let strip = 16.0f32;
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let Some(on) = layout.rects.get(page).filter(|_| bw > strip && bh > strip) else { return };
    let bg = Hsla { a: 0.92, ..edge };
    let ink = if edge.l < 0.5 { ripplet::gpui::white() } else { ripplet::gpui::black() }.opacity(0.65);
    let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    window.paint_quad(fill(Bounds::new(point(px(ox), px(oy)), size(px(bw), px(strip))), bg));
    window.paint_quad(fill(Bounds::new(point(px(ox), px(oy)), size(px(strip), px(bh))), bg));
    let zoom = layout.zoom.max(0.01);
    let step_pt = [1., 2., 5., 10., 20., 50., 100., 200., 500., 1000.]
        .into_iter()
        .find(|step| step * zoom >= 44.0)
        .unwrap_or(1000.0);
    let step = step_pt * zoom;
    let small = |mark: i64| {
        let text: SharedString = format!("{}", mark as f32 * step_pt).into();
        let run = ripplet::gpui::TextRun {
            len: text.len(),
            font: ripplet::gpui::Font::default(),
            color: ink,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        (text, run)
    };
    for across in [true, false] {
        let (corner, long) = if across { (on[0] - scroll.0, bw) } else { (on[1] - scroll.1, bh) };
        let first = ((strip - corner) / step).ceil() as i64;
        let last = ((long - corner) / step).floor() as i64;
        for mark in first..=last {
            let at = corner + mark as f32 * step;
            let (tick, place) = if across {
                (Bounds::new(point(px(ox + at), px(oy)), size(px(1.), px(strip))), (ox + at + 3., oy + 2.))
            } else {
                (Bounds::new(point(px(ox), px(oy + at)), size(px(strip), px(1.))), (ox + 1., oy + at + 2.))
            };
            window.paint_quad(fill(tick, ink.opacity(0.4)));
            let (text, run) = small(mark);
            let line = window.text_system().shape_line(text, px(if across { 9. } else { 7. }), &[run], None);
            let place = point(px(place.0), px(place.1));
            let _ = line.paint(place, px(11.), ripplet::gpui::TextAlign::Left, None, window, cx);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_highlights(
    window: &mut Window,
    id: DocId,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    page_size: (f32, f32),
) {
    let rects = crate::find::highlights_on_page(id, page);
    if rects.is_empty() {
        return;
    }
    let yellow = hsla(0.14, 0.95, 0.55, 0.35);
    let orange = hsla(0.08, 0.95, 0.55, 0.55);
    let orange_border = hsla(0.08, 0.95, 0.55, 1.0);
    let origin = page_bounds.origin;
    for (rect, current) in rects {
        let rect = rotate_rect(rect, page_size.0, page_size.1, rotation);
        let w = (rect[2] - rect[0]) * zoom;
        let h = (rect[3] - rect[1]) * zoom;
        if w <= 0. || h <= 0. {
            continue;
        }
        let x = f32::from(origin.x) + rect[0] * zoom;
        let y = f32::from(origin.y) + rect[1] * zoom;
        let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        if current {
            window.paint_quad(fill(bounds, orange).border_widths(px(1.)).border_color(orange_border));
        } else {
            window.paint_quad(fill(bounds, yellow));
        }
    }
}

/// A thin overlay scrollbar showing where the view is in the document.
fn scrollbar(doc: Doc, viewport: (f32, f32), content: (f32, f32), scroll_y: f32) -> impl IntoElement {
    let t = use_theme();
    let visible = viewport.1 > 0. && content.1 > viewport.1 + 1.;
    let track = (viewport.1 - 8.).max(1.);
    let thumb = (track * viewport.1 / content.1.max(1.)).clamp(28f32.min(track), track);
    let max = (content.1 - viewport.1).max(1.);
    let top = 4. + (track - thumb) * (scroll_y / max);
    div().when(visible, |d| {
        d.child(
            drag_area("page-scrollbar", move |e, _, _| {
                if let DragPhase::Move = e.phase {
                    let per_px = max / (track - thumb).max(1.);
                    doc.scroll.update(|s| s.1 = (s.1 + f32::from(e.delta.y) * per_px).clamp(0., max));
                }
                if let DragPhase::End = e.phase
                    && let Some(l) = layout(doc)
                {
                    doc.scroll.update(|s| s.1 = l.whole_row(s.1));
                }
            })
            .absolute()
            .top(px(top))
            .right(px(3.))
            .w(px(7.))
            .h(px(thumb))
            .rounded_full()
            .bg(t.muted.opacity(0.35))
            .hover(|s| s.bg(t.muted.opacity(0.6))),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::PageInfo;

    fn page(w: f32, h: f32) -> PageInfo {
        PageInfo { width: w, height: h, label: String::new(), crop: [0., 0., w, h], rotation: 0 }
    }

    const VIEW: (f32, f32) = (1000., 800.);

    #[test]
    fn two_up_rows_fit_and_cover_sits_on_the_right() {
        let pages = vec![page(300., 400.); 5];
        let view = ViewLayout {
            mode: ViewMode::TwoUp,
            two_up_continuous: true,
            cover: false,
            rotation: 0,
            page_gaps: true,
            tool_strip: false,
        };
        let laid = Layout::new_with(&pages, 1., VIEW, view);
        assert_eq!(laid.rows, vec![(0, 2), (2, 4), (4, 5)]);
        assert_eq!(laid.rects[0][1], laid.rects[1][1]);
        assert!(laid.rects[0][0] + laid.rects[0][2] < laid.rects[1][0], "gap between facing pages");
        let y = laid.rects[0][1] + 10.;
        let (x0, x1) = (laid.rects[0][0] + 10., laid.rects[1][0] + 10.);
        assert_eq!(laid.page_at_point(x0, y), Some(0));
        assert_eq!(laid.page_at_point(x1, y), Some(1));

        let covered = ViewLayout { cover: true, ..view };
        let laid = Layout::new_with(&pages, 1., VIEW, covered);
        assert_eq!(laid.rows, vec![(0, 1), (1, 3), (3, 5)]);
        assert!(laid.rects[0][0] > laid.content.0 / 2., "the cover is alone on the right");
        assert_eq!(laid.rects[1][1], laid.rects[2][1], "pages 2 and 3 face each other");
        assert_eq!(laid.page_at(laid.scroll_to(2)), 1, "spread starts at page 2");
    }

    #[test]
    fn fitting_content_centres_it_not_the_page_corner() {
        // Content in the bottom right quarter of a 300 x 400 page, at 4x.
        let (sx, sy) = centre_on([20., 10., 1200., 1600.], [200., 300., 300., 400.], 4., VIEW, (9e9, 9e9));
        assert_eq!((sx + VIEW.0 / 2., sy + VIEW.1 / 2.), (20. + 250. * 4., 10. + 350. * 4.));
    }

    #[test]
    fn rotation_swaps_layout_and_fit() {
        let pages = vec![page(300., 400.)];
        let view = ViewLayout { rotation: 90, ..ViewLayout::default() };
        let laid = Layout::new_with(&pages, 1., VIEW, view);
        assert_eq!((laid.rects[0][2], laid.rects[0][3]), (400., 300.));
        let rotated = Layout::zoom_for_view(Fit::Width, &pages, 0, (1000., 800.), &view);
        let upright = Layout::zoom_for_view(Fit::Width, &pages, 0, (1000., 800.), &ViewLayout::default());
        assert!(rotated < upright, "a landscape-turned page is wider");
        let fit = Layout::zoom_for_view(Fit::Page, &pages, 0, (1000., 800.), &view);
        assert!((400. * fit <= 1000. - 2. * PAD + 0.01) && (300. * fit <= 800. - 2. * PAD + 0.01));
    }

    #[test]
    fn single_page_flips_one_page_at_a_time() {
        let pages = vec![page(300., 400.), page(300., 400.), page(300., 400.)];
        let view = ViewLayout { mode: ViewMode::SinglePage, ..ViewLayout::default() };
        let laid = Layout::new_with(&pages, 1., VIEW, view);
        assert_eq!(laid.page_at(laid.scroll_to(0)), 0);
        assert_eq!(laid.page_at(laid.scroll_to(1)), 1);
        assert_eq!(laid.step(1, true), 2);
        assert_eq!(laid.step(1, false), 0);
        assert_eq!(laid.page_at(laid.scroll_to(2)), 2);
    }

    #[test]
    fn the_last_page_ends_above_the_dock() {
        let pages = vec![page(300., 400.); 3];
        let dock = crate::toolstrip::dock_room(VIEW.0, VIEW.1);
        for mode in [ViewMode::Continuous, ViewMode::SinglePage, ViewMode::TwoUp] {
            for two_up_continuous in [false, true] {
                let view = ViewLayout { tool_strip: true, mode, two_up_continuous, ..ViewLayout::default() };
                for fit in [Fit::Width, Fit::Page, Fit::Zoom(4.)] {
                    let zoom = Layout::zoom_for_view(fit, &pages, 0, VIEW, &view);
                    let laid = Layout::new_with(&pages, zoom, VIEW, view);
                    let r = laid.rects[2];
                    let below = laid.content.1 - (r[1] + r[3]);
                    assert!(below >= dock, "{mode:?} {fit:?}: only {below} below the last page");
                    if fit == Fit::Page {
                        let tall = laid.rects[0][3];
                        assert!(tall <= VIEW.1 - dock - 2. * PAD + 0.5, "a fitted page is above the dock");
                    }
                }
            }
        }
        // Without the dock (read mode), pages get the room back.
        let plain = Layout::new_with(&pages, 1., VIEW, ViewLayout::default());
        let docked = ViewLayout { tool_strip: true, ..ViewLayout::default() };
        assert_eq!(plain.content.1 + dock, Layout::new_with(&pages, 1., VIEW, docked).content.1);
    }

    #[test]
    fn two_up_cover_fit_page_fits_the_spread() {
        let pages = vec![page(300., 400.); 3];
        let view = ViewLayout {
            mode: ViewMode::TwoUp,
            two_up_continuous: false,
            cover: true,
            rotation: 0,
            page_gaps: true,
            tool_strip: false,
        };
        let fit = Layout::zoom_for_view(Fit::Page, &pages, 1, VIEW, &view);
        let laid = Layout::new_with(&pages, fit, VIEW, view);
        let top = laid.scroll_to(1);
        for &i in &[1usize, 2] {
            let r = laid.rects[i];
            assert!(r[0] >= 0. && r[0] + r[2] <= VIEW.0 + 0.01);
            assert!(r[1] >= top && r[1] + r[3] <= top + VIEW.1 + 0.01);
        }
    }
}
