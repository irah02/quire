//! Compare files: word-level text differences and visual differences between
//! two PDFs, shown side by side or as an overlay with highlighted regions and
//! a list of changes.
//!
//! The comparison runs off the UI thread through [`crate::jobs`] with progress
//! and cancel. Preview pages are rendered off the UI thread in the
//! background and cached by the preview component.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pdfcraft_compare::{
    Change, Comparison, Kind, Side, Word, compare as compare_words, report as compare_report,
    structural_similarity, visual_regions,
};
use pdfcraft_render::{PageRenderer, RenderConfig, RenderRequest};
use ripplet::command::{Command, CommandResult, Param};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::gpui::{FontWeight, Hsla, px};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{self, PageInfo, Workspace};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// Acrobat's compare colours: replaced blue, inserted green, deleted red.
fn kind_rgb(kind: Kind) -> [u8; 3] {
    match kind {
        Kind::Replaced => [51, 115, 242],
        Kind::Inserted => [51, 191, 77],
        Kind::Deleted => [230, 64, 64],
    }
}

fn visual_rgb() -> [u8; 3] {
    [240, 140, 26]
}

fn kind_hsla(kind: Kind) -> Hsla {
    let [r, g, b] = kind_rgb(kind);
    ripplet::gpui::rgb((r as u32) << 16 | (g as u32) << 8 | b as u32).into()
}

fn visual_hsla() -> Hsla {
    let [r, g, b] = visual_rgb();
    ripplet::gpui::rgb((r as u32) << 16 | (g as u32) << 8 | b as u32).into()
}

/// One compared page's visual differences.
#[derive(Clone, Debug, PartialEq)]
struct VisualDiff {
    page: usize,
    /// User-space boxes in the newer document.
    regions: Vec<[f64; 4]>,
    similarity: Option<f64>,
}

/// Everything a comparison produced, kept with the two documents' bytes for previews.
struct CompareResult {
    old_name: String,
    new_name: String,
    old_pages: Vec<PageInfo>,
    new_pages: Vec<PageInfo>,
    old_bytes: Arc<Vec<u8>>,
    new_bytes: Arc<Vec<u8>>,
    old_password: Option<String>,
    new_password: Option<String>,
    comparison: Comparison,
    visual: Vec<VisualDiff>,
    /// Which pages are shown together: the old one's and the new one's index.
    pairs: Vec<(Option<usize>, Option<usize>)>,
    replaced: usize,
    inserted: usize,
    deleted: usize,
    visual_count: usize,
    report: String,
}

impl CompareResult {
    fn page_count(&self) -> usize {
        self.pairs.len()
    }

    /// Where a change is seen: on the page that has its words.
    fn row_of(&self, change: &pdfcraft_compare::Change) -> usize {
        let row = match change.kind {
            Kind::Deleted => self.pairs.iter().position(|p| p.0 == Some(change.old.page)),
            _ => self.pairs.iter().position(|p| p.1 == Some(change.new.page)),
        };
        row.unwrap_or(0)
    }
}

/// Pairs pages by number.
fn by_number(old: usize, new: usize) -> Vec<(Option<usize>, Option<usize>)> {
    (0..old.max(new)).map(|p| ((p < old).then_some(p), (p < new).then_some(p))).collect()
}

/// Pairs the pages of two versions by what they say, so that a page put in or
/// taken out doesn't shift all that follow.
fn pair_pages(
    old_words: &[Word],
    new_words: &[Word],
    old: usize,
    new: usize,
) -> Vec<(Option<usize>, Option<usize>)> {
    // Beyond this it would take longer than it is worth.
    if old * new > 4_000_000 || old == 0 || new == 0 {
        return by_number(old, new);
    }
    let words = |all: &[Word], pages: usize| {
        let mut sets = vec![HashSet::new(); pages];
        for word in all {
            if let Some(set) = sets.get_mut(word.page) {
                set.insert(word.text.clone());
            }
        }
        sets
    };
    let (a, b) = (words(old_words, old), words(new_words, new));
    // Pages without text, scans say, are told apart only by their order.
    let alike = |i: usize, j: usize| -> f32 {
        if a[i].is_empty() || b[j].is_empty() {
            return if a[i].is_empty() && b[j].is_empty() { 0.5 } else { 0.01 };
        }
        // Nothing to look at closely when even the sizes don't fit.
        let (small, large) = if a[i].len() < b[j].len() { (&a[i], &b[j]) } else { (&b[j], &a[i]) };
        let shared = small.iter().filter(|w| large.contains(*w)).count() as f32;
        shared / (small.len() + large.len()) as f32 * 2. + 0.01
    };
    // The best total from page i and j on.
    let width = new + 1;
    let mut best = vec![0f32; (old + 1) * width];
    let mut pair = vec![0f32; old * new];
    // Far from the diagonal only pages that were moved in bulk could match.
    let reach = old.abs_diff(new) + 60;
    for i in (0..old).rev() {
        for j in (0..new).rev() {
            let score = if i.abs_diff(j) <= reach { alike(i, j) } else { 0. };
            pair[i * new + j] = score;
            let together = score + best[(i + 1) * width + j + 1];
            best[i * width + j] = together.max(best[(i + 1) * width + j]).max(best[i * width + j + 1]);
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut pairs = Vec::with_capacity(old.max(new));
    while i < old && j < new {
        let here = best[i * width + j];
        if pair[i * new + j] > 0. && here <= pair[i * new + j] + best[(i + 1) * width + j + 1] {
            pairs.push((Some(i), Some(j)));
            i += 1;
            j += 1;
        } else if here <= best[(i + 1) * width + j] {
            pairs.push((Some(i), None));
            i += 1;
        } else {
            pairs.push((None, Some(j)));
            j += 1;
        }
    }
    pairs.extend((i..old).map(|p| (Some(p), None)));
    pairs.extend((j..new).map(|p| (None, Some(p))));
    pairs
}

#[derive(Clone)]
enum CompareSource {
    Path(PathBuf),
    Bytes { name: String, bytes: Arc<Vec<u8>>, password: Option<String> },
}

struct CompareInput {
    old: CompareSource,
    new: CompareSource,
    pages: Option<Value>,
    visual: bool,
    dpi: f64,
}

#[derive(Clone, Copy)]
struct Ui {
    picker_open: Signal<bool>,
    picker_old: Signal<String>,
    picker_new: Signal<String>,
    picker_pages: Signal<String>,
    picker_visual: Signal<bool>,
    picker_side: Signal<bool>,
    picker_error: Signal<String>,
    open: Signal<bool>,
    result: Signal<Option<Arc<CompareResult>>>,
    token: Signal<u64>,
    page: Signal<usize>,
    selected: Signal<Option<usize>>,
    side_by_side: Signal<bool>,
    show_text: Signal<bool>,
    show_visual: Signal<bool>,
    error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

/// Creates the compare signals and records the workspace. Call once in the app's root setup.
pub fn init(ws: Workspace) {
    let ui = Ui {
        picker_open: signal(false),
        picker_old: signal(String::new()),
        picker_new: signal(String::new()),
        picker_pages: signal(String::new()),
        picker_visual: signal(true),
        picker_side: signal(true),
        picker_error: signal(String::new()),
        open: signal(false),
        result: signal(None),
        token: signal(0u64),
        page: signal(0usize),
        selected: signal(None),
        side_by_side: signal(true),
        show_text: signal(true),
        show_visual: signal(true),
        error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    // It holds both files whole.
    effect(move || {
        if !ui.open.get() {
            untrack(|| ui.result.set_always(None));
        }
    });
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("compare::init was not called"))
}

// ===========================================================================
// Comparison worker
// ===========================================================================

fn to_page_info(info: &pdfcraft_render::PageInfo) -> PageInfo {
    PageInfo {
        width: info.width,
        height: info.height,
        label: info.label.clone(),
        crop: info.crop,
        rotation: info.rotation,
    }
}

type SourceParts = (String, Arc<Vec<u8>>, Option<String>);

fn resolve_source(source: CompareSource) -> Result<SourceParts, String> {
    match source {
        CompareSource::Path(path) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
            Ok((name, Arc::new(bytes), None))
        }
        CompareSource::Bytes { name, bytes, password } => Ok((name, bytes, password)),
    }
}

/// Splits a page's text layer into words in reading order with user-space rectangles,
/// matching the engine's compare words.
fn page_words(text: &pdfcraft_render::PageText, info: &pdfcraft_render::PageInfo, page: usize) -> Vec<Word> {
    let mut words: Vec<(String, [f32; 4])> = Vec::new();
    let mut last_line = u32::MAX;
    let mut gap = false;
    let mut last_under = false;
    for (i, g) in text.glyphs.iter().enumerate() {
        let line = text.line_of.get(i).copied().unwrap_or(0);
        if g.text.trim().is_empty() {
            gap = true;
            continue;
        }
        let under = g.text.chars().all(|c| c == '_');
        let breaks = words.is_empty()
            || gap
            || line != last_line
            || text.space_before.get(i).copied().unwrap_or(false)
            || last_under != under;
        gap = false;
        last_line = line;
        match words.last_mut() {
            Some((w, r)) if !breaks => {
                w.push_str(&g.text);
                r[0] = r[0].min(g.rect[0]);
                r[1] = r[1].min(g.rect[1]);
                r[2] = r[2].max(g.rect[2]);
                r[3] = r[3].max(g.rect[3]);
            }
            _ => {
                words.push((g.text.clone(), g.rect));
                last_under = under;
            }
        }
    }
    words
        .into_iter()
        .map(|(text, r)| {
            let a = info.view_to_user(r[0], r[1]);
            let b = info.view_to_user(r[2], r[3]);
            Word {
                text,
                page,
                rect: [
                    f64::from(a[0].min(b[0])),
                    f64::from(a[1].min(b[1])),
                    f64::from(a[0].max(b[0])),
                    f64::from(a[1].max(b[1])),
                ],
            }
        })
        .collect()
}

pub fn extract_words(
    ctx: &jobs::JobCtx,
    bytes: &Arc<Vec<u8>>,
    password: Option<&str>,
    infos: &[pdfcraft_render::PageInfo],
    selected: &[usize],
    progress: (f32, f32),
) -> Result<Vec<Word>, String> {
    let pages: Vec<usize> = if selected.is_empty() {
        (0..infos.len()).collect()
    } else {
        let mut pages: Vec<usize> = selected.iter().copied().filter(|p| *p < infos.len()).collect();
        pages.sort_unstable();
        pages.dedup();
        pages
    };
    // Reading a page's words takes a few milliseconds, which adds up in a long
    // document: several threads, each with its own reader, share the work.
    let chunks: Vec<&[usize]> = pages.chunks(16).collect();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let stop = AtomicBool::new(false);
    let parts = Mutex::new(Vec::with_capacity(chunks.len()));
    let read = || {
        let config = RenderConfig { password: password.map(Arc::from), ..Default::default() };
        let mut renderer = PageRenderer::new(bytes.clone(), config);
        while let Some((index, chunk)) = {
            let index = next.fetch_add(1, Ordering::Relaxed);
            chunks.get(index).map(|c| (index, *c))
        } {
            let mut words = Vec::new();
            for &page in chunk {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let rendered = renderer.render(RenderRequest {
                    page,
                    kind: pdfcraft_render::RequestKind::Text,
                    scale: 1.0,
                    ..Default::default()
                });
                if let Some(text) = rendered.text {
                    words.extend(page_words(&text, &infos[page], page));
                }
                done.fetch_add(1, Ordering::Relaxed);
            }
            parts.lock().unwrap_or_else(|e| e.into_inner()).push((index, words));
        }
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8).min(chunks.len());
    std::thread::scope(|scope| {
        let mut readers = Vec::new();
        for _ in 0..threads {
            let thread = std::thread::Builder::new().name("quire-words".into()).stack_size(8 << 20);
            readers
                .push(thread.spawn_scoped(scope, read).map_err(|e| format!("Couldn't start reading: {e}"))?);
        }
        while readers.iter().any(|r| !r.is_finished()) {
            if ctx.cancelled() {
                stop.store(true, Ordering::Relaxed);
            }
            let share = done.load(Ordering::Relaxed) as f32 / pages.len().max(1) as f32;
            ctx.progress(progress.0 + (progress.1 - progress.0) * share);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok::<(), String>(())
    })?;
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    let mut parts = parts.into_inner().unwrap_or_else(|e| e.into_inner());
    parts.sort_unstable_by_key(|(index, _)| *index);
    Ok(parts.into_iter().flat_map(|(_, words)| words).collect())
}

fn compare_preview_png(
    bytes: &Arc<Vec<u8>>,
    password: Option<&str>,
    info: &PageInfo,
    page: usize,
) -> Option<(u32, u32, Vec<u8>)> {
    let area = f64::from(info.width.max(1.0)) * f64::from(info.height.max(1.0));
    let scale = (1100.0 / f64::from(info.width.max(info.height).max(1.0)))
        .min((2_000_000.0 / area.max(1.0)).sqrt())
        .clamp(0.2, 1.8) as f32;
    let config = RenderConfig { password: password.map(Arc::from), ..Default::default() };
    let mut renderer = PageRenderer::new(bytes.clone(), config);
    let shot = renderer.render(RenderRequest { page, scale, ..Default::default() });
    if shot.error.is_some() || shot.width == 0 || shot.height == 0 {
        return None;
    }
    Some((shot.width, shot.height, shot.rgba.to_vec()))
}

fn user_rect_to_pixels(info: &PageInfo, rect: [f64; 4], scale_x: f64, scale_y: f64) -> [i32; 4] {
    let [vx0, vy0] = info.user_to_view_f64(rect[0], rect[1]);
    let [vx1, vy1] = info.user_to_view_f64(rect[2], rect[3]);
    let x0 = (vx0.min(vx1) * scale_x).floor() as i32;
    let y0 = (vy0.min(vy1) * scale_y).floor() as i32;
    let x1 = (vx0.max(vx1) * scale_x).ceil() as i32;
    let y1 = (vy0.max(vy1) * scale_y).ceil() as i32;
    [x0, y0, x1, y1]
}

fn blend_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    rect: [i32; 4],
    color: [u8; 3],
    alpha: f32,
    border: Option<(i32, [u8; 3])>,
) {
    let (w, h) = (width as i32, height as i32);
    let x0 = rect[0].clamp(0, w);
    let y0 = rect[1].clamp(0, h);
    let x1 = rect[2].clamp(0, w);
    let y1 = rect[3].clamp(0, h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y as usize) * (width as usize) + x as usize) * 4;
            if i + 3 >= rgba.len() {
                continue;
            }
            for c in 0..3 {
                let dst = f32::from(rgba[i + c]);
                let src = f32::from(color[c]);
                rgba[i + c] = (src * a + dst * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    if let Some((bw, bc)) = border
        && bw > 0
    {
        let blend = |rgba: &mut [u8], x: i32, y: i32| {
            if x < 0 || y < 0 || x >= w || y >= h {
                return;
            }
            let i = ((y as usize) * (width as usize) + x as usize) * 4;
            if i + 3 >= rgba.len() {
                return;
            }
            for c in 0..3 {
                let dst = f32::from(rgba[i + c]);
                let src = f32::from(bc[c]);
                rgba[i + c] = (src * 0.95 + dst * 0.05).round().clamp(0.0, 255.0) as u8;
            }
        };
        for t in 0..bw {
            for x in x0..x1 {
                blend(rgba, x, y0 + t);
                blend(rgba, x, y1 - 1 - t);
            }
            for y in y0..y1 {
                blend(rgba, x0 + t, y);
                blend(rgba, x1 - 1 - t, y);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_side_highlights(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    result: &CompareResult,
    page: usize,
    old_side: bool,
    selected: Option<usize>,
    show_text: bool,
    show_visual: bool,
) {
    let info = if old_side { result.old_pages.get(page) } else { result.new_pages.get(page) };
    let Some(info) = info else { return };
    let scale_x = f64::from(width) / f64::from(info.width.max(1.0));
    let scale_y = f64::from(height) / f64::from(info.height.max(1.0));
    if show_text {
        for (index, change) in result.comparison.changes.iter().enumerate() {
            if old_side && change.kind == Kind::Inserted {
                continue;
            }
            if !old_side && change.kind == Kind::Deleted {
                continue;
            }
            let side = if old_side { &change.old } else { &change.new };
            if side.page != page && !side.rects.is_empty() {
                // Changes crossing a page break only highlight their own page.
                if side.page != page {
                    continue;
                }
            }
            if side.page != page {
                continue;
            }
            let selected_here = selected == Some(index);
            let color = kind_rgb(change.kind);
            for &rect in &side.rects {
                let px = user_rect_to_pixels(info, rect, scale_x, scale_y);
                let alpha = if selected_here { 0.48 } else { 0.28 };
                let border = Some((if selected_here { 2 } else { 1 }, color));
                blend_rect(rgba, width, height, px, color, alpha, border);
            }
        }
    }
    if show_visual
        && !old_side
        && let Some(diff) = result.visual.iter().find(|v| v.page == page)
    {
        let color = visual_rgb();
        for &rect in &diff.regions {
            let px = user_rect_to_pixels(info, rect, scale_x, scale_y);
            blend_rect(rgba, width, height, px, color, 0.24, Some((1, color)));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_overlay_highlights(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    result: &CompareResult,
    (old_page, page): (usize, usize),
    selected: Option<usize>,
    show_text: bool,
    show_visual: bool,
) {
    let Some(info) = result.new_pages.get(page) else { return };
    let scale_x = f64::from(width) / f64::from(info.width.max(1.0));
    let scale_y = f64::from(height) / f64::from(info.height.max(1.0));
    if show_text {
        for (index, change) in result.comparison.changes.iter().enumerate() {
            if change.kind == Kind::Inserted {
                continue;
            }
            if change.old.page == old_page
                && let Some(old_info) = result.old_pages.get(old_page)
            {
                let color = kind_rgb(Kind::Deleted);
                let selected_here = selected == Some(index);
                let old_sx = f64::from(width) / f64::from(old_info.width.max(1.0));
                let old_sy = f64::from(height) / f64::from(old_info.height.max(1.0));
                for &rect in &change.old.rects {
                    let px = user_rect_to_pixels(old_info, rect, old_sx, old_sy);
                    blend_rect(
                        rgba,
                        width,
                        height,
                        px,
                        color,
                        if selected_here { 0.42 } else { 0.22 },
                        Some((1, color)),
                    );
                }
            }
            if change.new.page == page && change.kind != Kind::Deleted {
                let color = kind_rgb(change.kind);
                let selected_here = selected == Some(index);
                for &rect in &change.new.rects {
                    let px = user_rect_to_pixels(info, rect, scale_x, scale_y);
                    blend_rect(
                        rgba,
                        width,
                        height,
                        px,
                        color,
                        if selected_here { 0.42 } else { 0.22 },
                        Some((1, color)),
                    );
                }
            }
        }
    }
    if show_visual && let Some(diff) = result.visual.iter().find(|v| v.page == page) {
        let color = visual_rgb();
        for &rect in &diff.regions {
            let px = user_rect_to_pixels(info, rect, scale_x, scale_y);
            blend_rect(rgba, width, height, px, color, 0.20, Some((1, color)));
        }
    }
}

fn run_compare(ctx: &jobs::JobCtx, input: CompareInput) -> Result<CompareResult, String> {
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    let (old_name, old_bytes, old_password) = resolve_source(input.old)?;
    let (new_name, new_bytes, new_password) = resolve_source(input.new)?;
    ctx.progress(0.02);
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    let mut session = crate::doc::worker_session();
    let old_id = session
        .open(old_name.clone(), None, old_bytes.clone(), old_password.as_deref())
        .map_err(|e| format!("Couldn't open {old_name}: {e}"))?;
    let new_id = session
        .open(new_name.clone(), None, new_bytes.clone(), new_password.as_deref())
        .map_err(|e| format!("Couldn't open {new_name}: {e}"))?;
    let (old_infos, new_infos) = {
        let old_doc = session.get(old_id).ok_or_else(|| "The older document closed".to_string())?;
        let new_doc = session.get(new_id).ok_or_else(|| "The newer document closed".to_string())?;
        (old_doc.info.pages.clone(), new_doc.info.pages.clone())
    };
    drop(session);
    let old_pages: Vec<PageInfo> = old_infos.iter().map(to_page_info).collect();
    let new_pages: Vec<PageInfo> = new_infos.iter().map(to_page_info).collect();
    let selected: Vec<usize> = match input.pages {
        // The older file may have more: those pages were taken out.
        Some(value) => {
            let longer = if old_pages.len() > new_pages.len() { &old_pages } else { &new_pages };
            crate::doc::parse_page_selection(longer, 0, &value)?
        }
        None => Vec::new(),
    };
    let old_words =
        extract_words(ctx, &old_bytes, old_password.as_deref(), &old_infos, &selected, (0.05, 0.45))?;
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    let new_words =
        extract_words(ctx, &new_bytes, new_password.as_deref(), &new_infos, &selected, (0.45, 0.82))?;
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    let mut comparison = compare_words(&old_words, &new_words);
    let new_page_count = new_infos.len();
    for ch in &mut comparison.changes {
        if ch.new.rects.is_empty() && ch.new.near.is_none() {
            let page = ch.old.page.min(new_page_count.saturating_sub(1));
            ch.new.page = page;
            ch.new.near = if ch.old.page == page { ch.old.rects.first().copied() } else { None };
            if ch.new.near.is_none() {
                ch.new.near = new_infos.get(page).map(|info| info.crop.map(f64::from));
            }
        }
        if ch.old.rects.is_empty() {
            ch.old.page = ch.new.page;
            if ch.old.near.is_none() {
                ch.old.near = ch.new.rects.first().copied();
            }
        }
    }
    // Chosen by number, they are compared by number.
    let pairs = if selected.is_empty() {
        pair_pages(&old_words, &new_words, old_infos.len(), new_infos.len())
    } else {
        by_number(old_infos.len(), new_infos.len())
    };
    let mut visual = Vec::new();
    if input.visual {
        let both = pairs.iter().filter_map(|(old, new)| Some(((*old)?, (*new)?)));
        let visual_pages: Vec<(usize, usize)> =
            both.filter(|(_, new)| selected.is_empty() || selected.contains(new)).collect();
        let scale = (input.dpi.clamp(18.0, 150.0) / 72.0) as f32;
        let old_config =
            RenderConfig { password: old_password.as_deref().map(Arc::from), ..Default::default() };
        let new_config =
            RenderConfig { password: new_password.as_deref().map(Arc::from), ..Default::default() };
        let mut old_renderer = PageRenderer::new(old_bytes.clone(), old_config);
        let mut new_renderer = PageRenderer::new(new_bytes.clone(), new_config);
        let total = visual_pages.len().max(1) as f32;
        for (index, (old_page, page)) in visual_pages.iter().copied().enumerate() {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let request = RenderRequest { page, scale, ..Default::default() };
            let old_shot = old_renderer.render(RenderRequest { page: old_page, ..request });
            let new_shot = new_renderer.render(request);
            let mut entry = VisualDiff { page, regions: Vec::new(), similarity: None };
            if old_shot.error.is_none() && new_shot.error.is_none() {
                let old_img = (&old_shot.rgba[..], old_shot.width, old_shot.height);
                let new_img = (&new_shot.rgba[..], new_shot.width, new_shot.height);
                entry.similarity = structural_similarity(old_img, new_img);
                let info = &new_infos[page];
                let s = new_shot.width as f32 / info.width.max(1e-3);
                for r in visual_regions(new_img, old_img, 24) {
                    let p = info.view_to_user(r[0] as f32 / s, r[1] as f32 / s);
                    let q = info.view_to_user(r[2] as f32 / s, r[3] as f32 / s);
                    entry.regions.push([
                        f64::from(p[0].min(q[0])),
                        f64::from(p[1].min(q[1])),
                        f64::from(p[0].max(q[0])),
                        f64::from(p[1].max(q[1])),
                    ]);
                }
            }
            // One that can only be drawn in one of them differs as a whole.
            if old_shot.error.is_some() != new_shot.error.is_some() {
                entry.regions.push(new_infos[page].crop.map(f64::from));
            }
            visual.push(entry);
            ctx.progress(0.82 + 0.17 * ((index + 1) as f32 / total));
        }
    }
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    ctx.progress(0.99);
    let report = compare_report(&comparison, &old_name, &new_name);
    ctx.progress(1.0);
    let replaced = comparison.count(Kind::Replaced);
    let inserted = comparison.count(Kind::Inserted);
    let deleted = comparison.count(Kind::Deleted);
    let visual_count = visual.iter().map(|v| v.regions.len()).sum();
    Ok(CompareResult {
        old_name,
        new_name,
        old_pages,
        new_pages,
        old_bytes,
        new_bytes,
        old_password,
        new_password,
        comparison,
        visual,
        pairs,
        replaced,
        inserted,
        deleted,
        visual_count,
        report,
    })
}

fn compare_result_json(result: &CompareResult, limit: usize) -> Value {
    let r2 = |r: &[f64; 4]| r.map(|v| (v * 100.0).round() / 100.0);
    let side = |s: &Side| {
        json!({
            "text": s.text,
            "page": s.page + 1,
            "rects": s.rects.iter().map(r2).collect::<Vec<_>>(),
        })
    };
    let changes: Vec<Value> = result
        .comparison
        .changes
        .iter()
        .take(limit)
        .map(|ch: &Change| {
            json!({
                "kind": ch.kind.label().to_lowercase(),
                "old": side(&ch.old),
                "new": side(&ch.new),
            })
        })
        .collect();
    let visual: Vec<Value> = result
        .visual
        .iter()
        .flat_map(|p| p.regions.iter().map(move |r| json!({ "page": p.page + 1, "rect": r2(r) })))
        .collect();
    let similarity: Vec<Value> = result
        .visual
        .iter()
        .map(|p| {
            json!({
                "page": p.page + 1,
                "ssim": p.similarity.map(|v| (v * 10_000.0).round() / 10_000.0),
            })
        })
        .collect();
    json!({
        "identical": result.comparison.identical(),
        "replaced": result.comparison.count(Kind::Replaced),
        "inserted": result.comparison.count(Kind::Inserted),
        "deleted": result.comparison.count(Kind::Deleted),
        "old_words": result.comparison.old_words,
        "new_words": result.comparison.new_words,
        "change_count": result.comparison.changes.len(),
        "changes": changes,
        "visual": visual,
        "similarity": similarity,
        "old": result.old_name,
        "new": result.new_name,
    })
}

// ===========================================================================
// Command and picker dialog
// ===========================================================================

fn open_picker() {
    let ui = ui();
    let ws = WORKSPACE.with(|slot| *slot.borrow());
    let active = ws.and_then(|ws| ws.doc());
    let new_hint =
        active.and_then(|d| d.path.get_untracked()).map(|p| p.display().to_string()).unwrap_or_default();
    untrack(|| {
        ui.picker_new.set(new_hint);
        ui.picker_error.set(String::new());
        ui.picker_open.set(true);
    });
}

fn confirm_picker(ws: Workspace, ui: Ui) {
    let old = ui.picker_old.get_untracked().trim().to_string();
    if old.is_empty() {
        ui.picker_error.set("Choose the older PDF file".to_string());
        return;
    }
    let new = ui.picker_new.get_untracked().trim().to_string();
    if new.is_empty() && ws.doc().is_none() {
        ui.picker_error.set("Choose the newer PDF file, or open it first".to_string());
        return;
    }
    let mut args = Args::new().with("old", old);
    if !new.is_empty() {
        args = args.with("new", new);
    }
    let pages = ui.picker_pages.get_untracked().trim().to_string();
    if !pages.is_empty() {
        args = args.with("pages", pages);
    }
    args = args.with("visual", ui.picker_visual.get_untracked());
    args = args.with("side_by_side", ui.picker_side.get_untracked());
    ui.picker_open.set(false);
    untrack(|| ui.side_by_side.set(ui.picker_side.get_untracked()));
    command::trigger("doc.compare", args);
}

/// The open document of this file.
fn open_document(ws: Workspace, path: &Path) -> Option<doc::Doc> {
    let path = path.canonicalize().ok()?;
    let same =
        |d: &&doc::Doc| d.path.get_untracked().and_then(|p| p.canonicalize().ok()).as_ref() == Some(&path);
    ws.docs.with_untracked(|docs| docs.iter().find(same).copied())
}

fn compare_command(ws: Workspace, args: &Args) -> CommandResult {
    let Some(old) = args.opt::<String>("old")? else {
        if command::from_automation() {
            return Err("missing argument `old`: the older PDF path".to_string());
        }
        open_picker();
        return Ok(json!({ "prompted": true }));
    };
    let old_path = PathBuf::from(old);
    let new_arg = args.opt::<String>("new")?;
    let new_source = match new_arg {
        Some(path) => match open_document(ws, Path::new(&path)) {
            // As it is on the screen, with what isn't saved yet.
            Some(doc) => {
                let (bytes, password) = doc::working_source(doc.id)
                    .ok_or_else(|| "The document is no longer open".to_string())?;
                CompareSource::Bytes { name: doc.name.get_untracked(), bytes, password }
            }
            None => CompareSource::Path(PathBuf::from(path)),
        },
        None => {
            let doc = ws
                .doc()
                .ok_or_else(|| "Pass `new` (the newer PDF path) or open the newer document".to_string())?;
            let (bytes, password) =
                doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
            CompareSource::Bytes { name: doc.name.get_untracked(), bytes, password }
        }
    };
    // From the disk, also when it is open: "what have I changed since saving".
    let old_source = match open_document(ws, &old_path).and_then(|doc| doc::working_source(doc.id)) {
        Some((_, password @ Some(_))) => {
            let bytes =
                std::fs::read(&old_path).map_err(|e| format!("Couldn't read {}: {e}", old_path.display()))?;
            let name = old_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            CompareSource::Bytes { name, bytes: Arc::new(bytes), password }
        }
        _ => CompareSource::Path(old_path),
    };
    let pages = args.opt::<Value>("pages")?;
    if let Some(value) = &pages {
        match value {
            Value::String(text) if text.trim().is_empty() => {
                if pages.is_some() {
                    // Empty string means all pages.
                }
            }
            Value::Array(items) if items.is_empty() => {}
            Value::String(_) | Value::Array(_) | Value::Number(_) => {}
            _ => return Err("pages must be a page number, a range string or an array of pages".to_string()),
        }
    }
    let visual = args.opt::<bool>("visual")?.unwrap_or(true);
    let dpi = args.opt::<f64>("dpi")?.unwrap_or(72.0);
    if !dpi.is_finite() || !(18.0..=150.0).contains(&dpi) {
        return Err("dpi must be between 18 and 150".to_string());
    }
    let limit = args.opt::<i64>("limit")?.unwrap_or(500).max(1) as usize;
    let side_by_side = args.opt::<bool>("side_by_side")?.unwrap_or(true);
    let report_path = args.opt::<String>("report")?.map(PathBuf::from);
    let input = CompareInput { old: old_source, new: new_source, pages, visual, dpi };
    let slot: Arc<Mutex<Option<CompareResult>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Comparing files…",
        move |ctx| {
            let result = run_compare(ctx, input)?;
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(compared) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(json!({}));
            };
            let mut value = compare_result_json(&compared, limit);
            if let Some(path) = report_path {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
                }
                crate::doc::write_atomically(&path, compared.report.as_bytes())?;
                if let Some(map) = value.as_object_mut() {
                    map.insert("report_path".into(), json!(path.display().to_string()));
                    map.insert("report_bytes".into(), json!(compared.report.len()));
                }
            }
            if !command::from_automation() {
                let ui = ui();
                let first_page = compared
                    .comparison
                    .changes
                    .first()
                    .map(|c| compared.row_of(c))
                    .or_else(|| {
                        let page = visual_rows(&compared).first()?.page;
                        compared.pairs.iter().position(|p| p.1 == Some(page))
                    })
                    .unwrap_or(0);
                let compared = Arc::new(compared);
                untrack(|| {
                    ui.result.set_always(Some(compared));
                    ui.token.update(|n| *n = n.wrapping_add(1));
                    ui.page.set(first_page);
                    ui.selected.set(None);
                    ui.side_by_side.set(side_by_side);
                    ui.open.set(true);
                    ui.error.set(String::new());
                });
                if let Some(map) = value.as_object_mut() {
                    map.insert("open".into(), json!(true));
                }
            }
            Ok(value)
        },
    )
}

/// The size of a large dialog's content: `width` with a main part `height` high where the window has
/// room for them, else what fits, with the dialog's margins and the lines above and below the part.
pub fn roomy(window: &Window, width: f32, height: f32) -> (ripplet::gpui::Pixels, ripplet::gpui::Pixels) {
    let room = window.viewport_size();
    (px(width).min(room.width - px(90.)).max(px(280.)), px(height).min(room.height - px(230.)).max(px(160.)))
}

/// Registers the `doc.compare` command.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("doc.compare", "Compare Files…")
            .category("Document")
            .description(
                "Compare the text and appearance of two PDFs, showing a side-by-side or overlay view with highlighted differences and a list of changes",
            )
            .param(Param::string("old", "The older PDF file").optional())
            .param(Param::string("new", "The newer PDF file (defaults to the open document)").optional())
            .param(Param::json("pages", "Pages to compare: a page number, range string or JSON array (default all)").optional())
            .param(Param::boolean("visual", "Also compare rendered pages visually (default true)").optional())
            .param(Param::json("dpi", "Visual compare DPI, 18 to 150 (default 72)").optional())
            .param(Param::json("limit", "List at most this many text changes (default 500)").optional())
            .param(Param::boolean("side_by_side", "Open the comparison side by side (false: overlay)").optional())
            .param(Param::string("report", "Also write the text comparison report to this path").optional())
            .enabled_when(move || {
                command::from_automation() || ws.doc().is_some() || UI.with(|u| u.borrow().is_some())
            })
            .run_with(move |args| compare_command(ws, args)),
    );
}

// ===========================================================================
// Preview rendering and dialogs
// ===========================================================================

#[derive(Clone)]
struct PreviewImages {
    side_by_side: bool,
    old: Option<Arc<[u8]>>,
    new: Option<Arc<[u8]>>,
    overlay: Option<Arc<[u8]>>,
}

fn render_preview_images(
    result: &CompareResult,
    row: usize,
    side_by_side: bool,
    selected: Option<usize>,
    show_text: bool,
    show_visual: bool,
) -> Result<PreviewImages, String> {
    let (old_page, new_page) = result.pairs.get(row).copied().unwrap_or_default();
    let (old_page, page) = (old_page.unwrap_or(usize::MAX), new_page.unwrap_or(usize::MAX));
    let old = result.old_pages.get(old_page).map(|info| {
        compare_preview_png(&result.old_bytes, result.old_password.as_deref(), info, old_page)
            .map(|(w, h, rgba)| (info.clone(), w, h, rgba))
    });
    let new = result.new_pages.get(page).map(|info| {
        compare_preview_png(&result.new_bytes, result.new_password.as_deref(), info, page)
            .map(|(w, h, rgba)| (info.clone(), w, h, rgba))
    });
    if !side_by_side {
        let overlay = match (old.as_ref().and_then(|o| o.as_ref()), new.as_ref().and_then(|n| n.as_ref())) {
            (Some(old), Some(new)) => {
                let (_info, w, h, new_rgba) = new;
                let mut rgba = new_rgba.clone();
                // Blend old rendering under the new one, then tint differing pixels orange.
                let mut diff_mask = Vec::new();
                let old_rgba = &resized(&old.3, (old.1, old.2), (*w, *h));
                if old_rgba.len() == rgba.len() {
                    let mut changed = vec![false; (*w as usize) * (*h as usize)];
                    for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let o = &old_rgba[i * 4..i * 4 + 4];
                        let diff = px[..3].iter().zip(&o[..3]).any(|(a, b)| a.abs_diff(*b) > 24);
                        changed[i] = diff;
                        for c in 0..3 {
                            px[c] = ((u16::from(px[c]) + u16::from(o[c])) / 2) as u8;
                        }
                        px[3] = 255;
                    }
                    if changed.iter().any(|c| *c) {
                        diff_mask = changed;
                    }
                }
                if !diff_mask.is_empty() {
                    let color = visual_rgb();
                    for (i, changed) in diff_mask.iter().copied().enumerate() {
                        if !changed {
                            continue;
                        }
                        let j = i * 4;
                        for c in 0..3 {
                            let dst = f32::from(rgba[j + c]);
                            let src = f32::from(color[c]);
                            rgba[j + c] = (src * 0.28 + dst * 0.72).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                }
                paint_overlay_highlights(
                    &mut rgba,
                    *w,
                    *h,
                    result,
                    (old_page, page),
                    selected,
                    show_text,
                    show_visual,
                );
                pdfcraft_engine::export::encode_png(*w, *h, &rgba).map(Arc::<[u8]>::from)?
            }
            (None, Some(new)) => {
                let (_info, w, h, new_rgba) = new;
                let mut rgba = new_rgba.clone();
                paint_overlay_highlights(
                    &mut rgba,
                    *w,
                    *h,
                    result,
                    (old_page, page),
                    selected,
                    show_text,
                    show_visual,
                );
                pdfcraft_engine::export::encode_png(*w, *h, &rgba).map(Arc::<[u8]>::from)?
            }
            (Some(old), None) => {
                let (_info, w, h, old_rgba) = old;
                let mut rgba = old_rgba.clone();
                for px in rgba.as_chunks_mut::<4>().0.iter_mut() {
                    px[3] = 255;
                }
                paint_side_highlights(
                    &mut rgba,
                    *w,
                    *h,
                    result,
                    old_page,
                    true,
                    selected,
                    show_text,
                    show_visual,
                );
                pdfcraft_engine::export::encode_png(*w, *h, &rgba).map(Arc::<[u8]>::from)?
            }
            (None, None) => {
                return Ok(PreviewImages { side_by_side: false, old: None, new: None, overlay: None });
            }
        };
        return Ok(PreviewImages { side_by_side: false, old: None, new: None, overlay: Some(overlay) });
    }
    let old_png = match old {
        Some(Some((_info, w, h, mut rgba))) => {
            paint_side_highlights(&mut rgba, w, h, result, old_page, true, selected, show_text, show_visual);
            Some(Arc::<[u8]>::from(pdfcraft_engine::export::encode_png(w, h, &rgba)?))
        }
        _ => None,
    };
    let new_png = match new {
        Some(Some((_info, w, h, mut rgba))) => {
            paint_side_highlights(&mut rgba, w, h, result, page, false, selected, show_text, show_visual);
            Some(Arc::<[u8]>::from(pdfcraft_engine::export::encode_png(w, h, &rgba)?))
        }
        _ => None,
    };
    Ok(PreviewImages { side_by_side: true, old: old_png, new: new_png, overlay: None })
}

/// `rgba` at another size, each pixel from the nearest one.
fn resized(rgba: &[u8], (w, h): (u32, u32), (to_w, to_h): (u32, u32)) -> Vec<u8> {
    if (w, h) == (to_w, to_h) || w == 0 || h == 0 {
        return rgba.to_vec();
    }
    let mut out = Vec::with_capacity(to_w as usize * to_h as usize * 4);
    for y in 0..u64::from(to_h) {
        let from = y * u64::from(h) / u64::from(to_h) * u64::from(w);
        for x in 0..u64::from(to_w) {
            let at = (from + x * u64::from(w) / u64::from(to_w)) as usize * 4;
            out.extend_from_slice(rgba.get(at..at + 4).unwrap_or(&[255; 4]));
        }
    }
    out
}

/// Pages that look different, after the text's differences in the list.
fn visual_rows(result: &CompareResult) -> Vec<&VisualDiff> {
    result.visual.iter().filter(|v| !v.regions.is_empty()).collect()
}

fn select_change(ui: Ui, index: usize) {
    let Some(result) = ui.result.get_untracked() else { return };
    let texts = result.comparison.changes.len();
    if index >= texts {
        let Some(diff) = visual_rows(&result).get(index - texts).map(|d| d.page) else { return };
        let row = result.pairs.iter().position(|p| p.1 == Some(diff)).unwrap_or(0);
        ui.selected.set(Some(index));
        ui.page.set(row);
        return;
    }
    let Some(change) = result.comparison.changes.get(index) else { return };
    let page = result.row_of(change);
    untrack(|| {
        ui.selected.set(Some(index));
        ui.page.set(page);
    });
}

fn compare_view(ui: Ui) -> Component {
    component(move || {
        let list_state = ListHandle::new();
        let preview: Signal<Option<Result<PreviewImages, String>>> = signal(None);
        let serial = Rc::new(Cell::new(0u64));
        let rows = derived(move || -> Vec<usize> {
            let Some(result) = ui.result.get() else { return Vec::new() };
            let texts = result.comparison.changes.len();
            let mut rows: Vec<usize> = if ui.show_text.get() { (0..texts).collect() } else { Vec::new() };
            if ui.show_visual.get() {
                rows.extend((0..visual_rows(&result).len()).map(|i| texts + i));
            }
            rows
        });
        effect(move || {
            let open = ui.open.get();
            let _ = ui.token.get();
            // Whatever is still being drawn is for something else.
            serial.set(serial.get().wrapping_add(1));
            if !open {
                untrack(|| preview.set_always(None));
                return;
            }
            let Some(result) = ui.result.get_untracked() else {
                untrack(|| preview.set_always(None));
                return;
            };
            let page = ui.page.get();
            let side = ui.side_by_side.get();
            let selected = ui.selected.get();
            let show_text = ui.show_text.get();
            let show_visual = ui.show_visual.get();
            let generation = {
                let next = serial.get().wrapping_add(1);
                serial.set(next);
                next
            };
            let serial_worker = serial.clone();
            spawn_local(async move {
                let rendered = spawn_background(async move {
                    render_preview_images(&result, page, side, selected, show_text, show_visual)
                })
                .await;
                if serial_worker.get() == generation {
                    preview.set_always(Some(rendered));
                }
            })
            .detach();
        });
        move |window: &mut Window, _| {
            let t = use_theme();
            let open = ui.open.get();
            if !open {
                return div().into_any_element();
            }
            let Some(result) = ui.result.get() else {
                return div().into_any_element();
            };
            let page = ui.page.get();
            let selected = ui.selected.get();
            let show_text = ui.show_text.get();
            let preview_value = preview.get();
            let has_rows = rows.with(|r| !r.is_empty());
            let page_count = result.page_count();
            let page = page.min(page_count.saturating_sub(1));
            let replaced = result.replaced;
            let inserted = result.inserted;
            let deleted = result.deleted;
            let visual_count = result.visual_count;
            let badge = |label: String, color: Hsla| {
                let t = use_theme();
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded(px(4.))
                    .bg(color.opacity(0.16))
                    .text_color(color)
                    .text_size(t.scaled(11.))
                    .child(label)
            };
            let (width, height) = roomy(window, 1080., 560.);
            let mut root = div().debug_selector(|| "compare-view".into()).w(width).flex().flex_col().gap_2();
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(t.scaled(12.))
                    .child(div().text_color(t.muted).child(format!("Old: {}", result.old_name)))
                    .child(div().text_color(t.muted).child("→"))
                    .child(div().text_color(t.muted).child(format!("New: {}", result.new_name)))
                    .child(div().flex_1())
                    .child(icon_button("compare-close", Icon::X, "Close comparison", false).on_click(
                        move |_, _, _| {
                            untrack(|| ui.open.set(false));
                        },
                    )),
            );
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(badge(format!("{replaced} replaced"), kind_hsla(Kind::Replaced)))
                    .child(badge(format!("{inserted} inserted"), kind_hsla(Kind::Inserted)))
                    .child(badge(format!("{deleted} deleted"), kind_hsla(Kind::Deleted)))
                    .child(badge(format!("{visual_count} visual"), visual_hsla()))
                    .child(div().flex_1())
                    .child(checkbox("compare-show-text", ui.show_text, "Text").text_size(t.scaled(12.)))
                    .child(checkbox("compare-show-visual", ui.show_visual, "Visual").text_size(t.scaled(12.)))
                    .child(segmented(
                        "compare-layout",
                        ui.side_by_side,
                        [(true, "Side by side"), (false, "Overlay")],
                    ))
                    .child(icon_button("compare-prev", Icon::ChevronLeft, "Previous page", false).on_click(
                        move |_, _, _| {
                            let p = page.saturating_sub(1);
                            untrack(|| ui.page.set(p));
                        },
                    ))
                    .child(div().text_size(t.scaled(12.)).child(format!(
                        "Page {} / {}",
                        page.min(page_count.saturating_sub(1)) + 1,
                        page_count.max(1)
                    )))
                    .child(icon_button("compare-next", Icon::ChevronRight, "Next page", false).on_click(
                        move |_, _, _| {
                            let p = (page + 1).min(page_count.saturating_sub(1));
                            untrack(|| ui.page.set(p));
                        },
                    )),
            );
            let mut main = div().flex().gap_3().h(height).min_h_0();
            let preview_area = div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.background)
                .overflow_hidden()
                .child(match preview_value {
                    None => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child("Rendering comparison preview…")
                        .into_any_element(),
                    Some(Err(e)) => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .text_size(t.scaled(12.))
                        .text_color(t.danger)
                        .child(e)
                        .into_any_element(),
                    Some(Ok(images)) => {
                        if images.side_by_side {
                            let half = |label: &'static str, png: Option<Arc<[u8]>>| {
                                let t = use_theme();
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(t.scaled(11.))
                                            .text_color(t.muted)
                                            .child(label),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h_0()
                                            .rounded(px(4.))
                                            .overflow_hidden()
                                            .bg(t.surface)
                                            .child(match png {
                                                Some(png) => {
                                                    ripplet::image(ImageData::Bytes(png)).into_any_element()
                                                }
                                                None => div()
                                                    .size_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(t.scaled(12.))
                                                    .text_color(t.muted)
                                                    .child("No page at this position")
                                                    .into_any_element(),
                                            }),
                                    )
                            };
                            div()
                                .size_full()
                                .flex()
                                .gap_2()
                                .p_2()
                                .child(half("Old", images.old.clone()))
                                .child(half("New", images.new.clone()))
                                .into_any_element()
                        } else {
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .p_2()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(t.scaled(11.))
                                        .text_color(t.muted)
                                        .child("Overlay (old + new, differing pixels highlighted)"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_h_0()
                                        .rounded(px(4.))
                                        .overflow_hidden()
                                        .bg(t.surface)
                                        .child(match images.overlay.clone() {
                                            Some(png) => {
                                                ripplet::image(ImageData::Bytes(png)).into_any_element()
                                            }
                                            None => div()
                                                .size_full()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(t.scaled(12.))
                                                .text_color(t.muted)
                                                .child("No page at this position")
                                                .into_any_element(),
                                        }),
                                )
                                .into_any_element()
                        }
                    }
                });
            main = main.child(preview_area);
            let list_state = list_state.clone();
            let list_closure = move |i: usize, change_index: &usize| -> AnyElement {
                let t = use_theme();
                let row_index = *change_index;
                let Some(result) = ui.result.get_untracked() else { return div().into_any_element() };
                let is_selected = selected == Some(row_index);
                let texts = result.comparison.changes.len();
                let (color, text, detail) = if let Some(change) = result.comparison.changes.get(row_index) {
                    let text = match change.kind {
                        Kind::Replaced => format!("\"{}\" → \"{}\"", change.old.text, change.new.text),
                        Kind::Inserted => format!("+ \"{}\"", change.new.text),
                        Kind::Deleted => format!("− \"{}\"", change.old.text),
                    };
                    let page = match change.kind {
                        Kind::Deleted => format!("old page {}", change.old.page + 1),
                        _ => format!("page {}", change.new.page + 1),
                    };
                    (kind_hsla(change.kind), text, format!("{} · {page}", change.kind.label()))
                } else if let Some(diff) = visual_rows(&result).get(row_index - texts) {
                    let places = match diff.regions.len() {
                        1 => "Looks different in one place".to_string(),
                        n => format!("Looks different in {n} places"),
                    };
                    (visual_hsla(), places, format!("Visual · page {}", diff.page + 1))
                } else {
                    return div().into_any_element();
                };
                let text: String = if text.chars().count() > 120 {
                    format!("{}…", text.chars().take(119).collect::<String>())
                } else {
                    text
                };
                div()
                    .id(("compare-row", i))
                    .debug_selector(move || format!("compare-change-{i}"))
                    .role(ripplet::gpui::Role::ListItem)
                    .aria_label(format!("{text}, {detail}"))
                    .aria_selected(is_selected)
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                    .w_full()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_start()
                    .gap_2()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .when(is_selected, |d| d.bg(t.accent.opacity(0.16)))
                    .when(!is_selected, |d| d.hover(move |s| s.bg(t.border.opacity(0.35))))
                    .on_click(move |_, _, _| select_change(ui, row_index))
                    .child(div().w(px(3.)).h(px(28.)).flex_none().rounded(px(1.)).bg(color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(div().text_size(t.scaled(12.)).text_color(t.text).child(text))
                            .child(div().text_size(t.scaled(10.)).text_color(color).child(detail)),
                    )
                    .into_any_element()
            };
            let list_panel = div()
                .w(px(330.))
                .flex_none()
                .flex()
                .flex_col()
                .gap_1()
                .min_h_0()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.background)
                .child(
                    div()
                        .flex_none()
                        .px_2()
                        .py_1()
                        .text_size(t.scaled(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.muted)
                        .child(format!(
                            "Differences ({})",
                            if show_text { result.comparison.changes.len() } else { 0 }
                        )),
                )
                .child(div().flex_1().min_h_0().overflow_hidden().child(if !has_rows {
                    div()
                        .p_3()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(if !show_text {
                            "Text differences are hidden.".to_string()
                        } else if result.comparison.identical() {
                            "No differences in the text.".to_string()
                        } else {
                            "No differences in the selected pages.".to_string()
                        })
                        .into_any_element()
                } else {
                    variable_list(rows, &list_state, list_closure).size_full().into_any_element()
                }));
            main = main.child(list_panel);
            root = root.child(main);
            root.when(!result.comparison.identical() && selected.is_none(), |d| {
                d.child(
                    div()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child("Click a difference to jump to it; differences are shaded on the pages."),
                )
            })
            .into_any_element()
        }
    })
}

fn picker_body(ui: Ui, ws: Option<Workspace>) -> impl IntoElement {
    let t = use_theme();
    let error = ui.picker_error.get();
    let field = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(label))
            .child(ripplet::labelled(label, control))
    };
    div()
        .w(px(540.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Text is compared word by word; visual differences are found page by page."),
        )
        .child(field(
            "Old file",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().child(
                        text_input(ui.picker_old)
                            .key("compare-old")
                            .autofocus()
                            .text_size(t.scaled(13.))
                            .placeholder("Older PDF path"),
                    ),
                )
                .child(button("compare-pick-old", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                    spawn_local(async move {
                        if let Some(paths) =
                            dialogs::open(OpenDialog::files().prompt("Choose Older PDF")).await
                            && let Some(path) = paths.first()
                        {
                            ui.picker_old.set(path.display().to_string());
                        }
                    })
                    .detach();
                }))
                .into_any_element(),
        ))
        .child(field(
            "New file (empty compares the open document)",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().child(
                        text_input(ui.picker_new)
                            .key("compare-new")
                            .text_size(t.scaled(13.))
                            .placeholder("Newer PDF path (or leave empty for the open document)"),
                    ),
                )
                .child(button("compare-pick-new", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                    spawn_local(async move {
                        if let Some(paths) =
                            dialogs::open(OpenDialog::files().prompt("Choose Newer PDF")).await
                            && let Some(path) = paths.first()
                        {
                            ui.picker_new.set(path.display().to_string());
                        }
                    })
                    .detach();
                }))
                .into_any_element(),
        ))
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div().flex_1().child(field(
                        "Pages (empty compares all)",
                        text_input(ui.picker_pages)
                            .key("compare-pages")
                            .text_size(t.scaled(13.))
                            .placeholder("1-3, 5")
                            .into_any_element(),
                    )),
                )
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap_4()
                        .pb_1()
                        .child(
                            checkbox("compare-picker-visual", ui.picker_visual, "Compare appearance")
                                .text_size(t.scaled(12.)),
                        )
                        .child(
                            checkbox("compare-picker-side", ui.picker_side, "Side by side")
                                .text_size(t.scaled(12.)),
                        ),
                ),
        )
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("compare-picker-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.picker_open.set(false)),
                )
                .child(button("compare-picker-go", "Compare", Variant::Primary).on_click(move |_, _, _| {
                    if let Some(ws) = ws {
                        confirm_picker(ws, ui);
                    }
                })),
        )
}

/// The app-wide Compare picker and comparison view modals.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    let ws = WORKSPACE.with(|slot| *slot.borrow());
    div()
        .child(crate::view::dialog(ui.picker_open, "Compare Files", move || picker_body(ui, ws)))
        .child(wide_modal(ui.open, "Compare Files", 1180., move || compare_view(ui)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inserted_page_shifts_no_other() {
        let words = |pages: &[&str]| -> Vec<Word> {
            let on = pages.iter().enumerate();
            let split = on.flat_map(|(page, text)| text.split(' ').map(move |w| (page, w)));
            split.map(|(page, text)| Word { text: text.into(), page, rect: [0.; 4] }).collect()
        };
        let old = words(&["the first page", "about cats", "about dogs and more"]);
        let new = words(&["something new entirely", "the first page", "about dogs and much more"]);
        let pairs = pair_pages(&old, &new, 3, 3);
        assert_eq!(pairs, [(None, Some(0)), (Some(0), Some(1)), (Some(1), None), (Some(2), Some(2))]);
        // Scans, with no text at all, stay side by side.
        assert_eq!(pair_pages(&[], &[], 2, 3), by_number(2, 3));
    }

    #[test]
    fn compare_preview_renders_both_layouts() {
        let old_bytes = Arc::new(std::fs::read("samples/compare-old.pdf").expect("old sample"));
        let new_bytes = Arc::new(std::fs::read("samples/compare-new.pdf").expect("new sample"));
        let mut session = crate::doc::worker_session();
        let old_id = session.open("old.pdf".to_string(), None, old_bytes.clone(), None).expect("old opens");
        let new_id = session.open("new.pdf".to_string(), None, new_bytes.clone(), None).expect("new opens");
        let old_pages: Vec<PageInfo> =
            session.get(old_id).expect("old doc").info.pages.iter().map(to_page_info).collect();
        let new_pages: Vec<PageInfo> =
            session.get(new_id).expect("new doc").info.pages.iter().map(to_page_info).collect();
        let result = CompareResult {
            old_name: "old.pdf".to_string(),
            new_name: "new.pdf".to_string(),
            old_pages,
            new_pages,
            old_bytes,
            new_bytes,
            old_password: None,
            new_password: None,
            comparison: Comparison::default(),
            visual: Vec::new(),
            pairs: by_number(1, 1),
            replaced: 0,
            inserted: 0,
            deleted: 0,
            visual_count: 0,
            report: String::new(),
        };
        let side = render_preview_images(&result, 0, true, None, true, true).expect("side preview");
        assert!(side.old.as_ref().is_some_and(|b| b.starts_with(b"\x89PNG")));
        assert!(side.new.as_ref().is_some_and(|b| b.starts_with(b"\x89PNG")));
        let overlay = render_preview_images(&result, 0, false, None, true, true).expect("overlay preview");
        assert!(overlay.overlay.as_ref().is_some_and(|b| b.starts_with(b"\x89PNG")));
    }
}
