//! Fill & Sign: typing text, placing marks and dates, and drawing or typing
//! a reusable signature and initials.
//!
//! Every placement is an engine annotation added through [`Doc::apply`], so
//! it is undoable and movable like any comment. Saved signatures live in the
//! app's data folder (`<data>/quire/signatures.json`) and are reused across
//! documents and sessions. All user actions are commands; the `sign.fill.*`
//! commands also accept placement arguments for automation.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;

use pdfcraft_engine::{
    BorderShape, Edit, FillMark, MAX_SIGNATURE_CHARS, NewAnnotation, Rgb, Shape, Style, script_missing,
    script_outline, text_box_at, typed_signature_shape,
};
use pdfcraft_fonts::shaped_text;
use ripplet::command::{self, Command, CommandResult};
use ripplet::gpui::{
    Bounds, FillOptions, FillRule, Hsla, LineCap, LineJoin, MouseButton, PathBuilder, PathStyle, Pixels,
    StrokeOptions, Window, canvas, fill, hsla, point, px, size,
};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::annot;
use crate::doc::{self, Doc, PageInfo, Workspace};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// Aspect ratio of the drawing pad: its height in units of its width, as
/// the engine's PDF stroke space uses it.
const PAD_ASPECT: f64 = 150.0 / 460.0;
/// Default font size of Fill & Sign text and dates, in points.
const TEXT_SIZE: f64 = 10.0;
/// Width cap of placed signatures and initials, in points.
const SIGNATURE_WIDTH: f64 = 150.0;

/// A saved signature or initials: either freehand strokes drawn on the pad
/// (normalised to 0–1, x right and y down) or text in the script face.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedSignature {
    Drawn { strokes: Vec<Vec<[f32; 2]>> },
    Typed { text: String },
}

impl SavedSignature {
    /// The saved value as automation JSON.
    pub fn json(&self) -> Value {
        match self {
            SavedSignature::Drawn { strokes } => json!({
                "kind": "drawn",
                "strokes": strokes,
            }),
            SavedSignature::Typed { text } => json!({
                "kind": "typed",
                "text": text,
            }),
        }
    }
}

/// The two saved slots, as written to the app data file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedSlots {
    #[serde(default)]
    signature: Option<SavedSignature>,
    #[serde(default)]
    initials: Option<SavedSignature>,
}

/// A Fill & Sign tool, in toolbar order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FillTool {
    Text,
    Check,
    Cross,
    Dot,
    Line,
    Date,
    Signature,
    Initials,
}

impl FillTool {
    /// Every Fill & Sign tool, in toolbar order.
    pub const ALL: [FillTool; 8] = [
        FillTool::Text,
        FillTool::Check,
        FillTool::Cross,
        FillTool::Dot,
        FillTool::Line,
        FillTool::Date,
        FillTool::Signature,
        FillTool::Initials,
    ];

    /// The stable name used in automation and persistence.
    pub fn as_str(self) -> &'static str {
        match self {
            FillTool::Text => "text",
            FillTool::Check => "check",
            FillTool::Cross => "cross",
            FillTool::Dot => "dot",
            FillTool::Line => "line",
            FillTool::Date => "date",
            FillTool::Signature => "signature",
            FillTool::Initials => "initials",
        }
    }

    /// The command id that selects (or places) this tool.
    pub fn command_id(self) -> &'static str {
        match self {
            FillTool::Text => "sign.fill.text",
            FillTool::Check => "sign.fill.check",
            FillTool::Cross => "sign.fill.cross",
            FillTool::Dot => "sign.fill.dot",
            FillTool::Line => "sign.fill.line",
            FillTool::Date => "sign.fill.date",
            FillTool::Signature => "sign.fill.signature",
            FillTool::Initials => "sign.fill.initials",
        }
    }

    /// The command's human label, matching the command registry.
    pub fn command_label(self) -> &'static str {
        match self {
            FillTool::Text => "Fill & Sign: add text",
            FillTool::Check => "Fill & Sign: checkmark",
            FillTool::Cross => "Fill & Sign: cross",
            FillTool::Dot => "Fill & Sign: dot",
            FillTool::Line => "Fill & Sign: line",
            FillTool::Date => "Fill & Sign: date",
            FillTool::Signature => "Fill & Sign: sign",
            FillTool::Initials => "Fill & Sign: initials",
        }
    }

    /// The short label shown in the toolbar and pickers.
    pub fn label(self) -> &'static str {
        match self {
            FillTool::Text => "Add text",
            FillTool::Check => "Checkmark",
            FillTool::Cross => "Cross",
            FillTool::Dot => "Dot",
            FillTool::Line => "Line",
            FillTool::Date => "Date",
            FillTool::Signature => "Signature",
            FillTool::Initials => "Initials",
        }
    }

    /// Parses a tool name (case-insensitive).
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "text" | "add-text" => Some(FillTool::Text),
            "check" | "checkmark" | "check-mark" => Some(FillTool::Check),
            "cross" | "x" => Some(FillTool::Cross),
            "dot" => Some(FillTool::Dot),
            "line" => Some(FillTool::Line),
            "date" => Some(FillTool::Date),
            "signature" | "sign" => Some(FillTool::Signature),
            "initials" => Some(FillTool::Initials),
            _ => None,
        }
    }

    fn icon(self) -> Icon {
        match self {
            FillTool::Text => Icon::Type,
            FillTool::Check => Icon::Check,
            FillTool::Cross => Icon::X,
            FillTool::Dot => Icon::CircleDot,
            FillTool::Line => Icon::Minus,
            FillTool::Date => Icon::Calendar,
            FillTool::Signature => Icon::Signature,
            FillTool::Initials => Icon::PenLine,
        }
    }

    fn mark(self) -> Option<FillMark> {
        match self {
            FillTool::Check => Some(FillMark::Check),
            FillTool::Cross => Some(FillMark::Cross),
            FillTool::Dot => Some(FillMark::Dot),
            FillTool::Line => Some(FillMark::Line),
            _ => None,
        }
    }
}

/// The signature pad's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SigTab {
    Draw,
    Type,
}

#[derive(Clone, Copy)]
struct Ui {
    tool: Signal<FillTool>,
    /// Default properties of newly placed text and dates.
    text_size: Signal<f64>,
    text_color: Signal<Hsla>,
    text_border: Signal<f64>,
    color_open: Signal<bool>,
    /// The in-place text box being typed on the page.
    text_open: Signal<bool>,
    text_draft: Signal<String>,
    text_page: Signal<usize>,
    text_at: Signal<[f32; 2]>,
    text_serial: Signal<u64>,
    signature: Signal<Option<SavedSignature>>,
    initials: Signal<Option<SavedSignature>>,
    dialog_open: Signal<bool>,
    dialog_initials: Signal<bool>,
    dialog_editing: Signal<bool>,
    dialog_tab: Signal<SigTab>,
    dialog_text: Signal<String>,
    dialog_strokes: Signal<Vec<Vec<[f32; 2]>>>,
    dialog_error: Signal<String>,
}

thread_local! {
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// The document the open text box belongs to.
    static TEXT_DOC: RefCell<Option<Doc>> = const { RefCell::new(None) };
}

fn signatures_path() -> Option<PathBuf> {
    Some(crate::data_dir()?.join("signatures.json"))
}

fn load_slots() -> SavedSlots {
    let Some(path) = signatures_path() else { return SavedSlots::default() };
    let Ok(bytes) = std::fs::read(&path) else { return SavedSlots::default() };
    let Ok(mut slots) = serde_json::from_slice::<SavedSlots>(&bytes) else {
        return SavedSlots::default();
    };
    slots.signature = slots.signature.and_then(sanitize_saved);
    slots.initials = slots.initials.and_then(sanitize_saved);
    slots
}

fn write_slots(slots: &SavedSlots) -> Result<(), String> {
    let path = signatures_path().ok_or_else(|| "Couldn't find the app data folder".to_string())?;
    let dir = path.parent().ok_or_else(|| "Couldn't find the app data folder".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let bytes = serde_json::to_vec_pretty(slots).map_err(|e| format!("Couldn't save signatures: {e}"))?;
    crate::doc::write_atomically(&path, &bytes)
}

fn sanitize_saved(sig: SavedSignature) -> Option<SavedSignature> {
    match sig {
        SavedSignature::Drawn { strokes } => {
            let strokes = clean_strokes(strokes);
            (!strokes.is_empty()).then_some(SavedSignature::Drawn { strokes })
        }
        SavedSignature::Typed { text } => {
            let text = text.trim().to_string();
            if text.is_empty()
                || text.chars().count() > MAX_SIGNATURE_CHARS
                || script_missing(&text).is_some()
            {
                None
            } else {
                Some(SavedSignature::Typed { text })
            }
        }
    }
}

fn clean_strokes(strokes: Vec<Vec<[f32; 2]>>) -> Vec<Vec<[f32; 2]>> {
    strokes
        .into_iter()
        .filter_map(|stroke| {
            let points: Vec<[f32; 2]> = stroke
                .into_iter()
                .filter_map(|p| {
                    (p[0].is_finite() && p[1].is_finite())
                        .then_some([p[0].clamp(0.0, 1.0), p[1].clamp(0.0, 1.0)])
                })
                .collect();
            (!points.is_empty()).then_some(points)
        })
        .collect()
}

/// Creates the Fill & Sign signals and loads saved signatures. Call once in
/// the app's setup before opening documents.
pub fn init() {
    let slots = load_slots();
    let ui = Ui {
        tool: signal(FillTool::Signature),
        text_size: signal(TEXT_SIZE),
        text_color: signal(hsla(0.0, 0.0, 0.05, 1.0)),
        text_border: signal(0.0),
        color_open: signal(false),
        text_open: signal(false),
        text_draft: signal(String::new()),
        text_page: signal(0),
        text_at: signal([0.0, 0.0]),
        text_serial: signal(0u64),
        signature: signal(slots.signature),
        initials: signal(slots.initials),
        dialog_open: signal(false),
        dialog_initials: signal(false),
        dialog_editing: signal(false),
        dialog_tab: signal(SigTab::Draw),
        dialog_text: signal(String::new()),
        dialog_strokes: signal(Vec::new()),
        dialog_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("fillsign::init was not called"))
}

/// The active Fill & Sign tool.
pub fn active_tool() -> FillTool {
    ui().tool.get_untracked()
}

/// Closes the text box when another tool or document takes over. Its text is
/// put on the page first, as clicking away does. Text that can't be (the
/// document became read-only) isn't thrown away: the box stays open, and this
/// returns false.
pub fn leave_tool() -> bool {
    let Some(ui) = try_ui() else { return true };
    if let Some(doc) = TEXT_DOC.with(|d| *d.borrow())
        && doc::with_document(doc.id, |_| ()).is_some()
        && let Err(err) = untrack(|| commit_text(doc))
    {
        toast::error(format!("{err}. The text is still open; Escape drops it."));
        return false;
    }
    close_text_edit(&ui);
    true
}

/// Whether another page tool may take over. A box still open in a document
/// that isn't shown waits there.
pub fn may_leave() -> bool {
    let owner = TEXT_DOC.with(|d| d.borrow().map(|d| d.id));
    let shown = WORKSPACE.with(|w| w.borrow().map(|ws| ws.active.get_untracked()));
    let waits_elsewhere = owner.is_some_and(|o| shown.is_some_and(|s| s != Some(o)));
    waits_elsewhere || leave_tool()
}

/// Whether the open text box belongs to `doc`.
fn text_box_is_in(doc: Doc) -> bool {
    TEXT_DOC.with(|d| d.borrow().is_some_and(|d| d.id == doc.id))
}

/// Closes the open text box when the active document changes or closes.
pub fn watch_active(ws: Workspace) {
    WORKSPACE.with(|w| *w.borrow_mut() = Some(ws));
    effect(move || {
        let active = ws.active.get();
        let Some(owner) = TEXT_DOC.with(|d| d.borrow().map(|d| d.id)) else { return };
        if Some(owner) != active {
            leave_tool();
        } else if view::tool() != Tool::FillSign {
            // Back at text that couldn't be placed: go on editing it.
            untrack(|| view::set_tool(Tool::FillSign));
        }
    });
}

fn close_text_edit(ui: &Ui) {
    TEXT_DOC.with(|d| *d.borrow_mut() = None);
    untrack(|| {
        ui.text_open.set(false);
        ui.text_draft.set(String::new());
    });
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// `at` in displayed-page points (top-left origin) to PDF user space.
fn view_point_to_user(info: &PageInfo, p: [f64; 2]) -> [f64; 2] {
    info.view_to_user_f64(p[0], p[1])
}

/// The linear part of the page's display orientation matrix.
fn rotation_matrix(rotation: i64) -> [f64; 4] {
    match rotation.rem_euclid(360) {
        90 => [0.0, 1.0, -1.0, 0.0],
        180 => [-1.0, 0.0, 0.0, -1.0],
        270 => [0.0, -1.0, 1.0, 0.0],
        _ => [1.0, 0.0, 0.0, 1.0],
    }
}

/// A pad point (x right, y down, 0–1) in PDF's upward y in pad-width units.
fn pdf_stroke_point([x, y]: [f32; 2]) -> [f64; 2] {
    [f64::from(x), f64::from(1.0 - y) * PAD_ASPECT]
}

fn annotation_edit(page: usize, shape: Shape, contents: &str, author: &str) -> Edit {
    let style = Style::default_for(&shape);
    Edit::AddAnnotation(NewAnnotation {
        page,
        shape,
        style,
        contents: contents.to_string(),
        author: author.to_string(),
    })
}

/// How Fill & Sign text and dates look: font size, colour and border.
#[derive(Clone, Copy)]
struct TextLook {
    size: f64,
    color: Rgb,
    border: f64,
    border_color: Option<Rgb>,
    border_shape: BorderShape,
}

fn typewriter_edit(
    page: usize,
    info: &PageInfo,
    at: [f64; 2],
    text: &str,
    look: TextLook,
    author: &str,
) -> Result<Edit, String> {
    let TextLook { size, color, border, border_color, border_shape } = look;
    let min_width = if border > 0.0 && border_shape == BorderShape::Circle { 0.0 } else { 20.0 };
    let longest =
        text.lines().map(|line| pdfcraft_engine::annot_text::text_width(line, size)).fold(0.0_f64, f64::max);
    let width = (longest + 8.0).clamp(min_width, 600.0);
    let rows = pdfcraft_engine::annot_text::wrap(text, size, width - 4.0).len().max(1);
    let height = rows as f64 * size * 1.2 + 6.0;
    let rect = text_box_at(i64::from(info.rotation), at, width, height)
        .ok_or_else(|| "The text position is not valid".to_string())?;
    let shape = Shape::Typewriter {
        rect: [rect[0] - border, rect[1] - border, rect[2] + border, rect[3] + border],
        font_size: size,
    };
    let mut style = Style::default_for(&shape);
    style.color = color;
    style.width = border;
    style.border_color = if border > 0.0 { border_color } else { None };
    style.border_shape = if border > 0.0 { border_shape } else { BorderShape::Rectangle };
    Ok(Edit::AddAnnotation(NewAnnotation {
        page,
        shape,
        style,
        contents: text.to_string(),
        author: author.to_string(),
    }))
}

/// A drawn signature with its left edge at `at`, 150 pt wide, upright as the
/// page displays it.
fn drawn_signature_edit(
    page: usize,
    at: [f64; 2],
    strokes: &[Vec<[f32; 2]>],
    rotation: i64,
    author: &str,
) -> Option<Edit> {
    let width = SIGNATURE_WIDTH;
    let points: Vec<[f64; 2]> = strokes.iter().flatten().copied().map(pdf_stroke_point).collect();
    let first = *points.first()?;
    let (min_y, max_y) =
        points.iter().skip(1).fold((first[1], first[1]), |(lo, hi), p| (lo.min(p[1]), hi.max(p[1])));
    let center_y = (min_y + max_y) / 2.0;
    // Not with the pad's empty margin: it goes where the click was.
    let left = points.iter().map(|p| p[0]).fold(first[0], f64::min);
    let [a, b, c, d] = rotation_matrix(rotation);
    let out: Vec<Vec<[f64; 2]>> = strokes
        .iter()
        .filter(|stroke| !stroke.is_empty())
        .map(|stroke| {
            stroke
                .iter()
                .map(|point| {
                    let [x, y] = pdf_stroke_point(*point);
                    let dx = (x - left) * width;
                    let dy = (y - center_y) * width;
                    [at[0] + a * dx + c * dy, at[1] + b * dx + d * dy]
                })
                .collect()
        })
        .collect();
    (!out.is_empty()).then(|| annotation_edit(page, Shape::Signature { strokes: out }, "", author))
}

/// Typed signature or initials with its left edge at `at`, upright as the
/// page displays it, capped at the drawn signature's width.
fn typed_signature_edit(
    page: usize,
    at: [f64; 2],
    text: &str,
    initials: bool,
    rotation: i64,
    author: &str,
) -> Result<Edit, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("The signature text is empty".to_string());
    }
    if text.chars().count() > MAX_SIGNATURE_CHARS {
        return Err(format!("The signature can have at most {MAX_SIGNATURE_CHARS} characters"));
    }
    if let Some(c) = script_missing(text) {
        return Err(format!(
            "The signature font can't draw \"{}\" (U+{:04X}); use Latin, Cyrillic or Greek letters, or type fewer characters",
            c.escape_debug(),
            u32::from(c)
        ));
    }
    let outline = script_outline(text);
    let [left, bottom, right, top] = outline.bounds();
    let span_y = (top - bottom).max(0.1);
    let span_x = right - left;
    if outline.contours.is_empty() || span_x <= 0.01 {
        return Err("The signature text has nothing to draw".to_string());
    }
    let base_height: f64 = if initials { 24.0 } else { 32.0 };
    let height = base_height.min(SIGNATURE_WIDTH * span_y / span_x);
    let shape = typed_signature_shape(at, text, height, rotation)
        .ok_or_else(|| "The signature text has nothing to draw".to_string())?;
    Ok(annotation_edit(page, shape, "", author))
}

fn signature_edit(
    page: usize,
    info: &PageInfo,
    at: [f64; 2],
    sig: &SavedSignature,
    initials: bool,
    author: &str,
) -> Result<Edit, String> {
    let rotation = i64::from(info.rotation);
    match sig {
        SavedSignature::Drawn { strokes } => {
            let strokes = clean_strokes(strokes.clone());
            drawn_signature_edit(page, at, &strokes, rotation, author)
                .ok_or_else(|| "The signature has no strokes to place".to_string())
        }
        SavedSignature::Typed { text } => typed_signature_edit(page, at, text, initials, rotation, author),
    }
}

fn apply_added(doc: Doc, page: usize, edit: Edit) -> Result<Value, String> {
    let before: HashSet<(usize, usize)> = doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
    doc.apply(edit)?;
    let added = doc
        .annotations
        .get_untracked()
        .iter()
        .filter(|a| a.page == page && !before.contains(&a.key()))
        .max_by_key(|a| a.index)
        .map(|a| a.key());
    if let Some(key) = added {
        doc.selected_annot.set(Some(key));
    }
    match annot::added_result(doc, page, &before)? {
        Some(value) => Ok(value),
        None => Ok(json!({ "added": true, "page": page + 1 })),
    }
}

// ===========================================================================
// Placement and text box
// ===========================================================================

/// Adds the active tool's item at a click on `page` (view-space point after
/// the page's own `/Rotate`). Text opens the in-place type box; other tools
/// place immediately.
pub fn page_clicked(
    doc: Doc,
    page: usize,
    info: &PageInfo,
    view_pt: [f32; 2],
) -> Result<Option<Value>, String> {
    ensure_editable(doc)?;
    let ui = ui();
    let tool = ui.tool.get_untracked();
    let author = annot::author();
    match tool {
        FillTool::Text => {
            if ui.text_open.get_untracked() {
                if let Some(other) = TEXT_DOC.with(|d| *d.borrow()).filter(|d| d.id != doc.id) {
                    let name = other.name.get_untracked();
                    return Err(format!("Finish the text in {name} first, or press Escape there to drop it"));
                }
                commit_text(doc)?;
            }
            doc.selected_annot.set(None);
            let size = ui.text_size.get_untracked() as f32;
            let top = [view_pt[0].clamp(0.0, info.width), (view_pt[1] - size * 0.6).clamp(0.0, info.height)];
            TEXT_DOC.with(|d| *d.borrow_mut() = Some(doc));
            untrack(|| {
                ui.text_page.set(page);
                ui.text_at.set(top);
                ui.text_draft.set(String::new());
                ui.text_serial.update(|n| *n += 1);
            });
            ui.text_open.set(true);
            Ok(Some(json!({
                "prompted": true,
                "type": "text",
                "tool": tool.as_str(),
                "page": page + 1,
            })))
        }
        FillTool::Date => {
            if ui.text_open.get_untracked() {
                commit_text(doc)?;
            }
            let text = doc::with_session(|s| s.today_text_for_pdf(None, None))?;
            let size = ui.text_size.get_untracked();
            let at_view = [
                f64::from(view_pt[0].clamp(0.0, info.width)),
                f64::from((view_pt[1] - (size as f32 * 0.6)).clamp(0.0, info.height)),
            ];
            let at = view_point_to_user(info, at_view);
            let look = TextLook {
                size,
                color: annot::hsla_to_rgb(ui.text_color.get_untracked()),
                border: ui.text_border.get_untracked(),
                border_color: None,
                border_shape: BorderShape::Rectangle,
            };
            let edit = typewriter_edit(page, info, at, &text, look, &author)?;
            apply_added(doc, page, edit).map(Some)
        }
        FillTool::Signature | FillTool::Initials => {
            let initials = tool == FillTool::Initials;
            let saved = if initials { ui.initials.get_untracked() } else { ui.signature.get_untracked() };
            let Some(sig) = saved else {
                open_signature_dialog(initials, false);
                return Ok(Some(json!({
                    "prompted": true,
                    "signature_missing": true,
                    "initials": initials,
                })));
            };
            let at = view_point_to_user(info, [f64::from(view_pt[0]), f64::from(view_pt[1])]);
            let edit = signature_edit(page, info, at, &sig, initials, &author)?;
            apply_added(doc, page, edit).map(Some)
        }
        mark => {
            let Some(mark) = mark.mark() else {
                return Ok(None);
            };
            let at = view_point_to_user(info, [f64::from(view_pt[0]), f64::from(view_pt[1])]);
            let rect = mark.rect_at(at, i64::from(info.rotation));
            let edit = annotation_edit(page, Shape::Mark { rect, mark }, "", &author);
            apply_added(doc, page, edit).map(Some)
        }
    }
}

/// Commits the open text box when the page background is clicked.
pub fn click_off_page(doc: Doc) -> Result<Option<Value>, String> {
    let ui = ui();
    if ui.text_open.get_untracked() && text_box_is_in(doc) { commit_text(doc) } else { Ok(None) }
}

/// Whether the open text box holds text that isn't on the page yet (tracked).
pub fn has_open_text(doc: Doc) -> bool {
    try_ui().is_some_and(|ui| {
        ui.text_open.get() && text_box_is_in(doc) && ui.text_draft.with(|text| !text.trim().is_empty())
    })
}

/// The edit that puts `draft` where the open text box is.
fn box_edit(ui: Ui, doc: Doc, draft: &str) -> Result<Edit, String> {
    let page = ui.text_page.get_untracked();
    let info = doc
        .pages
        .get_untracked()
        .get(page)
        .cloned()
        .ok_or_else(|| "The page no longer exists".to_string())?;
    let at_view = ui.text_at.get_untracked();
    let at = view_point_to_user(&info, [f64::from(at_view[0]), f64::from(at_view[1])]);
    let look = TextLook {
        size: ui.text_size.get_untracked(),
        color: annot::hsla_to_rgb(ui.text_color.get_untracked()),
        border: ui.text_border.get_untracked(),
        border_color: None,
        border_shape: BorderShape::Rectangle,
    };
    typewriter_edit(page, &info, at, draft, look, &annot::author())
}

/// What applying the open text box would do to `doc`, for a backup.
pub fn draft_edit(doc: Doc) -> Option<Edit> {
    let ui = try_ui().filter(|_| untrack(|| has_open_text(doc)))?;
    box_edit(ui, doc, &ui.text_draft.get_untracked()).ok()
}

/// Commits the open text box into a typewriter annotation. An empty box is
/// simply closed. On an engine refusal the draft stays open for retry.
pub fn commit_text(doc: Doc) -> Result<Option<Value>, String> {
    let Some(ui) = try_ui() else { return Ok(None) };
    if !ui.text_open.get_untracked() || !text_box_is_in(doc) {
        return Ok(None);
    }
    ensure_editable(doc)?;
    let draft = ui.text_draft.get_untracked();
    if draft.trim().is_empty() {
        close_text_edit(&ui);
        return Ok(None);
    }
    let page = ui.text_page.get_untracked();
    let edit = box_edit(ui, doc, &draft)?;
    let before: HashSet<(usize, usize)> = doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
    doc.apply(edit)?;
    if let Some(a) = doc
        .annotations
        .get_untracked()
        .iter()
        .filter(|a| a.page == page && !before.contains(&a.key()))
        .max_by_key(|a| a.index)
    {
        doc.selected_annot.set(Some(a.key()));
    }
    close_text_edit(&ui);
    if !crate::font_files::is_open()
        && let Some(c) = shaped_text::first_undrawable(&draft)
    {
        toast::info(format!("PDF's standard fonts have no \"{c}\", so it shows as ? on the page"));
    }
    match annot::added_result(doc, page, &before)? {
        Some(value) => Ok(Some(value)),
        None => Ok(Some(json!({ "added": true, "page": page + 1 }))),
    }
}

// ===========================================================================
// Signature dialog
// ===========================================================================

/// Opens the signature pad for the signature or initials slot. `editing`
/// changes the title to Change when a slot already holds something.
pub fn open_signature_dialog(initials: bool, editing: bool) {
    let ui = ui();
    let slot = if initials { ui.initials.get_untracked() } else { ui.signature.get_untracked() };
    let (tab, text, strokes) = match &slot {
        Some(SavedSignature::Typed { text }) => (SigTab::Type, text.clone(), Vec::new()),
        Some(SavedSignature::Drawn { strokes }) => (SigTab::Draw, String::new(), strokes.clone()),
        None => (SigTab::Draw, String::new(), Vec::new()),
    };
    untrack(|| {
        ui.dialog_initials.set(initials);
        ui.dialog_editing.set(editing);
        ui.dialog_tab.set(tab);
        ui.dialog_text.set(text);
        ui.dialog_strokes.set(strokes);
        ui.dialog_error.set(String::new());
    });
    ui.dialog_open.set(true);
}

fn close_dialog(ui: Ui) {
    untrack(|| {
        ui.dialog_open.set(false);
        ui.dialog_text.set(String::new());
        ui.dialog_strokes.set(Vec::new());
        ui.dialog_error.set(String::new());
    });
}

fn store_slot(initials: bool, value: Option<SavedSignature>) -> Result<(), String> {
    let ui = ui();
    let value = value.and_then(sanitize_saved);
    let mut slots =
        SavedSlots { signature: ui.signature.get_untracked(), initials: ui.initials.get_untracked() };
    if initials {
        slots.initials = value.clone();
    } else {
        slots.signature = value.clone();
    }
    write_slots(&slots)?;
    if initials {
        ui.initials.set(value);
    } else {
        ui.signature.set(value);
    }
    Ok(())
}

fn apply_dialog(ui: Ui) {
    let saved = match ui.dialog_tab.get_untracked() {
        SigTab::Draw => {
            let strokes = clean_strokes(ui.dialog_strokes.get_untracked());
            if strokes.is_empty() {
                ui.dialog_error.set("Draw your signature first.".to_string());
                return;
            }
            SavedSignature::Drawn { strokes }
        }
        SigTab::Type => {
            let text = ui.dialog_text.get_untracked().trim().to_string();
            if text.is_empty() {
                ui.dialog_error.set("Type your signature first.".to_string());
                return;
            }
            if text.chars().count() > MAX_SIGNATURE_CHARS {
                ui.dialog_error
                    .set(format!("The signature can have at most {MAX_SIGNATURE_CHARS} characters"));
                return;
            }
            if let Some(c) = script_missing(&text) {
                ui.dialog_error.set(format!(
                    "The signature font can't draw \"{}\" (U+{:04X}); use Latin, Cyrillic or Greek letters",
                    c.escape_debug(),
                    u32::from(c)
                ));
                return;
            }
            SavedSignature::Typed { text }
        }
    };
    let initials = ui.dialog_initials.get_untracked();
    match store_slot(initials, Some(saved)) {
        Ok(()) => {
            close_dialog(ui);
            leave_tool();
            ui.tool.set(if initials { FillTool::Initials } else { FillTool::Signature });
            view::set_tool(Tool::FillSign);
            toast::success(if initials { "Initials saved" } else { "Signature saved" });
        }
        Err(e) => {
            ui.dialog_error.set(e);
        }
    }
}

/// The app-wide signature pad modal, shown while it is open.
pub fn dialog() -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else {
        return div().into_any_element();
    };
    let initials = ui.dialog_initials.get();
    let editing = ui.dialog_editing.get();
    let title = match (initials, editing) {
        (false, false) => "Add Signature",
        (false, true) => "Change Signature",
        (true, false) => "Add Initials",
        (true, true) => "Change Initials",
    };
    crate::view::dialog(ui.dialog_open, title, move || signature_dialog_body(ui)).into_any_element()
}

fn signature_dialog_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let tab = ui.dialog_tab.get();
    let error = ui.dialog_error.get();
    let pane: AnyElement = match tab {
        SigTab::Draw => draw_pane(ui).into_any_element(),
        SigTab::Type => type_pane(ui).into_any_element(),
    };
    div()
        .w(px(460.))
        .flex()
        .flex_col()
        .gap_3()
        .child(tab_bar("signature-tabs", ui.dialog_tab, [(SigTab::Draw, "Draw"), (SigTab::Type, "Type")]))
        .child(pane)
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("signature-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| close_dialog(ui)),
                )
                .child(
                    button("signature-apply", "Apply", Variant::Primary)
                        .on_click(move |_, _, _| apply_dialog(ui)),
                ),
        )
}

fn draw_pane(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let strokes = ui.dialog_strokes.get();
    let empty = strokes.is_empty();
    let pad_strokes = strokes.clone();
    let ink = hsla(0.0, 0.0, 0.12, 1.0);
    let pad = drag_area("signature-pad", move |e, _, _| {
        if e.button != MouseButton::Left {
            return;
        }
        match e.phase {
            DragPhase::Start => {
                let (x, y) = e.fraction();
                ui.dialog_strokes.update(|s| s.push(vec![[x, y]]));
            }
            DragPhase::Move => {
                let (x, y) = e.fraction();
                let point = [x, y];
                ui.dialog_strokes.update(|s| {
                    if let Some(stroke) = s.last_mut() {
                        let far = stroke
                            .last()
                            .is_none_or(|last| (last[0] - point[0]).hypot(last[1] - point[1]) > 0.0025);
                        if far {
                            stroke.push(point);
                        }
                    } else {
                        s.push(vec![point]);
                    }
                });
            }
            _ => {}
        }
    })
    .w(px(460.))
    .h(px(150.))
    .rounded_md()
    .border_1()
    .border_color(t.border)
    .bg(hsla(0.0, 0.0, 1.0, 1.0))
    .overflow_hidden()
    .when(empty, |d| {
        d.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_size(t.scaled(13.))
                .text_color(hsla(0.0, 0.0, 0.45, 1.0))
                .child("Draw your signature here"),
        )
    })
    .child(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                paint_strokes(window, bounds, &pad_strokes, 2.5, ink);
            },
        )
        .absolute()
        .size_full(),
    );
    let ui_clear = ui;
    div().flex().flex_col().gap_2().child(pad).child(
        div().flex().justify_end().child(
            button("signature-clear", "Clear", Variant::Ghost)
                .on_click(move |_, _, _| ui_clear.dialog_strokes.set(Vec::new())),
        ),
    )
}

fn type_pane(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let text = ui.dialog_text.get();
    let empty = text.trim().is_empty();
    let preview = SavedSignature::Typed { text: text.clone() };
    let ink = hsla(0.0, 0.0, 0.12, 1.0);
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            text_input(ui.dialog_text)
                .key("signature-type-input")
                .autofocus()
                .text_size(t.scaled(16.))
                .placeholder("Type your name"),
        )
        .child(
            div()
                .id("signature-type-preview")
                .w(px(460.))
                .h(px(100.))
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(hsla(0.0, 0.0, 1.0, 1.0))
                .relative()
                .overflow_hidden()
                .when(empty, |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(t.scaled(13.))
                            .text_color(hsla(0.0, 0.0, 0.45, 1.0))
                            .child("Your signature preview"),
                    )
                })
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            paint_saved_signature(window, bounds, &preview, ink, 2.5);
                        },
                    )
                    .absolute()
                    .size_full(),
                ),
        )
}

fn paint_strokes(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    strokes: &[Vec<[f32; 2]>],
    line_width: f32,
    color: Hsla,
) {
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    for stroke in strokes {
        let Some(first) = stroke.first() else { continue };
        if stroke.len() == 1 {
            let x = ox + first[0] * w;
            let y = oy + first[1] * h;
            let r = line_width / 2.0;
            window.paint_quad(fill(
                Bounds::new(point(px(x - r), px(y - r)), size(px(line_width), px(line_width))),
                color,
            ));
            continue;
        }
        let stroke_style = PathStyle::Stroke(StrokeOptions {
            line_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            miter_limit: 4.0,
        });
        let mut path = PathBuilder::stroke(px(line_width)).with_style(stroke_style);
        path.move_to(point(px(ox + first[0] * w), px(oy + first[1] * h)));
        for p in stroke.iter().skip(1) {
            path.line_to(point(px(ox + p[0] * w), px(oy + p[1] * h)));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

fn paint_saved_signature(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    sig: &SavedSignature,
    color: Hsla,
    line_width: f32,
) {
    match sig {
        SavedSignature::Drawn { strokes } => paint_strokes(window, bounds, strokes, line_width, color),
        SavedSignature::Typed { text } if !text.trim().is_empty() => {
            let outline = script_outline(text);
            let [left, bottom, right, top] = outline.bounds();
            let (span_x, span_y) = ((right - left).max(0.01), (top - bottom).max(0.1));
            if outline.contours.is_empty() || outline.width <= 0.0 {
                return;
            }
            let padding = 4.0_f32.min(f32::from(bounds.size.width) * 0.04);
            let avail_w = (f32::from(bounds.size.width) - 2.0 * padding).max(1.0);
            let avail_h = (f32::from(bounds.size.height) - 2.0 * padding).max(1.0);
            let scale = (f64::from(avail_w) / span_x).min(f64::from(avail_h) / span_y);
            let draw_w = span_x * scale;
            let draw_h = span_y * scale;
            let ox = f32::from(bounds.origin.x) + padding + (avail_w - draw_w as f32) / 2.0;
            let oy = f32::from(bounds.origin.y) + padding + (avail_h - draw_h as f32) / 2.0;
            let mut path =
                PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero }));
            for contour in &outline.contours {
                let Some(first) = contour.first() else { continue };
                let to_px = |p: [f64; 2]| {
                    let x = ox + ((p[0] - left) * scale) as f32;
                    let y = oy + ((top - p[1]) * scale) as f32;
                    point(px(x), px(y))
                };
                path.move_to(to_px(*first));
                for p in contour.iter().skip(1) {
                    path.line_to(to_px(*p));
                }
                path.close();
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
        _ => {}
    }
}

// ===========================================================================
// Toolbar and on-page text box
// ===========================================================================

/// The Fill & Sign toolbar shown above the page view while the tool is
/// active: the eight tools, text styling and the saved signature slots.
pub fn toolbar(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let ui = ui();
            let active = ui.tool.get();
            let saved_sig = ui.signature.get();
            let saved_init = ui.initials.get();
            let color = ui.text_color.get();
            let color_open = ui.color_open.get();
            let mut row = div()
                .id("fill-toolbar-row")
                .debug_selector(|| "fill-toolbar-row".into())
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .h(px(crate::view::TOOL_ROW_HEIGHT))
                .flex_none()
                .children(FillTool::ALL.iter().map(|&tool| {
                    let on = active == tool;
                    icon_button(
                        SharedString::from(format!("fill-tool-{}", tool.as_str())),
                        tool.icon(),
                        format!("{} (Fill & Sign)", tool.label()),
                        on,
                    )
                    .on_click(move |_, _, _| {
                        command::trigger(tool.command_id(), Args::new());
                    })
                }));
            if matches!(active, FillTool::Text | FillTool::Date) {
                let sizes: Vec<(f64, SharedString)> = [8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 24.0, 36.0]
                    .into_iter()
                    .map(|s| (s, SharedString::from(format!("{s:.0} pt"))))
                    .collect();
                row = row
                    .child(div().w(px(1.)).h(px(18.)).bg(t.border))
                    .child(div().w(px(104.)).child(select("fill-text-size", ui.text_size, sizes)))
                    .child(
                        div()
                            .id("fill-color-toggle")
                            .debug_selector(|| "fill-color-toggle".into())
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
                    );
            }
            row = row
                .child(div().flex_1())
                .child(saved_slot(t, false, saved_sig))
                .child(saved_slot(t, true, saved_init));
            let mut root = div()
                .id("fill-toolbar")
                .debug_selector(|| "fill-toolbar".into())
                .flex_none()
                .flex()
                .flex_col()
                .bg(t.surface)
                .mx(px(12.))
                .mb_1()
                .rounded(px(16.))
                .border_1()
                .border_color(t.border)
                .child(row);
            if color_open && matches!(active, FillTool::Text | FillTool::Date) {
                root = root.child(
                    div()
                        .id("fill-style-panel")
                        .debug_selector(|| "fill-style-panel".into())
                        .px_3()
                        .pb_2()
                        .pt_1()
                        .border_t_1()
                        .border_color(t.border)
                        .child(div().w(px(230.)).child(color_picker("fill-color", ui.text_color).no_alpha())),
                );
            }
            let _ = doc;
            root
        }
    })
    .key(("fill-toolbar", doc.id.0 as usize))
}

fn saved_slot(t: ripplet::ui::Theme, initials: bool, saved: Option<SavedSignature>) -> AnyElement {
    let (what, use_cmd, change_cmd, remove_cmd) = if initials {
        ("Initials", "sign.fill.initials", "sign.fill.initials.change", "sign.fill.initials.remove")
    } else {
        ("Signature", "sign.fill.signature", "sign.fill.signature.change", "sign.fill.signature.remove")
    };
    let label = div().text_size(t.scaled(11.)).text_color(t.muted).child(what);
    let body = match saved {
        Some(sig) => {
            let preview = signature_preview(sig.clone(), 66.0, 22.0, t.text);
            let use_id = format!("fill-use-{}", if initials { "initials" } else { "signature" });
            let change_id = format!("fill-change-{}", if initials { "initials" } else { "signature" });
            let remove_id = format!("fill-remove-{}", if initials { "initials" } else { "signature" });
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id(SharedString::from(use_id))
                        .focusable()
                        .tab_stop(true)
                        .role(ripplet::gpui::Role::Button)
                        .aria_label(format!("Use {what}"))
                        .tooltip(tooltip(format!("Use {what}")))
                        .px_1()
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .border_1()
                        .border_color(t.border)
                        .bg(t.background)
                        .cursor_pointer()
                        .hover(move |s| s.border_color(t.accent.opacity(0.7)))
                        .on_click(move |_, _, _| command::trigger(use_cmd, Args::new()))
                        .child(preview),
                )
                .child(
                    icon_button(SharedString::from(change_id), Icon::Pencil, format!("Change {what}"), false)
                        .on_click(move |_, _, _| command::trigger(change_cmd, Args::new())),
                )
                .child(
                    icon_button(
                        SharedString::from(remove_id),
                        Icon::Trash2,
                        format!("Remove saved {what}"),
                        false,
                    )
                    .on_click(move |_, _, _| command::trigger(remove_cmd, Args::new())),
                )
        }
        None => {
            let add_id = format!("fill-add-{}", if initials { "initials" } else { "signature" });
            div().flex().items_center().gap_1().child(
                icon_button(SharedString::from(add_id), Icon::Plus, format!("Add {what}"), false)
                    .on_click(move |_, _, _| command::trigger(use_cmd, Args::new())),
            )
        }
    };
    div().flex().items_center().gap_1p5().pl_2().child(label).child(body).into_any_element()
}

fn signature_preview(sig: SavedSignature, width: f32, height: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            paint_saved_signature(window, bounds, &sig, color, 1.8);
        },
    )
    .w(px(width))
    .h(px(height))
}

/// The in-place text input over the page while Add text is typing.
pub fn overlay(doc: Doc, layout: &Layout, scroll: (f32, f32)) -> AnyElement {
    let ui = ui();
    if !ui.text_open.get() || !text_box_is_in(doc) {
        return div().into_any_element();
    }
    let page = ui.text_page.get();
    let at = ui.text_at.get();
    let serial = ui.text_serial.get();
    let draft = ui.text_draft.get();
    let pages = doc.pages.get();
    let Some(info) = pages.get(page) else {
        return div().into_any_element();
    };
    let Some(r) = layout.rects.get(page).copied() else {
        return div().into_any_element();
    };
    let t = use_theme();
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let (rx, ry) = viewer::rotate_point(at[0], at[1], info.width, info.height, layout.rotation);
    let x = r[0] + rx * zoom - scroll.0;
    let y = r[1] + ry * zoom - scroll.1;
    let size = ui.text_size.get();
    let size_px = ((size as f32) * zoom).max(10.0);
    let longest =
        draft.lines().map(|line| pdfcraft_engine::annot_text::text_width(line, size)).fold(0.0_f64, f64::max)
            as f32;
    let w = ((longest + 24.0) * zoom).clamp(120.0, 420.0);
    let h = (size_px * 1.2 + 14.0).max(36.0);
    let doc_blur = doc;
    let doc_enter = doc;
    let serial_guard = serial;
    let selector = format!("fill-text-{}", serial);
    div()
        .id(("fill-text-overlay", serial as usize))
        .debug_selector(move || selector.clone())
        .occlude()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .flex()
        .items_center()
        .overflow_hidden()
        .rounded(px(3.))
        .border_1()
        .border_color(t.accent)
        .bg(t.surface)
        .shadow_sm()
        .on_mouse_down_out(move |_, _, _| {
            if ui.text_serial.get_untracked() == serial_guard
                && let Err(e) = commit_text(doc_blur)
            {
                toast::error(e);
            }
        })
        .child(
            text_input(ui.text_draft)
                .key(SharedString::from(format!("fill-text-input-{}", serial)))
                .autofocus()
                .bare()
                .text_size(px(size_px))
                .placeholder("Type text")
                .on_submit(move |_| {
                    if let Err(e) = commit_text(doc_enter) {
                        toast::error(e);
                    }
                }),
        )
        .into_any_element()
}

// ===========================================================================
// Commands
// ===========================================================================

fn parse_point(value: &Value) -> Result<[f64; 2], String> {
    let items = value.as_array().ok_or_else(|| "at must be [x, y] in page points".to_string())?;
    if items.len() != 2 {
        return Err("at must be [x, y] in page points".to_string());
    }
    let x = items[0].as_f64().ok_or_else(|| "at coordinates must be numbers".to_string())?;
    let y = items[1].as_f64().ok_or_else(|| "at coordinates must be numbers".to_string())?;
    if !x.is_finite() || !y.is_finite() {
        return Err("at coordinates must be finite".to_string());
    }
    Ok([x, y])
}

fn parse_strokes(value: &Value) -> Result<Vec<Vec<[f32; 2]>>, String> {
    let list = value.as_array().ok_or_else(|| "strokes must be an array of point arrays".to_string())?;
    let mut strokes = Vec::new();
    for stroke in list {
        let points =
            stroke.as_array().ok_or_else(|| "strokes must be an array of point arrays".to_string())?;
        let mut out = Vec::new();
        for point in points {
            let pair = point.as_array().ok_or_else(|| "each stroke point must be [x, y]".to_string())?;
            if pair.len() != 2 {
                return Err("each stroke point must be [x, y]".to_string());
            }
            let x = pair[0].as_f64().ok_or_else(|| "stroke coordinates must be numbers".to_string())?;
            let y = pair[1].as_f64().ok_or_else(|| "stroke coordinates must be numbers".to_string())?;
            if !x.is_finite() || !y.is_finite() {
                return Err("stroke coordinates must be finite".to_string());
            }
            out.push([x as f32, y as f32]);
        }
        strokes.push(out);
    }
    let strokes = clean_strokes(strokes);
    if strokes.is_empty() {
        return Err("strokes must contain at least one point".to_string());
    }
    Ok(strokes)
}

fn saved_from_args(args: &Args) -> Result<Option<SavedSignature>, String> {
    if let Some(text) = args.opt::<String>("text")? {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("text must not be empty".to_string());
        }
        if text.chars().count() > MAX_SIGNATURE_CHARS {
            return Err(format!("The signature can have at most {MAX_SIGNATURE_CHARS} characters"));
        }
        if let Some(c) = script_missing(&text) {
            return Err(format!(
                "The signature font can't draw \"{}\" (U+{:04X}); use Latin, Cyrillic or Greek letters",
                c.escape_debug(),
                u32::from(c)
            ));
        }
        return Ok(Some(SavedSignature::Typed { text }));
    }
    if let Some(value) = args.opt::<Value>("strokes")? {
        let strokes = parse_strokes(&value)?;
        return Ok(Some(SavedSignature::Drawn { strokes }));
    }
    Ok(None)
}

fn slots_json(ui: Ui) -> Value {
    json!({
        "signature": ui.signature.get_untracked().map(|s| s.json()),
        "initials": ui.initials.get_untracked().map(|s| s.json()),
        "signature_saved": ui.signature.get_untracked().is_some(),
        "initials_saved": ui.initials.get_untracked().is_some(),
    })
}

fn select_fill_tool(ws: Workspace, tool: FillTool) -> CommandResult {
    ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let ui = ui();
    if ui.tool.get_untracked() != tool {
        leave_tool();
    }
    untrack(|| ui.tool.set(tool));
    view::set_tool(Tool::FillSign);
    let missing = match tool {
        FillTool::Signature => ui.signature.get_untracked().is_none(),
        FillTool::Initials => ui.initials.get_untracked().is_none(),
        _ => false,
    };
    let mut dialog = false;
    if missing {
        open_signature_dialog(tool == FillTool::Initials, false);
        dialog = true;
    }
    let mut value = slots_json(ui);
    if let Some(obj) = value.as_object_mut() {
        obj.insert("tool".into(), json!(tool.as_str()));
        obj.insert("active".into(), json!(true));
        obj.insert("dialog".into(), json!(dialog));
    }
    Ok(value)
}

fn command_fill(ws: Workspace, command_tool: FillTool, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let actual_tool = match args.opt::<String>("type")? {
        Some(name) => FillTool::parse(&name).ok_or_else(|| format!("unknown Fill & Sign type `{name}`"))?,
        None => command_tool,
    };
    let at_value = args.opt::<Value>("at")?;
    let has_placement_args = at_value.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("text")?.is_some()
        || args.opt::<Value>("strokes")?.is_some()
        || args.opt::<String>("format")?.is_some()
        || args.opt::<String>("language")?.is_some()
        || args.opt::<f64>("font_size")?.is_some()
        || args.opt::<Value>("color")?.is_some()
        || args.opt::<f64>("border")?.is_some()
        || args.opt::<Value>("border_color")?.is_some()
        || args.opt::<String>("border_shape")?.is_some();
    if !has_placement_args {
        return select_fill_tool(ws, actual_tool);
    }
    let at_value = at_value.ok_or_else(|| "missing argument `at`: [x, y] page points".to_string())?;
    let at_view = parse_point(&at_value)?;
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len().saturating_sub(1)),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The document has no pages".to_string())?;
    let author = args.opt::<String>("author")?.unwrap_or_else(annot::author);
    let kind = actual_tool.as_str();
    let requested_color = args.opt::<Value>("color")?.map(|v| annot::parse_color(&v)).transpose()?;
    if requested_color.is_some() && !matches!(actual_tool, FillTool::Text | FillTool::Date) {
        return Err("color is only for type text or date".to_string());
    }
    let requested_size = args.opt::<f64>("font_size")?;
    if requested_size.is_some() && !matches!(actual_tool, FillTool::Text | FillTool::Date) {
        return Err("font_size is only for type text or date".to_string());
    }
    let size = requested_size.unwrap_or(TEXT_SIZE);
    if !(4.0..=300.0).contains(&size) {
        return Err("font_size must be 4–300 pt".to_string());
    }
    let requested_border = args.opt::<f64>("border")?;
    if requested_border.is_some() && !matches!(actual_tool, FillTool::Text | FillTool::Date) {
        return Err("border is only for type text or date".to_string());
    }
    let border = requested_border.unwrap_or(0.0);
    if !(0.0..=12.0).contains(&border) {
        return Err("border must be 0–12 pt".to_string());
    }
    let border_color = args.opt::<Value>("border_color")?.map(|v| annot::parse_color(&v)).transpose()?;
    if border_color.is_some() && border <= 0.0 {
        return Err("border_color needs a border".to_string());
    }
    let border_shape = args
        .opt::<String>("border_shape")?
        .map(|name| {
            BorderShape::parse(&name)
                .ok_or_else(|| format!("unknown border shape `{name}` (use rectangle, oval or circle)"))
        })
        .transpose()?;
    if border_shape.is_some() && !matches!(actual_tool, FillTool::Text | FillTool::Date) {
        return Err("border_shape is only for type text or date".to_string());
    }
    if border_shape.is_some_and(|s| s != BorderShape::Rectangle) && border <= 0.0 {
        return Err("border_shape needs a border".to_string());
    }
    match actual_tool {
        FillTool::Text => {
            let text =
                args.opt::<String>("text")?.ok_or_else(|| "text is required to place text".to_string())?;
            if text.trim().is_empty() {
                return Err("text must not be empty".to_string());
            }
            let at = view_point_to_user(&info, at_view);
            let look = TextLook {
                size,
                color: requested_color.unwrap_or([0.0, 0.0, 0.0]),
                border,
                border_color,
                border_shape: border_shape.unwrap_or(BorderShape::Rectangle),
            };
            let edit = typewriter_edit(page, &info, at, &text, look, &author)?;
            apply_added(doc, page, edit)
        }
        FillTool::Date => {
            let format = args.opt::<String>("format")?;
            let language = args.opt::<String>("language")?;
            if let Some(lang) = &language
                && pdfcraft_engine::dates::date_language(lang).is_none()
            {
                return Err(format!("unknown date language {lang:?}"));
            }
            let text = doc::with_session(|s| s.today_text_for_pdf(format.as_deref(), language.as_deref()))?;
            let at = view_point_to_user(&info, at_view);
            let look = TextLook {
                size,
                color: requested_color.unwrap_or([0.0, 0.0, 0.0]),
                border,
                border_color,
                border_shape: border_shape.unwrap_or(BorderShape::Rectangle),
            };
            let edit = typewriter_edit(page, &info, at, &text, look, &author)?;
            apply_added(doc, page, edit)
        }
        FillTool::Signature | FillTool::Initials => {
            if args.opt::<String>("format")?.is_some() || args.opt::<String>("language")?.is_some() {
                return Err("format and language are only for type date".to_string());
            }
            let sig = match saved_from_args(args)? {
                Some(sig) => sig,
                None => {
                    let ui = ui();
                    let initials = actual_tool == FillTool::Initials;
                    if initials {
                        ui.initials.get_untracked()
                    } else {
                        ui.signature.get_untracked()
                    }
                    .ok_or_else(|| {
                        let slot = if initials { "initials" } else { "signature" };
                        format!(
                            "No saved {slot}: create one with sign.fill.{slot}.change or pass text/strokes"
                        )
                    })?
                }
            };
            let at = view_point_to_user(&info, at_view);
            let edit = signature_edit(page, &info, at, &sig, actual_tool == FillTool::Initials, &author)?;
            apply_added(doc, page, edit)
        }
        mark => {
            if args.opt::<String>("text")?.is_some()
                || args.opt::<Value>("strokes")?.is_some()
                || args.opt::<String>("format")?.is_some()
                || args.opt::<String>("language")?.is_some()
            {
                return Err(format!("text/strokes/format/language do not apply to {kind}"));
            }
            let Some(mark) = mark.mark() else {
                return Err(format!("unknown Fill & Sign type `{kind}`"));
            };
            let at = view_point_to_user(&info, at_view);
            let rect = mark.rect_at(at, i64::from(info.rotation));
            let edit = annotation_edit(page, Shape::Mark { rect, mark }, "", &author);
            apply_added(doc, page, edit)
        }
    }
}

fn command_signature_change(slot: &'static str, editing_label: &'static str, args: &Args) -> CommandResult {
    let initials = slot == "initials";
    let value = saved_from_args(args)?;
    if let Some(sig) = value {
        store_slot(initials, Some(sig))?;
        let ui = ui();
        let mut out = slots_json(ui);
        if let Some(obj) = out.as_object_mut() {
            obj.insert("saved".into(), json!(true));
            obj.insert("slot".into(), json!(slot));
        }
        return Ok(out);
    }
    let ui = ui();
    let editing =
        if initials { ui.initials.get_untracked().is_some() } else { ui.signature.get_untracked().is_some() };
    open_signature_dialog(initials, editing);
    let mut out = slots_json(ui);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("prompted".into(), json!(true));
        obj.insert("slot".into(), json!(slot));
        obj.insert("command".into(), json!(editing_label));
    }
    Ok(out)
}

fn command_signature_remove(slot: &'static str) -> CommandResult {
    let initials = slot == "initials";
    let ui = ui();
    let had =
        if initials { ui.initials.get_untracked().is_some() } else { ui.signature.get_untracked().is_some() };
    store_slot(initials, None)?;
    let mut out = slots_json(ui);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("removed".into(), json!(had));
        obj.insert("slot".into(), json!(slot));
    }
    Ok(out)
}

/// Registers every Fill & Sign command on the workspace.
pub fn register_commands(ws: Workspace) {
    for tool in FillTool::ALL {
        let description = match tool {
            FillTool::Text => {
                "Select the Add text tool, or place typed text at page point `at` with `page` and `text`"
            }
            FillTool::Check => "Select the checkmark tool, or place a checkmark at page point `at`",
            FillTool::Cross => "Select the cross tool, or place a cross at page point `at`",
            FillTool::Dot => "Select the dot tool, or place a dot at page point `at`",
            FillTool::Line => "Select the line tool, or place a line at page point `at`",
            FillTool::Date => "Select the date tool, or place today's date at page point `at`",
            FillTool::Signature => {
                "Select the signature tool, or place the saved signature (or `text`/`strokes`) at `at`"
            }
            FillTool::Initials => {
                "Select the initials tool, or place the saved initials (or `text`/`strokes`) at `at`"
            }
        };
        command::register(
            Command::new(tool.command_id(), tool.command_label())
                .category("Sign")
                .description(description)
                .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
                .param(
                    Param::json(
                        "at",
                        "Page point [x, y] in points from the top-left of the displayed page (omit to select the tool)",
                    )
                    .optional(),
                )
                .param(
                    Param::string(
                        "type",
                        "Fill type when differing from the command: text, check, cross, dot, line, date, signature or initials",
                    )
                    .optional(),
                )
                .param(Param::string("text", "Text to place, or signature/initials text").optional())
                .param(Param::number("font_size", "Font size in points for text or date (4–300, default 10)").optional())
                .param(Param::json("color", "Text colour as #rrggbb or [r, g, b] (text or date)").optional())
                .param(Param::number("border", "Border width around typed text in points (0–12, default 0)").optional())
                .param(Param::json("border_color", "Border colour as #rrggbb or [r, g, b]").optional())
                .param(Param::string("border_shape", "Border shape: rectangle, oval or circle").optional())
                .param(
                    Param::json(
                        "strokes",
                        "Signature or initials strokes: arrays of [x, y] pad points (0–1, y down)",
                    )
                    .optional(),
                )
                .param(Param::string("format", "Date format pattern (date)").optional())
                .param(Param::string("language", "Date month/weekday language code (date)").optional())
                .param(Param::string("author", "Author name").optional())
                .enabled_when(move || ws.doc().is_some())
                .run_with(move |args| command_fill(ws, tool, args)),
        );
    }
    command::register(
        Command::new("sign.fill.signature.change", "Change Saved Signature…")
            .category("Sign")
            .description("Save a new signature (from `text` or `strokes`), or open the signature pad to draw or type one")
            .param(Param::string("text", "Type the signature as text in the script face").optional())
            .param(
                Param::json("strokes", "Drawn signature strokes: arrays of [x, y] pad points (0–1, y down)").optional(),
            )
            .run_with(move |args| command_signature_change("signature", "change", args)),
    );
    command::register(
        Command::new("sign.fill.initials.change", "Change Saved Initials…")
            .category("Sign")
            .description("Save new initials (from `text` or `strokes`), or open the signature pad to draw or type them")
            .param(Param::string("text", "Type the initials as text in the script face").optional())
            .param(
                Param::json("strokes", "Drawn initials strokes: arrays of [x, y] pad points (0–1, y down)").optional(),
            )
            .run_with(move |args| command_signature_change("initials", "initials", args)),
    );
    command::register(
        Command::new("sign.fill.signature.remove", "Remove Saved Signature")
            .category("Sign")
            .description("Remove the saved signature from this app's data folder")
            .run_with(move |_| command_signature_remove("signature")),
    );
    command::register(
        Command::new("sign.fill.initials.remove", "Remove Saved Initials")
            .category("Sign")
            .description("Remove the saved initials from this app's data folder")
            .run_with(move |_| command_signature_remove("initials")),
    );
    command::register(
        Command::new("sign.fill.cancel", "Cancel Fill & Sign")
            .category("Sign")
            .description("Close the open text box, or leave the Fill & Sign tool")
            .keys("escape")
            .hide_from_palette()
            .enabled_when(move || {
                view::tool() == Tool::FillSign
                    && ws.doc().is_some()
                    && !crate::safety::prompt_open()
                    && !view::is_read_mode()
            })
            .run_with(move |_| {
                let ui = ui();
                let had_text =
                    ui.text_open.get_untracked() && untrack(|| ws.doc()).is_some_and(text_box_is_in);
                if had_text {
                    close_text_edit(&ui);
                } else {
                    view::set_tool(Tool::Select);
                }
                Ok(json!({
                    "active": view::tool() == Tool::FillSign,
                    "text_open": ui.text_open.get_untracked(),
                    "closed_text": had_text,
                }))
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaving_the_tool_puts_the_open_text_on_the_page() {
        init();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/form.pdf");
        let doc = Doc::open_with_password(&path, None).unwrap_or_else(|_| panic!("open form.pdf"));
        let before = doc.annotations.get_untracked().len();
        let ui = ui();
        let type_text = || {
            TEXT_DOC.with(|d| *d.borrow_mut() = Some(doc));
            ui.text_at.set([40.0, 40.0]);
            ui.text_open.set(true);
            ui.text_draft.set("Typed".to_string());
        };
        type_text();
        leave_tool();
        assert_eq!(doc.annotations.get_untracked().len(), before + 1);
        assert!(!ui.text_open.get_untracked());
        // A document closed meanwhile has nowhere to put it.
        type_text();
        doc.close();
        leave_tool();
        assert!(!ui.text_open.get_untracked());
    }

    #[test]
    fn text_in_an_open_box_is_applied_before_saving() {
        init();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/form.pdf");
        let doc = Doc::open_with_password(&path, None).unwrap_or_else(|_| panic!("open form.pdf"));
        let before = doc.annotations.get_untracked().len();
        let ui = ui();
        TEXT_DOC.with(|d| *d.borrow_mut() = Some(doc));
        ui.text_at.set([40.0, 40.0]);
        ui.text_open.set(true);
        assert!(!crate::doc::has_open_edits(doc), "nothing typed yet");
        ui.text_draft.set("Typed".to_string());
        assert!(crate::doc::has_open_edits(doc));
        crate::doc::commit_open_edits(doc).unwrap();
        assert!(!crate::doc::has_open_edits(doc));
        assert!(doc.dirty.get_untracked());
        assert_eq!(doc.annotations.get_untracked().len(), before + 1);
        doc.close();
    }
}
