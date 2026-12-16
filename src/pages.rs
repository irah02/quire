//! Rendered page images: requested by views, rendered by the engine's thread
//! pool, cached on the GPU.
//!
//! Each frame, every view that shows pages (the page view, thumbnails, the
//! organizer) asks for the images it needs with [`want`] and paints whatever
//! is ready with [`best`], which falls back to the same page at another zoom
//! while the exact one renders, so zooming never flashes blank pages.
//! [`finish`], painted last in the window, sends the frame's missing images
//! to the engine's render pool (replacing what's queued, so pages scrolled
//! past are never rendered) and frees images no view used for a while.
//!
//! A poller on the UI thread collects finished pages while any are pending
//! and bumps [`tick`], which re-renders the views that painted fallbacks.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use pdfcraft_engine::DocId;
use pdfcraft_render::{RenderRequest, RequestKind};
use ripplet::gpui::{
    BorderStyle, Bounds, Corners, Hsla, Pixels, RenderImage, Window, black, fill, outline, point, px, size,
    white,
};
use ripplet::paint::PixelBuffer;
use ripplet::prelude::*;

use crate::doc::with_document;

/// The most pixels one page image may have (16 MP, 64 MB). Higher zooms show
/// a smaller render scaled up.
pub const MAX_PIXELS: f32 = 16.0e6;
/// GPU memory kept for images no view used this frame.
const SPARE_BYTES: usize = 384 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    doc: u64,
    page: usize,
    /// The image's width in device pixels.
    width: u32,
    /// The page's width in points (`f32` bits): with `width`, the exact scale.
    pt: u32,
    look: usize,
}

struct Slot {
    image: Arc<RenderImage>,
    last_used: u64,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    images: HashMap<Key, Slot>,
    /// Requests that failed (an empty page box, a renderer error): not retried
    /// until the page's look changes.
    failed: HashSet<Key>,
    /// This frame's requests, per document, in the order views asked.
    wanted: HashMap<DocId, Vec<Key>>,
    /// What's queued in each document's pool now.
    queued: HashMap<DocId, Vec<Key>>,
    frame: u64,
    /// Evicted images, freed from the GPU at the end of the frame.
    retired: Vec<Arc<RenderImage>>,
    rendered: u64,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    static TICK: Cell<Option<Signal<u64>>> = const { Cell::new(None) };
    static POLLING: Cell<bool> = const { Cell::new(false) };
}

/// Creates the signal views read to hear about finished pages. Call once,
/// in the app's root component.
pub fn init() {
    TICK.with(|t| t.set(Some(signal(0))));
}

/// Read by views that paint pages: changes when new images are ready.
pub fn tick() -> u64 {
    TICK.with(|t| t.get()).map_or(0, |s| s.get())
}

/// The width in device pixels to render a `width_pt` × `height_pt` page at,
/// for `wanted` pixels on screen: `wanted`, unless that would put the image
/// over [`MAX_PIXELS`].
pub fn pixel_width(width_pt: f32, height_pt: f32, wanted: f32) -> u32 {
    let (w, h) = (width_pt.max(1.), height_pt.max(1.));
    let cap = (MAX_PIXELS * w / h).sqrt();
    wanted.min(cap).round().max(1.) as u32
}

/// Asks for `page` of `doc`, `width_pt` points wide, rendered `width` device
/// pixels wide (from [`pixel_width`]), this frame.
pub fn want(doc: DocId, look: usize, page: usize, width_pt: f32, width: u32) {
    let key = Key { doc: doc.0, page, width, pt: width_pt.to_bits(), look };
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let list = c.wanted.entry(doc).or_default();
        if !list.contains(&key) {
            list.push(key);
        }
    });
}

/// The image to paint for `page`: the one `width` pixels wide if it's
/// ready, otherwise the same page at the nearest other size (larger
/// preferred), if any. Marks what it returns as used this frame.
pub fn best(doc: DocId, look: usize, page: usize, width_pt: f32, width: u32) -> Option<Arc<RenderImage>> {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let frame = c.frame;
        let exact = Key { doc: doc.0, page, width, pt: width_pt.to_bits(), look };
        let key = if c.images.contains_key(&exact) {
            exact
        } else {
            *c.images.keys().filter(|k| k.doc == doc.0 && k.page == page && k.look == look).min_by_key(
                |k| {
                    // Prefer the closest size, and above over below.
                    let d = k.width.abs_diff(width) as u64 * 2;
                    if k.width >= width { d } else { d + 1 }
                },
            )?
        };
        let slot = c.images.get_mut(&key)?;
        slot.last_used = frame;
        Some(slot.image.clone())
    })
}

/// Ends a frame: queues the missing images and frees stale ones. Paint it
/// once, after every view that paints pages.
pub fn finish() -> impl IntoElement {
    ripplet::gpui::canvas(|_, _, _| (), |_, (), window, _| end_frame(window)).absolute().size_0()
}

fn end_frame(window: &mut Window) {
    let start_polling = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let c = &mut *c;
        let wanted = std::mem::take(&mut c.wanted);
        let mut pending = false;
        // Documents that wanted nothing this frame keep nothing queued.
        let idle: Vec<DocId> = c.queued.keys().filter(|d| !wanted.contains_key(d)).copied().collect();
        for doc in idle {
            c.queued.remove(&doc);
            with_document(doc, |d| d.renderer.set_queue(Vec::new()));
        }
        for (doc, keys) in wanted {
            let missing: Vec<Key> =
                keys.into_iter().filter(|k| !c.images.contains_key(k) && !c.failed.contains(k)).collect();
            pending |= !missing.is_empty();
            if c.queued.get(&doc) != Some(&missing) {
                let requests = missing.iter().map(request).collect();
                with_document(doc, |d| d.renderer.set_queue(requests));
                c.queued.insert(doc, missing);
            }
        }
        // Keep what was used this frame, plus the most recently used others
        // up to the budget.
        let frame = c.frame;
        let mut spare: Vec<(Key, u64, usize)> = c
            .images
            .iter()
            .filter(|(_, s)| s.last_used != frame)
            .map(|(k, s)| (*k, s.last_used, s.bytes))
            .collect();
        spare.sort_by_key(|(_, used, _)| std::cmp::Reverse(*used));
        let mut kept = 0;
        for (key, _, bytes) in spare {
            kept += bytes;
            if kept > SPARE_BYTES
                && let Some(slot) = c.images.remove(&key)
            {
                c.retired.push(slot.image);
            }
        }
        for image in c.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        c.frame += 1;
        pending
    });
    if start_polling && !POLLING.with(|p| p.replace(true)) {
        spawn_local(poll()).detach();
    }
}

fn request(key: &Key) -> RenderRequest {
    RenderRequest {
        page: key.page,
        kind: RequestKind::Pixels,
        tile: None,
        // Exactly `width` pixels wide: the engine renders `ceil(pt * scale - 0.01)`.
        scale: key.width as f32 / f32::from_bits(key.pt).max(1.),
        // Echoed back: which size and look this render is for.
        tag: (u64::from(key.width) << 32) | (key.look as u64 & 0xffff_ffff),
        preview: false,
    }
}

/// Collects finished renders until nothing is pending.
async fn poll() {
    loop {
        let (got, pending) = CACHE.with(|c| {
            let mut c = c.borrow_mut();
            let c = &mut *c;
            let mut got = false;
            let docs: Vec<DocId> = c.queued.keys().copied().collect();
            for doc in docs {
                let finished =
                    with_document(doc, |d| std::iter::from_fn(|| d.renderer.try_recv()).collect::<Vec<_>>())
                        .unwrap_or_default();
                for page in finished {
                    let tag = page.request.tag;
                    let Some(key) = c.queued.get(&doc).and_then(|q| {
                        q.iter()
                            .find(|k| {
                                k.page == page.request.page
                                    && u64::from(k.width) == tag >> 32
                                    && (k.look as u64 & 0xffff_ffff) == tag & 0xffff_ffff
                            })
                            .copied()
                    }) else {
                        continue; // No longer wanted.
                    };
                    if let Some(q) = c.queued.get_mut(&doc) {
                        q.retain(|k| *k != key);
                    }
                    got = true;
                    if page.error.is_some() || page.width == 0 || page.height == 0 {
                        c.failed.insert(key);
                        continue;
                    }
                    let bytes: &[u8] = page.rgba.as_ref();
                    let Some(buffer) = PixelBuffer::from_rgba(page.width, page.height, bytes.to_vec()) else {
                        c.failed.insert(key);
                        continue;
                    };
                    c.rendered += 1;
                    let frame = c.frame;
                    c.images.insert(
                        key,
                        Slot { image: buffer.into_image(), last_used: frame, bytes: bytes.len() },
                    );
                }
            }
            let pending = c.queued.values().any(|q| !q.is_empty());
            (got, pending)
        });
        if got && let Some(tick) = TICK.with(|t| t.get()) {
            tick.update(|n| *n += 1);
        }
        if !pending {
            POLLING.with(|p| p.set(false));
            return;
        }
        sleep(Duration::from_millis(8)).await;
    }
}

/// Paints a page into `bounds` (logical pixels): a soft shadow, the paper,
/// and the page image, pixel for pixel. The page's top-left corner is snapped
/// to a device pixel and the image is requested exactly as many pixels wide
/// as the page is on screen, so the GPU never resamples it (which would
/// soften text). Returns where the page was painted.
#[allow(clippy::too_many_arguments)]
pub fn paint_page(
    window: &mut Window,
    doc: DocId,
    look: usize,
    page: usize,
    size_pt: (f32, f32),
    bounds: Bounds<Pixels>,
    edge: Hsla,
    shadow: bool,
) -> Bounds<Pixels> {
    let device = window.scale_factor();
    let x = (f32::from(bounds.origin.x) * device).round();
    let y = (f32::from(bounds.origin.y) * device).round();
    let wanted = (f32::from(bounds.size.width) * device).round().max(1.);
    let width = pixel_width(size_pt.0, size_pt.1, wanted);
    // The height the engine will render at that width, so paper and image agree.
    let height = if width as f32 == wanted {
        pdfcraft_render::device_pixels(size_pt.1, width as f32 / size_pt.0.max(1.)) as f32
    } else {
        // Capped: the image is scaled up to fill the page anyway.
        (f32::from(bounds.size.height) * device).round().max(1.)
    };
    let rect =
        Bounds::new(point(px(x / device), px(y / device)), size(px(wanted / device), px(height / device)));
    want(doc, look, page, size_pt.0, width);
    if shadow {
        for (spread, alpha) in [(6., 0.04), (3., 0.06), (1., 0.10)] {
            window.paint_quad(fill(rect.dilate(px(spread)), Hsla { a: alpha, ..black() }));
        }
    }
    window.paint_quad(fill(rect, white()));
    if let Some(image) = best(doc, look, page, size_pt.0, width) {
        let _ = window.paint_image(rect, rect, Corners::default(), image, 0, false);
    }
    // A hairline edge, drawn over the image so light pages stand out.
    window.paint_quad(outline(rect, edge, BorderStyle::Solid).border_widths(px(1. / device)));
    rect
}

/// Drops a closed document's images (freed at the end of the next frame).
pub fn forget(doc: DocId) {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let c = &mut *c;
        let gone: Vec<Key> = c.images.keys().filter(|k| k.doc == doc.0).copied().collect();
        for key in gone {
            if let Some(slot) = c.images.remove(&key) {
                c.retired.push(slot.image);
            }
        }
        c.failed.retain(|k| k.doc != doc.0);
        c.queued.remove(&doc);
        c.wanted.remove(&doc);
    });
}

/// (images cached, bytes, pages rendered so far): for the status bar and tests.
#[allow(dead_code)]
pub fn stats() -> (usize, usize, u64) {
    CACHE.with(|c| {
        let c = c.borrow();
        (c.images.len(), c.images.values().map(|s| s.bytes).sum(), c.rendered)
    })
}
