//! Redaction: marking areas and text for redaction, showing the marks as red
//! outlines, applying them through the engine's redaction with a confirmation
//! modal, and clearing them before they are applied.
//!
//! Marks are ordinary engine `Redact` annotations added through [`Doc::apply`],
//! so they are undoable while pending. Applying them goes through
//! `Edit::ApplyRedactions`, which permanently removes the content under them.
//! Saving is what makes that removal final in the file, which the confirmation
//! modal says.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use pdfcraft_engine::{
    DocId, Edit, NewAnnotation, OverlayFont, OverlayLook, RedactPattern, Rgb, Shape, Style, rect_quad,
};
use pdfcraft_render::{PageRenderer, RenderRequest, RequestKind};
use ripplet::command::{Command, CommandResult};
use ripplet::gpui::{Bounds, FontWeight, Hsla, Pixels, Window, fill, point, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::annot::AnnotInfo;
use crate::doc::{Doc, PageInfo, Workspace, with_document};
use crate::find;
use crate::jobs::{self, CANCELLED};
use crate::selection;
use crate::text;
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// The red used for pending redaction marks and the live rectangle preview.
fn mark_color() -> Hsla {
    ripplet::gpui::hsla(0.0, 0.86, 0.54, 0.95)
}

/// What applying redactions is waiting for while the confirmation modal is open.
struct PendingApply {
    doc: Doc,
    pages: Option<Vec<usize>>,
}

/// A rectangle drag marking an area for redaction, in page view-space points.
struct Draft {
    doc: DocId,
    page: usize,
    start: [f32; 2],
    end: [f32; 2],
}

/// What new redaction marks look like once applied (Redaction Properties).
#[derive(Clone, Debug, PartialEq)]
struct RedactPrefs {
    /// Box fill (`None`: the content just disappears).
    fill: Option<Rgb>,
    /// Outline colour and opacity of the pending mark.
    outline: Rgb,
    opacity: f64,
    /// Text drawn on the box once applied (`OverlayLook::repeat`, font and alignment).
    overlay: String,
    look: OverlayLook,
}

impl Default for RedactPrefs {
    fn default() -> Self {
        Self {
            fill: Some([0.0, 0.0, 0.0]),
            outline: [0.89, 0.13, 0.13],
            opacity: 1.0,
            overlay: String::new(),
            look: OverlayLook::default(),
        }
    }
}

impl RedactPrefs {
    fn json(&self) -> Value {
        let rgb = |c: Rgb| json!([c[0], c[1], c[2]]);
        json!({
            "fill": self.fill.map(rgb),
            "outline": rgb(self.outline),
            "opacity": self.opacity,
            "overlay": self.overlay,
            "font": self.look.font.name(),
            "font_resource": self.look.font.resource(),
            "font_size": self.look.size,
            "font_color": rgb(self.look.color),
            "align": self.look.align,
            "repeat": self.look.repeat,
        })
    }
}

/// The search mode of Find text and redact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchMode {
    Phrase,
    Words,
    Pattern,
}

#[derive(Clone, Copy)]
struct Ui {
    confirm_open: Signal<bool>,
    confirm_error: Signal<String>,
    // Redaction properties
    props_open: Signal<bool>,
    props_fill: Signal<String>,
    props_outline: Signal<String>,
    props_opacity: Signal<String>,
    props_overlay: Signal<String>,
    props_font: Signal<usize>,
    props_size: Signal<String>,
    props_color: Signal<String>,
    props_align: Signal<u8>,
    props_repeat: Signal<bool>,
    props_error: Signal<String>,
    // Mark page range
    pages_open: Signal<bool>,
    pages_text: Signal<String>,
    pages_error: Signal<String>,
    // Find text and redact
    search_open: Signal<bool>,
    search_mode: Signal<SearchMode>,
    search_text: Signal<String>,
    search_words: Signal<String>,
    search_pattern: Signal<usize>,
    search_case: Signal<bool>,
    search_whole: Signal<bool>,
    search_status: Signal<String>,
    search_error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static PENDING_APPLY: RefCell<Option<PendingApply>> = const { RefCell::new(None) };
    static DRAFT: RefCell<Option<Draft>> = const { RefCell::new(None) };
    static PREFS: RefCell<RedactPrefs> = RefCell::new(RedactPrefs::default());
}

/// Creates the redaction dialog signals. Call once in the app's root component.
pub fn init() {
    let ui = Ui {
        confirm_open: signal(false),
        confirm_error: signal(String::new()),
        props_open: signal(false),
        props_fill: signal(String::new()),
        props_outline: signal(String::new()),
        props_opacity: signal(String::new()),
        props_overlay: signal(String::new()),
        props_font: signal(0),
        props_size: signal(String::new()),
        props_color: signal(String::new()),
        props_align: signal(1),
        props_repeat: signal(false),
        props_error: signal(String::new()),
        pages_open: signal(false),
        pages_text: signal(String::new()),
        pages_error: signal(String::new()),
        search_open: signal(false),
        search_mode: signal(SearchMode::Phrase),
        search_text: signal(String::new()),
        search_words: signal(String::new()),
        search_pattern: signal(0),
        search_case: signal(false),
        search_whole: signal(false),
        search_status: signal(String::new()),
        search_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

/// Closes the dialogs here when another document is in front, or none: they
/// would mark or change that one.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    let before = std::cell::Cell::new(ws.active.get_untracked());
    effect(move || {
        let active = ws.active.get();
        if before.replace(active) != active {
            untrack(|| {
                for open in [ui.confirm_open, ui.pages_open, ui.search_open] {
                    open.set(false);
                }
                PENDING_APPLY.with(|p| p.borrow_mut().take());
            });
        }
    });
}

fn prefs() -> RedactPrefs {
    PREFS.with(|p| p.borrow().clone())
}

fn set_prefs(value: RedactPrefs) {
    PREFS.with(|p| *p.borrow_mut() = value);
}

fn color_hex(c: Rgb) -> String {
    let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c[0]), byte(c[1]), byte(c[2]))
}

fn parse_color_text(text: &str, what: &str) -> Result<Rgb, String> {
    let value = Value::String(text.trim().to_string());
    crate::annot::parse_color(&value).map_err(|e| format!("{what}: {e}"))
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("redact::init was not called"))
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// The number of redaction marks waiting on `doc`.
pub fn pending_marks(doc: Doc) -> usize {
    doc.annotations.get_untracked().iter().filter(|a| a.subtype == "Redact").count()
}

/// The engine edit adding one redaction mark over `quads` on `page`, using
/// the current redaction properties. `overlay` overrides the properties' text
/// when given.
pub(crate) fn mark_edit(page: usize, quads: Vec<[f64; 8]>, overlay: Option<String>) -> Edit {
    let prefs = prefs();
    let shape = Shape::Redact { quads, overlay: overlay.unwrap_or(prefs.overlay), look: prefs.look };
    let mut style = Style::default_for(&shape);
    style.fill = prefs.fill;
    style.color = prefs.outline;
    style.opacity = prefs.opacity.clamp(0.1, 1.0);
    Edit::AddAnnotation(NewAnnotation {
        page,
        shape,
        style,
        contents: String::new(),
        author: "Quire".to_string(),
    })
}

/// Applies one or several mark edits as one undoable step.
fn apply_mark_edits(doc: Doc, mut edits: Vec<Edit>, label: &str) -> Result<(), String> {
    if edits.is_empty() {
        return Err("Nothing to mark for redaction".to_string());
    }
    let edit =
        if edits.len() == 1 { edits.remove(0) } else { Edit::Batch { label: label.to_string(), edits } };
    doc.apply(edit)
}

/// The result JSON of a marking command.
fn mark_result(doc: Doc, marked: usize, pages: Vec<usize>) -> Value {
    json!({
        "marked": marked,
        "pages_marked": pages,
        "marks_pending": pending_marks(doc),
    })
}

// ===========================================================================
// Live rectangle drag on the page view
// ===========================================================================

/// Starts a redaction-area drag on `page` at a page view-space point.
pub fn draft_start(doc: Doc, page: usize, view_pt: [f32; 2]) {
    DRAFT.with(|d| {
        *d.borrow_mut() = Some(Draft { doc: doc.id, page, start: view_pt, end: view_pt });
    });
}

/// Extends the current redaction-area drag to a content point, clamped to the page.
pub fn draft_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    DRAFT.with(|d| {
        let mut guard = d.borrow_mut();
        let Some(draft) = guard.as_mut() else { return };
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
    });
}

/// Cancels any redaction-area drag in progress.
pub fn cancel_draft() {
    DRAFT.with(|d| *d.borrow_mut() = None);
}

/// Finishes the current redaction-area drag, adding one redaction mark.
pub fn draft_finish(doc: Doc) -> Result<(), String> {
    let Some(draft) = DRAFT.with(|d| d.borrow_mut().take()) else { return Ok(()) };
    if draft.doc != doc.id {
        return Ok(());
    }
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    let Some(info) = pages.get(draft.page).cloned() else {
        return Err("The page no longer exists".to_string());
    };
    let r = [
        draft.start[0].min(draft.end[0]),
        draft.start[1].min(draft.end[1]),
        draft.start[0].max(draft.end[0]),
        draft.start[1].max(draft.end[1]),
    ];
    if r[2] - r[0] < 2.0 || r[3] - r[1] < 2.0 {
        return Ok(());
    }
    let quad = info.view_rect_to_quad(r);
    apply_mark_edits(doc, vec![mark_edit(draft.page, vec![quad], None)], "Mark for redaction")
}

// ===========================================================================
// Commands
// ===========================================================================

/// The `redact.mark` command: marks a rectangle on a page from automation.
fn command_mark(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => crate::doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
    let value: Value = args.get("rect")?;
    let items = value.as_array().ok_or_else(|| "rect must be an array [x0, y0, x1, y1]".to_string())?;
    if items.len() != 4 {
        return Err("rect must be an array [x0, y0, x1, y1]".to_string());
    }
    let mut r = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        r[i] = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())? as f32;
    }
    if !r.iter().all(|v| v.is_finite()) {
        return Err("rect coordinates must be finite numbers".to_string());
    }
    let r = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
    if r[2] - r[0] < 1.0 || r[3] - r[1] < 1.0 {
        return Err("rect is too small".to_string());
    }
    let quad = info.view_rect_to_quad(r);
    apply_mark_edits(
        doc,
        vec![mark_edit(page, vec![quad], args.opt::<String>("overlay")?)],
        "Mark for redaction",
    )?;
    Ok(mark_result(doc, 1, vec![page + 1]))
}

/// The `redact.mark-selection` command: marks the current text selection across
/// its pages.
fn command_mark_selection(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let Some(selected) = doc.selection.get_untracked() else {
        return Err("Select some text to redact".to_string());
    };
    let pages = doc.pages.get_untracked();
    let count = pages.len();
    if count == 0 {
        return Err("The document has no pages".to_string());
    }
    let (start, end) = selected.ordered();
    let last = end.page.min(count - 1);
    if start.page > last {
        return Err("Select some text to redact".to_string());
    }
    let page_ids: Vec<usize> = (start.page..=last).collect();
    let texts = text::ensure_pages_sync(doc, &page_ids)?;
    let mut edits = Vec::new();
    let mut marked_pages = Vec::new();
    for (page, page_text) in page_ids.iter().zip(texts.iter()) {
        if let Some(range) = selected.range_on(*page, page_text.glyphs.len()) {
            let quads: Vec<[f64; 8]> =
                page_text.line_rects(range).iter().map(|r| pages[*page].view_rect_to_quad(*r)).collect();
            if quads.is_empty() {
                continue;
            }
            edits.push(mark_edit(*page, quads, None));
            marked_pages.push(*page + 1);
        }
    }
    if edits.is_empty() {
        return Err("Select some text to redact".to_string());
    }
    let marked = edits.len();
    apply_mark_edits(doc, edits, "Mark selection for redaction")?;
    selection::clear(doc);
    Ok(mark_result(doc, marked, marked_pages))
}

/// The `redact.mark-matches` command: marks every current find match.
fn command_mark_matches(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    if find::is_searching(doc) {
        return Err(
            "Still searching: mark the matches when all pages are read, so that none is missed".into()
        );
    }
    let matches = find::current_matches(doc);
    if matches.is_empty() {
        return Err("There are no find matches to mark; search with find.search first".to_string());
    }
    let pages = doc.pages.get_untracked();
    let mut edits = Vec::new();
    let mut marked_pages = HashSet::new();
    for m in &matches {
        let Some(info) = pages.get(m.page) else { continue };
        let quads: Vec<[f64; 8]> = m.rects.iter().map(|r| info.view_rect_to_quad(*r)).collect();
        if quads.is_empty() {
            continue;
        }
        edits.push(mark_edit(m.page, quads, None));
        marked_pages.insert(m.page + 1);
    }
    if edits.is_empty() {
        return Err("The find matches have no markable areas".to_string());
    }
    let marked = edits.len();
    apply_mark_edits(doc, edits, "Mark find matches for redaction")?;
    let mut pages_marked: Vec<usize> = marked_pages.into_iter().collect();
    pages_marked.sort_unstable();
    Ok(mark_result(doc, marked, pages_marked))
}

/// The `redact.list` command: the pending redaction marks.
fn command_list(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let annotations = doc.annotations.get_untracked();
    let pages = doc.pages.get_untracked();
    let mut marks: Vec<&AnnotInfo> = annotations.iter().filter(|a| a.subtype == "Redact").collect();
    marks.sort_by_key(|a| (a.page, a.index));
    let mut list = Vec::with_capacity(marks.len());
    for a in &marks {
        let view_rect =
            pages.get(a.page).map(|page| crate::annot::annotation_view_rect(a, page)).unwrap_or(a.rect);
        list.push(json!({
            "id": a.id(),
            "page": a.page + 1,
            "rect": view_rect.iter().map(|v| (v * 100.0).round() / 100.0).collect::<Vec<_>>(),
            "quads": a.quads.len(),
        }));
    }
    Ok(json!({ "count": list.len(), "marks": list }))
}

/// Applies pending redaction marks through the engine and reports what was left
/// where redaction doesn't reach.
fn apply_redactions(doc: Doc, pages: Option<Vec<usize>>) -> Result<Value, String> {
    let before = pending_marks(doc);
    if before == 0 {
        return Err("There are no redaction marks to apply".to_string());
    }
    doc.apply(Edit::ApplyRedactions { pages: pages.clone() })?;
    let after = pending_marks(doc);
    let elsewhere = with_document(doc.id, |d| d.redaction_elsewhere()).flatten().unwrap_or_default();
    let ident = with_document(doc.id, |d| d.redaction_identification()).flatten().unwrap_or_default();
    let claim = |c: pdfcraft_engine::RedactionClaim| match c {
        pdfcraft_engine::RedactionClaim::None => "none",
        pdfcraft_engine::RedactionClaim::Kept => "kept",
        pdfcraft_engine::RedactionClaim::Lost => "lost",
    };
    let name = doc.name.get_untracked();
    let applied = before.saturating_sub(after);
    let mut message = format!(
        "Applied {applied} redaction {}. Save to remove the content from the file.",
        if applied == 1 { "mark" } else { "marks" }
    );
    if elsewhere.total() > 0 {
        message.push_str(" Removed text still appears in other places; Sanitize removes them.");
    }
    if elsewhere.unsearched {
        message.push_str(" Some text couldn't be read, so other places weren't searched for it.");
    }
    toast::success(message);
    Ok(json!({
        "applied": applied,
        "marks_pending": after,
        "still_holding": {
            "bookmarks": elsewhere.bookmarks,
            "attachments": elsewhere.attachments,
            "comments": elsewhere.comments,
            "xmp": elsewhere.xmp,
            "total": elsewhere.total(),
            "unsearched": elsewhere.unsearched,
        },
        "identification": { "pdfa": claim(ident.pdfa), "pdfua": claim(ident.pdfua) },
        "save_as": pdfcraft_engine::redacted_file_name(&name),
    }))
}

/// The `redact.apply` command: direct under automation, confirmed in the UI.
fn command_apply(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let pages = match args.opt::<Vec<usize>>("pages")? {
        Some(numbers) => {
            let n = doc.page_count();
            if numbers.is_empty() {
                return Err("pages must not be empty".to_string());
            }
            let mut pages = Vec::with_capacity(numbers.len());
            for number in numbers {
                if number == 0 || number > n {
                    return Err(format!("The document has pages 1 to {n}"));
                }
                pages.push(number - 1);
            }
            Some(pages)
        }
        None => None,
    };
    let before = pending_marks(doc);
    if before == 0 {
        return Err("There are no redaction marks to apply".to_string());
    }
    if command::from_automation() {
        apply_redactions(doc, pages)
    } else {
        open_confirm(doc, pages);
        Ok(json!({ "prompted": true, "marks_pending": before }))
    }
}

/// The `redact.clear` command: removes pending marks without applying them.
fn command_clear(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let before = pending_marks(doc);
    if before == 0 {
        return Err("There are no redaction marks to clear".to_string());
    }
    doc.apply(Edit::ClearRedactions)?;
    Ok(json!({ "cleared": before, "marks_pending": pending_marks(doc) }))
}

// ===========================================================================
// Redaction Properties
// ===========================================================================

fn apply_pref_args(args: &Args, mut prefs: RedactPrefs) -> Result<RedactPrefs, String> {
    if let Some(value) = args.opt::<Value>("fill")? {
        prefs.fill = match value {
            Value::Null => None,
            Value::String(ref text)
                if matches!(text.trim().to_ascii_lowercase().as_str(), "" | "none" | "transparent") =>
            {
                None
            }
            other => Some(crate::annot::parse_color(&other)?),
        };
    }
    if let Some(value) = args.opt::<Value>("outline")? {
        prefs.outline = crate::annot::parse_color(&value)?;
    }
    if let Some(opacity) = args.opt::<f64>("opacity")? {
        if !(0.1..=1.0).contains(&opacity) {
            return Err("opacity must be between 0.1 and 1".to_string());
        }
        prefs.opacity = opacity;
    }
    if let Some(overlay) = args.opt::<String>("overlay")? {
        prefs.overlay = overlay;
    }
    if let Some(font) = args.opt::<String>("font")? {
        let key = font.trim().to_ascii_lowercase();
        let picked = OverlayFont::ALL.into_iter().find(|f| {
            f.name().to_ascii_lowercase().starts_with(&key)
                || f.resource().to_ascii_lowercase() == key
                || f.name().to_ascii_lowercase().replace(' ', "-") == key
        });
        prefs.look.font = picked.ok_or_else(|| format!("unknown overlay font `{font}`"))?;
    }
    if let Some(value) = args.opt::<Value>("font_size")?.or(args.opt::<Value>("size")?) {
        let size = match value {
            Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
            Value::String(s) => {
                s.trim().parse::<f64>().map_err(|_| "font_size must be a number".to_string())?
            }
            _ => return Err("font_size must be a number".to_string()),
        };
        if !size.is_finite() || !(0.0..=400.0).contains(&size) {
            return Err("font_size must be between 0 and 400".to_string());
        }
        prefs.look.size = size;
    }
    if let Some(value) = args.opt::<Value>("font_color")?.or(args.opt::<Value>("color")?) {
        prefs.look.color = crate::annot::parse_color(&value)?;
    }
    if let Some(value) = args.opt::<Value>("align")? {
        let align = match value {
            Value::Number(n) => n.as_u64().filter(|a| *a <= 2).map(|a| a as u8),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "left" | "l" | "0" => Some(0),
                "center" | "centre" | "c" | "1" => Some(1),
                "right" | "r" | "2" => Some(2),
                _ => None,
            },
            _ => None,
        }
        .ok_or_else(|| "align must be left, center or right".to_string())?;
        prefs.look.align = align;
    }
    if let Some(repeat) = args.opt::<bool>("repeat")? {
        prefs.look.repeat = repeat;
    }
    Ok(prefs)
}

fn open_prefs_modal() {
    let ui = ui();
    let current = prefs();
    let fill = current.fill.map_or_else(String::new, color_hex);
    untrack(|| {
        batch(|| {
            ui.props_fill.set(fill);
            ui.props_outline.set(color_hex(current.outline));
            ui.props_opacity.set(format!("{:.0}%", current.opacity * 100.0));
            ui.props_overlay.set(current.overlay);
            ui.props_font.set(OverlayFont::ALL.iter().position(|f| *f == current.look.font).unwrap_or(0));
            ui.props_size.set(format!("{}", current.look.size));
            ui.props_color.set(color_hex(current.look.color));
            ui.props_align.set(current.look.align.min(2));
            ui.props_repeat.set(current.look.repeat);
            ui.props_error.set(String::new());
            ui.props_open.set(true);
        });
    });
}

fn confirm_prefs_modal(ui: Ui) {
    let result = (|| -> Result<RedactPrefs, String> {
        let fill_text = ui.props_fill.get_untracked();
        let fill = if fill_text.trim().is_empty() || fill_text.trim().eq_ignore_ascii_case("none") {
            None
        } else {
            Some(parse_color_text(&fill_text, "Fill colour")?)
        };
        let outline = parse_color_text(&ui.props_outline.get_untracked(), "Outline colour")?;
        let opacity_text = ui.props_opacity.get_untracked();
        let opacity = match opacity_text.trim().trim_end_matches('%').trim().parse::<f64>() {
            Ok(v) if opacity_text.contains('%') => v / 100.0,
            Ok(v) if v > 1.0 => v / 100.0,
            Ok(v) => v,
            Err(_) => return Err("Opacity must be a percentage or a number from 0.1 to 1".to_string()),
        };
        if !(0.1..=1.0).contains(&opacity) {
            return Err("Opacity must be between 10% and 100%".to_string());
        }
        let size_text = ui.props_size.get_untracked();
        let size: f64 =
            size_text.trim().parse().map_err(|_| "Font size must be a number (0 for auto)".to_string())?;
        if !(0.0..=400.0).contains(&size) {
            return Err("Font size must be between 0 and 400".to_string());
        }
        let color = parse_color_text(&ui.props_color.get_untracked(), "Font colour")?;
        let font =
            OverlayFont::ALL.get(ui.props_font.get_untracked()).copied().unwrap_or(OverlayFont::Helvetica);
        Ok(RedactPrefs {
            fill,
            outline,
            opacity,
            overlay: ui.props_overlay.get_untracked(),
            look: OverlayLook {
                font,
                size,
                color,
                align: ui.props_align.get_untracked().min(2),
                repeat: ui.props_repeat.get_untracked(),
            },
        })
    })();
    match result {
        Ok(value) => {
            set_prefs(value);
            ui.props_open.set(false);
        }
        Err(error) => ui.props_error.set(error),
    }
}

fn props_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.props_error.get();
    let row = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(100.)).text_size(t.scaled(12.)).text_color(t.muted).child(label))
            .child(div().flex_1().child(ripplet::labelled(label, control)))
    };
    let fonts: Vec<(usize, SharedString)> =
        OverlayFont::ALL.iter().enumerate().map(|(i, f)| (i, SharedString::from(f.name()))).collect();
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("These properties apply to new redaction marks."),
        )
        .child(row(
            "Box fill",
            text_input(ui.props_fill)
                .key("redact-fill")
                .text_size(t.scaled(13.))
                .placeholder("#000000 or empty for none")
                .into_any_element(),
        ))
        .child(row(
            "Outline",
            text_input(ui.props_outline)
                .key("redact-outline")
                .text_size(t.scaled(13.))
                .placeholder("#e42121")
                .into_any_element(),
        ))
        .child(row(
            "Opacity",
            text_input(ui.props_opacity)
                .key("redact-opacity")
                .text_size(t.scaled(13.))
                .placeholder("100%")
                .into_any_element(),
        ))
        .child(row(
            "Overlay text",
            text_input(ui.props_overlay)
                .key("redact-overlay")
                .text_size(t.scaled(13.))
                .placeholder("Text drawn on the redacted area")
                .into_any_element(),
        ))
        .child(row("Font", select("redact-font", ui.props_font, fonts).into_any_element()))
        .child(row(
            "Font size",
            text_input(ui.props_size)
                .key("redact-size")
                .text_size(t.scaled(13.))
                .placeholder("0 = auto")
                .into_any_element(),
        ))
        .child(row(
            "Font colour",
            text_input(ui.props_color)
                .key("redact-color")
                .text_size(t.scaled(13.))
                .placeholder("#ff0000")
                .into_any_element(),
        ))
        .child(row(
            "Alignment",
            segmented("redact-align", ui.props_align, [(0u8, "Left"), (1u8, "Center"), (2u8, "Right")])
                .into_any_element(),
        ))
        .child(checkbox("redact-repeat", ui.props_repeat, "Repeat overlay text"))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("redact-props-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.props_open.set(false)),
                )
                .child(
                    button("redact-props-ok", "OK", Variant::Primary)
                        .on_click(move |_, _, _| confirm_prefs_modal(ui)),
                ),
        )
}

// ===========================================================================
// Mark page range and Find text and redact
// ===========================================================================

/// Marks whole `pages` (0-based) with the current redaction properties.
fn mark_pages(doc: Doc, pages: &[usize]) -> Result<Value, String> {
    ensure_editable(doc)?;
    let infos = doc.pages.get_untracked();
    if infos.is_empty() {
        return Err("The document has no pages".to_string());
    }
    // All of the page, with what a crop hides: that is in the file too.
    let boxes = with_document(doc.id, |d| d.page_boxes()).unwrap_or_default();
    let mut edits = Vec::new();
    let mut marked = Vec::new();
    for &page in pages {
        let Some(info) = infos.get(page) else { continue };
        let mut c = info.crop.map(f64::from);
        if let Some(b) = boxes.get(page) {
            let m = b[0]; // The media box.
            c = [c[0].min(m[0]), c[1].min(m[1]), c[2].max(m[2]), c[3].max(m[3])];
        }
        let quad = rect_quad(c);
        edits.push(mark_edit(page, vec![quad], None));
        marked.push(page + 1);
    }
    if edits.is_empty() {
        return Err("Select at least one page".to_string());
    }
    let count = marked.len();
    apply_mark_edits(doc, edits, "Mark pages for redaction")?;
    Ok(mark_result(doc, count, marked))
}

fn pages_from_redact_args(doc: Doc, args: &Args) -> Result<Vec<usize>, String> {
    let infos = doc.pages.get_untracked();
    let current = doc.current.get_untracked().min(infos.len().saturating_sub(1));
    if let Some(value) = args.opt::<Value>("pages")? {
        return crate::doc::parse_page_selection(&infos, current, &value);
    }
    if let Some(value) = args.opt::<Value>("page")? {
        return Ok(vec![crate::doc::resolve_page(&infos, current, &value)?]);
    }
    if let Some(range) = args.opt::<String>("range")? {
        return crate::doc::parse_page_range_text(&infos, &range);
    }
    Ok(vec![current])
}

/// The `redact.pages` command: marks whole pages for redaction.
fn command_pages(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    if doc.page_count() == 0 {
        return Err("The document has no pages".to_string());
    }
    let has_args = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("range")?.is_some();
    if !has_args && !command::from_automation() {
        let ui = ui();
        let current = doc.current.get_untracked() + 1;
        untrack(|| {
            batch(|| {
                ui.pages_text.set(current.to_string());
                ui.pages_error.set(String::new());
                ui.pages_open.set(true);
            });
        });
        return Ok(json!({ "prompted": true, "page": current }));
    }
    let pages = pages_from_redact_args(doc, args)?;
    mark_pages(doc, &pages)
}

fn confirm_pages_modal(ui: Ui, ws: Workspace) {
    let Some(doc) = ws.doc() else {
        ui.pages_open.set(false);
        return;
    };
    let result = (|| -> Result<Value, String> {
        let infos = doc.pages.get_untracked();
        let pages = crate::doc::parse_page_range_text(&infos, &ui.pages_text.get_untracked())?;
        mark_pages(doc, &pages)
    })();
    match result {
        Ok(_) => ui.pages_open.set(false),
        Err(error) => ui.pages_error.set(error),
    }
}

fn pages_body(ui: Ui, ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let error = ui.pages_error.get();
    div()
        .w(px(430.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(
            "Mark whole pages for redaction. Apply the redactions afterwards to remove their content.",
        ))
        .child(
            text_input(ui.pages_text)
                .key("redact-pages-input")
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Pages (e.g. 1-3, 5)"),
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
                    button("redact-pages-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.pages_open.set(false)),
                )
                .child(
                    button("redact-pages-ok", "Mark pages", Variant::Danger)
                        .on_click(move |_, _, _| confirm_pages_modal(ui, ws)),
                ),
        )
}

/// What Find text and redact searches for.
#[derive(Clone, Debug)]
enum SearchSpec {
    Phrase { text: String, case_sensitive: bool, whole_words: bool },
    Words { words: Vec<String>, case_sensitive: bool, whole_words: bool },
    Pattern(RedactPattern),
}

impl SearchSpec {
    fn json(&self) -> Value {
        match self {
            SearchSpec::Phrase { text, case_sensitive, whole_words } => json!({
                "mode": "phrase", "text": text, "case_sensitive": case_sensitive, "whole_words": whole_words,
            }),
            SearchSpec::Words { words, case_sensitive, whole_words } => json!({
                "mode": "words", "words": words, "case_sensitive": case_sensitive, "whole_words": whole_words,
            }),
            SearchSpec::Pattern(pattern) => json!({ "mode": "pattern", "pattern": pattern.id() }),
        }
    }
}

fn parse_search_args(args: &Args) -> Result<Option<SearchSpec>, String> {
    let mode = args.opt::<String>("mode")?.map(|m| m.trim().to_ascii_lowercase()).or_else(|| {
        if args.opt::<String>("pattern").ok().flatten().is_some() {
            Some("pattern".to_string())
        } else if args.opt::<Value>("words").ok().flatten().is_some() {
            Some("words".to_string())
        } else {
            None
        }
    });
    let case_sensitive = args.opt::<bool>("case_sensitive")?.unwrap_or(false);
    let whole_words = args.opt::<bool>("whole_words")?.unwrap_or(false);
    match mode.as_deref() {
        None => {
            let Some(text) = args.opt::<String>("query")?.or(args.opt::<String>("text")?) else {
                return Ok(None);
            };
            if text.trim().is_empty() {
                return Err("Type the text to find and redact".to_string());
            }
            Ok(Some(SearchSpec::Phrase { text, case_sensitive, whole_words }))
        }
        Some("phrase" | "text" | "word") => {
            let text = args
                .opt::<String>("query")?
                .or(args.opt::<String>("text")?)
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| "Type the text to find and redact".to_string())?;
            Ok(Some(SearchSpec::Phrase { text, case_sensitive, whole_words }))
        }
        Some("words" | "list") => {
            let words = if let Some(value) = args.opt::<Value>("words")? {
                match value {
                    Value::String(text) => pdfcraft_engine::redact_word_list(&text),
                    Value::Array(items) => items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|w| !w.is_empty())
                        .map(str::to_string)
                        .collect(),
                    _ => return Err("words must be a string or an array of strings".to_string()),
                }
            } else if let Some(text) = args.opt::<String>("query")?.or(args.opt::<String>("text")?) {
                pdfcraft_engine::redact_word_list(&text)
            } else {
                Vec::new()
            };
            if words.is_empty() {
                return Err("Type at least one word or phrase per line".to_string());
            }
            Ok(Some(SearchSpec::Words { words, case_sensitive, whole_words }))
        }
        Some("pattern" | "patterns") => {
            let raw = args.opt::<String>("pattern")?.unwrap_or_else(|| "phone".to_string());
            let key = raw.trim().to_ascii_lowercase().replace(['_', ' '], "-");
            let pattern = pdfcraft_engine::REDACT_PATTERNS
                .into_iter()
                .find(|p| p.id() == key || p.label().eq_ignore_ascii_case(raw.trim()))
                .ok_or_else(|| format!("unknown redaction pattern `{raw}`"))?;
            Ok(Some(SearchSpec::Pattern(pattern)))
        }
        Some(other) => Err(format!("unknown search mode `{other}` (use phrase, words or pattern)")),
    }
}

/// Marks found by the search worker: page and quad list per match.
type FoundMarks = Vec<(usize, Vec<[f64; 8]>)>;

/// A warning naming the pages (0-based) a redaction search couldn't read.
fn unread_warning(pages: &[usize]) -> Option<String> {
    const SHOWN: usize = 10;
    let first = pages.iter().take(SHOWN).map(|p| (p + 1).to_string()).collect::<Vec<_>>().join(", ");
    let more = pages.len().saturating_sub(SHOWN);
    match pages.len() {
        0 => None,
        1 => Some(format!("Page {first} couldn't be read and wasn't searched. Check it by hand.")),
        _ if more > 0 => Some(format!(
            "Pages {first} and {more} more couldn't be read and weren't searched. Check them by hand."
        )),
        _ => Some(format!("Pages {first} couldn't be read and weren't searched. Check them by hand.")),
    }
}

/// Finds matches off the UI thread and marks them for redaction on completion.
fn start_redact_search(ws: Workspace, doc: Doc, spec: SearchSpec, pages: Vec<usize>) -> CommandResult {
    let _ = ws;
    ensure_editable(doc)?;
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let (bytes, mut config) =
        crate::doc::render_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    // Also in hidden layers: they are in the file, for anyone to show.
    let layers = doc.layers.get_untracked();
    config.layers = Arc::new(layers.iter().map(|l| (l.id.0 as i32, i32::from(l.id.1), true)).collect());
    config.hide_comments = false;
    let (source, _) =
        crate::doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let mut infos = doc.pages.get_untracked().clone();
    // What a page's crop hides is in the file too, and searched without it.
    let hides = |b: &[[f64; 4]; 5]| {
        let (media, crop) = (b[0], b[1]);
        crop[0] > media[0] + 0.5
            || crop[1] > media[1] + 0.5
            || crop[2] < media[2] - 0.5
            || crop[3] < media[3] - 0.5
    };
    let boxes = with_document(doc.id, |d| d.page_boxes()).unwrap_or_default();
    let cropped: Vec<usize> = pages.iter().copied().filter(|&p| boxes.get(p).is_some_and(hides)).collect();
    let whole = if cropped.is_empty() { None } else { Some(crate::doc::WorkerCopy::of(doc.id)?) };
    let slot: Arc<Mutex<(FoundMarks, Vec<usize>)>> = Arc::default();
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let spec_work = spec.clone();
    jobs::run(
        "Finding text to redact…",
        move |ctx| {
            let mut bytes = bytes;
            if let Some(copy) = whole {
                let (mut session, id) = copy.open()?;
                let (which, spec) = (pdfcraft_engine::PageBox::Crop, pdfcraft_engine::BoxSpec::Remove);
                let uncrop = Edit::SetPageBox { pages: cropped, which, spec };
                session.apply(id, uncrop).map_err(|e| e.to_string())?;
                let open = session.get(id).ok_or("The document is no longer open")?;
                bytes = open.bytes.clone();
                infos = Arc::new(crate::doc::page_infos(open));
            }
            let mut renderer = PageRenderer::new(bytes, config);
            let total = pages.len().max(1);
            let mut found: FoundMarks = Vec::new();
            let mut unread: Vec<usize> = Vec::new();
            for (index, &page) in pages.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                ctx.progress(0.05 + 0.9 * index as f32 / total as f32);
                let out = renderer.render(RenderRequest {
                    page,
                    kind: RequestKind::Text,
                    scale: 1.0,
                    ..Default::default()
                });
                let Some(text) = out.text else {
                    unread.push(page);
                    continue;
                };
                if text.truncated {
                    unread.push(page);
                }
                let hits = match &spec_work {
                    SearchSpec::Phrase { text: needle, case_sensitive, whole_words } => {
                        text.find_opts(needle, *case_sensitive, *whole_words)
                    }
                    SearchSpec::Words { words, case_sensitive, whole_words } => words
                        .iter()
                        .flat_map(|word| text.find_opts(word, *case_sensitive, *whole_words))
                        .collect(),
                    SearchSpec::Pattern(pattern) => {
                        text.find_with(|chars| pdfcraft_engine::find_pattern(*pattern, chars))
                    }
                };
                let Some(info) = infos.get(page) else { continue };
                for hit in hits {
                    let quads: Vec<[f64; 8]> =
                        text.line_rects(hit).into_iter().map(|r| info.view_rect_to_quad(r)).collect();
                    if !quads.is_empty() {
                        found.push((page, quads));
                    }
                }
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let count = found.len();
            if let Ok(mut guard) = slot_work.lock() {
                *guard = (found, unread);
            }
            ctx.progress(1.0);
            Ok(jobs::Outcome::toast("", json!({ "matches": count })))
        },
        move |result| {
            result?;
            let (found, unread) = slot_finish.lock().map(|g| g.clone()).unwrap_or_default();
            let pages_unread: Vec<usize> = unread.iter().map(|p| p + 1).collect();
            if let Some(warning) = unread_warning(&unread) {
                toast::error(warning);
            }
            if found.is_empty() {
                toast::info("No matches were found to mark for redaction");
                return Ok(
                    json!({ "marked": 0, "pages_marked": [], "matches": 0, "pages_unread": pages_unread }),
                );
            }
            crate::doc::ensure_unchanged(doc.id, &source)?;
            let edits: Vec<Edit> =
                found.iter().map(|(page, quads)| mark_edit(*page, quads.clone(), None)).collect();
            let marked = edits.len();
            let mut marked_pages: Vec<usize> = found.iter().map(|(page, _)| page + 1).collect();
            marked_pages.sort_unstable();
            marked_pages.dedup();
            apply_mark_edits(doc, edits, "Find text and redact")?;
            toast::success(format!(
                "Marked {marked} {} for redaction",
                if marked == 1 { "match" } else { "matches" }
            ));
            Ok(json!({
                "marked": marked,
                "pages_marked": marked_pages,
                "marks_pending": pending_marks(doc),
                "pages_unread": pages_unread,
                "search": spec.json(),
            }))
        },
    )
}

/// The `redact.search` command: finds text or patterns on pages and marks
/// every match for redaction.
fn command_search(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let spec = parse_search_args(args)?;
    let Some(spec) = spec else {
        if command::from_automation() {
            return Err("Pass query, words or pattern to search and redact from automation".to_string());
        }
        let ui = ui();
        untrack(|| {
            batch(|| {
                ui.search_mode.set(SearchMode::Phrase);
                ui.search_text.set(String::new());
                ui.search_words.set(String::new());
                ui.search_pattern.set(0);
                ui.search_case.set(false);
                ui.search_whole.set(false);
                ui.search_status.set(String::new());
                ui.search_error.set(String::new());
                ui.search_open.set(true);
            });
        });
        return Ok(json!({ "prompted": true }));
    };
    let pages = {
        let infos = doc.pages.get_untracked();
        let current = doc.current.get_untracked();
        if let Some(value) = args.opt::<Value>("pages")? {
            crate::doc::parse_page_selection(&infos, current, &value)?
        } else if let Some(range) = args.opt::<String>("range")? {
            crate::doc::parse_page_range_text(&infos, &range)?
        } else {
            (0..infos.len()).collect()
        }
    };
    start_redact_search(ws, doc, spec, pages)
}

fn confirm_search_modal(ui: Ui, ws: Workspace) {
    let Some(doc) = ws.doc() else {
        ui.search_open.set(false);
        return;
    };
    let spec = match ui.search_mode.get_untracked() {
        SearchMode::Phrase => {
            let text = ui.search_text.get_untracked();
            if text.trim().is_empty() {
                ui.search_error.set("Type the text to find and redact".to_string());
                return;
            }
            SearchSpec::Phrase {
                text,
                case_sensitive: ui.search_case.get_untracked(),
                whole_words: ui.search_whole.get_untracked(),
            }
        }
        SearchMode::Words => {
            let words = pdfcraft_engine::redact_word_list(&ui.search_words.get_untracked());
            if words.is_empty() {
                ui.search_error.set("Type at least one word or phrase per line".to_string());
                return;
            }
            SearchSpec::Words {
                words,
                case_sensitive: ui.search_case.get_untracked(),
                whole_words: ui.search_whole.get_untracked(),
            }
        }
        SearchMode::Pattern => {
            let pattern = pdfcraft_engine::REDACT_PATTERNS
                .get(ui.search_pattern.get_untracked().min(pdfcraft_engine::REDACT_PATTERNS.len() - 1))
                .copied()
                .unwrap_or(RedactPattern::Phone);
            SearchSpec::Pattern(pattern)
        }
    };
    let pages: Vec<usize> = (0..doc.page_count()).collect();
    match start_redact_search(ws, doc, spec, pages) {
        Ok(_) => ui.search_open.set(false),
        Err(error) => ui.search_error.set(error),
    }
}

fn search_body(ui: Ui, ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let mode = ui.search_mode.get();
    let error = ui.search_error.get();
    let patterns: Vec<(usize, SharedString)> = pdfcraft_engine::REDACT_PATTERNS
        .iter()
        .enumerate()
        .map(|(i, p)| (i, SharedString::from(p.label())))
        .collect();
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Find text, words or patterns on every page and mark every match for redaction. Text in images isn't found; recognize text (OCR) first."),
        )
        .child(segmented(
            "redact-search-mode",
            ui.search_mode,
            [
                (SearchMode::Phrase, "Single word or phrase"),
                (SearchMode::Words, "Multiple words or phrases"),
                (SearchMode::Pattern, "Patterns"),
            ],
        ))
        .when(mode == SearchMode::Phrase, |d| {
            d.child(
                text_input(ui.search_text)
                    .key("redact-search-text")
                    .autofocus()
                    .text_size(t.scaled(13.))
                    .placeholder("Text to find"),
            )
        })
        .when(mode == SearchMode::Words, |d| {
            d.child(
                text_area(ui.search_words)
                    .key("redact-search-words")
                    .rows(4, 8)
                    .text_size(t.scaled(13.))
                    .placeholder("One word or phrase per line"),
            )
        })
        .when(mode == SearchMode::Pattern, |d| {
            d.child(select("redact-search-pattern", ui.search_pattern, patterns))
        })
        .when(mode != SearchMode::Pattern, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(checkbox("redact-search-case", ui.search_case, "Case-sensitive"))
                    .child(checkbox("redact-search-whole", ui.search_whole, "Whole words only")),
            )
        })
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("redact-search-cancel", "Close", Variant::Ghost).on_click(move |_, _, _| ui.search_open.set(false)))
                .child(button("redact-search-mark", "Mark all", Variant::Danger).on_click(move |_, _, _| confirm_search_modal(ui, ws))),
        )
}

/// Selects the Redact tool (or returns to Select when it is already active).
fn select_tool(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    crate::annot::cancel_draft();
    cancel_draft();
    let next = if view::tool() == Tool::Redact { Tool::Select } else { Tool::Redact };
    view::set_tool(next);
    let mut value = view::json(Some(doc));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("tool".into(), json!(next.as_str()));
        obj.insert("redact_tool".into(), json!(next == Tool::Redact));
        obj.insert("active".into(), json!(next == Tool::Redact));
        obj.insert("marks_pending".into(), json!(pending_marks(doc)));
    }
    Ok(value)
}

/// Registers the redaction commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("tool.redact", "Redact Tool")
            .category("Redact")
            .description("Drag rectangles on the page to mark areas for redaction")
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| select_tool(ws)),
    );
    command::register(
        Command::new("redact.mark", "Mark Area for Redaction")
            .category("Redact")
            .description("Mark a rectangle on a page for redaction")
            .hide_from_palette()
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points (top-left origin)"))
            .param(Param::string("overlay", "Text drawn on the box once applied").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_mark(ws, args)),
    );
    command::register(
        Command::new("redact.mark-selection", "Mark Selection for Redaction")
            .category("Redact")
            .description("Mark the selected text for redaction")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| command_mark_selection(ws)),
    );
    command::register(
        Command::new("redact.mark-matches", "Mark Find Matches for Redaction")
            .category("Redact")
            .description("Mark every current find match for redaction")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| command_mark_matches(ws)),
    );
    command::register(
        Command::new("redact.apply", "Apply Redactions…")
            .category("Redact")
            .description("Permanently remove the content under the redaction marks")
            .param(Param::json("pages", "Page numbers from 1 to apply only their marks").optional())
            .enabled_when(move || {
                ws.doc().is_some_and(|d| {
                    d.read_only.get().is_none() && (command::from_automation() || pending_marks(d) > 0)
                })
            })
            .run_with(move |args| command_apply(ws, args)),
    );
    command::register(
        Command::new("redact.clear", "Clear Redaction Marks")
            .category("Redact")
            .description("Remove every pending redaction mark without applying it")
            .enabled_when(move || {
                ws.doc().is_some_and(|d| {
                    d.read_only.get().is_none() && (command::from_automation() || pending_marks(d) > 0)
                })
            })
            .run_with(move |_| command_clear(ws)),
    );
    command::register(
        Command::new("redact.list", "List Redaction Marks")
            .category("Redact")
            .description("List the pending redaction marks as JSON")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| command_list(ws)),
    );
    command::register(
        Command::new("redact.pages", "Mark Page Range…")
            .category("Redact")
            .description("Mark whole pages for redaction with the current redaction properties")
            .param(
                Param::json("pages", "Pages as a range or JSON array (default: the shown page)").optional(),
            )
            .param(Param::json("page", "One page from 1 or label").optional())
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_pages(ws, args)),
    );
    command::register(
        Command::new("redact.search", "Find text and redact…")
            .category("Redact")
            .description("Find text, words or patterns on pages off the UI thread with progress and cancel, and mark every match for redaction")
            .param(Param::string("query", "Text to find and redact").optional())
            .param(Param::string("text", "Alias for query").optional())
            .param(Param::string("mode", "Search mode: phrase (default), words or pattern").optional())
            .param(Param::json("words", "Words or phrases, one per line as a string or as a JSON array").optional())
            .param(Param::string("pattern", "Pattern id or name: phone, email, credit-card, ssn, date or iban").optional())
            .param(Param::boolean("case_sensitive", "Match case").optional())
            .param(Param::boolean("whole_words", "Match whole words only").optional())
            .param(Param::json("pages", "Pages to search as a range or JSON array (default all)").optional())
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_search(ws, args)),
    );
    command::register(
        Command::new("redact.properties", "Redaction properties…")
            .category("Redact")
            .description("Read or set the look of new redaction marks: fill, outline, opacity, overlay text, font and alignment")
            .param(Param::json("fill", "Box fill colour as #rrggbb or [r,g,b], or none/null").optional())
            .param(Param::json("outline", "Outline colour of the pending mark").optional())
            .param(Param::number("opacity", "Opacity from 0.1 to 1").optional())
            .param(Param::string("overlay", "Overlay text drawn once applied").optional())
            .param(Param::string("font", "Overlay font: Helvetica, Times or Courier").optional())
            .param(Param::number("font_size", "Overlay font size (0 auto)").optional())
            .param(Param::number("size", "Alias for font_size").optional())
            .param(Param::json("font_color", "Overlay text colour").optional())
            .param(Param::json("color", "Alias for font_color").optional())
            .param(Param::string("align", "Overlay alignment: left, center or right").optional())
            .param(Param::boolean("repeat", "Repeat overlay text to fill the area").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let has_args = args.opt::<Value>("fill")?.is_some()
                    || args.opt::<Value>("outline")?.is_some()
                    || args.opt::<f64>("opacity")?.is_some()
                    || args.opt::<String>("overlay")?.is_some()
                    || args.opt::<String>("font")?.is_some()
                    || args.opt::<Value>("font_size")?.is_some()
                    || args.opt::<Value>("size")?.is_some()
                    || args.opt::<Value>("font_color")?.is_some()
                    || args.opt::<Value>("color")?.is_some()
                    || args.opt::<Value>("align")?.is_some()
                    || args.opt::<bool>("repeat")?.is_some();
                if !has_args {
                    if command::from_automation() {
                        return Ok(prefs().json());
                    }
                    open_prefs_modal();
                    let mut value = prefs().json();
                    if let Some(map) = value.as_object_mut() {
                        map.insert("prompted".into(), json!(true));
                    }
                    return Ok(value);
                }
                let updated = apply_pref_args(args, prefs())?;
                let value = updated.json();
                set_prefs(updated);
                let mut value = value;
                if let Some(map) = value.as_object_mut() {
                    map.insert("updated".into(), json!(true));
                }
                Ok(value)
            }),
    );
}

// ===========================================================================
// Confirmation modal
// ===========================================================================

fn open_confirm(doc: Doc, pages: Option<Vec<usize>>) {
    let ui = ui();
    PENDING_APPLY.with(|p| *p.borrow_mut() = Some(PendingApply { doc, pages }));
    untrack(|| {
        ui.confirm_error.set(String::new());
        ui.confirm_open.set(true);
    });
}

fn close_confirm() {
    let ui = ui();
    untrack(|| {
        ui.confirm_open.set(false);
        ui.confirm_error.set(String::new());
    });
    PENDING_APPLY.with(|p| *p.borrow_mut() = None);
}

fn confirm_apply() {
    // Kept until it succeeds, so pressing the button again after an error
    // tries again rather than closing the dialog as if it had worked.
    let Some((doc, pages)) = PENDING_APPLY.with(|p| p.borrow().as_ref().map(|p| (p.doc, p.pages.clone())))
    else {
        close_confirm();
        return;
    };
    match apply_redactions(doc, pages) {
        Ok(_) => close_confirm(),
        Err(error) => ui().confirm_error.set(error),
    }
}

/// The app-wide redaction confirmation modal, shown while it is open.
pub fn dialog(ws: Workspace) -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else {
        return div().into_any_element();
    };
    div()
        .child(crate::view::dialog(ui.confirm_open, "Apply Redactions", move || confirm_body(ui)))
        .child(crate::view::dialog(ui.props_open, "Redaction Tool Properties", move || props_body(ui)))
        .child(crate::view::dialog(ui.search_open, "Find text and redact", move || search_body(ui, ws)))
        .child(crate::view::dialog(ui.pages_open, "Mark Page Range", move || pages_body(ui, ws)))
        .into_any_element()
}

fn confirm_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.confirm_error.get();
    let count = PENDING_APPLY.with(|p| p.borrow().as_ref().map_or(0, |p| pending_marks(p.doc)));
    div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(format!("Apply {count} redaction {}?", if count == 1 { "mark" } else { "marks" })),
        )
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("The content under the marks is permanently removed when you apply them. This cannot be undone after you save the document."),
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
                    button("redact-confirm-cancel", "Cancel", Variant::Ghost)
                        .on_click(|_, _, _| close_confirm()),
                )
                .child(
                    button("redact-confirm-apply", "Apply Redactions", Variant::Danger)
                        .on_click(|_, _, _| confirm_apply()),
                ),
        )
}

// ===========================================================================
// Toolbar and painting
// ===========================================================================

/// The redaction toolbar shown above the page view while the Redact tool is
/// active.
pub fn toolbar(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let marks = doc.annotations.get().iter().filter(|a| a.subtype == "Redact").count();
            div()
                .id("redact-toolbar")
                .debug_selector(|| "redact-toolbar".into())
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .h(px(crate::view::TOOL_ROW_HEIGHT))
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
                        .gap_1p5()
                        .px_1()
                        .text_size(t.scaled(12.))
                        .text_color(t.danger)
                        .child(icon(Icon::Eraser))
                        .child("Redact"),
                )
                .child(
                    div()
                        .px_1()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child("Drag on the page to mark an area"),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("redact-mark-count")
                        .debug_selector(|| "redact-mark-count".into())
                        .px_1()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child(format!("{marks} {}", if marks == 1 { "mark" } else { "marks" })),
                )
                .child(
                    button("redact-mark-selection", "Mark Selection", Variant::Ghost)
                        .on_click(|_, _, _| command::trigger("redact.mark-selection", Args::new())),
                )
                .child(
                    button("redact-mark-matches", "Mark Find Matches", Variant::Ghost)
                        .on_click(|_, _, _| command::trigger("redact.mark-matches", Args::new())),
                )
                .child(
                    button("redact-clear", "Clear", Variant::Ghost)
                        .on_click(|_, _, _| command::trigger("redact.clear", Args::new())),
                )
                .child(
                    button("redact-apply", "Apply Redactions…", Variant::Danger)
                        .on_click(|_, _, _| command::trigger("redact.apply", Args::new())),
                )
        }
    })
    .key(("redact-toolbar", doc.id.0 as usize))
}

/// Paints the live redaction-area rectangle preview on a page.
pub fn paint_draft(
    window: &mut Window,
    doc: Doc,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
) {
    let draft = DRAFT.with(|d| d.borrow().as_ref().map(|d| (d.doc, d.page, d.start, d.end)));
    let Some((draft_doc, draft_page, start, end)) = draft else { return };
    if draft_doc != doc.id || draft_page != page {
        return;
    }
    let rect = [start[0].min(end[0]), start[1].min(end[1]), start[0].max(end[0]), start[1].max(end[1])];
    let rotated = viewer::rotate_rect(rect, info.width, info.height, rotation);
    let x = f32::from(page_bounds.origin.x) + rotated[0] * zoom;
    let y = f32::from(page_bounds.origin.y) + rotated[1] * zoom;
    let w = (rotated[2] - rotated[0]) * zoom;
    let h = (rotated[3] - rotated[1]) * zoom;
    if w <= 0. || h <= 0. {
        return;
    }
    let color = mark_color();
    let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    window.paint_quad(fill(bounds, Hsla { a: 0.14, ..color }).border_widths(px(1.5)).border_color(color));
}

/// Paints a red outline over every pending redaction mark on `page`.
pub fn paint_marks(
    window: &mut Window,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    annotations: &[AnnotInfo],
) {
    let color = mark_color();
    for a in annotations.iter().filter(|a| a.page == page && a.subtype == "Redact") {
        let rects: Vec<[f32; 4]> = if a.quads.is_empty() {
            vec![viewer::rotate_rect(
                crate::annot::annotation_view_rect(a, info),
                info.width,
                info.height,
                rotation,
            )]
        } else {
            a.quads
                .iter()
                .map(|q| {
                    let mut min = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
                    for i in 0..4 {
                        let [vx, vy] = info.user_to_view(q[2 * i], q[2 * i + 1]);
                        let (rx, ry) = viewer::rotate_point(vx, vy, info.width, info.height, rotation);
                        min[0] = min[0].min(rx);
                        min[1] = min[1].min(ry);
                        min[2] = min[2].max(rx);
                        min[3] = min[3].max(ry);
                    }
                    min
                })
                .collect()
        };
        for rect in rects {
            let w = (rect[2] - rect[0]) * zoom;
            let h = (rect[3] - rect[1]) * zoom;
            if w <= 0. || h <= 0. {
                continue;
            }
            let x = f32::from(page_bounds.origin.x) + rect[0] * zoom;
            let y = f32::from(page_bounds.origin.y) + rect[1] * zoom;
            let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
            window.paint_quad(
                fill(bounds, Hsla { a: 0.0, ..color }).border_widths(px(1.5)).border_color(color),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_a_search_could_not_read_are_named() {
        assert_eq!(unread_warning(&[]), None);
        assert!(unread_warning(&[2]).unwrap().starts_with("Page 3 couldn't"));
        assert!(unread_warning(&[0, 4]).unwrap().starts_with("Pages 1, 5 couldn't"));
        let many: Vec<usize> = (0..12).collect();
        assert!(unread_warning(&many).unwrap().contains("10 and 2 more"));
    }
}
