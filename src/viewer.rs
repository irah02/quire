//! The page view: every page in one continuous, zoomable column.
//!
//! It is one canvas element, painted directly: no element per page, so a
//! thousand-page document costs the same per frame as a one-page one. Only
//! the pages in (or near) view are requested from the renderer, at the
//! view's exact device resolution; until a render arrives, the page shows
//! the nearest render it has, scaled.

use std::cell::RefCell;
use std::collections::HashMap;

use pdfcraft_engine::DocId;
use ripplet::gpui::{
    Bounds, ContentMask, Hsla, Pixels, ScrollEvent, Window, canvas, fill, hsla, point, px, size,
};
use ripplet::prelude::*;

use crate::doc::{Doc, Fit, PageInfo};
use crate::pages;

/// Space around the column, and between pages.
const PAD: f32 = 28.;
const GAP: f32 = 18.;
pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 16.;
/// Zoom steps for zoom in/out.
pub const ZOOM_STEPS: &[f32] = &[
    0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 6.0, 8.0, 12.0,
    16.0,
];

/// Where each page goes at a zoom, in content coordinates (logical pixels).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub zoom: f32,
    pub viewport: (f32, f32),
    pub content: (f32, f32),
    /// Each page's rectangle: x, y, width, height.
    pub rects: Vec<[f32; 4]>,
}

impl Layout {
    pub fn new(pages: &[PageInfo], zoom: f32, viewport: (f32, f32)) -> Layout {
        let widest = pages.iter().map(|p| p.width).fold(0f32, f32::max) * zoom;
        let content_w = (widest + 2. * PAD).max(viewport.0);
        let mut y = PAD;
        let rects = pages
            .iter()
            .map(|p| {
                let (w, h) = (p.width * zoom, p.height * zoom);
                let r = [(content_w - w) / 2., y, w, h];
                y += h + GAP;
                r
            })
            .collect();
        let content_h = (y - GAP + PAD).max(viewport.1);
        Layout { zoom, viewport, content: (content_w, content_h), rects }
    }

    /// The zoom a fit mode comes to for this view.
    pub fn zoom_for(fit: Fit, pages: &[PageInfo], current: usize, viewport: (f32, f32)) -> f32 {
        let widest = pages.iter().map(|p| p.width).fold(1f32, f32::max);
        let by_width = (viewport.0 - 2. * PAD) / widest;
        let zoom = match fit {
            Fit::Zoom(z) => z,
            Fit::Width => by_width,
            Fit::Page => {
                let page = pages.get(current).or(pages.first());
                let (w, h) = page.map_or((612., 792.), |p| (p.width, p.height));
                ((viewport.0 - 2. * PAD) / w).min((viewport.1 - 2. * PAD) / h)
            }
        };
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    }

    /// The farthest the view can scroll.
    pub fn max_scroll(&self) -> (f32, f32) {
        ((self.content.0 - self.viewport.0).max(0.), (self.content.1 - self.viewport.1).max(0.))
    }

    /// The page under the middle of the view at this scroll.
    pub fn page_at(&self, scroll_y: f32) -> usize {
        let middle = scroll_y + self.viewport.1 / 2.;
        let i = self.rects.partition_point(|r| r[1] + r[3] + GAP / 2. < middle);
        i.min(self.rects.len().saturating_sub(1))
    }

    /// The scroll that puts the top of `page` near the top of the view.
    pub fn scroll_to(&self, page: usize) -> f32 {
        let y = self.rects.get(page).map_or(0., |r| r[1] - PAD / 2.);
        y.clamp(0., self.max_scroll().1)
    }
}

thread_local! {
    /// Each document's last layout, for commands that scroll by pages.
    static LAYOUTS: RefCell<HashMap<DocId, Layout>> = RefCell::new(HashMap::new());
    /// Where the view sits in the window, for pointer-anchored zoom.
    static ORIGIN: RefCell<(f32, f32)> = const { RefCell::new((0., 0.)) };
}

/// The document's last layout, if it was shown.
pub fn layout(doc: Doc) -> Option<Layout> {
    LAYOUTS.with(|l| l.borrow().get(&doc.id).cloned())
}

/// Scrolls so `page` is at the top of the view.
pub fn show_page(doc: Doc, page: usize) {
    match layout(doc) {
        Some(l) => {
            doc.scroll.update(|s| s.1 = l.scroll_to(page));
            doc.current.set(page.min(l.rects.len().saturating_sub(1)));
        }
        None => doc.go_to.set(Some(page)),
    }
}

/// Zooms to `zoom`, keeping the content point under `anchor` (a point in the
/// view, logical pixels) where it is.
pub fn zoom_to(doc: Doc, zoom: f32, anchor: Option<(f32, f32)>) {
    let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    let Some(old) = layout(doc) else {
        doc.fit.set(Fit::Zoom(zoom));
        return;
    };
    let (ax, ay) = anchor.unwrap_or((old.viewport.0 / 2., old.viewport.1 / 2.));
    let (sx, sy) = doc.scroll.get_untracked();
    // Anchor in page terms: which page, and where on it (in points).
    let content = (sx + ax, sy + ay);
    let page = old.page_at(content.1 - old.viewport.1 / 2.);
    let r = old.rects.get(page).copied().unwrap_or([0., 0., 1., 1.]);
    let on_page = ((content.0 - r[0]) / old.zoom, (content.1 - r[1]) / old.zoom);
    let pages = doc.pages.get_untracked();
    let new = Layout::new(&pages, zoom, old.viewport);
    let nr = new.rects.get(page).copied().unwrap_or([0., 0., 1., 1.]);
    let target = (nr[0] + on_page.0 * zoom - ax, nr[1] + on_page.1 * zoom - ay);
    let max = new.max_scroll();
    doc.fit.set(Fit::Zoom(zoom));
    doc.scroll.set((target.0.clamp(0., max.0), target.1.clamp(0., max.1)));
}

/// Scrolls minimally so `rect_in_points` on `page` is in view, centring it
/// vertically when it was outside the view.
pub fn reveal(doc: Doc, page: usize, rect_in_points: [f32; 4]) {
    let Some(l) = layout(doc) else {
        doc.go_to.set(Some(page));
        return;
    };
    let Some(r) = l.rects.get(page).copied() else { return };
    let zoom = l.zoom;
    let (x0, y0) = (r[0] + rect_in_points[0] * zoom, r[1] + rect_in_points[1] * zoom);
    let (x1, y1) = (r[0] + rect_in_points[2] * zoom, r[1] + rect_in_points[3] * zoom);
    let (sx, sy) = doc.scroll.get_untracked();
    let (vw, vh) = l.viewport;
    let visible = x0 >= sx && x1 <= sx + vw && y0 >= sy && y1 <= sy + vh;
    if !visible {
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
}

/// The next zoom step above (or below) `zoom`.
pub fn step_zoom(zoom: f32, up: bool) -> f32 {
    if up {
        ZOOM_STEPS.iter().copied().find(|&z| z > zoom * 1.01).unwrap_or(MAX_ZOOM)
    } else {
        ZOOM_STEPS.iter().rev().copied().find(|&z| z < zoom * 0.99).unwrap_or(MIN_ZOOM)
    }
}

/// The page view of the shown document.
pub fn page_view(doc: Doc) -> Component {
    component_props(doc, |doc| {
        // The view's size, learned when it lays out.
        let viewport = signal((0f32, 0f32));
        move |_, _| render(doc.get(), viewport)
    })
}

fn render(doc: Doc, viewport: Signal<(f32, f32)>) -> impl IntoElement {
    let t = use_theme();
    let _ = pages::tick();
    let _ = crate::find::tick();
    let pages_info = doc.pages.get();
    let look = doc.look.get();
    let (vw, vh) = viewport.get();
    let fit = doc.fit.get();
    let current = doc.current.get_untracked();
    let zoom = if vw > 0. { Layout::zoom_for(fit, &pages_info, current, (vw, vh)) } else { 1. };
    let layout = Layout::new(&pages_info, zoom, (vw, vh));
    let max = layout.max_scroll();
    let (mut sx, mut sy) = doc.scroll.get();
    if vw > 0. {
        // A resize that changes the zoom (fit width/page) keeps the same
        // spot of the same page at the top of the view; a raw pixel offset
        // would land somewhere else at the new zoom.
        if let Some(prev) = layout_of(doc.id)
            && prev.viewport != (vw, vh)
            && prev.viewport.0 > 0.
            && (prev.zoom - zoom).abs() > 1e-4
            && prev.rects.len() == layout.rects.len()
            && !layout.rects.is_empty()
        {
            let page = prev.rects.partition_point(|r| r[1] + r[3] < sy).min(prev.rects.len() - 1);
            let (old, new) = (prev.rects[page], layout.rects[page]);
            let within = ((sy - old[1]) / old[3].max(1.)).clamp(-0.5, 1.);
            sy = new[1] + within * new[3];
            sx *= zoom / prev.zoom;
            untrack(|| doc.scroll.set((sx, sy)));
        }
        if let Some(page) = doc.go_to.get() {
            sy = layout.scroll_to(page);
            untrack(|| {
                doc.go_to.set(None);
                doc.scroll.set((sx, sy));
            });
        }
        sx = sx.clamp(0., max.0);
        sy = sy.clamp(0., max.1);
        let page = layout.page_at(sy);
        untrack(|| {
            if doc.current.get() != page {
                doc.current.set(page);
            }
            if doc.zoom.get() != zoom {
                doc.zoom.set(zoom);
            }
        });
        LAYOUTS.with(|l| l.borrow_mut().insert(doc.id, layout.clone()));
    }
    let id = doc.id;
    let content = layout.content;
    let backdrop = t.background;
    let paper_edge: Hsla = t.border;
    div()
        .id("page-view")
        .relative()
        .debug_selector(|| "page-view".into())
        .size_full()
        .bg(backdrop)
        .on_scroll(move |e: &ScrollEvent, window: &mut Window, _| {
            let Some(l) = layout_of(id) else { return };
            let delta = e.delta.pixel_delta(px(16.));
            let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
            if e.modifiers.platform || e.modifiers.control {
                let origin = ORIGIN.with(|o| *o.borrow());
                let anchor = (f32::from(e.position.x) - origin.0, f32::from(e.position.y) - origin.1);
                let factor = (dy / 400.).exp();
                zoom_to(doc, l.zoom * factor, Some(anchor));
            } else {
                let (dx, dy) = if e.modifiers.shift && dx == 0. { (dy, 0.) } else { (dx, dy) };
                let max = l.max_scroll();
                doc.scroll.update(|s| {
                    s.0 = (s.0 - dx).clamp(0., max.0);
                    s.1 = (s.1 - dy).clamp(0., max.1);
                });
            }
            window.refresh();
        })
        .child(
            canvas(
                move |bounds, _, _| {
                    let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    ORIGIN
                        .with(|o| *o.borrow_mut() = (f32::from(bounds.origin.x), f32::from(bounds.origin.y)));
                    if viewport.get_untracked() != size {
                        viewport.set(size);
                    }
                    bounds
                },
                move |_, bounds: Bounds<Pixels>, window, _| {
                    paint_pages(window, bounds, id, look, &pages_info, &layout, (sx, sy), paper_edge);
                },
            )
            .size_full(),
        )
        .child(scrollbar(doc, (vw, vh), content, sy))
        .child(crate::find::bar(doc))
}

fn layout_of(id: DocId) -> Option<Layout> {
    LAYOUTS.with(|l| l.borrow().get(&id).cloned())
}

#[allow(clippy::too_many_arguments)]
fn paint_pages(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    id: DocId,
    look: usize,
    pages_info: &[PageInfo],
    layout: &Layout,
    scroll: (f32, f32),
    edge: Hsla,
) {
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
                // Near the view: render ahead, at the size it will be shown.
                let width = pages::pixel_width(info.width, info.height, (r[2] * device).round());
                pages::want(id, look, i, info.width, width);
                continue;
            }
            let page = Bounds::new(point(px(ox + r[0]), px(oy + r[1])), size(px(r[2]), px(r[3])));
            let painted = pages::paint_page(window, id, look, i, (info.width, info.height), page, edge, true);
            paint_highlights(window, id, i, painted, layout.zoom);
        }
    });
}

fn paint_highlights(window: &mut Window, id: DocId, page: usize, page_bounds: Bounds<Pixels>, zoom: f32) {
    let rects = crate::find::highlights_on_page(id, page);
    if rects.is_empty() {
        return;
    }
    let yellow = hsla(0.14, 0.95, 0.55, 0.35);
    let orange = hsla(0.08, 0.95, 0.55, 0.55);
    let orange_border = hsla(0.08, 0.95, 0.55, 1.0);
    let origin = page_bounds.origin;
    for (rect, current) in rects {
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
