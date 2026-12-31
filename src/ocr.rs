//! Scan & OCR: text recognition with progress and cancel, scan clean-up
//! (deskew/clean), camera image enhancement, multi-file recognition, and the
//! Verify screen for correcting recognized text before applying it.
//!
//! Recognition and enhancement run off the UI thread through [`crate::jobs`].
//! Applying recognized searchable text is one undoable edit through
//! [`Doc::apply`]; enhancements use the engine's scan-clean and page
//! replacement edits.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;

use pdfcraft_engine::camera_clean::{Look, MAX_LEVEL};
use pdfcraft_engine::ocr::{
    self, ConfidenceBand, EngineChoice, MergeStrategy, OcrGuard, OcrPage, OcrSettings, OutputMode,
    PlacedWord, band_for, is_suspect, validate_ocr_words,
};
use pdfcraft_engine::scan_clean::{ScanCleanSettings, SkippedImage};
use pdfcraft_engine::{DocId, Edit, EditError};
use pdfcraft_render::{PageRenderer, RenderConfig, RenderRequest};
use ripplet::command::{Command, CommandResult, Param};
use ripplet::gpui::{Bounds, Hsla, PathBuilder, Pixels, Window, fill, point, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, PageInfo, Workspace, with_session};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// Which pages a dialog reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PageChoice {
    #[default]
    All,
    Current,
    Range,
}

/// The camera corner quad being placed, in page view-space points.
#[derive(Clone, Debug, PartialEq)]
struct CameraDraft {
    doc: DocId,
    page: usize,
    corners: [[f32; 2]; 4],
}

/// The document and recognition a Verify screen belongs to.
#[derive(Clone)]
struct VerifySource {
    doc: DocId,
    guard: OcrGuard,
    bytes: Arc<Vec<u8>>,
    password: Option<String>,
    infos: Arc<Vec<PageInfo>>,
    settings: OcrSettings,
}

/// A review kept for automation (`ocr.correct` with `retain`).
struct RetainedReview {
    handle: i64,
    doc: DocId,
    guard: OcrGuard,
    pages: Vec<OcrPage>,
    settings: OcrSettings,
}

#[derive(Clone, Copy)]
struct Ui {
    recognize_open: Signal<bool>,
    rec_pages: Signal<PageChoice>,
    rec_range: Signal<String>,
    rec_language: Signal<String>,
    rec_engine: Signal<String>,
    rec_output: Signal<String>,
    rec_dpi: Signal<String>,
    rec_force: Signal<bool>,
    rec_skip_pages: Signal<bool>,
    rec_auto_rotate: Signal<bool>,
    rec_deskew: Signal<bool>,
    rec_denoise: Signal<bool>,
    rec_binarize: Signal<bool>,
    rec_out: Signal<String>,
    /// The file chosen for it, where replacing it was agreed to.
    rec_chosen: Signal<String>,
    rec_error: Signal<String>,
    enhance_open: Signal<bool>,
    enh_pages: Signal<PageChoice>,
    enh_range: Signal<String>,
    enh_level: Signal<f32>,
    enh_edge: Signal<bool>,
    enh_despeckle: Signal<bool>,
    enh_error: Signal<String>,
    camera: Signal<Option<CameraDraft>>,
    camera_mode: Signal<Look>,
    camera_level: Signal<f32>,
    camera_status: Signal<String>,
    verify_open: Signal<bool>,
    verify_pages: Signal<Option<Arc<Vec<OcrPage>>>>,
    verify_removed: Signal<Arc<BTreeSet<(usize, usize)>>>,
    verify_verified: Signal<Arc<BTreeSet<(usize, usize)>>>,
    verify_corrected: Signal<Arc<BTreeSet<(usize, usize)>>>,
    verify_selected: Signal<Option<(usize, usize)>>,
    verify_current: Signal<usize>,
    verify_correction: Signal<String>,
    verify_error: Signal<String>,
    verify_status: Signal<String>,
    verify_counts: Signal<(usize, usize, usize)>,
    verify_token: Signal<u64>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
    static VERIFY_SOURCE: RefCell<Option<VerifySource>> = const { RefCell::new(None) };
    static RETAINED: RefCell<Vec<RetainedReview>> = const { RefCell::new(Vec::new()) };
    static NEXT_REVIEW: Cell<i64> = const { Cell::new(1) };
    static CAMERA_DRAG: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Creates the OCR signals and records the workspace. Call once in the app's root setup.
pub fn init(ws: Workspace) {
    let ui = Ui {
        recognize_open: signal(false),
        rec_pages: signal(PageChoice::All),
        rec_range: signal(String::new()),
        rec_language: signal("en".to_string()),
        rec_engine: signal("auto".to_string()),
        rec_output: signal("searchable".to_string()),
        rec_dpi: signal("300".to_string()),
        rec_force: signal(false),
        rec_skip_pages: signal(true),
        rec_auto_rotate: signal(false),
        rec_deskew: signal(false),
        rec_denoise: signal(false),
        rec_binarize: signal(false),
        rec_out: signal(String::new()),
        rec_chosen: signal(String::new()),
        rec_error: signal(String::new()),
        enhance_open: signal(false),
        enh_pages: signal(PageChoice::All),
        enh_range: signal(String::new()),
        enh_level: signal(50.0f32),
        enh_edge: signal(true),
        enh_despeckle: signal(false),
        enh_error: signal(String::new()),
        camera: signal(None),
        camera_mode: signal(Look::Colour),
        camera_level: signal(50.0f32),
        camera_status: signal(String::new()),
        verify_open: signal(false),
        verify_pages: signal(None),
        verify_removed: signal(Arc::new(BTreeSet::new())),
        verify_verified: signal(Arc::new(BTreeSet::new())),
        verify_corrected: signal(Arc::new(BTreeSet::new())),
        verify_selected: signal(None),
        verify_current: signal(0),
        verify_correction: signal(String::new()),
        verify_error: signal(String::new()),
        verify_status: signal(String::new()),
        verify_counts: signal((0usize, 0usize, 0usize)),
        verify_token: signal(0u64),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    // However it is closed, the words read aren't kept.
    effect(move || {
        if !ui.verify_open.get() {
            untrack(|| {
                VERIFY_SOURCE.with(|s| *s.borrow_mut() = None);
                ui.verify_error.set(String::new());
                ui.verify_pages.set(None);
                for words in [ui.verify_removed, ui.verify_verified, ui.verify_corrected] {
                    words.set(Arc::new(BTreeSet::new()));
                }
            });
        }
    });
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("ocr::init was not called"))
}

/// Read by the page view so camera changes repaint it.
pub fn paint_tick() {
    if let Some(ui) = try_ui() {
        let _ = ui.camera.get();
        let _ = ui.camera_status.get();
    }
}

/// Clears the camera tool's quad when another page tool is chosen.
pub fn leave_camera() {
    CAMERA_DRAG.with(|d| d.set(None));
    if let Some(ui) = try_ui() {
        untrack(|| ui.camera.set(None));
    }
}

/// Drops state belonging to a closed document.
pub fn forget(doc: DocId) {
    CAMERA_DRAG.with(|d| d.set(None));
    if let Some(ui) = try_ui() {
        if ui.camera.get_untracked().is_some_and(|c| c.doc == doc) {
            untrack(|| ui.camera.set(None));
        }
        if VERIFY_SOURCE.with(|s| s.borrow().as_ref().is_some_and(|v| v.doc == doc)) {
            untrack(|| ui.verify_open.set(false));
            VERIFY_SOURCE.with(|s| *s.borrow_mut() = None);
        }
    }
    RETAINED.with(|r| r.borrow_mut().retain(|r| r.doc != doc));
}

/// Closes dialogs when the active document changes or closes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(ui) = try_ui() else { return };
        let stale_verify = ui.verify_open.get_untracked()
            && VERIFY_SOURCE.with(|s| s.borrow().as_ref().is_some_and(|v| Some(v.doc) != active));
        if stale_verify {
            untrack(|| ui.verify_open.set(false));
            VERIFY_SOURCE.with(|s| *s.borrow_mut() = None);
        }
        if ui.camera.get_untracked().is_some_and(|c| Some(c.doc) != active) {
            untrack(|| {
                ui.camera.set(None);
                if view::tool() == Tool::Camera {
                    view::set_tool(Tool::Select);
                }
            });
        }
        if active.is_none() {
            untrack(|| {
                ui.recognize_open.set(false);
                ui.enhance_open.set(false);
                ui.verify_open.set(false);
            });
        }
    });
}

// ===========================================================================
// Shared OCR arguments and settings
// ===========================================================================

fn parse_engine(value: Option<&str>) -> Result<EngineChoice, String> {
    match value.map(|s| s.trim().to_ascii_lowercase()) {
        None => Ok(EngineChoice::Auto),
        Some(v) if matches!(v.as_str(), "auto" | "automatic" | "ensemble") => Ok(EngineChoice::Auto),
        Some(v) if matches!(v.as_str(), "ocrs" | "built-in" | "builtin") => Ok(EngineChoice::Ocrs),
        Some(v) if v == "tesseract" => Ok(EngineChoice::Tesseract),
        Some(other) => Err(format!("unsupported OCR engine `{other}` (use auto, ocrs or tesseract)")),
    }
}

fn parse_strategy(value: Option<&str>) -> Result<MergeStrategy, String> {
    match value.map(|s| s.trim().to_ascii_lowercase()) {
        None => Ok(MergeStrategy::PrimaryOnly),
        Some(v) if matches!(v.as_str(), "primary" | "primary-only" | "primary_only") => {
            Ok(MergeStrategy::PrimaryOnly)
        }
        Some(v) if matches!(v.as_str(), "confidence" | "confidence-weighted" | "confidence_weighted") => {
            Ok(MergeStrategy::ConfidenceWeighted)
        }
        Some(v) if matches!(v.as_str(), "rover" | "rover-vote" | "rover_vote" | "vote") => {
            Ok(MergeStrategy::RoverVote)
        }
        Some(other) => Err(format!("unsupported strategy `{other}` (use primary, confidence or rover)")),
    }
}

fn parse_output_mode(value: Option<&str>) -> Result<OutputMode, String> {
    match value.map(|s| s.trim().to_ascii_lowercase()) {
        None => Ok(OutputMode::Searchable),
        Some(v)
            if matches!(
                v.as_str(),
                "searchable" | "searchable-image" | "searchable_image" | "searchableimage"
            ) =>
        {
            Ok(OutputMode::Searchable)
        }
        Some(v) if matches!(v.as_str(), "editable" | "editable-text" | "editable_text" | "editabletext") => {
            Ok(OutputMode::EditableText)
        }
        Some(other) => Err(format!("unsupported output mode `{other}` (use searchable or editable)")),
    }
}

/// Parses the shared OCR settings and output mode from automation arguments.
fn settings_from_args(args: &Args) -> Result<(OcrSettings, OutputMode), String> {
    let engine = parse_engine(args.opt::<String>("engine")?.as_deref())?;
    let strategy = match args.opt::<String>("strategy")? {
        Some(s) => parse_strategy(Some(&s))?,
        None => engine.default_strategy(),
    };
    let output_mode = parse_output_mode(args.opt::<String>("output_mode")?.as_deref())?;
    let mut settings = OcrSettings { engine, strategy, output_mode, ..OcrSettings::default() };
    if let Some(dpi) = args.opt::<f64>("dpi")? {
        if !dpi.is_finite() || !(72.0..=600.0).contains(&dpi) {
            return Err("dpi must be between 72 and 600".to_string());
        }
        settings.dpi = dpi as f32;
    }
    if let Some(language) = args.opt::<String>("language")? {
        let language = language.trim();
        if language.is_empty() {
            return Err("language must not be empty".to_string());
        }
        settings.language = language.to_string();
    }
    for (key, slot) in [
        ("skip_text_pages", &mut settings.skip_text_pages),
        ("skip_text_files", &mut settings.skip_text_files),
        ("force_ocr", &mut settings.force_ocr),
        ("auto_rotate", &mut settings.auto_rotate),
        ("deskew", &mut settings.deskew),
        ("denoise", &mut settings.denoise),
        ("binarize", &mut settings.binarize),
        ("native_text_only", &mut settings.native_text_only),
    ] {
        if let Some(v) = args.opt::<bool>(key)? {
            *slot = v;
        }
    }
    if let Some(threshold) = args.opt::<f64>("low_confidence_threshold")? {
        settings.low_confidence_threshold = threshold.clamp(0.0, 100.0) as f32;
    }
    Ok((settings, output_mode))
}

fn default_settings() -> OcrSettings {
    OcrSettings {
        engine: EngineChoice::Auto,
        strategy: MergeStrategy::ConfidenceWeighted,
        ..OcrSettings::default()
    }
}

/// Parses an optional `page`/`pages` selection; absent means every page.
fn pages_from_args(doc: Doc, args: &Args, default_current: bool) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    if let Some(value) = args.opt::<Value>("pages")? {
        return doc::parse_page_selection(&pages, doc.current.get_untracked(), &value);
    }
    if let Some(value) = args.opt::<Value>("page")? {
        let page = doc::resolve_page(&pages, doc.current.get_untracked(), &value)?;
        return Ok(vec![page]);
    }
    if default_current {
        return Ok(vec![doc.current.get_untracked().min(pages.len() - 1)]);
    }
    Ok(Vec::new())
}

fn resolve_ui_pages(doc: Doc, choice: PageChoice, range: &str) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    match choice {
        PageChoice::All => Ok((0..pages.len()).collect()),
        PageChoice::Current => Ok(vec![doc.current.get_untracked().min(pages.len() - 1)]),
        PageChoice::Range => doc::parse_page_range_text(&pages, range),
    }
}

fn band_name(conf: Option<f32>) -> &'static str {
    match conf.map(band_for) {
        Some(ConfidenceBand::High) => "high",
        Some(ConfidenceBand::Medium) => "medium",
        Some(ConfidenceBand::Low) => "low",
        None => "unknown",
    }
}

fn band_rgb(conf: Option<f32>) -> [u8; 3] {
    match conf.map(band_for) {
        Some(ConfidenceBand::High) => [52, 168, 83],
        Some(ConfidenceBand::Medium) => [230, 160, 30],
        Some(ConfidenceBand::Low) => [210, 55, 55],
        None => [130, 130, 140],
    }
}

fn band_hsla(conf: Option<f32>) -> Hsla {
    let [r, g, b] = band_rgb(conf);
    ripplet::gpui::rgb((r as u32) << 16 | (g as u32) << 8 | b as u32).into()
}

/// The words found, as per-page automation JSON.
fn ocr_pages_json(found: &[OcrPage], include_text: bool) -> Vec<Value> {
    found
        .iter()
        .map(|p| match &p.skipped {
            Some(why) => json!({ "page": p.page + 1, "skipped": why }),
            None => {
                let mut value = json!({
                    "page": p.page + 1,
                    "words": p.words.len(),
                    "already_on_page": p.already_on_page,
                });
                if !p.notes.is_empty() {
                    value["notes"] = json!(p.notes);
                }
                if let Some(conf) = p.mean_confidence() {
                    value["mean_confidence"] = json!((conf * 10.0).round() / 10.0);
                }
                if include_text {
                    value["text"] = json!(p.text());
                }
                value
            }
        })
        .collect()
}

/// A word's box in display points from the page's top-left: [x, y, w, h].
fn word_box(w: &PlacedWord, info: &PageInfo) -> [f64; 4] {
    let to_view = |pt: [f64; 2]| info.user_to_view_f64(pt[0], pt[1]);
    let corners = [
        to_view(w.origin),
        to_view([w.origin[0] + w.across[0], w.origin[1] + w.across[1]]),
        to_view([w.origin[0] + w.up[0], w.origin[1] + w.up[1]]),
        to_view([w.origin[0] + w.across[0] + w.up[0], w.origin[1] + w.across[1] + w.up[1]]),
    ];
    let min_x = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let min_y = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let max_y = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    [min_x, min_y, max_x - min_x, max_y - min_y]
}

/// Review JSON: every word with its box, confidence, band and suspect flag.
fn review_json(doc: Doc, found: &[OcrPage]) -> Value {
    let infos = doc.pages.get_untracked();
    let mut suspects = 0usize;
    let list: Vec<Value> = found
        .iter()
        .map(|p| {
            let info = infos.get(p.page);
            let words: Vec<Value> = p
                .words
                .iter()
                .map(|w| {
                    let suspect = is_suspect(w.confidence);
                    if suspect {
                        suspects += 1;
                    }
                    json!({
                        "text": w.text,
                        "box": info.map(|i| word_box(w, i)),
                        "confidence": w.confidence.map(|c| (c * 10.0).round() / 10.0),
                        "band": band_name(w.confidence),
                        "suspect": suspect,
                        "source": w.source,
                    })
                })
                .collect();
            let mut page = json!({
                "page": p.page + 1,
                "already_on_page": p.already_on_page,
                "words": words,
            });
            if let Some(conf) = p.mean_confidence() {
                page["mean_confidence"] = json!((conf * 10.0).round() / 10.0);
            }
            if let Some(why) = &p.skipped {
                page["skipped"] = json!(why);
            }
            if !p.notes.is_empty() {
                page["notes"] = json!(p.notes);
            }
            page
        })
        .collect();
    json!({
        "words": found.iter().map(|p| p.words.len()).sum::<usize>(),
        "suspects": suspects,
        "pages": list,
    })
}

// ===========================================================================
// Recognition job
// ===========================================================================

struct OcrWorkerResult {
    found: Vec<OcrPage>,
    written: Option<PathBuf>,
}

struct RecognitionInput {
    name: String,
    bytes: Arc<Vec<u8>>,
    password: Option<String>,
    pages: Vec<usize>,
    settings: OcrSettings,
    region_view: Option<[f32; 4]>,
    corrections: Option<Vec<Correction>>,
    output_mode: OutputMode,
    out: Option<PathBuf>,
    /// Where the files of Quire's own engine are.
    models: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct Correction {
    page: usize,
    word: usize,
    text: String,
}

/// Validates and applies corrections (1-based page and word positions) to found words.
fn apply_corrections(found: &mut [OcrPage], corrections: &[Correction]) -> Result<(), String> {
    if corrections.len() > 65_536 {
        return Err("at most 65536 OCR corrections are allowed".to_string());
    }
    let mut total_bytes = 0usize;
    let mut seen = BTreeSet::new();
    for c in corrections {
        total_bytes = total_bytes
            .checked_add(c.text.len())
            .filter(|n| *n <= 4 * 1024 * 1024)
            .ok_or_else(|| "OCR corrections exceed 4 MiB".to_string())?;
        if c.page == 0 || c.word == 0 {
            return Err("correction page and word are 1-based positions".to_string());
        }
        if !seen.insert((c.page, c.word)) {
            return Err("duplicate OCR word correction".to_string());
        }
        let pi = found
            .iter()
            .position(|p| p.page == c.page - 1)
            .ok_or_else(|| "correction page is not in this OCR review".to_string())?;
        let Some(w) = found[pi].words.get_mut(c.word - 1) else {
            return Err("correction word is not in this OCR review".to_string());
        };
        w.text = c.text.clone();
    }
    for page in found.iter_mut() {
        page.words.retain(|w| !w.text.trim().is_empty());
    }
    validate_ocr_words(found.iter().flat_map(|p| &p.words))?;
    Ok(())
}

fn parse_corrections(args: &Args) -> Result<Option<Vec<Correction>>, String> {
    let Some(value) = args.opt::<Value>("corrections")? else { return Ok(None) };
    let items = value.as_array().ok_or_else(|| "corrections must be an array".to_string())?;
    if items.len() > 65_536 {
        return Err("at most 65536 OCR corrections are allowed".to_string());
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err("each correction must be an object {page, word, text}".to_string());
        };
        if obj.keys().any(|k| !matches!(k.as_str(), "page" | "word" | "text")) {
            return Err("corrections accept only page, word and text".to_string());
        }
        let page = item
            .get("page")
            .and_then(Value::as_i64)
            .ok_or_else(|| "correction page must be a number".to_string())?;
        let word = item
            .get("word")
            .and_then(Value::as_i64)
            .ok_or_else(|| "correction word must be a number".to_string())?;
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| "correction text must be a string".to_string())?;
        if page < 1 || word < 1 {
            return Err("correction page and word are 1-based positions".to_string());
        }
        out.push(Correction { page: page as usize, word: word as usize, text: text.to_string() });
    }
    Ok(Some(out))
}

fn run_recognition(ctx: &jobs::JobCtx, input: RecognitionInput) -> Result<OcrWorkerResult, String> {
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    let mut session = crate::doc::worker_session();
    let id = session
        .open(input.name.clone(), None, input.bytes.clone(), input.password.as_deref())
        .map_err(|e| format!("Couldn't read {}: {e}", input.name))?;
    let mut job = session
        .ocr_job(id, &input.pages, input.settings.clone())
        .ok_or_else(|| "The document could not be read".to_string())?;
    if let Some(region) = input.region_view {
        if job.pages.len() != 1 {
            return Err("region reads one page: name it in page or pages".to_string());
        }
        let page = job.pages[0];
        let scale = f64::from(job.render_scale(page));
        let px: Vec<f32> = region.iter().map(|v| (f64::from(*v) * scale) as f32).collect();
        job.settings.region = Some([px[0], px[1], px[2], px[3]]);
    }
    crate::ocr_files::load(input.models.as_deref())?;
    let recognizers = ocr::recognizers(&job.settings)?;
    let total = job.pages.len();
    let found = job.run(&recognizers, |done, _| {
        if ctx.cancelled() {
            return false;
        }
        if total > 0 {
            ctx.progress((done as f32 / total as f32) * 0.9);
        }
        true
    });
    if ctx.cancelled() {
        return Err(CANCELLED.to_string());
    }
    let mut found = found;
    if let Some(corrections) = &input.corrections {
        apply_corrections(&mut found, corrections)?;
    }
    if input.output_mode == OutputMode::EditableText {
        if found.iter().all(|p| p.words.is_empty()) {
            return Err("the recognition found no words, so there is no editable text to write".to_string());
        }
        let bytes = session.editable_ocr_bytes(id, &found)?;
        ctx.progress(0.97);
        let mut written = None;
        if let Some(out) = input.out {
            ctx.commit()?;
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
            }
            doc::write_atomically(&out, bytes.as_slice())?;
            written = Some(out);
        }
        ctx.progress(1.0);
        return Ok(OcrWorkerResult { found, written });
    }
    ctx.progress(1.0);
    Ok(OcrWorkerResult { found, written: None })
}

// ===========================================================================
// Recognise text command and dialog
// ===========================================================================

fn validate_output_path(doc: Doc, out: &Path, editable: bool) -> Result<(), String> {
    if !editable {
        return Ok(());
    }
    if let Some(source) = doc.path.get_untracked()
        && let (Ok(a), Ok(b)) = (std::fs::canonicalize(out), std::fs::canonicalize(&source))
        && a == b
    {
        return Err("out is the source document; the editable output is a new file, so choose another path"
            .to_string());
    }
    if command::from_automation() && out.exists() {
        return Err(format!(
            "out already exists ({}); the editable output is a new file, so choose a path that does not exist yet",
            out.display()
        ));
    }
    Ok(())
}

fn start_recognize_job(
    ws: Workspace,
    doc: Doc,
    pages: Vec<usize>,
    settings: OcrSettings,
    region_view: Option<[f32; 4]>,
) -> CommandResult {
    let again = pages.clone();
    let go = move |settings| start_recognize_job(ws, doc, again, settings, region_view);
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    if region_view.is_some() && pages.len() != 1 {
        return Err("region reads one page: name it in page or pages".to_string());
    }
    // Asked last: nobody should fetch files for what is refused anyway.
    let Some(settings) = crate::ocr_files::ready(settings, Some(doc), go)? else { return asking() };
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let guard =
        with_session(|s| s.ocr_guard(doc.id)).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let copy = doc.security.get_untracked().permissions.copying;
    let slot: Arc<Mutex<Option<OcrWorkerResult>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let models = crate::ocr_files::folder().ok();
    jobs::run(
        "Recognizing text…",
        move |ctx| {
            let input = RecognitionInput {
                models,
                name,
                bytes,
                password,
                pages,
                settings,
                region_view,
                corrections: None,
                output_mode: OutputMode::Searchable,
                out: None,
            };
            let result = run_recognition(ctx, input)?;
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(worker) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(json!({ "words": 0, "pages": [] }));
            };
            if let Some(why) = with_session(|s| s.stale_reason(&guard)) {
                return Err(why);
            }
            let words = worker.found.iter().map(|p| p.words.len()).sum::<usize>();
            let edits: Vec<Edit> = worker
                .found
                .iter()
                .filter(|p| !p.words.is_empty())
                .map(|p| Edit::AddOcrText { page: p.page, words: p.words.clone() })
                .collect();
            let applied = !edits.is_empty();
            if applied {
                doc.apply(Edit::Batch { label: "Recognize text".into(), edits })?;
            }
            let value = json!({
                "words": words,
                "pages": ocr_pages_json(&worker.found, copy),
                "already_on_page": worker.found.iter().map(|p| p.already_on_page).sum::<usize>(),
                "output_mode": "searchable",
                "applied": applied,
            });
            if !command::from_automation() {
                if words > 0 {
                    toast::success(format!("Recognized {words} words"));
                } else {
                    toast::info("No words were recognized");
                }
            }
            Ok(value)
        },
    )
}

/// Goes on once the user has answered.
fn asking() -> CommandResult {
    Ok(json!({ "asking": true }))
}

fn recognize_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let has_args = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("output_mode")?.is_some()
        || args.opt::<String>("engine")?.is_some()
        || args.opt::<String>("language")?.is_some()
        || args.opt::<Value>("region")?.is_some()
        || args.opt::<String>("out")?.is_some();
    if !has_args && !command::from_automation() {
        open_recognize_dialog();
        return Ok(json!({ "prompted": true }));
    }
    let (settings, output_mode) = settings_from_args(args)?;
    let pages = pages_from_args(doc, args, false)?;
    let region = match args.opt::<Value>("region")? {
        Some(value) => Some(parse_region(&value)?),
        None => None,
    };
    let out = args.opt::<String>("out")?.map(PathBuf::from);
    if output_mode == OutputMode::EditableText {
        return start_editable_recognition(ws, doc, pages, settings, region, out);
    }
    if out.is_some() {
        return Err("out is only used with output_mode editable; remove it, or choose editable".to_string());
    }
    start_recognize_job(ws, doc, pages, settings, region)
}

fn start_editable_recognition(
    ws: Workspace,
    doc: Doc,
    pages: Vec<usize>,
    settings: OcrSettings,
    region_view: Option<[f32; 4]>,
    out: Option<PathBuf>,
) -> CommandResult {
    let (again, to) = (pages.clone(), out.clone());
    let go = move |settings| start_editable_recognition(ws, doc, again, settings, region_view, to);
    if !doc.security.get_untracked().permissions.copying {
        return Err("This document doesn't allow copying text and images".to_string());
    }
    let out = out.ok_or_else(|| "output_mode editable needs out: the new PDF file to write".to_string())?;
    validate_output_path(doc, &out, true)?;
    if region_view.is_some() && pages.len() != 1 {
        return Err("region reads one page: name it in page or pages".to_string());
    }
    // Asked last: nobody should fetch files for what is refused anyway.
    let Some(settings) = crate::ocr_files::ready(settings, Some(doc), go)? else { return asking() };
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let name = doc.name.get_untracked();
    let copy = doc.security.get_untracked().permissions.copying;
    let out_display = out.display().to_string();
    let slot: Arc<Mutex<Option<OcrWorkerResult>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let models = crate::ocr_files::folder().ok();
    jobs::run(
        "Recognizing text…",
        move |ctx| {
            let input = RecognitionInput {
                models,
                name,
                bytes,
                password,
                pages,
                settings,
                region_view,
                corrections: None,
                output_mode: OutputMode::EditableText,
                out: Some(out),
            };
            let result = run_recognition(ctx, input)?;
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(worker) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(json!({}));
            };
            let value = json!({
                "out": worker.written.as_ref().map(|p| p.display().to_string()).unwrap_or(out_display),
                "words": worker.found.iter().map(|p| p.words.len()).sum::<usize>(),
                "pages": ocr_pages_json(&worker.found, copy),
                "output_mode": "editable",
            });
            if !command::from_automation() {
                toast::success("Wrote editable text PDF");
            }
            Ok(value)
        },
    )
}

fn parse_region(value: &Value) -> Result<[f32; 4], String> {
    let items = value.as_array().ok_or_else(|| "region must be [x0, y0, x1, y1] in points".to_string())?;
    if items.len() != 4 {
        return Err("region must be [x0, y0, x1, y1] in points".to_string());
    }
    let mut out = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        let v = item
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| "region must be [x0, y0, x1, y1] in points".to_string())?;
        out[i] = v as f32;
    }
    Ok(out)
}

fn open_recognize_dialog() {
    let ui = ui();
    untrack(|| {
        ui.rec_error.set(String::new());
        ui.recognize_open.set(true);
    });
}

fn confirm_recognize(ws: Workspace, ui: Ui) {
    let Some(doc) = ws.doc() else {
        ui.rec_error.set("No document is open".to_string());
        return;
    };
    let pages = match resolve_ui_pages(doc, ui.rec_pages.get_untracked(), &ui.rec_range.get_untracked()) {
        Ok(p) => p,
        Err(e) => {
            ui.rec_error.set(e);
            return;
        }
    };
    let engine = match parse_engine(Some(&ui.rec_engine.get_untracked())) {
        Ok(e) => e,
        Err(e) => {
            ui.rec_error.set(e);
            return;
        }
    };
    let output_mode = match parse_output_mode(Some(&ui.rec_output.get_untracked())) {
        Ok(m) => m,
        Err(e) => {
            ui.rec_error.set(e);
            return;
        }
    };
    let dpi = match ui.rec_dpi.get_untracked().trim().parse::<f64>() {
        Ok(d) if (72.0..=600.0).contains(&d) => d as f32,
        _ => {
            ui.rec_error.set("DPI must be a number between 72 and 600".to_string());
            return;
        }
    };
    let language = ui.rec_language.get_untracked().trim().to_string();
    if language.is_empty() {
        ui.rec_error.set("Choose a language".to_string());
        return;
    }
    let settings = OcrSettings {
        dpi,
        language,
        engine,
        strategy: engine.default_strategy(),
        output_mode,
        skip_text_pages: ui.rec_skip_pages.get_untracked(),
        force_ocr: ui.rec_force.get_untracked(),
        auto_rotate: ui.rec_auto_rotate.get_untracked(),
        deskew: ui.rec_deskew.get_untracked(),
        denoise: ui.rec_denoise.get_untracked(),
        binarize: ui.rec_binarize.get_untracked(),
        ..OcrSettings::default()
    };
    let out_text = ui.rec_out.get_untracked().trim().to_string();
    if output_mode == OutputMode::Searchable {
        ui.recognize_open.set(false);
        if let Err(e) = start_recognize_job(ws, doc, pages, settings, None) {
            toast::error(e);
        }
        return;
    }
    if !out_text.is_empty() {
        let agreed = ui.rec_chosen.get_untracked() == out_text;
        let out = PathBuf::from(out_text);
        // Typed, so nobody was asked about replacing it.
        if out.exists() && !agreed {
            ui.rec_error.set(format!("{} already exists; choose another name", out.display()));
            return;
        }
        ui.recognize_open.set(false);
        ui.rec_chosen.set(String::new());
        if let Err(e) = start_editable_recognition(ws, doc, pages, settings, None, Some(out)) {
            toast::error(e);
        }
        return;
    }
    if !doc.security.get_untracked().permissions.copying {
        ui.rec_error.set("This document doesn't allow copying text and images".to_string());
        return;
    }
    let dir = doc
        .path
        .get_untracked()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = Path::new(&doc.name.get_untracked())
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("document")
        .to_string();
    let name = format!("{stem}_ocr.pdf");
    ui.recognize_open.set(false);
    spawn_local(async move {
        if let Some(path) = crate::doc::ask_save(doc, dir, &name).await
            && let Err(e) = start_editable_recognition(ws, doc, pages, settings, None, Some(path))
        {
            toast::error(e);
        }
    })
    .detach();
}

// ===========================================================================
// Enhance scanned file
// ===========================================================================

fn enhance_summary(report: &pdfcraft_engine::scan_clean::ScanCleanReport) -> String {
    let mut out = if report.pages.is_empty() {
        "No scanned pages were cleaned up.".to_string()
    } else {
        format!(
            "Cleaned up the scan on {} {}.",
            report.pages.len(),
            if report.pages.len() == 1 { "page" } else { "pages" }
        )
    };
    if !report.not_scanned.is_empty() {
        out.push_str(&format!(
            " {} {} not a scan.",
            report.not_scanned.len(),
            if report.not_scanned.len() == 1 { "page is" } else { "pages are" }
        ));
    }
    if let Some(first) = report.skipped.first() {
        let page = first.pages.first().map_or_else(String::new, |p| (p + 1).to_string());
        out.push_str(&format!(
            " {} {} left as it was (page {page}: {}).",
            report.skipped.len(),
            if report.skipped.len() == 1 { "image was" } else { "images were" },
            first.reason
        ));
    }
    out
}

fn report_json(report: &pdfcraft_engine::scan_clean::ScanCleanReport) -> Value {
    let numbered = |p: &[usize]| p.iter().map(|p| p + 1).collect::<Vec<_>>();
    let skipped: Vec<Value> = report
        .skipped
        .iter()
        .map(|SkippedImage { pages, name, reason }| {
            json!({ "pages": numbered(pages), "name": name, "reason": reason })
        })
        .collect();
    json!({
        "pages_cleaned": numbered(&report.pages),
        "images": report.images,
        "not_scanned": numbered(&report.not_scanned),
        "skipped": skipped,
    })
}

fn start_enhance_job(
    ws: Workspace,
    doc: Doc,
    pages: Vec<usize>,
    settings: ScanCleanSettings,
) -> CommandResult {
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    if !settings.changes_something() {
        return Err(
            "Choose at least one cleanup filter (background removal, edge shadows or despeckle)".to_string()
        );
    }
    let job = with_session(|s| s.scan_clean_job(doc.id, &pages, settings)).map_err(|e| e.to_string())?;
    let total = job.total().max(1);
    let slot: Arc<Mutex<Option<pdfcraft_engine::scan_clean::ScanCleaned>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Enhancing scanned pages…",
        move |ctx| {
            let cleaned = job
                .run(|done, _| {
                    ctx.progress(done as f32 / total as f32);
                    !ctx.cancelled()
                })
                .map_err(|e| match e {
                    EditError::Cancelled => CANCELLED.to_string(),
                    other => other.to_string(),
                })?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.99);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(cleaned);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(cleaned) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(json!({}));
            };
            let report = with_session(|s| s.apply_scan_clean(doc.id, cleaned)).map_err(|e| e.to_string())?;
            doc.sync();
            let mut value = report_json(&report);
            value["undo"] = json!(doc.undo.get_untracked());
            if !command::from_automation() {
                toast::success(enhance_summary(&report));
            }
            Ok(value)
        },
    )
}

fn enhance_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let has_args = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<i64>("level")?.is_some()
        || args.opt::<bool>("edge_shadows")?.is_some()
        || args.opt::<bool>("despeckle")?.is_some();
    if !has_args && !command::from_automation() {
        let ui = ui();
        untrack(|| {
            ui.enh_error.set(String::new());
            ui.enhance_open.set(true);
        });
        return Ok(json!({ "prompted": true }));
    }
    let level = match args.opt::<i64>("level")? {
        None => ScanCleanSettings::default().level,
        Some(l @ 0..=100) => l as u8,
        Some(other) => return Err(format!("level must be between 0 and 100, not {other}")),
    };
    let level = level.min(MAX_LEVEL);
    let mut settings = ScanCleanSettings::at(level);
    if let Some(on) = args.opt::<bool>("edge_shadows")? {
        settings.edge_shadows = on;
    }
    if let Some(on) = args.opt::<bool>("despeckle")? {
        settings.despeckle = on;
    }
    let pages = pages_from_args(doc, args, false)?;
    start_enhance_job(ws, doc, pages, settings)
}

fn confirm_enhance(ws: Workspace, ui: Ui) {
    let Some(doc) = ws.doc() else {
        ui.enh_error.set("No document is open".to_string());
        return;
    };
    let pages = match resolve_ui_pages(doc, ui.enh_pages.get_untracked(), &ui.enh_range.get_untracked()) {
        Ok(p) => p,
        Err(e) => {
            ui.enh_error.set(e);
            return;
        }
    };
    let level = ui.enh_level.get_untracked().round().clamp(0.0, MAX_LEVEL as f32) as u8;
    let settings = ScanCleanSettings {
        level,
        edge_shadows: ui.enh_edge.get_untracked(),
        despeckle: ui.enh_despeckle.get_untracked(),
    };
    if !settings.changes_something() {
        ui.enh_error.set("Choose at least one cleanup filter".to_string());
        return;
    }
    ui.enhance_open.set(false);
    if let Err(e) = start_enhance_job(ws, doc, pages, settings) {
        toast::error(e);
    }
}

// ===========================================================================
// Batch recognition
// ===========================================================================

fn start_batch_job(
    ws: Workspace,
    paths: Vec<PathBuf>,
    folder: PathBuf,
    settings: OcrSettings,
) -> CommandResult {
    if paths.is_empty() {
        return Err("Choose at least one PDF file".to_string());
    }
    if folder.as_os_str().is_empty() {
        return Err("Choose an output folder".to_string());
    }
    let (again, to) = (paths.clone(), folder.clone());
    let go = move |settings| start_batch_job(ws, again, to, settings);
    let names: Vec<String> = paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| format!("{} has no file name", p.display()))
        })
        .collect::<Result<_, _>>()?;
    let mut seen = HashSet::new();
    let mut duplicates = Vec::new();
    for name in &names {
        if !seen.insert(name.to_lowercase()) {
            duplicates.push(name.clone());
        }
    }
    duplicates.sort();
    duplicates.dedup();
    if !duplicates.is_empty() {
        return Err(format!(
            "several paths share a file name, so their outputs in the folder would overwrite each other: {}",
            duplicates.join(", ")
        ));
    }
    let mut collisions = Vec::new();
    for name in &names {
        if folder.join(name).exists() {
            collisions.push(name.clone());
        }
    }
    if !collisions.is_empty() {
        collisions.sort();
        return Err(format!(
            "the output folder already holds {} (delete or move them, or choose another folder): {}",
            if collisions.len() == 1 { "a file of that name" } else { "files of those names" },
            collisions.join(", ")
        ));
    }
    let Some(settings) = crate::ocr_files::ready(settings, None, go)? else { return asking() };
    let total_files = paths.len();
    let models = crate::ocr_files::folder().ok();
    jobs::run(
        "Recognizing text in multiple files…",
        move |ctx| {
            std::fs::create_dir_all(&folder)
                .map_err(|e| format!("Couldn't create {}: {e}", folder.display()))?;
            crate::ocr_files::load(models.as_deref())?;
            let recognizers = ocr::recognizers(&settings)?;
            let mut files = Vec::new();
            let (mut ok, mut skipped_files, mut words) = (0usize, 0usize, 0usize);
            for (index, path) in paths.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let name = names[index].clone();
                let base = index as f32 / total_files as f32;
                let span = 1.0 / total_files as f32;
                let result: Result<Value, String> = (|| {
                    let bytes =
                        std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
                    let bytes = Arc::new(bytes);
                    match ocr::FileJob::open(&name, bytes, None, settings.clone(), false)? {
                        ocr::Opened::Skipped(r) => {
                            let skipped_pages: Vec<usize> =
                                r.pages.iter().filter(|p| p.skipped.is_some()).map(|p| p.page + 1).collect();
                            Ok(json!({
                                "path": path.display().to_string(),
                                "skipped": r.file_skipped,
                                "skipped_pages": skipped_pages,
                            }))
                        }
                        ocr::Opened::Read(mut file) => {
                            let job = file
                                .job
                                .take()
                                .ok_or_else(|| "the document could not be read".to_string())?;
                            let pages_total = job.pages.len().max(1);
                            let pages = job.run(&recognizers, |done, _| {
                                if ctx.cancelled() {
                                    return false;
                                }
                                ctx.progress(base + span * (done as f32 / pages_total as f32));
                                true
                            });
                            if ctx.cancelled() {
                                return Err(CANCELLED.to_string());
                            }
                            let result = file.finish(pages)?;
                            let skipped_pages: Vec<usize> = result
                                .pages
                                .iter()
                                .filter(|p| p.skipped.is_some())
                                .map(|p| p.page + 1)
                                .collect();
                            let target = folder.join(&name);
                            if let Some(parent) = target.parent()
                                && !parent.as_os_str().is_empty()
                            {
                                std::fs::create_dir_all(parent)
                                    .map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
                            }
                            doc::write_atomically(&target, result.bytes.as_slice())?;
                            let word_count = result.words();
                            let threshold = settings.low_confidence_threshold;
                            let mut entry = json!({
                                "path": path.display().to_string(),
                                "output": target.display().to_string(),
                                "words": word_count,
                                "skipped_pages": skipped_pages,
                            });
                            if let Some((count, pages)) = ocr::low_confidence_pages(&result.pages, threshold)
                            {
                                entry["low_confidence"] = json!({
                                    "count": count,
                                    "pages": pages,
                                    "threshold": threshold,
                                });
                            }
                            Ok(entry)
                        }
                    }
                })();
                match result {
                    Ok(mut entry) => {
                        if entry.get("skipped").is_some() {
                            skipped_files += 1;
                        } else {
                            ok += 1;
                            words += entry.get("words").and_then(Value::as_u64).unwrap_or(0) as usize;
                        }
                        entry["source"] = json!(path.display().to_string());
                        files.push(entry);
                    }
                    Err(e) => files.push(json!({ "path": path.display().to_string(), "error": e })),
                }
                ctx.progress(base + span);
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let value = json!({
                "files": files,
                "recognized": ok,
                "words": words,
                "skipped_files": skipped_files,
                "folder": folder.display().to_string(),
            });
            let failed: Vec<&str> = files.iter().filter_map(|f| f["error"].as_str()).collect();
            if let Some(first) = failed.first().filter(|_| failed.len() == total_files) {
                let more =
                    if total_files > 1 { format!(" (none of {total_files} files)") } else { String::new() };
                return Err(format!("No text was recognized{more}: {first}"));
            }
            let mut message =
                format!("Recognized text in {ok} {} ({words} words)", if ok == 1 { "file" } else { "files" });
            if !failed.is_empty() {
                message += &format!("; {} couldn't be read", failed.len());
            }
            Ok(Outcome::toast(message, value))
        },
        move |result| jobs::finish(ws, result),
    )
}

fn batch_command(ws: Workspace, args: &Args) -> CommandResult {
    let has_paths = args.opt::<Value>("paths")?.is_some();
    let has_folder = args.opt::<String>("folder")?.is_some();
    if (!has_paths || !has_folder) && !command::from_automation() {
        spawn_local(async move {
            let Some(paths) =
                ripplet::dialogs::open(ripplet::dialogs::OpenDialog::files().multiple().prompt("Recognize"))
                    .await
            else {
                return;
            };
            let Some(dirs) =
                ripplet::dialogs::open(ripplet::dialogs::OpenDialog::directories().prompt("Choose Folder"))
                    .await
            else {
                return;
            };
            let Some(folder) = dirs.first().cloned() else { return };
            let args = Args::new()
                .with("paths", paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>())
                .with("folder", folder.display().to_string());
            command::trigger("ocr.recognize_batch", args);
        })
        .detach();
        return Ok(json!({ "prompted": true }));
    }
    let paths: Vec<String> = args
        .opt::<Vec<String>>("paths")?
        .ok_or_else(|| "missing argument `paths`: PDF files to recognize".to_string())?;
    let folder = args
        .opt::<String>("folder")?
        .ok_or_else(|| "missing argument `folder`: where to write searchable copies".to_string())?;
    let (mut settings, _) = settings_from_args(args)?;
    settings.output_mode = OutputMode::Searchable;
    start_batch_job(ws, paths.into_iter().map(PathBuf::from).collect(), PathBuf::from(folder), settings)
}

// ===========================================================================
// Camera image enhancement
// ===========================================================================

const CAMERA_INSET: f32 = 0.05;
const CAMERA_MAX_SCALE: f32 = 600.0 / 72.0;
const CAMERA_DEFAULT_SCALE: f32 = 300.0 / 72.0;
const CAMERA_MAX_PIXELS: f64 = 40_000_000.0;

fn inset_corners(info: &PageInfo) -> [[f32; 2]; 4] {
    let dx = info.width * CAMERA_INSET;
    let dy = info.height * CAMERA_INSET;
    [[dx, dy], [info.width - dx, dy], [info.width - dx, info.height - dy], [dx, info.height - dy]]
}

fn camera_draft(doc: Doc, page: usize, info: &PageInfo) -> CameraDraft {
    CameraDraft { doc: doc.id, page, corners: inset_corners(info) }
}

fn camera_args(draft: &CameraDraft, mode: Look, level: u8) -> Args {
    let corners: Vec<f64> = draft.corners.iter().flat_map(|c| [f64::from(c[0]), f64::from(c[1])]).collect();
    Args::new()
        .with("page", draft.page as i64 + 1)
        .with("corners", corners)
        .with("mode", mode.name())
        .with("level", i64::from(level))
}

/// Triggers Enhance camera image for the active camera quad (Enter key).
pub fn enhance_current_camera() {
    let Some(ui) = try_ui() else { return };
    let Some(draft) = ui.camera.get_untracked() else { return };
    let mode = ui.camera_mode.get_untracked();
    let level = ui.camera_level.get_untracked().round().clamp(0.0, 100.0) as u8;
    let args = camera_args(&draft, mode, level);
    command::trigger("ocr.enhance_camera", args);
}

fn camera_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    if args.opt::<bool>("detect")?.unwrap_or(false) {
        return detect_camera_command(ws, args);
    }
    let has_args = args.opt::<Value>("corners")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("mode")?.is_some()
        || args.opt::<i64>("level")?.is_some();
    if !has_args && !command::from_automation() {
        let ui = ui();
        let pages = doc.pages.get_untracked();
        let page = doc.current.get_untracked().min(pages.len().saturating_sub(1));
        let Some(info) = pages.get(page) else {
            return Err("The document has no pages".to_string());
        };
        let draft = camera_draft(doc, page, info);
        // Another tool may still hold something that can't be kept.
        if view::set_tool(Tool::Camera) != Tool::Camera {
            return Ok(view::json(Some(doc)));
        }
        untrack(|| {
            ui.camera.set(Some(draft));
            ui.camera_status
                .set("Drag the corners onto the document's edges, then choose Enhance page.".to_string());
            ui.camera_mode.set(Look::Colour);
            ui.camera_level.set(50.0);
        });
        CAMERA_DRAG.with(|d| d.set(None));
        let mut value = view::json(Some(doc));
        if let Some(obj) = value.as_object_mut() {
            obj.insert("camera".into(), json!({ "page": page + 1, "edges_inset": true }));
        }
        return Ok(value);
    }
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let corners_view: Option<[[f64; 2]; 4]> = match args.opt::<Value>("corners")? {
        Some(value) => {
            let items = value
                .as_array()
                .ok_or_else(|| "corners must be [x1, y1, x2, y2, x3, y3, x4, y4]".to_string())?;
            if items.len() != 8 {
                return Err("corners must be [x1, y1, x2, y2, x3, y3, x4, y4]".to_string());
            }
            let mut nums = [0f64; 8];
            for (i, item) in items.iter().enumerate() {
                nums[i] = item
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| "corners must be finite numbers".to_string())?;
            }
            Some([[nums[0], nums[1]], [nums[2], nums[3]], [nums[4], nums[5]], [nums[6], nums[7]]])
        }
        None => None,
    };
    let mode = match args.opt::<String>("mode")? {
        None => Look::Colour,
        Some(name) => match name.trim().to_ascii_lowercase().as_str() {
            "original" => Look::Original,
            "colour" | "color" => Look::Colour,
            "greyscale" | "grayscale" | "gray" | "grey" => Look::Greyscale,
            "bw" | "blackwhite" | "black-and-white" => Look::BlackWhite,
            other => {
                return Err(format!("unknown camera mode `{other}` (use original, colour, greyscale or bw)"));
            }
        },
    };
    let level = match args.opt::<i64>("level")? {
        None => 0,
        Some(l @ 0..=100) => l as u8,
        Some(l) => return Err(format!("level must be between 0 and 100, not {l}")),
    };
    start_camera_job(ws, doc, page, corners_view, mode, level)
}

fn start_camera_job(
    ws: Workspace,
    doc: Doc,
    page: usize,
    corners_view: Option<[[f64; 2]; 4]>,
    mode: Look,
    level: u8,
) -> CommandResult {
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let name = doc.name.get_untracked();
    let guard =
        with_session(|s| s.ocr_guard(doc.id)).ok_or_else(|| "The document is no longer open".to_string())?;
    let detected = corners_view.is_none();
    type CameraSlot = Arc<Mutex<Option<(Vec<u8>, Vec<f32>)>>>;
    let slot: CameraSlot = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Enhancing camera image…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.05);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name.clone(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read {name}: {e}"))?;
            let (info, native, corners_user, render_bytes, config) = {
                let doc_ref = session.get(id).ok_or_else(|| "The document closed".to_string())?;
                let info = doc_ref
                    .info
                    .pages
                    .get(page)
                    .cloned()
                    .ok_or_else(|| format!("there is no page {}", page + 1))?;
                let native = doc_ref
                    .page_images(page)
                    .iter()
                    .filter(|i| i.width > 1 && i.height > 1)
                    .map(|i| {
                        let m = i.matrix;
                        let (w, h) = (m[0].hypot(m[1]), m[2].hypot(m[3]));
                        (i.width as f64 / w.max(1e-6)).max(i.height as f64 / h.max(1e-6)) as f32
                    })
                    .filter(|s| s.is_finite())
                    .reduce(f32::max);
                let corners_user = match corners_view {
                    Some(view) => view.map(|[vx, vy]| {
                        let [ux, uy] = info.view_to_user(vx as f32, vy as f32);
                        [ux as f64, uy as f64]
                    }),
                    None => session.detect_camera_corners(id, page).ok_or_else(|| {
                        "the document's edges could not be found on this page: pass corners [x1, y1, x2, y2, x3, y3, x4, y4]"
                            .to_string()
                    })?,
                };
                let config = session.render_config(id).unwrap_or_default();
                (info, native, corners_user, doc_ref.bytes.clone(), config)
            };
            ctx.progress(0.15);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let area = (info.width.max(1.0) as f64) * (info.height.max(1.0) as f64);
            let cap = (CAMERA_MAX_PIXELS / area).sqrt() as f32;
            let scale =
                native.unwrap_or(CAMERA_DEFAULT_SCALE).clamp(1.0, CAMERA_MAX_SCALE).min(cap).max(0.01);
            let mut renderer = PageRenderer::new(render_bytes, config);
            let shot = renderer.render(RenderRequest { page, scale, ..Default::default() });
            if let Some(error) = shot.error {
                return Err(format!("page {} could not be rendered: {error}", page + 1));
            }
            ctx.progress(0.35);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let k = shot.width as f64 / (info.width as f64).max(1e-3);
            let quad = corners_user.map(|[x, y]| {
                let [vx, vy] = info.user_to_view(x as f32, y as f32);
                [vx as f64 * k, vy as f64 * k]
            });
            let out = pdfcraft_engine::camera::warp(&shot.rgba, shot.width, shot.height, quad)
                .map_err(|e| e.to_string())?;
            ctx.progress(0.55);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let pixels = pdfcraft_engine::camera_clean::apply(&out.rgb, out.width, out.height, mode, level)
                .ok_or_else(|| "the straightened page could not be cleaned up".to_string())?;
            let (w, h) = (out.width, out.height);
            let rgba: Vec<u8> = match pixels {
                pdfcraft_engine::camera_clean::Pixels::Rgb(rgb) => {
                    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
                    for p in rgb.as_chunks::<3>().0 {
                        out.extend_from_slice(&[p[0], p[1], p[2], 255]);
                    }
                    out
                }
                pdfcraft_engine::camera_clean::Pixels::Grey(grey) => {
                    let mut out = Vec::with_capacity(grey.len() * 4);
                    for &v in &grey {
                        out.extend_from_slice(&[v, v, v, 255]);
                    }
                    out
                }
            };
            ctx.progress(0.7);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let dpi = (k * 72.0).clamp(1.0, 1200.0);
            let (img_name, encoded) = if mode == Look::BlackWhite {
                ("camera.png".to_string(), pdfcraft_engine::export::encode_png(w, h, &rgba)?)
            } else {
                ("camera.jpg".to_string(), pdfcraft_engine::export::encode_jpeg(w, h, &rgba, 90, dpi)?)
            };
            ctx.progress(0.85);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let replacement = crate::doc::worker_session();
            let pdf = replacement
                .create_from_images_with_resolution(
                    &[(img_name, encoded)],
                    pdfcraft_engine::ImageResolution::Dpi(dpi),
                )
                .map_err(|e| e.to_string())?;
            let used_view: Vec<f32> = corners_user
                .iter()
                .flat_map(|&[x, y]| info.user_to_view(x as f32, y as f32))
                .map(|v| (v * 100.0).round() / 100.0)
                .collect();
            ctx.progress(1.0);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some((pdf.to_vec(), used_view));
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some((pdf, corners)) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(json!({}));
            };
            if let Some(why) = with_session(|s| s.stale_reason(&guard)) {
                return Err(why);
            }
            doc.apply(Edit::Batch {
                label: "Enhance camera image".into(),
                edits: vec![Edit::ReplacePages {
                    pages: vec![page],
                    name: "camera.pdf".to_string(),
                    bytes: Arc::new(pdf),
                    src_pages: vec![0],
                }],
            })?;
            if !command::from_automation() && view::tool() == Tool::Camera {
                leave_camera();
                view::set_tool(Tool::Select);
            }
            let value = json!({
                "page": page + 1,
                "corners": corners,
                "detected": detected,
                "mode": mode.name(),
                "level": level,
                "replaced": true,
                "undo": doc.undo.get_untracked(),
            });
            if !command::from_automation() {
                toast::success(format!("Enhanced the camera image on page {}", page + 1));
            }
            Ok(value)
        },
    )
}

/// Starts a camera corner drag if the pointer is on a corner (or puts the quad
/// on the clicked page). Returns whether a corner is being dragged.
pub fn camera_pointer_down(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
) -> bool {
    let Some(ui) = try_ui() else { return false };
    let Some(page) = viewer::page_at_point_fast(layout, content_x, content_y) else {
        return false;
    };
    let Some(info) = pages.get(page) else { return false };
    let Some(view_pt) = crate::annot::content_to_view_point(layout, page, info, content_x, content_y) else {
        return false;
    };
    let mut draft = ui.camera.get_untracked();
    if draft.as_ref().is_none_or(|d| d.doc != doc.id || d.page != page) {
        let next = camera_draft(doc, page, info);
        untrack(|| {
            ui.camera.set(Some(next));
            ui.camera_status
                .set("Drag the corners onto the document's edges, then choose Enhance page.".to_string());
        });
        CAMERA_DRAG.with(|d| d.set(None));
        return false;
    }
    let Some(draft) = draft.as_mut() else { return false };
    let threshold = 16.0 / layout.zoom.max(0.001);
    let nearest = draft
        .corners
        .iter()
        .enumerate()
        .map(|(i, c)| {
            (
                i,
                measure_dp(
                    [f64::from(c[0]), f64::from(c[1])],
                    [f64::from(view_pt[0]), f64::from(view_pt[1])],
                ),
            )
        })
        .filter(|(_, d)| *d <= f64::from(threshold))
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((index, _)) = nearest {
        CAMERA_DRAG.with(|d| d.set(Some(index)));
        true
    } else {
        CAMERA_DRAG.with(|d| d.set(None));
        false
    }
}

fn measure_dp(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Moves the dragged camera corner to a content point.
pub fn camera_drag_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    let Some(index) = CAMERA_DRAG.with(|d| d.get()) else { return };
    let Some(ui) = try_ui() else { return };
    let Some(mut draft) = ui.camera.get_untracked() else { return };
    if draft.doc != doc.id {
        return;
    }
    let Some(info) = pages.get(draft.page) else { return };
    let Some(view_pt) = crate::annot::content_to_view_point(layout, draft.page, info, content_x, content_y)
    else {
        return;
    };
    draft.corners[index] = [view_pt[0].clamp(0.0, info.width), view_pt[1].clamp(0.0, info.height)];
    untrack(|| ui.camera.set(Some(draft)));
}

/// Ends a camera corner drag.
pub fn camera_drag_end() {
    CAMERA_DRAG.with(|d| d.set(None));
}

/// Paints the camera corner quad and handles on a page.
#[allow(clippy::too_many_arguments)]
pub fn paint_camera_overlay(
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
    let Some(draft) = ui.camera.get_untracked() else { return };
    if draft.doc != doc.id || draft.page != page {
        return;
    }
    let ox = f32::from(page_bounds.origin.x);
    let oy = f32::from(page_bounds.origin.y);
    let screen: Vec<(f32, f32)> = draft
        .corners
        .iter()
        .map(|c| {
            let (rx, ry) = viewer::rotate_point(c[0], c[1], info.width, info.height, rotation);
            (ox + rx * zoom, oy + ry * zoom)
        })
        .collect();
    let mut path = PathBuilder::stroke(px(2.0));
    path.move_to(point(px(screen[0].0), px(screen[0].1)));
    for &(x, y) in screen.iter().skip(1) {
        path.line_to(point(px(x), px(y)));
    }
    path.line_to(point(px(screen[0].0), px(screen[0].1)));
    if let Ok(path) = path.build() {
        window.paint_path(path, accent);
    }
    let half = 5.0f32;
    let white = Hsla { h: 0.0, s: 0.0, l: 0.98, a: 1.0 };
    for &(x, y) in &screen {
        let b = Bounds::new(point(px(x - half), px(y - half)), size(px(half * 2.), px(half * 2.)));
        window.paint_quad(fill(b, white).border_widths(px(2.0)).border_color(accent));
    }
}

/// The camera tool's toolbar.
pub fn camera_toolbar(doc: Doc) -> Component {
    component_props(doc, |doc_signal| {
        move |_, _| {
            let t = use_theme();
            let ui = ui();
            let draft = ui.camera.get();
            let mode = ui.camera_mode.get();
            let level = ui.camera_level.get();
            let status = ui.camera_status.get();
            let looks = [
                (Look::Original, "Original"),
                (Look::Colour, "Colour"),
                (Look::Greyscale, "Greyscale"),
                (Look::BlackWhite, "Black & white"),
            ];
            let page = draft.as_ref().map(|d| d.page + 1).unwrap_or(0);
            let _ = doc_signal;
            div()
                .id("camera-toolbar")
                .debug_selector(|| "camera-toolbar".into())
                .flex_none()
                .flex()
                .flex_col()
                .gap_1()
                .px_2()
                .py_1()
                .min_h(px(crate::view::TOOL_ROW_HEIGHT))
                .flex_none()
                .bg(t.surface)
                .mx(px(12.))
                .mb_1()
                .rounded(px(16.))
                .border_1()
                .border_color(t.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_1()
                                .text_color(t.accent)
                                .text_size(t.scaled(12.))
                                .child(icon(Icon::Crop))
                                .child("Camera image"),
                        )
                        .child(segmented("camera-mode", ui.camera_mode, looks))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(t.scaled(11.))
                                .text_color(t.muted)
                                .child("Clean-up")
                                .child(
                                    div().w(px(120.)).child(
                                        slider("camera-level", ui.camera_level, 0.0..=100.0)
                                            .step(1.)
                                            .aria_label("Clean-up"),
                                    ),
                                )
                                .child(div().w(px(28.)).child(format!("{:.0}", level.round()))),
                        )
                        .child(div().flex_1())
                        .child(
                            button("camera-detect", "Detect edges", Variant::Ghost)
                                .text_size(t.scaled(12.))
                                .on_click(move |_, _, _| {
                                    if let Some(draft) = ui.camera.get_untracked() {
                                        command::trigger(
                                            "ocr.enhance_camera",
                                            Args::new()
                                                .with("page", draft.page as i64 + 1)
                                                .with("detect", true),
                                        );
                                    }
                                }),
                        )
                        .child(
                            button("camera-enhance", "Enhance page", Variant::Primary)
                                .text_size(t.scaled(12.))
                                .on_click(move |_, _, _| {
                                    if let Some(draft) = ui.camera.get_untracked() {
                                        let args =
                                            camera_args(&draft, mode, level.round().clamp(0.0, 100.0) as u8);
                                        command::trigger("ocr.enhance_camera", args);
                                    }
                                }),
                        )
                        .child(
                            button("camera-cancel", "Done", Variant::Ghost)
                                .text_size(t.scaled(12.))
                                .on_click(|_, _, _| command::trigger("view.select-tool", Args::new())),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child(if status.is_empty() {
                            "Drag the corners onto the document's edges, then choose Enhance page."
                                .to_string()
                        } else {
                            status
                        })
                        .when(page > 0, |d| d.child(format!("Page {page}"))),
                )
        }
    })
    .key(("camera-toolbar", doc.id.0 as usize))
}

fn detect_camera_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let name = doc.name.get_untracked();
    let slot: Arc<Mutex<Option<Option<Vec<f32>>>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Finding the document edges…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name.clone(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read {name}: {e}"))?;
            let corners = session.detect_camera_corners(id, page);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let used = corners.map(|quad| {
                quad.iter()
                    .flat_map(|&[x, y]| info.user_to_view(x as f32, y as f32))
                    .map(|v| (v * 100.0).round() / 100.0)
                    .collect::<Vec<f32>>()
            });
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(used);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let found = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().flatten();
            let Some(flat) = found else {
                return Err(
                    "The document's edges could not be found on this page: drag the corners manually"
                        .to_string(),
                );
            };
            if flat.len() == 8 {
                let corners =
                    [[flat[0], flat[1]], [flat[2], flat[3]], [flat[4], flat[5]], [flat[6], flat[7]]];
                if let Some(ui) = try_ui() {
                    let same = ui.camera.get_untracked().is_some_and(|d| d.doc == doc.id && d.page == page);
                    if same {
                        untrack(|| {
                            ui.camera.set(Some(CameraDraft { doc: doc.id, page, corners }));
                            ui.camera_status.set(
                                "Edges found — adjust the corners if needed, then Enhance page.".to_string(),
                            );
                        });
                    }
                }
                return Ok(json!({ "page": page + 1, "corners": flat, "detected": true }));
            }
            Err("The document's edges could not be found on this page: drag the corners manually".to_string())
        },
    )
}

// ===========================================================================
// OCR Verify screen and ocr.correct
// ===========================================================================

fn close_verify(ui: Ui) {
    untrack(|| {
        ui.verify_open.set(false);
        ui.verify_error.set(String::new());
    });
    VERIFY_SOURCE.with(|s| *s.borrow_mut() = None);
}

fn verify_source() -> Option<VerifySource> {
    VERIFY_SOURCE.with(|s| s.borrow().clone())
}

fn verify_count_delta(ui: Ui, live: isize, uncertain: isize, verified: isize) {
    let (mut l, mut u, mut v) = ui.verify_counts.get_untracked();
    l = l.saturating_add_signed(live);
    u = u.saturating_add_signed(uncertain);
    v = v.saturating_add_signed(verified);
    let text = format!("{l} words · {u} low confidence · {v} verified");
    untrack(|| {
        if ui.verify_counts.get_untracked() != (l, u, v) {
            ui.verify_counts.set((l, u, v));
        }
        if ui.verify_status.get_untracked() != text {
            ui.verify_status.set(text);
        }
    });
}

fn verify_set_counts(ui: Ui, pages: &[OcrPage]) {
    let (mut live, mut uncertain, verified) = (0usize, 0usize, 0usize);
    for page in pages {
        for w in &page.words {
            if w.text.trim().is_empty() {
                continue;
            }
            live += 1;
            if is_suspect(w.confidence) {
                uncertain += 1;
            }
        }
    }
    let text = format!("{live} words · {uncertain} low confidence · {verified} verified");
    untrack(|| {
        ui.verify_counts.set((live, uncertain, verified));
        ui.verify_status.set(text);
    });
}

fn bump_verify(ui: Ui) {
    untrack(|| ui.verify_token.update(|n| *n = n.wrapping_add(1)));
}

fn load_verify(doc: Doc, guard: OcrGuard, found: Vec<OcrPage>, settings: OcrSettings) -> Result<(), String> {
    let ui = ui();
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let infos = doc.pages.get_untracked();
    let current = if found.iter().any(|p| p.page == doc.current.get_untracked()) {
        doc.current.get_untracked()
    } else {
        found.first().map(|p| p.page).unwrap_or_else(|| doc.current.get_untracked())
    };
    VERIFY_SOURCE.with(|slot| {
        *slot.borrow_mut() = Some(VerifySource { doc: doc.id, guard, bytes, password, infos, settings });
    });
    let pages = Arc::new(found);
    untrack(|| {
        ui.verify_pages.set(Some(pages));
        ui.verify_removed.set(Arc::new(BTreeSet::new()));
        ui.verify_verified.set(Arc::new(BTreeSet::new()));
        ui.verify_corrected.set(Arc::new(BTreeSet::new()));
        ui.verify_selected.set(None);
        ui.verify_current.set(current);
        ui.verify_correction.set(String::new());
        ui.verify_error.set(String::new());
        ui.verify_open.set(true);
    });
    if let Some(pages) = ui.verify_pages.get_untracked() {
        verify_set_counts(ui, &pages);
    }
    bump_verify(ui);
    Ok(())
}

fn verify_word(ui: Ui, key: (usize, usize)) -> Option<PlacedWord> {
    let pages = ui.verify_pages.get_untracked()?;
    pages.iter().find(|p| p.page == key.0).and_then(|p| p.words.get(key.1)).cloned()
}

fn verify_select(ui: Ui, key: (usize, usize)) {
    let text = verify_word(ui, key).map(|w| w.text).unwrap_or_default();
    untrack(|| {
        ui.verify_selected.set(Some(key));
        ui.verify_current.set(key.0);
        ui.verify_correction.set(text);
    });
    bump_verify(ui);
}

fn verify_edit_word(ui: Ui) {
    let Some(key) = ui.verify_selected.get_untracked() else { return };
    let text = ui.verify_correction.get_untracked();
    if text.trim().is_empty() {
        verify_remove(ui, key, true);
        return;
    }
    let Some(word) = verify_word(ui, key) else { return };
    if word.text == text {
        return;
    }
    let was_removed = ui.verify_removed.get_untracked().contains(&key);
    let is_verified = ui.verify_verified.get_untracked().contains(&key);
    let suspect = is_suspect(word.confidence);
    ui.verify_pages.update(|slot| {
        let Some(pages) = slot else { return };
        let pages = Arc::make_mut(pages);
        if let Some(page) = pages.iter_mut().find(|p| p.page == key.0)
            && let Some(word) = page.words.get_mut(key.1)
        {
            word.text = text.clone();
        }
    });
    ui.verify_corrected.update(|set| {
        Arc::make_mut(set).insert(key);
    });
    if was_removed {
        ui.verify_removed.update(|set| {
            Arc::make_mut(set).remove(&key);
        });
        let delta = if is_verified {
            (1, 0, 1)
        } else if suspect {
            (1, 1, 0)
        } else {
            (1, 0, 0)
        };
        verify_count_delta(ui, delta.0, delta.1, delta.2);
    }
    bump_verify(ui);
}

fn verify_remove(ui: Ui, key: (usize, usize), removed: bool) {
    let already = ui.verify_removed.get_untracked().contains(&key);
    if already == removed {
        return;
    }
    let Some(word) = verify_word(ui, key) else { return };
    let nonempty = !word.text.trim().is_empty();
    let suspect = is_suspect(word.confidence);
    let is_verified = ui.verify_verified.get_untracked().contains(&key);
    ui.verify_removed.update(|set| {
        let set = Arc::make_mut(set);
        if removed {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    });
    if nonempty {
        let (dl, du, dv) = if removed {
            (-1, if suspect && !is_verified { -1 } else { 0 }, if is_verified { -1 } else { 0 })
        } else {
            (1, if suspect && !is_verified { 1 } else { 0 }, if is_verified { 1 } else { 0 })
        };
        verify_count_delta(ui, dl, du, dv);
    }
    bump_verify(ui);
}

fn verify_set_verified(ui: Ui, key: (usize, usize), on: bool) {
    let already = ui.verify_verified.get_untracked().contains(&key);
    if already == on {
        return;
    }
    let Some(word) = verify_word(ui, key) else { return };
    let nonempty = !word.text.trim().is_empty();
    let removed = ui.verify_removed.get_untracked().contains(&key);
    let suspect = is_suspect(word.confidence);
    ui.verify_verified.update(|set| {
        let set = Arc::make_mut(set);
        if on {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    });
    if nonempty && !removed {
        let (du, dv) = if on { (if suspect { -1 } else { 0 }, 1) } else { (if suspect { 1 } else { 0 }, -1) };
        verify_count_delta(ui, 0, du, dv);
    }
    bump_verify(ui);
}

fn verify_uncertain(ui: Ui, forward: bool) {
    let Some(pages) = ui.verify_pages.get_untracked() else { return };
    let removed = ui.verify_removed.get_untracked();
    let verified = ui.verify_verified.get_untracked();
    let mut list: Vec<(usize, usize)> = Vec::new();
    for p in pages.iter() {
        for (i, w) in p.words.iter().enumerate() {
            let key = (p.page, i);
            if is_suspect(w.confidence) && !removed.contains(&key) && !verified.contains(&key) {
                list.push(key);
            }
        }
    }
    if list.is_empty() {
        toast::info("No low-confidence words left to review");
        return;
    }
    let current = ui.verify_selected.get_untracked();
    let target = match current {
        None if forward => list.first().copied(),
        None => list.last().copied(),
        Some(key) => {
            if forward {
                list.iter().copied().find(|k| *k > key).or_else(|| list.first().copied())
            } else {
                list.iter().rev().copied().find(|k| *k < key).or_else(|| list.last().copied())
            }
        }
    };
    if let Some(key) = target {
        verify_select(ui, key);
    }
}

fn verify_page_step(ui: Ui, forward: bool) {
    let Some(pages) = ui.verify_pages.get_untracked() else { return };
    let current = ui.verify_current.get_untracked();
    let mut indices: Vec<usize> = pages.iter().map(|p| p.page).collect();
    indices.sort_unstable();
    if indices.is_empty() {
        return;
    }
    let at = indices.iter().position(|p| *p == current);
    let next = match (at, forward) {
        (Some(i), true) => indices[(i + 1).min(indices.len() - 1)],
        (Some(i), false) => indices[i.saturating_sub(1)],
        (None, true) => indices[0],
        (None, false) => *indices.last().unwrap_or(&0),
    };
    untrack(|| {
        ui.verify_current.set(next);
        ui.verify_selected.set(None);
        ui.verify_correction.set(String::new());
    });
    bump_verify(ui);
}

fn verify_live_pages(ui: Ui) -> Result<Vec<OcrPage>, String> {
    let Some(pages) = ui.verify_pages.get_untracked() else {
        return Err("There is no recognition to apply".to_string());
    };
    let removed = ui.verify_removed.get_untracked();
    let mut out = Vec::with_capacity(pages.len());
    for page in pages.iter() {
        let words: Vec<PlacedWord> = page
            .words
            .iter()
            .enumerate()
            .filter(|(i, w)| !removed.contains(&(page.page, *i)) && !w.text.trim().is_empty())
            .map(|(_, w)| w.clone())
            .collect();
        let mut copy = page.clone();
        copy.words = words;
        out.push(copy);
    }
    validate_ocr_words(out.iter().flat_map(|p| &p.words))?;
    if out.iter().all(|p| p.words.is_empty()) {
        return Err("The OCR review has no words to apply".to_string());
    }
    Ok(out)
}

fn apply_live_verify(ws: Workspace, ui: Ui) -> CommandResult {
    let Some(doc) = ws.doc() else {
        return Err("No document is open".to_string());
    };
    let Some(source) = verify_source() else {
        return Err("There is no recognition to apply".to_string());
    };
    if source.doc != doc.id {
        return Err("The recognition belongs to another document".to_string());
    }
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    if let Some(why) = with_session(|s| s.stale_reason(&source.guard)) {
        ui.verify_error.set(why.clone());
        return Err(why);
    }
    let pages = match verify_live_pages(ui) {
        Ok(p) => p,
        Err(e) => {
            ui.verify_error.set(e.clone());
            return Err(e);
        }
    };
    let words = pages.iter().map(|p| p.words.len()).sum::<usize>();
    let edits: Vec<Edit> = pages
        .iter()
        .filter(|p| !p.words.is_empty())
        .map(|p| Edit::AddOcrText { page: p.page, words: p.words.clone() })
        .collect();
    if edits.is_empty() {
        return Err("The OCR review has no words to apply".to_string());
    }
    doc.apply(Edit::Batch { label: "Correct recognized text".into(), edits })?;
    close_verify(ui);
    toast::success(format!("Applied {words} recognized words"));
    Ok(json!({ "applied": words, "pages": pages.len(), "output_mode": "searchable" }))
}

fn start_editable_pages(ws: Workspace, doc: Doc, pages: Vec<OcrPage>, out: PathBuf) -> CommandResult {
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    if !doc.security.get_untracked().permissions.copying {
        return Err("This document doesn't allow copying text and images".to_string());
    }
    validate_output_path(doc, &out, true)?;
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let name = doc.name.get_untracked();
    let slot: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let out_display = out.display().to_string();
    let word_count = pages.iter().map(|p| p.words.len()).sum::<usize>();
    jobs::run(
        "Writing editable text PDF…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name.clone(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read {name}: {e}"))?;
            let pdf = session.editable_ocr_bytes(id, &pages)?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.commit()?;
            ctx.progress(0.8);
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
            }
            doc::write_atomically(&out, pdf.as_slice())?;
            ctx.progress(1.0);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(pdf.to_vec());
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let _ = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take();
            if !command::from_automation() {
                toast::success(format!("Wrote {out_display}"));
            }
            Ok(json!({
                "out": out_display,
                "words": word_count,
                "output_mode": "editable",
            }))
        },
    )
}

fn verify_apply_editable(ws: Workspace, ui: Ui) {
    let Some(doc) = ws.doc() else { return };
    let pages = match verify_live_pages(ui) {
        Ok(p) => p,
        Err(e) => {
            ui.verify_error.set(e);
            return;
        }
    };
    let dir = doc
        .path
        .get_untracked()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = Path::new(&doc.name.get_untracked())
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("document")
        .to_string();
    let name = format!("{stem}_ocr.pdf");
    close_verify(ui);
    spawn_local(async move {
        if let Some(path) = crate::doc::ask_save(doc, dir, &name).await
            && let Err(e) = start_editable_pages(ws, doc, pages, path)
        {
            toast::error(e);
        }
    })
    .detach();
}

fn load_retained(doc: DocId, guard: OcrGuard, pages: Vec<OcrPage>, settings: OcrSettings) -> i64 {
    let handle = NEXT_REVIEW.with(|n| {
        let v = n.get();
        n.set(v + 1);
        v
    });
    RETAINED.with(|store| {
        let mut store = store.borrow_mut();
        store.retain(|r| r.doc != doc);
        store.push(RetainedReview { handle, doc, guard, pages, settings });
        if store.len() > 32 {
            let excess = store.len() - 32;
            store.drain(0..excess);
        }
    });
    handle
}

fn find_retained(doc: DocId, handle: i64) -> Option<(usize, OcrGuard, Vec<OcrPage>, OcrSettings)> {
    RETAINED.with(|store| {
        let store = store.borrow();
        store
            .iter()
            .enumerate()
            .find(|(_, r)| r.doc == doc && r.handle == handle)
            .map(|(i, r)| (i, r.guard.clone(), r.pages.clone(), r.settings.clone()))
    })
}

fn remove_retained(index: usize) {
    RETAINED.with(|store| {
        let mut store = store.borrow_mut();
        if index < store.len() {
            store.remove(index);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn start_correct_job(
    ws: Workspace,
    doc: Doc,
    pages: Vec<usize>,
    settings: OcrSettings,
    corrections: Option<Vec<Correction>>,
    retain: bool,
    action: Option<String>,
    output_mode: OutputMode,
    out: Option<PathBuf>,
    open_verify: bool,
) -> CommandResult {
    let again = (pages.clone(), corrections.clone(), action.clone(), out.clone());
    let go = move |settings| {
        let (pages, corrections, action, out) = again;
        start_correct_job(
            ws,
            doc,
            pages,
            settings,
            corrections,
            retain,
            action,
            output_mode,
            out,
            open_verify,
        )
    };
    let apply = corrections.is_some() || action.as_deref() == Some("apply");
    let searchable = output_mode == OutputMode::Searchable;
    if searchable
        && apply
        && let Some(reason) = doc.read_only.get_untracked()
    {
        return Err(reason);
    }
    let mut extracted = None;
    if !searchable {
        if !doc.security.get_untracked().permissions.copying {
            return Err("This document doesn't allow copying text and images".to_string());
        }
        let out =
            out.ok_or_else(|| "output_mode editable needs out: the new PDF file to write".to_string())?;
        validate_output_path(doc, &out, true)?;
        extracted = Some(out);
    }
    let Some(settings) = crate::ocr_files::ready(settings, Some(doc), go)? else { return asking() };
    if !searchable {
        return finish_correct_editable(ws, doc, pages, settings, corrections, open_verify, extracted);
    }
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let guard =
        with_session(|s| s.ocr_guard(doc.id)).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let copy = doc.security.get_untracked().permissions.copying;
    let slot: Arc<Mutex<Option<OcrWorkerResult>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let settings_for_review = settings.clone();
    let models = crate::ocr_files::folder().ok();
    jobs::run(
        "Recognizing text…",
        move |ctx| {
            let input = RecognitionInput {
                models,
                name,
                bytes,
                password,
                pages,
                settings,
                region_view: None,
                corrections,
                output_mode: OutputMode::Searchable,
                out: None,
            };
            let result = run_recognition(ctx, input)?;
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(worker) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(json!({}));
            };
            if open_verify {
                let word_count: usize = worker.found.iter().map(|p| p.words.len()).sum();
                load_verify(doc, guard, worker.found, settings_for_review)?;
                return Ok(json!({
                    "review_open": true,
                    "words": word_count,
                }));
            }
            if apply {
                if let Some(why) = with_session(|s| s.stale_reason(&guard)) {
                    return Err(why);
                }
                let words = worker.found.iter().map(|p| p.words.len()).sum::<usize>();
                if worker.found.iter().all(|p| p.words.is_empty()) {
                    return Err("the OCR review has no words to apply".to_string());
                }
                let edits: Vec<Edit> = worker
                    .found
                    .iter()
                    .filter(|p| !p.words.is_empty())
                    .map(|p| Edit::AddOcrText { page: p.page, words: p.words.clone() })
                    .collect();
                doc.apply(Edit::Batch { label: "Correct recognized text".into(), edits })?;
                let value = json!({
                    "applied": words,
                    "words": words,
                    "pages": ocr_pages_json(&worker.found, copy),
                    "output_mode": "searchable",
                });
                if !command::from_automation() {
                    toast::success(format!("Applied {words} recognized words"));
                }
                Ok(value)
            } else {
                if let Some(why) = with_session(|s| s.stale_reason(&guard)) {
                    return Err(why);
                }
                let mut value = review_json(doc, &worker.found);
                if retain {
                    let handle =
                        load_retained(doc.id, guard.clone(), worker.found.clone(), settings_for_review);
                    value["review"] = json!(handle);
                }
                Ok(value)
            }
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_correct_editable(
    ws: Workspace,
    doc: Doc,
    pages: Vec<usize>,
    settings: OcrSettings,
    corrections: Option<Vec<Correction>>,
    open_verify: bool,
    out: Option<PathBuf>,
) -> CommandResult {
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let guard =
        with_session(|s| s.ocr_guard(doc.id)).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let copy = doc.security.get_untracked().permissions.copying;
    let settings_for_review = settings.clone();
    let out_display = out.as_ref().map(|p| p.display().to_string());
    let slot: Arc<Mutex<Option<OcrWorkerResult>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let models = crate::ocr_files::folder().ok();
    jobs::run(
        "Recognizing text…",
        move |ctx| {
            let input = RecognitionInput {
                models,
                name,
                bytes,
                password,
                pages,
                settings,
                region_view: None,
                corrections,
                output_mode: OutputMode::EditableText,
                out: out.clone(),
            };
            let result = run_recognition(ctx, input)?;
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            Ok(Outcome { value: json!({}), toast: None, open: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(worker) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(json!({}));
            };
            if open_verify {
                load_verify(doc, guard, worker.found, settings_for_review)?;
                return Ok(json!({ "review_open": true }));
            }
            let value = json!({
                "out": worker.written.as_ref().map(|p| p.display().to_string()).or(out_display),
                "words": worker.found.iter().map(|p| p.words.len()).sum::<usize>(),
                "pages": ocr_pages_json(&worker.found, copy),
                "output_mode": "editable",
            });
            if !command::from_automation() {
                toast::success("Wrote editable text PDF");
            }
            Ok(value)
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn correct_retained(
    ws: Workspace,
    doc: Doc,
    handle: i64,
    index: usize,
    guard: OcrGuard,
    mut pages: Vec<OcrPage>,
    settings: OcrSettings,
    args: &Args,
) -> CommandResult {
    let action = args.opt::<String>("action")?;
    if action.as_deref() == Some("discard") {
        if args.opt::<Value>("corrections")?.is_some() {
            return Err("discard cannot include corrections".to_string());
        }
        remove_retained(index);
        return Ok(json!({ "discarded": handle }));
    }
    let output_mode = parse_output_mode(args.opt::<String>("output_mode")?.as_deref())?;
    let corrections = parse_corrections(args)?.unwrap_or_default();
    if let Some(why) = with_session(|s| s.stale_reason(&guard)) {
        return Err(why);
    }
    apply_corrections(&mut pages, &corrections)?;
    if pages.iter().all(|p| p.words.is_empty()) {
        return Err("the OCR review has no words to apply".to_string());
    }
    let _ = settings;
    match output_mode {
        OutputMode::Searchable => {
            if let Some(reason) = doc.read_only.get_untracked() {
                return Err(reason);
            }
            let words = pages.iter().map(|p| p.words.len()).sum::<usize>();
            let edits: Vec<Edit> = pages
                .iter()
                .filter(|p| !p.words.is_empty())
                .map(|p| Edit::AddOcrText { page: p.page, words: p.words.clone() })
                .collect();
            doc.apply(Edit::Batch { label: "Correct recognized text".into(), edits })?;
            remove_retained(index);
            let value = json!({
                "applied": words,
                "words": words,
                "review": handle,
                "pages": ocr_pages_json(&pages, doc.security.get_untracked().permissions.copying),
                "output_mode": "searchable",
            });
            if !command::from_automation() {
                toast::success(format!("Applied {words} recognized words"));
            }
            Ok(value)
        }
        OutputMode::EditableText => {
            let out = args
                .opt::<String>("out")?
                .ok_or_else(|| "output_mode editable needs out: the new PDF file to write".to_string())?;
            let result = start_editable_pages(ws, doc, pages, PathBuf::from(out))?;
            remove_retained(index);
            Ok(result)
        }
    }
}

fn correct_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let action = args.opt::<String>("action")?;
    if let Some(handle) = args.opt::<i64>("review")? {
        let Some((index, guard, pages, settings)) = find_retained(doc.id, handle) else {
            return Err(
                "unknown OCR review for this document; call ocr.correct with retain: true first".to_string()
            );
        };
        return correct_retained(ws, doc, handle, index, guard, pages, settings, args);
    }
    if action.as_deref() == Some("discard") {
        return Err("discard needs a review handle".to_string());
    }
    let has_args = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<Value>("corrections")?.is_some()
        || args.opt::<String>("review")?.is_some()
        || args.opt::<String>("output_mode")?.is_some()
        || args.opt::<String>("engine")?.is_some();
    if !has_args && !command::from_automation() {
        let pages = pages_from_args(doc, args, true)?;
        let settings = default_settings();
        return start_correct_job(
            ws,
            doc,
            pages,
            settings,
            None,
            false,
            None,
            OutputMode::Searchable,
            None,
            true,
        );
    }
    let (mut settings, output_mode) = settings_from_args(args)?;
    settings.output_mode = output_mode;
    let pages = pages_from_args(doc, args, false)?;
    let corrections = parse_corrections(args)?;
    let retain = args.opt::<bool>("retain")?.unwrap_or(false);
    let out = args.opt::<String>("out")?.map(PathBuf::from);
    start_correct_job(ws, doc, pages, settings, corrections, retain, action, output_mode, out, false)
}

// ===========================================================================
// Commands and dialogs
// ===========================================================================

/// Registers the OCR commands.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("ocr.recognize", "Recognize Text…")
            .category("Scan & OCR")
            .description(
                "Recognize text on the current page, a page range or the whole document and add it as invisible searchable text, or write an editable text PDF",
            )
            .param(Param::json("pages", "Pages to read: a page number, range string, or JSON array (default all)").optional())
            .param(Param::json("page", "One page number or label to read").optional())
            .param(Param::string("language", "Language code (default en)").optional())
            .param(Param::string("engine", "Recognition engine: auto, ocrs or tesseract").optional())
            .param(Param::string("strategy", "Merge strategy: primary, confidence or rover").optional())
            .param(Param::string("output_mode", "searchable (default) or editable").optional())
            .param(Param::json("dpi", "Downsample to DPI, 72 to 600 (default 300)").optional())
            .param(Param::json("region", "Read only [x0, y0, x1, y1] in page points on one page").optional())
            .param(Param::boolean("force_ocr", "Read pages even if they already contain text").optional())
            .param(Param::boolean("skip_text_pages", "Leave pages that already contain text alone (default true)").optional())
            .param(Param::boolean("auto_rotate", "Auto-rotate pages before reading").optional())
            .param(Param::boolean("deskew", "Deskew skewed scans before reading").optional())
            .param(Param::boolean("denoise", "Apply a median denoise filter before reading").optional())
            .param(Param::boolean("binarize", "Binarize scans before reading").optional())
            .param(Param::string("out", "Write editable output to this new PDF path").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| recognize_command(ws, args)),
    );
    command::register(
        Command::new("ocr.enhance", "Enhance Scanned File…")
            .category("Scan & OCR")
            .description(
                "Clean up scanned pages in place: even out the background, remove edge shadows and despeckle, as one undoable edit",
            )
            .param(Param::json("pages", "Pages to clean up: a page number, range string, or JSON array (default all)").optional())
            .param(Param::json("page", "One page number or label to clean up").optional())
            .param(Param::json("level", "Background removal level, 0 to 100 (default 50)").optional())
            .param(Param::boolean("edge_shadows", "Remove shadows along scan edges (default on unless level is 0)").optional())
            .param(Param::boolean("despeckle", "Remove isolated dark specks (default from level 60)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| enhance_command(ws, args)),
    );
    command::register(
        Command::new("ocr.recognize_batch", "Recognize Text in Multiple Files…")
            .category("Scan & OCR")
            .description(
                "Read every page of each PDF and write searchable copies into a folder under the same names",
            )
            .param(Param::json("paths", "PDF files to recognize, as a JSON array of paths").optional())
            .param(Param::string("folder", "Output folder for the searchable copies").optional())
            .param(Param::string("language", "Language code (default en)").optional())
            .param(Param::string("engine", "Recognition engine: auto, ocrs or tesseract").optional())
            .param(Param::string("strategy", "Merge strategy: primary, confidence or rover").optional())
            .param(Param::json("dpi", "Downsample to DPI, 72 to 600 (default 300)").optional())
            .param(
                Param::boolean("skip_text_files", "Leave whole files that already contain text alone")
                    .optional(),
            )
            .param(
                Param::boolean(
                    "skip_text_pages",
                    "Leave pages that already contain text alone (default true)",
                )
                .optional(),
            )
            .param(Param::boolean("force_ocr", "Read regardless of skip options").optional())
            .param(Param::boolean("auto_rotate", "Auto-rotate pages before reading").optional())
            .param(Param::boolean("deskew", "Deskew skewed scans before reading").optional())
            .param(Param::boolean("denoise", "Apply a median denoise filter before reading").optional())
            .param(Param::boolean("binarize", "Binarize scans before reading").optional())
            .run_with(move |args| batch_command(ws, args)),
    );
    command::register(
        Command::new("ocr.enhance_camera", "Enhance Camera Image")
            .category("Scan & OCR")
            .description(
                "Straighten a photographed page: drag the four corners, or pass page and corners [x1, y1, …] in page points with mode original, colour, greyscale or bw and clean-up level",
            )
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("corners", "Corners [x1, y1, x2, y2, x3, y3, x4, y4] in page points").optional())
            .param(Param::string("mode", "Look: original, colour, greyscale or bw").optional())
            .param(Param::json("level", "Clean-up level 0 to 100 (default 0)").optional())
            .param(Param::boolean("detect", "Only detect the document edges and place the corners").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| camera_command(ws, args)),
    );
    command::register(
        Command::new("ocr.correct", "Correct Recognized Text…")
            .category("Scan & OCR")
            .description(
                "Run recognition and open the Verify screen to review words coloured by confidence before applying, or with corrections apply corrected words directly (retain returns a review handle)",
            )
            .param(Param::json("pages", "Pages to read (default all)").optional())
            .param(Param::json("page", "One page number or label to read").optional())
            .param(Param::string("language", "Language code (default en)").optional())
            .param(Param::string("engine", "Recognition engine: auto, ocrs or tesseract").optional())
            .param(Param::string("strategy", "Merge strategy: primary, confidence or rover").optional())
            .param(Param::json("dpi", "Downsample to DPI, 72 to 600 (default 300)").optional())
            .param(Param::boolean("force_ocr", "Read pages even if they already contain text").optional())
            .param(Param::boolean("skip_text_pages", "Leave pages that already contain text alone (default true)").optional())
            .param(Param::boolean("auto_rotate", "Auto-rotate pages before reading").optional())
            .param(Param::boolean("deskew", "Deskew skewed scans before reading").optional())
            .param(Param::boolean("denoise", "Apply a median denoise filter before reading").optional())
            .param(Param::boolean("binarize", "Binarize scans before reading").optional())
            .param(Param::json("corrections", "Corrections [{page, word, text}], 1-based; empty text removes a word").optional())
            .param(Param::boolean("retain", "Keep the recognition for later corrections; returns a review handle").optional())
            .param(Param::json("review", "A review handle from a retained recognition").optional())
            .param(Param::string("action", "apply, discard (with review), or recognize").optional())
            .param(Param::string("output_mode", "searchable (default) or editable").optional())
            .param(Param::string("out", "Write editable output to this new PDF path").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| correct_command(ws, args)),
    );
}

/// The app's OCR modals and the Verify screen.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    let ws = WORKSPACE.with(|slot| *slot.borrow());
    div()
        .child(crate::view::dialog(ui.recognize_open, "Recognize Text", move || {
            recognize_dialog_body(ui, ws)
        }))
        .child(crate::view::dialog(ui.enhance_open, "Enhance Scanned File", move || {
            enhance_dialog_body(ui, ws)
        }))
        .child(wide_modal(ui.verify_open, "Correct Recognized Text", 1160., move || verify_view(ui)))
        .into_any_element()
}

fn pages_field(
    t: &ripplet::ui::Theme,
    id: &'static str,
    choice: Signal<PageChoice>,
    range: Signal<String>,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(segmented(
            SharedString::from(format!("{id}-choice")),
            choice,
            [
                (PageChoice::All, "All pages"),
                (PageChoice::Current, "Current page"),
                (PageChoice::Range, "Range"),
            ],
        ))
        .when(choice.get() == PageChoice::Range, |d| {
            d.child(
                div().flex_1().child(
                    text_input(range)
                        .key(SharedString::from(format!("{id}-range")))
                        .text_size(t.scaled(13.))
                        .placeholder("1-3, 5"),
                ),
            )
        })
}

fn recognize_dialog_body(ui: Ui, ws: Option<Workspace>) -> impl IntoElement {
    let t = use_theme();
    let output = ui.rec_output.get();
    let error = ui.rec_error.get();
    let languages: Vec<(String, SharedString)> = [
        ("en", "English (en)"),
        ("de", "German (de)"),
        ("fr", "French (fr)"),
        ("es", "Spanish (es)"),
        ("it", "Italian (it)"),
        ("pt", "Portuguese (pt)"),
        ("ru", "Russian (ru)"),
        ("zh", "Chinese (zh)"),
        ("ja", "Japanese (ja)"),
        ("ko", "Korean (ko)"),
        ("ar", "Arabic (ar)"),
        ("nl", "Dutch (nl)"),
    ]
    .into_iter()
    .map(|(c, n)| (c.to_string(), SharedString::from(n)))
    .collect();
    let engines: Vec<(String, SharedString)> =
        [("auto", "Automatic"), ("tesseract", "Tesseract"), ("ocrs", "Built-in (English)")]
            .into_iter()
            .map(|(c, n)| (c.to_string(), SharedString::from(n)))
            .collect();
    let field = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(label))
            .child(ripplet::labelled(label, control))
    };
    let editable = output == "editable";
    div()
        .w(px(560.))
        .flex()
        .flex_col()
        .gap_3()
        .child(field("Pages", pages_field(&t, "ocr-pages", ui.rec_pages, ui.rec_range).into_any_element()))
        .child(
            div()
                .flex()
                .gap_2()
                .child(div().flex_1().child(field(
                    "Language",
                    select("ocr-language", ui.rec_language, languages).into_any_element(),
                )))
                .child(
                    div().flex_1().child(field(
                        "Engine",
                        select("ocr-engine", ui.rec_engine, engines).into_any_element(),
                    )),
                )
                .child(
                    div().w(px(96.)).child(field(
                        "DPI",
                        text_input(ui.rec_dpi)
                            .key("ocr-dpi")
                            .text_size(t.scaled(13.))
                            .placeholder("300")
                            .into_any_element(),
                    )),
                ),
        )
        .child(field(
            "Output",
            segmented(
                "ocr-output",
                ui.rec_output,
                [
                    ("searchable".to_string(), "Searchable image"),
                    ("editable".to_string(), "Editable text PDF"),
                ],
            )
            .into_any_element(),
        ))
        .when(editable, |d| {
            d.child(field(
                "Output file (leave empty to choose when recognizing)",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            text_input(ui.rec_out)
                                .key("ocr-out")
                                .text_size(t.scaled(13.))
                                .placeholder("Output PDF path"),
                        ),
                    )
                    .child(button("ocr-out-browse", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                        let dir = ws
                            .and_then(|ws| ws.doc())
                            .and_then(|d| d.path.get_untracked())
                            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                            .unwrap_or_else(|| PathBuf::from("."));
                        let (out, chosen) = (ui.rec_out, ui.rec_chosen);
                        spawn_local(async move {
                            if let Some(path) = ripplet::dialogs::save(dir, Some("editable_ocr.pdf")).await {
                                out.set(path.display().to_string());
                                chosen.set(path.display().to_string());
                            }
                        })
                        .detach();
                    }))
                    .into_any_element(),
            ))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_4()
                .gap_y_1()
                .child(checkbox("ocr-skip-pages", ui.rec_skip_pages, "Skip pages with text"))
                .child(checkbox("ocr-force", ui.rec_force, "Force OCR"))
                .child(checkbox("ocr-auto-rotate", ui.rec_auto_rotate, "Auto-rotate"))
                .child(checkbox("ocr-deskew", ui.rec_deskew, "Deskew"))
                .child(checkbox("ocr-denoise", ui.rec_denoise, "Denoise"))
                .child(checkbox("ocr-binarize", ui.rec_binarize, "Binarize")),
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
                    button("ocr-recognize-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.recognize_open.set(false)),
                )
                .child(button("ocr-recognize-go", "Recognize", Variant::Primary).on_click(move |_, _, _| {
                    if let Some(ws) = ws {
                        confirm_recognize(ws, ui);
                    }
                })),
        )
}

fn enhance_dialog_body(ui: Ui, ws: Option<Workspace>) -> impl IntoElement {
    let t = use_theme();
    let level = ui.enh_level.get();
    let error = ui.enh_error.get();
    let field = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(label))
            .child(ripplet::labelled(label, control))
    };
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Cleans up the scanned pictures in place; recognized text, comments and links on the pages stay as they are."),
        )
        .child(field("Pages", pages_field(&t, "enh-pages", ui.enh_pages, ui.enh_range).into_any_element()))
        .child(field(
            "Background removal",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(slider("enh-level", ui.enh_level, 0.0..=100.0).step(1.)))
                .child(div().w(px(34.)).text_size(t.scaled(12.)).child(format!("{:.0}", level.round())))
                .into_any_element(),
        ))
        .child(
            div()
                .flex()
                .gap_4()
                .child(checkbox("enh-edge-shadows", ui.enh_edge, "Edge shadow removal"))
                .child(checkbox("enh-despeckle", ui.enh_despeckle, "Despeckle")),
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
                    button("enhance-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.enhance_open.set(false)),
                )
                .child(button("enhance-go", "Enhance", Variant::Primary).on_click(move |_, _, _| {
                    if let Some(ws) = ws {
                        confirm_enhance(ws, ui);
                    }
                })),
        )
}

/// One row of the Verify screen's word list.
#[derive(Clone, PartialEq)]
struct WordRow {
    key: (usize, usize),
    text: String,
    confidence: Option<f32>,
    removed: bool,
    verified: bool,
    corrected: bool,
}

fn verify_view(ui: Ui) -> Component {
    component(move || {
        let list_state = ListHandle::new();
        let shown = list_state.clone();
        effect(move || {
            if let Some((_, word)) = ui.verify_selected.get() {
                shown.scroll_to_reveal(word);
            }
        });
        let preview: Signal<Option<Result<Arc<[u8]>, String>>> = signal(None);
        let serial = Rc::new(Cell::new(0u64));
        let rows = derived(move || -> Vec<WordRow> {
            let Some(pages) = ui.verify_pages.get() else { return Vec::new() };
            let current = ui.verify_current.get();
            let removed = ui.verify_removed.get();
            let verified = ui.verify_verified.get();
            let corrected = ui.verify_corrected.get();
            let Some(page) = pages.iter().find(|p| p.page == current) else { return Vec::new() };
            page.words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    let key = (page.page, i);
                    WordRow {
                        key,
                        text: w.text.clone(),
                        confidence: w.confidence,
                        removed: removed.contains(&key),
                        verified: verified.contains(&key),
                        corrected: corrected.contains(&key),
                    }
                })
                .collect()
        });
        effect(move || {
            let _ = ui.verify_token.get();
            let open = ui.verify_open.get();
            // Whatever is still being drawn is for something else.
            serial.set(serial.get().wrapping_add(1));
            if !open {
                untrack(|| preview.set(None));
                return;
            }
            let Some(source) = verify_source() else {
                untrack(|| preview.set(None));
                return;
            };
            let Some(pages) = ui.verify_pages.get_untracked() else {
                untrack(|| preview.set(None));
                return;
            };
            let current = ui.verify_current.get_untracked();
            let selected = ui.verify_selected.get_untracked();
            let removed = ui.verify_removed.get_untracked();
            let verified = ui.verify_verified.get_untracked();
            let Some(page) = pages.iter().find(|p| p.page == current).cloned() else {
                untrack(|| preview.set(None));
                return;
            };
            let Some(info) = source.infos.get(current).cloned() else {
                untrack(|| preview.set(None));
                return;
            };
            let removed_keys: Vec<(usize, usize)> = removed.iter().copied().collect();
            let verified_keys: Vec<(usize, usize)> = verified.iter().copied().collect();
            let generation = {
                let next = serial.get().wrapping_add(1);
                serial.set(next);
                next
            };
            let serial_worker = serial.clone();
            spawn_local(async move {
                let bytes = source.bytes.clone();
                let password = source.password.clone();
                let rendered = spawn_background(async move {
                    render_verify_preview(
                        &bytes,
                        password.as_deref(),
                        &info,
                        &page,
                        selected,
                        &removed_keys,
                        &verified_keys,
                    )
                })
                .await;
                if serial_worker.get() == generation {
                    preview.set(Some(rendered.map(Arc::<[u8]>::from)));
                }
            })
            .detach();
        });
        move |window: &mut Window, _| {
            let t = use_theme();
            let pages_signal = ui.verify_pages.get();
            let current = ui.verify_current.get();
            let selected = ui.verify_selected.get();
            let removed = ui.verify_removed.get();
            let verified = ui.verify_verified.get();
            let error = ui.verify_error.get();
            let status = ui.verify_status.get();
            let preview_value = preview.get();
            let word_count = rows.with(|r| r.len());
            let page_label = match pages_signal.as_ref().and_then(|p| {
                p.iter().position(|pg| pg.page == current).map(|i| format!("{} / {}", i + 1, p.len()))
            }) {
                Some(label) => label,
                None => "—".to_string(),
            };
            let page = pages_signal.as_ref().and_then(|p| p.iter().find(|pg| pg.page == current).cloned());
            let skipped = page.as_ref().and_then(|p| p.skipped.clone());
            let selected_word = selected.and_then(|key| {
                page.as_ref()
                    .filter(|p| p.page == key.0)
                    .and_then(|p| p.words.get(key.1))
                    .map(|w| (key, w.clone()))
            });
            let is_removed = selected.is_some_and(|k| removed.contains(&k));
            let is_verified = selected.is_some_and(|k| verified.contains(&k));
            let list_closure = move |i: usize, row: &WordRow| -> AnyElement {
                let t = use_theme();
                let text_color = if row.removed { t.muted } else { t.text };
                let ident = format!("verify-word-{i}");
                let row_key = row.key;
                div()
                    .id(("verify-word-row", i))
                    .debug_selector(move || ident.clone())
                    .role(ripplet::gpui::Role::ListItem)
                    .aria_label(match row.confidence {
                        Some(c) => format!("{}, {c:.0}% sure", row.text),
                        None => row.text.clone(),
                    })
                    .aria_selected(selected == Some(row.key))
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                    .w_full()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(selected == Some(row.key), |d| d.bg(t.accent.opacity(0.18)))
                    .when(selected != Some(row.key), |d| d.hover(move |s| s.bg(t.border.opacity(0.4))))
                    .on_click(move |_, _, _| verify_select(ui, row_key))
                    .child(
                        div().w(px(10.)).h(px(10.)).flex_none().rounded(px(2.)).bg(band_hsla(row.confidence)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.scaled(12.))
                            .text_color(if row.verified { t.accent } else { text_color })
                            .when(row.removed, |d| d.line_through())
                            .when(row.corrected && !row.removed, |d| d.underline())
                            .child(row.text.clone()),
                    )
                    .child(div().flex_none().text_size(t.scaled(10.)).text_color(t.muted).child(
                        match row.confidence {
                            Some(c) => format!("{c:.0}%"),
                            None => "—".to_string(),
                        },
                    ))
                    .into_any_element()
            };
            let (width, height) = crate::compare::roomy(window, 1040., 540.);
            let mut root = div().w(width).flex().flex_col().gap_2();
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_size(t.scaled(13.))
                            .font_weight(ripplet::gpui::FontWeight::MEDIUM)
                            .child("Recognized text"),
                    )
                    .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(status))
                    .child(div().flex_1())
                    .child(
                        button("verify-prev-page", "‹ Page", Variant::Ghost)
                            .text_size(t.scaled(12.))
                            .on_click(move |_, _, _| verify_page_step(ui, false)),
                    )
                    .child(div().text_size(t.scaled(12.)).child(format!("Page {page_label}")))
                    .child(
                        button("verify-next-page", "Page ›", Variant::Ghost)
                            .text_size(t.scaled(12.))
                            .on_click(move |_, _, _| verify_page_step(ui, true)),
                    )
                    .child(
                        button("verify-prev-low", "Previous low", Variant::Ghost)
                            .text_size(t.scaled(12.))
                            .on_click(move |_, _, _| verify_uncertain(ui, false)),
                    )
                    .child(
                        button("verify-next-low", "Next low", Variant::Ghost)
                            .text_size(t.scaled(12.))
                            .on_click(move |_, _, _| verify_uncertain(ui, true)),
                    ),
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
                    Some(Ok(bytes)) => ripplet::image(ImageData::Bytes(bytes)).into_any_element(),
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
                    None => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(if skipped.is_some() {
                            skipped.clone().unwrap_or_default()
                        } else {
                            "Rendering preview…".to_string()
                        })
                        .into_any_element(),
                });
            main = main.child(preview_area);
            let mut right = div().w(px(350.)).flex_none().flex().flex_col().gap_2().min_h_0();
            right = right.child(
                div()
                    .text_size(t.scaled(11.))
                    .text_color(t.muted)
                    .child(format!("{word_count} words on this page · click a word to edit"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .mt_1()
                            .text_size(t.scaled(10.))
                            .child(div().text_color(band_hsla(Some(95.))).child("High"))
                            .child(div().text_color(band_hsla(Some(80.))).child("Medium"))
                            .child(div().text_color(band_hsla(Some(50.))).child("Low"))
                            .child(div().text_color(band_hsla(None)).child("Unknown")),
                    ),
            );
            if let Some(why) = &skipped {
                right = right.child(
                    div().text_size(t.scaled(12.)).text_color(t.muted).child(format!("Skipped: {why}")),
                );
            } else if word_count == 0 {
                right = right.child(
                    div()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child("OCR complete — no text recognized on this page."),
                );
            } else {
                right = right.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border)
                        .overflow_hidden()
                        .child(variable_list(rows, &list_state, list_closure).size_full()),
                );
            }
            right = right.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(t.border)
                    .bg(t.background)
                    .child(match selected_word.clone() {
                        Some((_, w)) => div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(t.scaled(11.))
                            .text_color(t.muted)
                            .child(format!(
                                "Word {} · {} · {}",
                                selected.map(|k| k.1 + 1).unwrap_or(0),
                                w.confidence.map_or_else(|| "—".to_string(), |c| format!("{c:.0}%")),
                                band_name(w.confidence)
                            ))
                            .when(is_removed, |d| d.child(div().text_color(t.danger).child("removed")))
                            .when(is_verified, |d| d.child(div().text_color(t.accent).child("verified")))
                            .into_any_element(),
                        None => div()
                            .text_size(t.scaled(11.))
                            .text_color(t.muted)
                            .child("Select a word to inspect it")
                            .into_any_element(),
                    })
                    .child(
                        text_input(ui.verify_correction)
                            .key("verify-correction")
                            .text_size(t.scaled(13.))
                            .placeholder("Corrected text (Enter commits; empty removes)")
                            .on_submit(move |_| verify_edit_word(ui)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(
                                button("verify-commit", "Update", Variant::Primary)
                                    .text_size(t.scaled(12.))
                                    .on_click(move |_, _, _| verify_edit_word(ui)),
                            )
                            .child(
                                button(
                                    "verify-remove",
                                    if is_removed { "Restore" } else { "Remove" },
                                    Variant::Ghost,
                                )
                                .text_size(t.scaled(12.))
                                .on_click(move |_, _, _| {
                                    if let Some(key) = ui.verify_selected.get_untracked() {
                                        verify_remove(ui, key, !is_removed);
                                    }
                                }),
                            )
                            .child(
                                button(
                                    "verify-verified",
                                    if is_verified { "Unverify" } else { "Verify" },
                                    Variant::Ghost,
                                )
                                .text_size(t.scaled(12.))
                                .on_click(move |_, _, _| {
                                    if let Some(key) = ui.verify_selected.get_untracked() {
                                        verify_set_verified(ui, key, !is_verified);
                                    }
                                }),
                            ),
                    ),
            );
            main = main.child(right);
            root = root.child(main);
            root = root
                .when(!error.is_empty(), |d| {
                    d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            button("verify-recognize-all", "Recognize all pages", Variant::Ghost)
                                .text_size(t.scaled(12.))
                                .on_click(move |_, _, _| {
                                    let Some(ws) = WORKSPACE.with(|slot| *slot.borrow()) else { return };
                                    let Some(doc) = ws.doc() else { return };
                                    let settings =
                                        verify_source().map(|s| s.settings).unwrap_or_else(default_settings);
                                    close_verify(ui);
                                    let all = (0..doc.pages.with_untracked(|p| p.len())).collect::<Vec<_>>();
                                    if let Err(e) = start_correct_job(
                                        ws,
                                        doc,
                                        all,
                                        settings,
                                        None,
                                        false,
                                        None,
                                        OutputMode::Searchable,
                                        None,
                                        true,
                                    ) {
                                        toast::error(e);
                                    }
                                }),
                        )
                        .child(div().flex_1())
                        .child(
                            button("verify-reject", "Reject", Variant::Ghost)
                                .on_click(move |_, _, _| close_verify(ui)),
                        )
                        .child(button("verify-editable", "Editable PDF…", Variant::Ghost).on_click(
                            move |_, _, _| {
                                if let Some(ws) = WORKSPACE.with(|slot| *slot.borrow()) {
                                    verify_apply_editable(ws, ui);
                                }
                            },
                        ))
                        .child(button("verify-accept", "Apply", Variant::Primary).on_click(
                            move |_, _, _| {
                                if let Some(ws) = WORKSPACE.with(|slot| *slot.borrow())
                                    && let Err(e) = apply_live_verify(ws, ui)
                                {
                                    ui.verify_error.set(e);
                                }
                            },
                        )),
                );
            root
        }
    })
}

fn render_verify_preview(
    bytes: &Arc<Vec<u8>>,
    password: Option<&str>,
    info: &PageInfo,
    page: &OcrPage,
    selected: Option<(usize, usize)>,
    removed: &[(usize, usize)],
    verified: &[(usize, usize)],
) -> Result<Vec<u8>, String> {
    let config = RenderConfig { password: password.map(Arc::from), ..Default::default() };
    let mut renderer = PageRenderer::new(bytes.clone(), config);
    let area = (info.width.max(1.0) as f64) * (info.height.max(1.0) as f64);
    let scale = 1.4f32.min(((3_500_000.0 / area.max(1.0)).sqrt()) as f32).max(0.2);
    let shot = renderer.render(RenderRequest {
        page: page.page,
        kind: pdfcraft_render::RequestKind::Pixels,
        scale,
        ..Default::default()
    });
    if let Some(error) = shot.error {
        return Err(format!("Could not render the page: {error}"));
    }
    let (w, h) = (shot.width, shot.height);
    if w == 0 || h == 0 {
        return Err("The page rendered empty".to_string());
    }
    let mut rgba = shot.rgba.to_vec();
    let k = w as f64 / f64::from(info.width.max(1e-3));
    let removed_set: BTreeSet<(usize, usize)> = removed.iter().copied().collect();
    let verified_set: BTreeSet<(usize, usize)> = verified.iter().copied().collect();
    let blend_at = |rgba: &mut Vec<u8>, x: i32, y: i32, color: [u8; 3], alpha: f32| {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
            return;
        }
        let i = ((y as usize) * (w as usize) + x as usize) * 4;
        if i + 3 >= rgba.len() {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        for c in 0..3 {
            let dst = f32::from(rgba[i + c]);
            let src = f32::from(color[c]);
            rgba[i + c] = (src * a + dst * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        }
    };
    for (i, word) in page.words.iter().enumerate() {
        let key = (page.page, i);
        if word.text.trim().is_empty() {
            continue;
        }
        let [vx, vy, vw, vh] = word_box(word, info);
        let x0 = (vx * k).floor() as i32;
        let y0 = (vy * k).floor() as i32;
        let x1 = ((vx + vw) * k).ceil() as i32;
        let y1 = ((vy + vh) * k).ceil() as i32;
        let rgb = band_rgb(word.confidence);
        let is_selected = selected == Some(key);
        let is_removed = removed_set.contains(&key);
        let is_verified = verified_set.contains(&key);
        let (fill_alpha, border): (f32, (f32, [u8; 3])) = if is_removed {
            (0.12, (1.0, [100, 100, 110]))
        } else if is_selected {
            (0.34, (2.0, [43, 95, 217]))
        } else {
            (0.20, (if is_verified { 1.5 } else { 1.0 }, if is_verified { [43, 95, 217] } else { rgb }))
        };
        for y in y0.max(0)..y1.min(h as i32) {
            for x in x0.max(0)..x1.min(w as i32) {
                blend_at(&mut rgba, x, y, if is_removed { [120, 120, 130] } else { rgb }, fill_alpha);
            }
        }
        let bw = border.0.round().max(1.0) as i32;
        let bc = border.1;
        for t in 0..bw {
            for x in x0.max(0)..x1.min(w as i32) {
                blend_at(&mut rgba, x, y0 + t, bc, 0.95);
                blend_at(&mut rgba, x, y1 - 1 - t, bc, 0.95);
            }
            for y in y0.max(0)..y1.min(h as i32) {
                blend_at(&mut rgba, x0 + t, y, bc, 0.95);
                blend_at(&mut rgba, x1 - 1 - t, y, bc, 0.95);
            }
        }
    }
    pdfcraft_engine::export::encode_png(w, h, &rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_preview_renders_word_boxes() {
        let bytes = Arc::new(std::fs::read("samples/scan-sample.pdf").expect("sample exists"));
        let mut session = crate::doc::worker_session();
        let id = session.open("scan.pdf".to_string(), None, bytes.clone(), None).expect("sample opens");
        let render_info = session.get(id).expect("doc").info.pages[0].clone();
        let info = PageInfo {
            width: render_info.width,
            height: render_info.height,
            label: render_info.label.clone(),
            crop: render_info.crop,
            rotation: render_info.rotation,
        };
        let word = PlacedWord {
            text: "Hello".to_string(),
            origin: [100.0, 600.0],
            across: [80.0, 0.0],
            up: [0.0, 20.0],
            confidence: Some(45.0),
            source: "test".to_string(),
        };
        let page =
            OcrPage { page: 0, words: vec![word], already_on_page: 0, skipped: None, notes: Vec::new() };
        let png = render_verify_preview(&bytes, None, &info, &page, Some((0, 0)), &[], &[])
            .expect("preview renders");
        assert!(png.starts_with(b"\x89PNG"));
    }
}
