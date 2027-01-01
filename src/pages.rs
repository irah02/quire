//! Rendered page images: requested by views, rendered by the engine's thread
//! pool, cached on the GPU.
//!
//! Each frame, every view that shows pages (the page view, thumbnails, the
//! organizer) asks for the images it needs with [`want_at`] / [`paint_page`]
//! and paints whatever is ready with [`best`], which falls back to the same
//! page at another zoom while the exact one renders, so zooming never flashes
//! blank pages.
//!
//! Deep zoom is tiled: when a whole page would exceed [`MAX_PIXELS`] (or the
//! engine's side limit), only the tiles intersecting the visible part of the
//! page are requested, using [`RenderRequest::tile`], and painted sharp at
//! the exact device resolution. View rotation is applied to the rendered
//! pixels before they enter the cache, so cache keys include it too.
//!
//! [`finish`], painted last in the window, sends the frame's missing images
//! to the engine's render pool (replacing what's queued, so pages scrolled
//! past are never rendered) and frees images no view used for a while. Once
//! the same pages have been shown for [`RESTING`], only those close by stay.
//!
//! A poller on the UI thread collects finished pages while any are pending
//! and bumps [`tick`], which re-renders the views that painted fallbacks.
//!
//! While the zoom is changing ([`zoom_changed`]), pages that already have an
//! image at another size keep showing it, and their exact size is requested
//! only once the zoom has held still for [`SETTLE`]: rendering every
//! in-between zoom would keep the render pool busy with images that are out
//! of date before they arrive, and upload each of them.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use pdfcraft_engine::DocId;
use pdfcraft_render::{MAX_SIDE, RenderRequest, RequestKind, Tile, device_pixels};
use ripplet::gpui::{
    BorderStyle, Bounds, Corners, Hsla, Pixels, RenderImage, Window, black, fill, outline, point, px, size,
    white,
};
use ripplet::paint::{AsyncImages, PixelBuffer};
use ripplet::prelude::*;

use crate::doc::with_document;

/// The most pixels one whole-page image may have (16 MP, 64 MB). Higher zooms
/// are rendered as visible tiles.
pub const MAX_PIXELS: f32 = 16.0e6;
/// The edge in device pixels of a deep-zoom tile.
const TILE: u32 = 1024;
/// Memory kept for images no view used this frame. They count twice, as the GPU
/// has its own copy.
const SPARE_BYTES: usize = 192 << 20;
/// How long the same pages are shown until most of the spare images go.
const RESTING: Duration = Duration::from_secs(30);
/// While resting, pages this close to one that is shown keep their images.
const CLOSE_BY: usize = 3;

/// A tile in view (rotated) device pixels.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct TileKey {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    doc: u64,
    page: usize,
    look: usize,
    /// View rotation in degrees clockwise: 0, 90, 180 or 270.
    rotation: u16,
    /// The whole page's raster size in the document's displayed orientation,
    /// in device pixels at `scale`.
    engine: (u32, u32),
    /// Device pixels per PDF point, exact bits.
    scale: u32,
    /// A tile in view pixels, or `None` for the whole page.
    tile: Option<TileKey>,
}

impl Key {
    /// The page's raster size in view orientation (after view rotation).
    fn view_dims(&self) -> (u32, u32) {
        if self.rotation % 180 == 90 { (self.engine.1, self.engine.0) } else { self.engine }
    }
}

struct Cache {
    images: AsyncImages<Key>,
    /// Requests that failed (an empty page box, a renderer error): not retried
    /// until the page's look changes.
    failed: HashSet<Key>,
    /// What's queued in each document's pool now.
    queued: HashMap<DocId, Vec<Key>>,
    /// What this frame has asked for so far, and what the last one did.
    asked: HashSet<Key>,
    shown: HashSet<Key>,
    /// When `shown` last changed, until the images it left behind are dropped.
    moved: Option<std::time::Instant>,
    rendered: u64,
}

impl Default for Cache {
    fn default() -> Self {
        Cache {
            images: AsyncImages::new(SPARE_BYTES),
            failed: HashSet::new(),
            queued: HashMap::new(),
            asked: HashSet::new(),
            shown: HashSet::new(),
            moved: None,
            rendered: 0,
        }
    }
}

/// How long the zoom must hold still before pages render at its exact size.
const SETTLE: Duration = Duration::from_millis(120);

thread_local! {
    static ZOOMED_AT: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    static SETTLE_TIMER: Cell<bool> = const { Cell::new(false) };
}

/// Notes that a view's zoom just changed (see the module docs).
pub fn zoom_changed() {
    ZOOMED_AT.with(|z| z.set(Some(std::time::Instant::now())));
}

/// Whether the zoom changed less than [`SETTLE`] ago: how long is left.
fn settling() -> Option<Duration> {
    let at = ZOOMED_AT.with(|z| z.get())?;
    SETTLE.checked_sub(at.elapsed()).filter(|left| !left.is_zero())
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    static TICK: Cell<Option<Signal<u64>>> = const { Cell::new(None) };
    static POLLING: Cell<bool> = const { Cell::new(false) };
    static RESTS: Cell<bool> = const { Cell::new(false) };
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

/// Has the views that paint pages draw again.
pub fn redraw() {
    if let Some(tick) = TICK.with(|t| t.get()).filter(|t| t.is_alive()) {
        tick.update(|n| *n += 1);
    }
}

/// The width in device pixels to render a `width_pt` × `height_pt` page at,
/// for `wanted` pixels on screen: `wanted`, unless that would put the image
/// over [`MAX_PIXELS`].
#[allow(dead_code)]
pub fn pixel_width(width_pt: f32, height_pt: f32, wanted: f32) -> u32 {
    let (w, h) = (width_pt.max(1.), height_pt.max(1.));
    let cap = (MAX_PIXELS * w / h).sqrt();
    wanted.min(cap).round().max(1.) as u32
}

/// How a page raster is requested: its engine orientation size, output
/// (view orientation) size, scale and whether it must be tiled.
#[derive(Clone, Copy, Debug)]
struct Geometry {
    rotation: u16,
    engine: (u32, u32),
    output: (u32, u32),
    scale: f32,
    tiled: bool,
}

/// Geometry of a page shown `wanted_w` device pixels wide in view orientation.
fn geometry(size_pt: (f32, f32), rotation: u16, wanted_w: f32) -> Geometry {
    let rotation = (rotation % 360 / 90) * 90;
    let (pw, ph) = (size_pt.0.max(1.), size_pt.1.max(1.));
    let (dw, _) = if rotation % 180 == 90 { (ph, pw) } else { (pw, ph) };
    let scale = (wanted_w / dw).max(f32::MIN_POSITIVE);
    let ew = device_pixels(pw, scale);
    let eh = device_pixels(ph, scale);
    let output = if rotation % 180 == 90 { (eh, ew) } else { (ew, eh) };
    let tiled = f64::from(output.0) * f64::from(output.1) > f64::from(MAX_PIXELS)
        || u64::from(output.0.max(output.1)) > MAX_SIDE as u64;
    Geometry { rotation, engine: (ew, eh), output, scale, tiled }
}

/// Pages drawn at most this many device pixels wide are rendered at twice
/// their size and shrunk by the GPU, whose 2:1 filter averages each 2×2
/// block. Rendered directly at thumbnail size, body text is a pixel or two
/// tall and comes out faint and soft; supersampled it stays dark and
/// legible. Four times the pixels is cheap at these sizes.
const SUPERSAMPLE_BELOW: f32 = 480.;

/// The geometry to *render* a page shown `wanted_w` device pixels wide at:
/// [`geometry`], doubled for small pages (see [`SUPERSAMPLE_BELOW`]).
fn render_geometry(size_pt: (f32, f32), rotation: u16, wanted_w: f32) -> Geometry {
    let factor = if wanted_w <= SUPERSAMPLE_BELOW { 2. } else { 1. };
    geometry(size_pt, rotation, wanted_w * factor)
}

fn want_key(key: Key) {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.asked.insert(key);
        c.images.want(key);
    });
}

fn get_key(key: &Key) -> Option<Arc<RenderImage>> {
    CACHE.with(|c| c.borrow_mut().images.get(key))
}

/// Asks for the whole-page image of `page` shown `screen` logical pixels
/// wide at `rotation`, this frame. Tiled pages request nothing here: only
/// the visible tiles are requested when the page is painted.
pub fn want_at(
    doc: DocId,
    look: usize,
    page: usize,
    size_pt: (f32, f32),
    screen: (f32, f32),
    rotation: u16,
    device: f32,
) {
    let wanted = (screen.0 * device).round().max(1.);
    let g = render_geometry(size_pt, rotation, wanted);
    if g.tiled {
        return;
    }
    want_key(Key {
        doc: doc.0,
        page,
        look,
        rotation: g.rotation,
        engine: g.engine,
        scale: g.scale.to_bits(),
        tile: None,
    });
}

thread_local! {
    /// What each document looked like before its last edits, the latest first,
    /// and what it looks like now: that stands in until the new one is drawn.
    static BEFORE: RefCell<HashMap<u64, (usize, Vec<usize>)>> = RefCell::new(HashMap::new());
}

/// An edit that left every page in its place changed how `doc` looks.
pub fn looked_like(doc: DocId, before: usize, now: usize) {
    if before == now {
        return;
    }
    BEFORE.with(|b| {
        let mut all = b.borrow_mut();
        let (last, looks) = all.entry(doc.0).or_insert((before, Vec::new()));
        if *last != before {
            looks.clear();
        }
        looks.retain(|look| *look != now);
        looks.insert(0, before);
        looks.truncate(8);
        *last = now;
    });
}

/// How far back `k` stands in for `probe`: 0 is the look of now.
fn age(k: &Key, probe: &Key) -> Option<u64> {
    if k.look == probe.look {
        return Some(0);
    }
    BEFORE.with(|b| {
        let all = b.borrow();
        let (now, looks) = all.get(&probe.doc)?;
        let at = looks.iter().position(|look| *look == k.look)?;
        (*now == probe.look).then_some(at as u64 + 1)
    })
}

/// The whole-page image to paint for `page`: the one at `key`'s size if it's
/// ready, otherwise the same page at the nearest other size (larger
/// preferred), if any. Marks what it returns as used this frame.
fn best(key: &Key) -> Option<Arc<RenderImage>> {
    let target_w = key.view_dims().0;
    let probe = *key;
    CACHE.with(|c| {
        c.borrow_mut().images.get_or_nearest(key, |k| {
            // The same page as it looks now, same orientation, whole page;
            // the closest size, larger first.
            if k.doc != probe.doc || k.page != probe.page || k.rotation != probe.rotation || k.tile.is_some()
            {
                return None;
            }
            let age = age(k, &probe)? << 40;
            let w = k.view_dims().0;
            let d = u64::from(w.abs_diff(target_w)) * 2;
            Some(age + if w >= target_w { d } else { d + 1 })
        })
    })
}

/// Whether a whole-page image of `key`'s page exists at another size.
fn has_stand_in(images: &mut ripplet::paint::AsyncImages<Key>, key: &Key) -> bool {
    let probe = *key;
    images
        .get_or_nearest(key, |k| {
            (k.doc == probe.doc
                && k.page == probe.page
                && k.look == probe.look
                && k.rotation == probe.rotation
                && k.tile.is_none())
            .then_some(0u64)
        })
        .is_some()
}

/// A cached whole-page image at any zoom for a page being shown as tiles; a
/// stand-in while the sharp tiles render, never requested itself. Marks it
/// used this frame.
fn best_whole(key: &Key) -> Option<Arc<RenderImage>> {
    let target_w = key.view_dims().0;
    let probe = *key;
    CACHE.with(|c| {
        c.borrow_mut().images.get_or_nearest(&Key { tile: None, ..probe }, |k| {
            if k.doc != probe.doc || k.page != probe.page || k.rotation != probe.rotation || k.tile.is_some()
            {
                return None;
            }
            let age = age(k, &probe)? << 40;
            let w = k.view_dims().0;
            let d = u64::from(w.abs_diff(target_w)) * 2;
            Some(age + if w >= target_w { d } else { d + 1 })
        })
    })
}

/// The first page as it is on the screen or in the side panel, unturned and at
/// least `width` pixels wide, if there is such an image.
pub fn first_page_shown(doc: DocId, look: usize, width: u32) -> Option<Arc<RenderImage>> {
    CACHE.with(|c| {
        // Never drawn itself: only what is there is looked through.
        let none = Key { doc: doc.0, page: 0, look, rotation: 0, engine: (0, 0), scale: 0, tile: None };
        c.borrow_mut().images.get_or_nearest(&none, |k| {
            let same = k.doc == doc.0 && k.page == 0 && k.look == look && k.rotation == 0;
            (same && k.tile.is_none() && k.engine.0 >= width).then_some(u64::from(k.engine.0))
        })
    })
}

/// Ends a frame: queues the missing images and frees stale ones. Paint it
/// once, after every view that paints pages.
pub fn finish() -> impl IntoElement {
    ripplet::gpui::canvas(|_, _, _| (), |_, (), window, _| end_frame(window)).absolute().size_0()
}

fn end_frame(window: &mut Window) {
    crate::bench::frame_end();
    let start_polling = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let c = &mut *c;
        let mut missing: HashMap<DocId, Vec<Key>> = HashMap::new();
        let asked = std::mem::take(&mut c.asked);
        if asked != c.shown {
            c.shown = asked;
            c.moved = Some(std::time::Instant::now());
        }
        let settle = settling();
        let mut deferred = false;
        for key in c.images.finish(window) {
            if c.failed.contains(&key) {
                continue;
            }
            // Mid-zoom, a page that has a stand-in waits for the zoom to settle.
            if settle.is_some() && key.tile.is_none() && has_stand_in(&mut c.images, &key) {
                deferred = true;
                continue;
            }
            missing.entry(DocId(key.doc)).or_default().push(key);
        }
        if deferred
            && let Some(left) = settle
            && !SETTLE_TIMER.with(|t| t.replace(true))
        {
            // Look again once the zoom has settled.
            crate::work::spawn_here(async move {
                ripplet::sleep(left + Duration::from_millis(5)).await;
                SETTLE_TIMER.with(|t| t.set(false));
                if let Some(tick) = TICK.with(|t| t.get()) {
                    tick.update(|n| *n += 1);
                }
            });
        }
        // Documents with nothing missing keep nothing queued.
        let idle: Vec<DocId> = c.queued.keys().filter(|d| !missing.contains_key(d)).copied().collect();
        for doc in idle {
            c.queued.remove(&doc);
            with_document(doc, |d| d.renderer.set_queue(Vec::new()));
        }
        let pending = !missing.is_empty();
        for (doc, keys) in missing {
            if c.queued.get(&doc) != Some(&keys) {
                let requests = keys.iter().map(request).collect();
                with_document(doc, |d| d.renderer.set_queue(requests));
                c.queued.insert(doc, keys);
            }
        }
        pending
    });
    if start_polling && !POLLING.with(|p| p.replace(true)) {
        crate::work::spawn_here(poll());
    }
    if CACHE.with(|c| c.borrow().moved.is_some()) && !RESTS.with(|r| r.replace(true)) {
        crate::work::spawn_here(rest_when_still());
    }
}

/// Waits until the same pages have been shown for a while, and drops the
/// images they don't need.
async fn rest_when_still() {
    while let Some(moved) = CACHE.with(|c| c.borrow().moved) {
        let left = RESTING.saturating_sub(moved.elapsed());
        if left.is_zero() {
            if rest() {
                // They are freed at the end of a frame.
                redraw();
                sleep(Duration::from_millis(500)).await;
                crate::memory::give_back();
            }
            break;
        }
        sleep(left).await;
    }
    RESTS.with(|r| r.set(false));
}

/// Drops the images of pages that are neither shown nor close by. Returns
/// whether there were any.
fn rest() -> bool {
    CACHE.with(|c| {
        let c = &mut *c.borrow_mut();
        c.moved = None;
        let before = c.images.usage().0;
        let shown = &c.shown;
        c.images.retain(|k| worth_keeping(k, shown));
        c.images.usage().0 < before
    })
}

fn worth_keeping(key: &Key, shown: &HashSet<Key>) -> bool {
    shown.contains(key)
        || key.tile.is_none()
            && shown
                .iter()
                .any(|s| s.doc == key.doc && s.look == key.look && s.page.abs_diff(key.page) <= CLOSE_BY)
}

/// Maps a tile in view (rotated) pixels to the engine's unrotated tile.
fn view_tile_to_engine(view: TileKey, engine: (u32, u32), rotation: u16) -> Tile {
    let (ew, eh) = engine;
    let (x, y, w, h) = match rotation % 360 {
        90 => (view.y, eh.saturating_sub(view.x + view.w), view.h, view.w),
        180 => (ew.saturating_sub(view.x + view.w), eh.saturating_sub(view.y + view.h), view.w, view.h),
        270 => (ew.saturating_sub(view.y + view.h), view.x, view.h, view.w),
        _ => (view.x, view.y, view.w, view.h),
    };
    Tile { x, y, w, h }
}

fn request(key: &Key) -> RenderRequest {
    let tile = key.tile.map(|t| view_tile_to_engine(t, key.engine, key.rotation));
    RenderRequest {
        page: key.page,
        kind: RequestKind::Pixels,
        tile,
        scale: f32::from_bits(key.scale),
        // Echoed back: identifies this key (including its tile and rotation).
        tag: ripplet::paint::key(key) & ((1u64 << 60) - 1),
        preview: false,
    }
}

/// Rotates RGBA8 pixels clockwise by a quarter-turn multiple, returning the
/// new dimensions and buffer.
pub(crate) fn rotate_rgba(bytes: &[u8], width: u32, height: u32, rotation: u16) -> (u32, u32, Vec<u8>) {
    let (w, h) = (width as usize, height as usize);
    let Some(len) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else { return (0, 0, Vec::new()) };
    if bytes.len() != len {
        return (0, 0, Vec::new());
    }
    match rotation % 360 {
        90 => {
            let mut out = vec![0u8; len];
            let out_w = h;
            for y in 0..h {
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let nx = h - 1 - y;
                    let ny = x;
                    let dst = (ny * out_w + nx) * 4;
                    out[dst..dst + 4].copy_from_slice(&bytes[src..src + 4]);
                }
            }
            (height, width, out)
        }
        180 => {
            let mut out = vec![0u8; len];
            for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(bytes.as_chunks::<4>().0.iter().rev())
            {
                dst.copy_from_slice(&src[..]);
            }
            (width, height, out)
        }
        270 => {
            let mut out = vec![0u8; len];
            let out_w = h;
            for y in 0..h {
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let nx = y;
                    let ny = w - 1 - x;
                    let dst = (ny * out_w + nx) * 4;
                    out[dst..dst + 4].copy_from_slice(&bytes[src..src + 4]);
                }
            }
            (height, width, out)
        }
        _ => (width, height, bytes.to_vec()),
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
                    let Some(key) = c.queued.get(&doc).and_then(|q| {
                        q.iter()
                            .find(|k| {
                                let req = request(k);
                                req.page == page.request.page
                                    && req.tile == page.request.tile
                                    && req.kind == page.request.kind
                                    && req.scale.to_bits() == page.request.scale.to_bits()
                                    && req.tag == page.request.tag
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
                    let (out_w, out_h, rgba) =
                        rotate_rgba(page.rgba.as_ref(), page.width, page.height, key.rotation);
                    if let Some(tile) = key.tile
                        && (out_w != tile.w || out_h != tile.h)
                    {
                        c.failed.insert(key);
                        continue;
                    }
                    let Some(buffer) = PixelBuffer::from_rgba(out_w, out_h, rgba) else {
                        c.failed.insert(key);
                        continue;
                    };
                    c.rendered += 1;
                    c.images.insert(key, buffer);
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
    paint_page_rotated(window, doc, look, page, size_pt, bounds, edge, shadow, 0)
}

thread_local! {
    /// Pages painted without any image yet, since the last [`take_blank`].
    static BLANK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many pages were painted blank (no image of any size ready) since the
/// last call.
pub fn take_blank() -> usize {
    BLANK.replace(0)
}

/// Like [`paint_page`], with the view rotated clockwise by `rotation` degrees
/// (0, 90, 180 or 270). A page too large for one image is drawn as visible
/// tiles instead. Returns where the page was painted.
#[allow(clippy::too_many_arguments)]
pub fn paint_page_rotated(
    window: &mut Window,
    doc: DocId,
    look: usize,
    page: usize,
    size_pt: (f32, f32),
    bounds: Bounds<Pixels>,
    edge: Hsla,
    shadow: bool,
    rotation: u16,
) -> Bounds<Pixels> {
    let device = window.scale_factor();
    let wanted = (f32::from(bounds.size.width) * device).round().max(1.);
    let g = geometry(size_pt, rotation, wanted);
    let x = (f32::from(bounds.origin.x) * device).round();
    let y = (f32::from(bounds.origin.y) * device).round();
    let rect = Bounds::new(
        point(px(x / device), px(y / device)),
        size(px(g.output.0 as f32 / device), px(g.output.1 as f32 / device)),
    );
    if shadow {
        let soft = |down: f32, blur: f32, alpha: f32| ripplet::gpui::BoxShadow {
            color: Hsla { a: alpha, ..black() },
            offset: point(px(0.), px(down)),
            blur_radius: px(blur),
            spread_radius: px(0.),
            inset: false,
        };
        window.paint_drop_shadows(rect, Corners::default(), &[soft(1., 3., 0.12), soft(8., 28., 0.14)]);
    }
    window.paint_quad(fill(rect, white()));
    // What to render: the shown size, or twice it for a small page.
    let r = if g.tiled { g } else { render_geometry(size_pt, rotation, wanted) };
    let whole = Key {
        doc: doc.0,
        page,
        look,
        rotation: r.rotation,
        engine: r.engine,
        scale: r.scale.to_bits(),
        tile: None,
    };
    if g.tiled {
        if let Some(image) = best_whole(&whole) {
            let _ = window.paint_image(rect, rect, Corners::default(), image, 0, false);
        }
        paint_tiles(window, whole, g, rect, (x, y), device);
    } else {
        want_key(whole);
        if let Some(image) = best(&whole) {
            let _ = window.paint_image(rect, rect, Corners::default(), image, 0, false);
        } else {
            BLANK.set(BLANK.get() + 1);
            if CACHE.with(|c| c.borrow().failed.contains(&whole)) {
                paint_failed(window, rect);
            }
        }
    }
    // A hairline edge, drawn over the image so light pages stand out.
    window.paint_quad(outline(rect, edge, BorderStyle::Solid).border_widths(px(1. / device)));
    rect
}

/// A cross over a page that can't be drawn: left white, it looks empty.
fn paint_failed(window: &mut Window, rect: Bounds<Pixels>) {
    let red = Hsla { h: 0., s: 0.6, l: 0.55, a: 0.5 };
    let mut path = ripplet::gpui::PathBuilder::stroke(px(1.5));
    path.move_to(rect.origin);
    path.line_to(rect.bottom_right());
    path.move_to(rect.top_right());
    path.line_to(rect.bottom_left());
    if let Ok(path) = path.build() {
        window.paint_path(path, red);
    }
}

/// Requests and paints the visible tiles of a deep-zoom page: only the part
/// of `rect` inside the window's content mask. The page's top-left corner is
/// at `origin` in device pixels.
fn paint_tiles(
    window: &mut Window,
    whole: Key,
    g: Geometry,
    rect: Bounds<Pixels>,
    origin: (f32, f32),
    device: f32,
) {
    let mask = window.content_mask().bounds;
    let visible = rect.intersect(&mask);
    if f32::from(visible.size.width) <= 0. || f32::from(visible.size.height) <= 0. {
        return;
    }
    let (ow, oh) = (g.output.0 as f32, g.output.1 as f32);
    let left = f32::from(visible.origin.x) * device - origin.0;
    let top = f32::from(visible.origin.y) * device - origin.1;
    let right = f32::from(visible.origin.x + visible.size.width) * device - origin.0;
    let bottom = f32::from(visible.origin.y + visible.size.height) * device - origin.1;
    let vx0 = left.floor().clamp(0., ow) as u32;
    let vy0 = top.floor().clamp(0., oh) as u32;
    let vx1 = right.ceil().clamp(0., ow) as u32;
    let vy1 = bottom.ceil().clamp(0., oh) as u32;
    let mut ty = (vy0 / TILE) * TILE;
    while ty < vy1 {
        let th = TILE.min(g.output.1.saturating_sub(ty));
        let mut tx = (vx0 / TILE) * TILE;
        while tx < vx1 {
            let tw = TILE.min(g.output.0.saturating_sub(tx));
            if tw == 0 || th == 0 {
                break;
            }
            let key = Key { tile: Some(TileKey { x: tx, y: ty, w: tw, h: th }), ..whole };
            want_key(key);
            if let Some(image) = get_key(&key) {
                let bx = (origin.0 + tx as f32) / device;
                let by = (origin.1 + ty as f32) / device;
                let tile_rect =
                    Bounds::new(point(px(bx), px(by)), size(px(tw as f32 / device), px(th as f32 / device)));
                let _ = window.paint_image(tile_rect, tile_rect, Corners::default(), image, 0, false);
            }
            tx += TILE;
        }
        ty += TILE;
    }
}

/// Drops a closed document's images (freed at the end of the next frame).
pub fn forget(doc: DocId) {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.images.retain(|k| k.doc != doc.0);
        c.failed.retain(|k| k.doc != doc.0);
        c.queued.remove(&doc);
    });
    if let Some(tick) = TICK.with(|t| t.get()).filter(|t| t.is_alive()) {
        // In a moment, when the document and its images are gone.
        ripplet::spawn_for(tick, async {
            sleep(Duration::from_secs(1)).await;
            crate::memory::give_back();
        })
        .detach();
    }
}

/// (images cached, bytes, pages rendered so far): for the status bar and tests.
#[allow(dead_code)]
pub fn stats() -> (usize, usize, u64) {
    CACHE.with(|c| {
        let c = c.borrow();
        let (count, bytes) = c.images.usage();
        (count, bytes, c.rendered)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resting_keeps_what_is_shown_and_close_by() {
        let key = |doc, page, tile: bool| Key {
            doc,
            page,
            look: 1,
            rotation: 0,
            engine: (1, 1),
            scale: 0,
            tile: tile.then_some(TileKey { x: 0, y: 0, w: 1, h: 1 }),
        };
        let all = [
            key(1, 10, false),
            key(1, 10, true),
            key(1, 7, false),
            key(1, 6, false),
            key(1, 13, false),
            key(1, 11, true),
            key(2, 10, false),
        ];
        CACHE.with(|c| {
            let c = &mut *c.borrow_mut();
            for k in all {
                c.images.insert(k, PixelBuffer::from_rgba(1, 1, vec![255; 4]).unwrap());
            }
            c.shown = HashSet::from([all[0], all[1]]);
        });
        assert!(rest());
        let left: Vec<bool> = CACHE.with(|c| all.iter().map(|k| c.borrow().images.contains(k)).collect());
        assert_eq!(left, [true, true, true, false, true, false, false]);
        assert!(!rest(), "nothing more to drop");
    }

    #[test]
    fn rotating_pixels_matches_quarter_turns() {
        // 2x1: red, green pixels.
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255];
        let (w, h, out) = rotate_rgba(&rgba, 2, 1, 90);
        assert_eq!((w, h), (1, 2));
        assert_eq!(&out[0..4], &[255, 0, 0, 255], "red ends on top");
        assert_eq!(&out[4..8], &[0, 255, 0, 255], "green ends below");
        let (w, h, out) = rotate_rgba(&rgba, 2, 1, 180);
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[0..4], &[0, 255, 0, 255]);
        let (w, h, out) = rotate_rgba(&rgba, 2, 1, 270);
        assert_eq!((w, h), (1, 2));
        assert_eq!(&out[0..4], &[0, 255, 0, 255]);
    }

    #[test]
    fn view_tiles_map_back_to_engine_tiles() {
        let engine = (2000, 3000);
        for rotation in [0u16, 90, 180, 270] {
            let (vw, vh) = if rotation % 180 == 90 { (engine.1, engine.0) } else { engine };
            let view = TileKey { x: 100, y: 200, w: 300, h: 400 };
            let tile = view_tile_to_engine(view, engine, rotation);
            assert!(tile.x + tile.w <= engine.0, "rotation {rotation}: x fits");
            assert!(tile.y + tile.h <= engine.1, "rotation {rotation}: y fits");
            let rotated = if rotation % 180 == 90 { (tile.h, tile.w) } else { (tile.w, tile.h) };
            assert_eq!(rotated, (view.w, view.h), "rotation {rotation}: rotated tile size");
            assert!(view.x + view.w <= vw && view.y + view.h <= vh);
        }
    }
}
