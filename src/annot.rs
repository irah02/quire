//! Comments and annotations: the engine's annotations mirrored into
//! signals, the Comments sidebar panel, the comment tools toolbar, on-page
//! selection and drawing gestures, and the `annot.*` automation commands.
//!
//! All edits go through [`Doc::apply`] as engine `Edit`s, so every comment
//! change is undoable. Page images show the annotations themselves (the
//! engine draws their appearances into its display copy); this module paints
//! the selection frame and handles, live drawing previews, and the Comments
//! panel.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use pdfcraft_engine::{
    AttachIcon, DocId, Document, Edit, LineEnding, Markup, NewAnnotation, NoteIcon, Rgb, Shape, StampKind,
    Style, SummarySort,
};
use ripplet::command::{Command, CommandResult};
use ripplet::gpui::{Bounds, Hsla, Pixels, Window, fill, point, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{Doc, PageInfo, Workspace};
use crate::jobs;
use crate::selection;
use crate::sidebar;
use crate::text;
use crate::view::{self, Tool};
use crate::viewer::{self, Layout};

/// One annotation as the UI sees it, copied from the engine's listing by
/// [`Doc::sync`](crate::doc::Doc::sync).
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotInfo {
    pub page: usize,
    pub index: usize,
    pub subtype: String,
    pub kind: String,
    pub intent: Option<String>,
    pub author: Option<String>,
    pub contents: Option<String>,
    pub modified: Option<String>,
    pub modified_pdf: Option<String>,
    pub name: Option<String>,
    pub parent: Option<(usize, usize)>,
    pub grouped: bool,
    pub rect: [f32; 4],
    pub color: Option<[f32; 3]>,
    pub quads: Vec<[f32; 8]>,
    pub locked: bool,
    pub points: Vec<[f32; 2]>,
    pub text_box: Option<[f32; 4]>,
    pub no_rotate: bool,
    pub state: Option<String>,
}

impl AnnotInfo {
    /// This annotation's key: its page and `/Annots` index.
    pub fn key(&self) -> (usize, usize) {
        (self.page, self.index)
    }

    /// The stable id used by automation: `"PAGE:INDEX"`, with the page
    /// counted from 1 and the index from 0.
    pub fn id(&self) -> String {
        format!("{}:{}", self.page + 1, self.index)
    }

    /// Whether this annotation replies to another comment.
    pub fn is_reply(&self) -> bool {
        self.parent.is_some()
    }

    /// A subordinate of a group (`/RT /Group`), part of its primary's comment.
    pub fn is_group_member(&self) -> bool {
        self.grouped && self.is_reply()
    }

    /// A comment of its own: not a reply or a status reply, and not a pop-up.
    pub fn is_comment(&self) -> bool {
        !self.is_reply() && self.state.is_none() && self.subtype != "Popup"
    }

    /// A reply shown under its comment (not a status reply or group member).
    pub fn is_reply_shown(&self) -> bool {
        self.is_reply() && self.state.is_none() && !self.is_group_member() && self.subtype != "Popup"
    }

    /// A short type name shared with `annot.add`: note, highlight, rectangle…
    pub fn type_name(&self) -> &'static str {
        match (self.subtype.as_str(), self.intent.as_deref()) {
            ("Text", _) => "note",
            ("Highlight", _) => "highlight",
            ("Underline", _) => "underline",
            ("StrikeOut", _) => "strikeout",
            ("Squiggly", _) => "squiggly",
            ("Square", _) => "rectangle",
            ("Circle", _) => "ellipse",
            ("Line", _) => "line",
            ("Ink", Some("FreehandHighlight")) => "freehand_highlight",
            ("Ink", _) => "ink",
            ("FreeText", Some("FreeTextTypeWriter")) => "typewriter",
            ("FreeText", Some("FreeTextCallout")) => "callout",
            ("FreeText", _) => "freetext",
            ("Polygon", Some("PolygonCloud")) => "cloud",
            ("Polygon", _) => "polygon",
            ("PolyLine", _) => "polyline",
            ("Stamp", _) => "stamp",
            ("Caret", _) => "caret",
            ("Redact", _) => "redact",
            ("FileAttachment", _) => "attachment",
            _ => "annotation",
        }
    }
}

/// Copies the engine's annotation list into the UI's mirror.
pub fn snapshot(doc: &Document) -> Vec<AnnotInfo> {
    doc.info
        .annotations
        .iter()
        .map(|a| AnnotInfo {
            page: a.page,
            index: a.index,
            subtype: a.subtype.clone(),
            kind: pdfcraft_engine::comment_kind(a).to_string(),
            intent: a.intent.clone(),
            author: a.author.clone(),
            contents: a.contents.clone(),
            modified: a.modified.clone(),
            modified_pdf: a.modified_pdf.clone(),
            name: a.name.clone(),
            parent: a.parent,
            grouped: a.grouped,
            rect: a.rect,
            color: a.color,
            quads: a.quads.clone(),
            locked: a.locked,
            points: a.points.clone(),
            text_box: a.text_box,
            no_rotate: a.no_rotate,
            state: a.state.clone(),
        })
        .collect()
}

// ===========================================================================
// Tools
// ===========================================================================

/// A commenting tool, chosen in the comment toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnnotTool {
    Note,
    Highlight,
    Underline,
    StrikeOut,
    Squiggly,
    FreehandHighlight,
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Polygon,
    PolyLine,
    Cloud,
    Ink,
    FreeText,
    Callout,
    Caret,
    Attach,
    Eraser,
}

impl AnnotTool {
    /// Every commenting tool, in toolbar order.
    pub const ALL: [AnnotTool; 19] = [
        AnnotTool::Highlight,
        AnnotTool::Underline,
        AnnotTool::StrikeOut,
        AnnotTool::Squiggly,
        AnnotTool::FreehandHighlight,
        AnnotTool::Note,
        AnnotTool::FreeText,
        AnnotTool::Callout,
        AnnotTool::Caret,
        AnnotTool::Attach,
        AnnotTool::Rectangle,
        AnnotTool::Ellipse,
        AnnotTool::Line,
        AnnotTool::Arrow,
        AnnotTool::Polygon,
        AnnotTool::PolyLine,
        AnnotTool::Cloud,
        AnnotTool::Ink,
        AnnotTool::Eraser,
    ];

    /// The stable name used in persistence and automation.
    pub fn as_str(self) -> &'static str {
        match self {
            AnnotTool::Note => "note",
            AnnotTool::Highlight => "highlight",
            AnnotTool::Underline => "underline",
            AnnotTool::StrikeOut => "strikeout",
            AnnotTool::Squiggly => "squiggly",
            AnnotTool::FreehandHighlight => "freehand_highlight",
            AnnotTool::Rectangle => "rectangle",
            AnnotTool::Ellipse => "ellipse",
            AnnotTool::Line => "line",
            AnnotTool::Arrow => "arrow",
            AnnotTool::Polygon => "polygon",
            AnnotTool::PolyLine => "polyline",
            AnnotTool::Cloud => "cloud",
            AnnotTool::Ink => "ink",
            AnnotTool::FreeText => "freetext",
            AnnotTool::Callout => "callout",
            AnnotTool::Caret => "caret",
            AnnotTool::Attach => "attachment",
            AnnotTool::Eraser => "eraser",
        }
    }

    /// The command id that selects this tool.
    pub fn command_id(self) -> &'static str {
        match self {
            AnnotTool::Note => "annot.note",
            AnnotTool::Highlight => "annot.highlight",
            AnnotTool::Underline => "annot.underline",
            AnnotTool::StrikeOut => "annot.strikeout",
            AnnotTool::Squiggly => "annot.squiggly",
            AnnotTool::FreehandHighlight => "annot.freehand_highlight",
            AnnotTool::Rectangle => "annot.rectangle",
            AnnotTool::Ellipse => "annot.ellipse",
            AnnotTool::Line => "annot.line",
            AnnotTool::Arrow => "annot.arrow",
            AnnotTool::Polygon => "annot.polygon",
            AnnotTool::PolyLine => "annot.polyline",
            AnnotTool::Cloud => "annot.cloud",
            AnnotTool::Ink => "annot.ink",
            AnnotTool::FreeText => "annot.freetext",
            AnnotTool::Callout => "annot.callout",
            AnnotTool::Caret => "annot.caret",
            AnnotTool::Attach => "annot.attach",
            AnnotTool::Eraser => "annot.eraser",
        }
    }

    /// The user-facing tool name.
    pub fn label(self) -> &'static str {
        match self {
            AnnotTool::Note => "Sticky Note",
            AnnotTool::Highlight => "Highlight",
            AnnotTool::Underline => "Underline",
            AnnotTool::StrikeOut => "Strikethrough",
            AnnotTool::Squiggly => "Squiggly Underline",
            AnnotTool::FreehandHighlight => "Freehand Highlight",
            AnnotTool::Rectangle => "Rectangle",
            AnnotTool::Ellipse => "Oval",
            AnnotTool::Line => "Line",
            AnnotTool::Arrow => "Arrow",
            AnnotTool::Polygon => "Polygon",
            AnnotTool::PolyLine => "Connected Lines",
            AnnotTool::Cloud => "Cloud",
            AnnotTool::Ink => "Freehand Ink",
            AnnotTool::FreeText => "Text Box",
            AnnotTool::Callout => "Callout",
            AnnotTool::Caret => "Insert Text",
            AnnotTool::Attach => "Attach File",
            AnnotTool::Eraser => "Eraser",
        }
    }

    /// The icon shown in the toolbar.
    pub fn icon(self) -> Icon {
        match self {
            AnnotTool::Note => Icon::StickyNote,
            AnnotTool::Highlight => Icon::Highlighter,
            AnnotTool::Underline => Icon::Underline,
            AnnotTool::Squiggly => Icon::LineSquiggle,
            AnnotTool::StrikeOut => Icon::Strikethrough,
            AnnotTool::FreehandHighlight => Icon::Brush,
            AnnotTool::Rectangle => Icon::Square,
            AnnotTool::Ellipse => Icon::Circle,
            AnnotTool::Line => Icon::Slash,
            AnnotTool::Arrow => Icon::MoveUpRight,
            AnnotTool::Polygon => Icon::Pentagon,
            AnnotTool::Cloud => Icon::Cloud,
            AnnotTool::PolyLine => Icon::Spline,
            AnnotTool::Ink => Icon::Pencil,
            AnnotTool::FreeText => Icon::Type,
            AnnotTool::Caret => Icon::TextCursorInput,
            AnnotTool::Callout => Icon::MessageSquareQuote,
            AnnotTool::Attach => Icon::Paperclip,
            AnnotTool::Eraser => Icon::Eraser,
        }
    }

    /// Parses a tool name from automation.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().replace(['_', '-', ' '], "").as_str() {
            "note" | "stickynote" | "sticky" | "text" => Some(AnnotTool::Note),
            "highlight" => Some(AnnotTool::Highlight),
            "underline" => Some(AnnotTool::Underline),
            "strikeout" | "strikethrough" | "strike" => Some(AnnotTool::StrikeOut),
            "squiggly" | "squigglyunderline" => Some(AnnotTool::Squiggly),
            "freehandhighlight" | "marker" => Some(AnnotTool::FreehandHighlight),
            "rectangle" | "square" | "rect" => Some(AnnotTool::Rectangle),
            "ellipse" | "oval" | "circle" => Some(AnnotTool::Ellipse),
            "line" => Some(AnnotTool::Line),
            "arrow" => Some(AnnotTool::Arrow),
            "polygon" => Some(AnnotTool::Polygon),
            "polyline" | "connectedlines" => Some(AnnotTool::PolyLine),
            "cloud" => Some(AnnotTool::Cloud),
            "ink" | "freehand" | "draw" | "pencil" => Some(AnnotTool::Ink),
            "freetext" | "textbox" | "free" | "typewriter" => Some(AnnotTool::FreeText),
            "callout" => Some(AnnotTool::Callout),
            "caret" | "inserttext" => Some(AnnotTool::Caret),
            "attachment" | "attach" | "fileattachment" => Some(AnnotTool::Attach),
            "eraser" => Some(AnnotTool::Eraser),
            _ => None,
        }
    }

    /// The text-markup kind for Highlight/Underline/Strikeout/Squiggly.
    pub fn markup_kind(self) -> Option<Markup> {
        match self {
            AnnotTool::Highlight => Some(Markup::Highlight),
            AnnotTool::Underline => Some(Markup::Underline),
            AnnotTool::StrikeOut => Some(Markup::StrikeOut),
            AnnotTool::Squiggly => Some(Markup::Squiggly),
            _ => None,
        }
    }

    /// Whether the tool collects a freehand path while dragging.
    fn collects_path(self) -> bool {
        matches!(self, AnnotTool::Ink | AnnotTool::FreehandHighlight | AnnotTool::Eraser)
    }

    /// Whether its corners are clicked one by one, as when measuring.
    pub fn has_corners(self) -> bool {
        matches!(self, AnnotTool::Polygon | AnnotTool::PolyLine | AnnotTool::Cloud)
    }

    /// A sample shape of this tool, for the engine's default style.
    fn sample_shape(self) -> Shape {
        match self {
            AnnotTool::Note => Shape::Note { at: [0.0, 0.0], icon: NoteIcon::Comment },
            AnnotTool::Highlight => Shape::TextMarkup { kind: Markup::Highlight, quads: Vec::new() },
            AnnotTool::Underline => Shape::TextMarkup { kind: Markup::Underline, quads: Vec::new() },
            AnnotTool::StrikeOut => Shape::TextMarkup { kind: Markup::StrikeOut, quads: Vec::new() },
            AnnotTool::Squiggly => Shape::TextMarkup { kind: Markup::Squiggly, quads: Vec::new() },
            AnnotTool::Rectangle => Shape::Rectangle { rect: [0.0; 4] },
            AnnotTool::Ellipse => Shape::Oval { rect: [0.0; 4] },
            AnnotTool::Line => {
                Shape::Line { from: [0.0; 2], to: [0.0; 2], start: LineEnding::None, end: LineEnding::None }
            }
            AnnotTool::Arrow => Shape::Line {
                from: [0.0; 2],
                to: [0.0; 2],
                start: LineEnding::None,
                end: LineEnding::OpenArrow,
            },
            AnnotTool::Polygon => Shape::Polygon { vertices: Vec::new(), cloud: false },
            AnnotTool::Cloud => Shape::Polygon { vertices: Vec::new(), cloud: true },
            AnnotTool::PolyLine => {
                Shape::PolyLine { vertices: Vec::new(), start: LineEnding::None, end: LineEnding::None }
            }
            AnnotTool::Ink => Shape::Ink { strokes: Vec::new() },
            AnnotTool::FreehandHighlight => Shape::FreehandHighlight { strokes: Vec::new() },
            AnnotTool::FreeText => Shape::TextBox { rect: [0.0; 4], font_size: 12.0 },
            AnnotTool::Callout => Shape::Callout {
                rect: [0.0; 4],
                knee: [0.0; 2],
                point: [0.0; 2],
                font_size: 12.0,
                ending: LineEnding::OpenArrow,
            },
            AnnotTool::Caret => Shape::Caret { rect: [0.0; 4] },
            AnnotTool::Attach => Shape::Attachment {
                at: [0.0; 2],
                icon: AttachIcon::PushPin,
                file: String::new(),
                data: Vec::new(),
            },
            AnnotTool::Eraser => Shape::Ink { strokes: Vec::new() },
        }
    }

    /// The engine's default style for this tool (colour, opacity and width).
    pub fn default_style(self) -> Style {
        Style::default_for(&self.sample_shape())
    }
}

// ===========================================================================
// Colours and styles
// ===========================================================================

/// Converts an engine colour (0–1 floats) to a GPUI colour.
pub(crate) fn rgb_to_hsla(c: Rgb) -> Hsla {
    ripplet::gpui::Rgba {
        r: c[0].clamp(0.0, 1.0) as f32,
        g: c[1].clamp(0.0, 1.0) as f32,
        b: c[2].clamp(0.0, 1.0) as f32,
        a: 1.0,
    }
    .into()
}

/// Converts a GPUI colour to an engine colour (0–1 floats).
pub(crate) fn hsla_to_rgb(c: Hsla) -> Rgb {
    let rgba = c.to_rgb();
    [f64::from(rgba.r), f64::from(rgba.g), f64::from(rgba.b)]
}

/// Formats an engine colour as `#rrggbb`.
fn color_hex(c: Rgb) -> String {
    let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c[0]), byte(c[1]), byte(c[2]))
}

/// Parses automation colour input: `#rrggbb` / `#rgb`, or an array of three
/// numbers (0–1 floats, or 0–255 integers).
pub(crate) fn parse_color(value: &Value) -> Result<Rgb, String> {
    match value {
        Value::String(text) => {
            let hex = text.trim().trim_start_matches('#');
            let digits = |s: &str| u8::from_str_radix(s, 16).ok().map(|v| f64::from(v) / 255.0);
            if !hex.is_ascii() {
                return Err(format!("invalid colour `{text}` (use #rrggbb)"));
            }
            let rgb = match hex.len() {
                3 => {
                    let d = |i: usize| digits(&hex[i..=i].repeat(2));
                    [
                        d(0).ok_or_else(|| format!("invalid colour `{text}`"))?,
                        d(1).ok_or_else(|| format!("invalid colour `{text}`"))?,
                        d(2).ok_or_else(|| format!("invalid colour `{text}`"))?,
                    ]
                }
                6 => [
                    digits(&hex[0..2]).ok_or_else(|| format!("invalid colour `{text}`"))?,
                    digits(&hex[2..4]).ok_or_else(|| format!("invalid colour `{text}`"))?,
                    digits(&hex[4..6]).ok_or_else(|| format!("invalid colour `{text}`"))?,
                ],
                _ => return Err(format!("invalid colour `{text}` (use #rrggbb)")),
            };
            Ok(rgb)
        }
        Value::Array(items) if items.len() == 3 => {
            let mut rgb = [0.0f64; 3];
            for (i, item) in items.iter().enumerate() {
                rgb[i] = item.as_f64().ok_or_else(|| "colour values must be numbers".to_string())?;
            }
            if !rgb.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 255.0) {
                return Err("colour values must be between 0 and 1 (or 0 and 255)".to_string());
            }
            if rgb.iter().any(|v| *v > 1.0) {
                rgb = rgb.map(|v| v / 255.0);
            }
            Ok(rgb)
        }
        _ => Err("colour must be a hex string or an [r, g, b] array".to_string()),
    }
}

/// The style values the toolbar edits for one tool.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ToolStyle {
    color: Hsla,
    opacity: f32,
    width: f32,
}

impl ToolStyle {
    fn default_for(tool: AnnotTool) -> Self {
        let style = tool.default_style();
        ToolStyle {
            color: rgb_to_hsla(style.color),
            opacity: style.opacity.clamp(0.1, 1.0) as f32,
            width: style.width.max(0.0) as f32,
        }
    }
}

// ===========================================================================
// Shared UI state
// ===========================================================================

/// The app-wide comment tool state. Signals are created once by [`init`].
#[derive(Clone, Copy)]
struct Ui {
    active: Signal<AnnotTool>,
    color: Signal<Hsla>,
    opacity: Signal<f32>,
    width: Signal<f32>,
    color_open: Signal<bool>,
    composer_open: Signal<bool>,
    composer_title: Signal<String>,
    composer_text: Signal<String>,
    composer_error: Signal<String>,
    stamp_open: Signal<bool>,
    stamp_choice: Signal<usize>,
    stamp_doc: Signal<Option<Doc>>,
}

/// What the comment composer modal is editing.
#[derive(Clone, Debug)]
enum Composer {
    /// A new sticky note or text box, with its shape already in user space.
    Add { page: usize, shape: Shape, style: Box<Style> },
    /// The text of an existing annotation.
    Edit { page: usize, index: usize },
    /// A reply to an existing annotation.
    Reply { page: usize, index: usize },
    /// Replacement text for marked-up text on `page`.
    Replace { page: usize, quads: Vec<[f64; 8]> },
}

/// A drawing gesture in progress, in page view-space points (top-left origin,
/// after the page's own `/Rotate`, before the view's rotation).
#[derive(Clone, Debug)]
struct Draft {
    doc: DocId,
    page: usize,
    tool: AnnotTool,
    points: Vec<[f32; 2]>,
    /// Where the pointer is, for shapes made of clicked corners.
    hover: Option<[f32; 2]>,
    look: usize,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static STYLES: RefCell<HashMap<AnnotTool, ToolStyle>> = RefCell::new(HashMap::new());
    static COMPOSER: RefCell<Option<Composer>> = const { RefCell::new(None) };
    static COMPOSER_DOC: RefCell<Option<Doc>> = const { RefCell::new(None) };
    static DRAFT: RefCell<Option<Draft>> = const { RefCell::new(None) };
    /// Copied comments as XFDF, ready to paste.
    static COMMENT_CLIP: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Creates the comment tool signals. Call once in the app's root component.
pub fn init() {
    let note = ToolStyle::default_for(AnnotTool::Note);
    let ui = Ui {
        active: signal(AnnotTool::Note),
        color: signal(note.color),
        opacity: signal(note.opacity),
        width: signal(note.width),
        color_open: signal(false),
        composer_open: signal(false),
        composer_title: signal(String::new()),
        composer_text: signal(String::new()),
        composer_error: signal(String::new()),
        stamp_open: signal(false),
        stamp_choice: signal(0usize),
        stamp_doc: signal(None),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("annot::init was not called"))
}

/// The active commenting tool.
pub fn active_tool() -> AnnotTool {
    ui().active.get_untracked()
}

/// Drops a closed document's transient comment UI state.
pub fn forget(doc: DocId) {
    DRAFT.with(|d| {
        if d.borrow().as_ref().is_some_and(|d| d.doc == doc) {
            *d.borrow_mut() = None;
        }
    });
    let close = COMPOSER_DOC.with(|d| d.borrow().is_some_and(|d| d.id == doc));
    if close {
        if let Some(ui) = UI.with(|slot| *slot.borrow()) {
            ui.composer_open.set(false);
        }
        COMPOSER.with(|c| *c.borrow_mut() = None);
        COMPOSER_DOC.with(|d| *d.borrow_mut() = None);
    }
}

/// Closes the composer when the active document changes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
        if ui.composer_open.get_untracked()
            && COMPOSER_DOC.with(|d| d.borrow().is_some_and(|doc| Some(doc.id) != active))
        {
            // What was typed is kept, as when saving.
            if let Some(doc) = COMPOSER_DOC.with(|d| *d.borrow())
                && still_there(doc)
                && let Err(error) = commit_open(doc)
            {
                toast::error(error);
            }
            ui.composer_open.set(false);
            COMPOSER.with(|c| *c.borrow_mut() = None);
            COMPOSER_DOC.with(|d| *d.borrow_mut() = None);
        }
    });
    crate::doc::close_with_document(
        ws,
        || UI.with(|slot| *slot.borrow())?.stamp_doc.get_untracked().map(|d| d.id),
        || {
            if let Some(ui) = UI.with(|slot| *slot.borrow()) {
                ui.stamp_open.set(false);
                ui.stamp_doc.set(None);
            }
        },
    );
}

fn still_there(doc: Doc) -> bool {
    crate::doc::with_document(doc.id, |_| ()).is_some()
}

/// The login name new comments are authored under.
pub(crate) fn author() -> String {
    for var in ["USER", "USERNAME", "LOGNAME"] {
        if let Ok(value) = std::env::var(var) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    "Guest".to_string()
}

/// Is this annotation type one with text that the Edit action should offer?
fn text_editable(a: &AnnotInfo) -> bool {
    matches!(
        a.subtype.as_str(),
        "Text" | "FreeText" | "Highlight" | "Underline" | "StrikeOut" | "Squiggly" | "Caret"
    )
}

/// Why the shown document cannot be edited, if it cannot.
fn ensure_editable(doc: Doc) -> Result<(), String> {
    if let Some(reason) = doc.read_only.get_untracked() { Err(reason) } else { Ok(()) }
}

/// The current toolbar style values as an engine style for `shape`.
fn style_from_ui(shape: &Shape) -> Style {
    let ui = ui();
    let mut style = Style::default_for(shape);
    style.color = hsla_to_rgb(ui.color.get_untracked());
    style.opacity = f64::from(ui.opacity.get_untracked().clamp(0.1, 1.0));
    style.width = f64::from(ui.width.get_untracked().max(0.0));
    style
}

/// Saves the current toolbar values under the old tool, then loads the new
/// tool's remembered style into the signals.
fn set_active_tool(tool: AnnotTool) {
    let ui = ui();
    let old = ui.active.get_untracked();
    if old != tool {
        let current = ToolStyle {
            color: ui.color.get_untracked(),
            opacity: ui.opacity.get_untracked(),
            width: ui.width.get_untracked(),
        };
        STYLES.with(|m| m.borrow_mut().insert(old, current));
        let next =
            STYLES.with(|m| m.borrow().get(&tool).copied()).unwrap_or_else(|| ToolStyle::default_for(tool));
        untrack(|| {
            ui.active.set(tool);
            ui.color.set(next.color);
            ui.opacity.set(next.opacity);
            ui.width.set(next.width);
        });
    } else {
        ui.active.set(tool);
    }
}

// ===========================================================================
// Geometry helpers
// ===========================================================================

fn normalize_rect(r: [f64; 4]) -> [f64; 4] {
    [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
}

/// A view-space rectangle (page points, top-left origin) in user space.
fn view_rect_to_user(page: &PageInfo, r: [f32; 4]) -> [f64; 4] {
    let a = page.view_to_user_f64(f64::from(r[0]), f64::from(r[1]));
    let b = page.view_to_user_f64(f64::from(r[2]), f64::from(r[3]));
    normalize_rect([a[0], a[1], b[0], b[1]])
}

/// A view-space point in user space.
fn view_point_to_user(page: &PageInfo, p: [f32; 2]) -> [f64; 2] {
    page.view_to_user_f64(f64::from(p[0]), f64::from(p[1]))
}

/// A view-space quad `[x0,y0,x1,y1,x2,y2,x3,y3]` (top-left, top-right,
/// bottom-left, bottom-right as read on screen) as a user-space quad.
fn view_quad_to_user(page: &PageInfo, q: &[f32; 8]) -> [f64; 8] {
    let mut out = [0.0; 8];
    for i in 0..4 {
        let p = view_point_to_user(page, [q[2 * i], q[2 * i + 1]]);
        out[2 * i] = p[0];
        out[2 * i + 1] = p[1];
    }
    out
}

/// Maps a user-space rectangle into page view space.
fn user_rect_to_view(page: &PageInfo, r: [f32; 4]) -> [f32; 4] {
    let [x0, y0, x1, y1] = normalize_rect(r.map(f64::from));
    let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for [x, y] in corners {
        let [vx, vy] = page.user_to_view(x as f32, y as f32);
        out[0] = out[0].min(vx);
        out[1] = out[1].min(vy);
        out[2] = out[2].max(vx);
        out[3] = out[3].max(vy);
    }
    out
}

/// The page view-space box of a user-space quad.
fn quad_view_rect(page: &PageInfo, q: &[f32; 8]) -> [f32; 4] {
    let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for i in 0..4 {
        let [vx, vy] = page.user_to_view(q[2 * i], q[2 * i + 1]);
        out[0] = out[0].min(vx);
        out[1] = out[1].min(vy);
        out[2] = out[2].max(vx);
        out[3] = out[3].max(vy);
    }
    out
}

/// The page view-space rectangle an annotation occupies on its page: the
/// union of its text-markup quads, a callout's text box, or its shown rect.
pub fn annotation_view_rect(a: &AnnotInfo, page: &PageInfo) -> [f32; 4] {
    if matches!(a.subtype.as_str(), "Highlight" | "Underline" | "StrikeOut" | "Squiggly")
        && !a.quads.is_empty()
    {
        let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for q in &a.quads {
            let r = quad_view_rect(page, q);
            out[0] = out[0].min(r[0]);
            out[1] = out[1].min(r[1]);
            out[2] = out[2].max(r[2]);
            out[3] = out[3].max(r[3]);
        }
        return out;
    }
    let rect = if let Some(tb) = a.text_box {
        tb
    } else if a.no_rotate {
        shown_rect(a.rect, page.rotation)
    } else {
        a.rect
    };
    user_rect_to_view(page, rect)
}

/// The box a NoRotate comment is drawn in on a page turned by `rotation`
/// (matches the engine's `Annotation::shown_rect`).
fn shown_rect(rect: [f32; 4], rotation: u16) -> [f32; 4] {
    let [x0, y0, x1, y1] = normalize_rect(rect.map(f64::from));
    let (w, h) = (x1 - x0, y1 - y0);
    match rotation % 360 {
        90 => [x0 as f32, y1 as f32, (x0 + h) as f32, (y1 + w) as f32],
        180 => [(x0 - w) as f32, y1 as f32, x0 as f32, (y1 + h) as f32],
        270 => [(x0 - h) as f32, (y1 - w) as f32, x0 as f32, y1 as f32],
        _ => [x0 as f32, y0 as f32, x1 as f32, y1 as f32],
    }
}

/// Maps a point in content coordinates to page view-space points on `page`.
fn content_to_view(
    layout: &Layout,
    page: usize,
    info: &PageInfo,
    content_x: f32,
    content_y: f32,
) -> Option<[f32; 2]> {
    let r = layout.rects.get(page).copied()?;
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let (vx, vy) = ((content_x - r[0]) / zoom, (content_y - r[1]) / zoom);
    let (x, y) = selection::unrotate_point(vx, vy, info.width, info.height, layout.rotation);
    Some([x, y])
}

/// Maps a content point to page view-space points on `page`.
pub fn content_to_view_point(
    layout: &Layout,
    page: usize,
    info: &PageInfo,
    content_x: f32,
    content_y: f32,
) -> Option<[f32; 2]> {
    content_to_view(layout, page, info, content_x, content_y)
}

/// The topmost top-level annotation at a content point.
pub fn annotation_at(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
) -> Option<(usize, usize)> {
    if crate::doc::with_document(doc.id, |d| d.comments_hidden()).unwrap_or(false) {
        return None;
    }
    let page = layout.page_at_point(content_x, content_y)?;
    let info = pages.get(page)?;
    let [vx, vy] = content_to_view(layout, page, info, content_x, content_y)?;
    let annotations = doc.annotations.get_untracked();
    // Lines and arrows count only near the stroke (a few pixels at any
    // zoom), so the text under a diagonal arrow's box stays selectable.
    let reach = (6.0 / layout.zoom.max(0.05)).max(2.0);
    let mut best: Option<(usize, usize)> = None;
    for a in annotations.iter().filter(|a| a.page == page && a.is_comment()) {
        let rect = annotation_view_rect(a, info);
        let inside = vx >= rect[0] - 2.0 && vx <= rect[2] + 2.0 && vy >= rect[1] - 2.0 && vy <= rect[3] + 2.0;
        if inside
            && (!matches!(a.subtype.as_str(), "Line" | "PolyLine") || near_stroke(a, info, [vx, vy], reach))
            && best.is_none_or(|(_, index)| a.index > index)
        {
            best = Some((a.page, a.index));
        }
    }
    best
}

/// Whether view point `p` lies within `reach` of a line's or polyline's
/// segments (its `points`, in user space). Without points, anywhere in the box.
fn near_stroke(a: &AnnotInfo, info: &PageInfo, p: [f32; 2], reach: f32) -> bool {
    if a.points.len() < 2 {
        return true;
    }
    let pts: Vec<[f32; 2]> = a.points.iter().map(|q| info.user_to_view(q[0], q[1])).collect();
    pts.windows(2).any(|w| segment_distance(p, w[0], w[1]) <= reach)
}

/// The distance from `p` to the segment `a`–`b`.
fn segment_distance(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0. { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0., 1.) } else { 0. };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

/// Moves the view so `page` (and the annotation's box) is visible, and
/// selects the annotation.
pub fn focus_annotation(doc: Doc, page: usize, index: usize) {
    let annotations = doc.annotations.get_untracked();
    let Some(a) = annotations.iter().find(|a| a.page == page && a.index == index).cloned() else {
        return;
    };
    doc.selected_annot.set(Some((page, index)));
    if doc.organize.get_untracked() {
        doc.organize.set(false);
        doc.go_to.set(Some(page));
    } else if let Some(info) = doc.pages.get_untracked().get(page).cloned() {
        let rect = annotation_view_rect(&a, &info);
        viewer::reveal(doc, page, rect);
    } else {
        viewer::show_page(doc, page);
    }
}

// ===========================================================================
// Text markup from the selection
// ===========================================================================

/// Whether an eraser stroke (view points) passes within `reach` of any of a
/// text markup's quads.
fn stroke_touches(points: &[[f32; 2]], a: &AnnotInfo, info: &PageInfo, reach: f32) -> bool {
    let rects: Vec<[f32; 4]> = a.quads.iter().map(|q| quad_view_rect(info, q)).collect();
    stroke_near(points, &rects, reach)
}

/// Whether a stroke comes within `reach` of one of the boxes.
fn stroke_near(points: &[[f32; 2]], rects: &[[f32; 4]], reach: f32) -> bool {
    let near = |p: &[f32; 2]| {
        rects.iter().any(|r| {
            p[0] >= r[0] - reach && p[0] <= r[2] + reach && p[1] >= r[1] - reach && p[1] <= r[3] + reach
        })
    };
    // Check along each segment too, so a fast stroke can't skip over a line.
    points.windows(2).any(|w| {
        let steps = ((w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) / reach.max(1.)).ceil().max(1.) as usize;
        (0..=steps).any(|i| {
            let t = i as f32 / steps as f32;
            near(&[w[0][0] + (w[1][0] - w[0][0]) * t, w[0][1] + (w[1][1] - w[0][1]) * t])
        })
    }) || points.first().is_some_and(near)
}

/// The selected text across pages as one text-markup annotation per page.
pub fn apply_markup(doc: Doc, tool: AnnotTool) -> Result<Vec<String>, String> {
    ensure_editable(doc)?;
    let kind = tool.markup_kind().ok_or_else(|| "not a text markup tool".to_string())?;
    let selection = doc.selection.get_untracked().ok_or_else(|| "Select some text to mark".to_string())?;
    let pages = doc.pages.get_untracked();
    let count = pages.len();
    if count == 0 {
        return Err("The document has no pages".to_string());
    }
    let (start, end) = selection.ordered();
    let last = end.page.min(count - 1);
    if start.page > last {
        return Err("Select some text to mark".to_string());
    }
    let page_ids: Vec<usize> = (start.page..=last).collect();
    let texts = text::ensure_pages_sync(doc, &page_ids)?;
    let before: HashSet<(usize, usize)> = doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
    let mut edits = Vec::new();
    for (page, page_text) in page_ids.iter().zip(texts.iter()) {
        if let Some(range) = selection.range_on(*page, page_text.glyphs.len()) {
            let rects = page_text.line_rects(range);
            let quads: Vec<[f64; 8]> = rects.iter().map(|r| pages[*page].view_rect_to_quad(*r)).collect();
            if quads.is_empty() {
                continue;
            }
            let shape = Shape::TextMarkup { kind, quads };
            let style = style_from_ui(&shape);
            edits.push(Edit::AddAnnotation(NewAnnotation {
                page: *page,
                shape,
                style,
                contents: String::new(),
                author: author(),
            }));
        }
    }
    if edits.is_empty() {
        return Err("Select some text to mark".to_string());
    }
    if edits.len() == 1 {
        doc.apply(edits.remove(0))?;
    } else {
        doc.apply(Edit::Batch { label: format!("Add {}", tool.label().to_lowercase()), edits })?;
    }
    selection::clear(doc);
    let after = doc.annotations.get_untracked();
    let mut ids: Vec<(usize, usize)> =
        after.iter().filter(|a| a.is_comment() && !before.contains(&a.key())).map(|a| a.key()).collect();
    ids.sort_unstable();
    if let Some(&key) = ids.last() {
        doc.selected_annot.set(Some(key));
    }
    Ok(ids.into_iter().map(|(p, i)| format!("{}:{}", p + 1, i)).collect())
}

// ===========================================================================
// Composer modal
// ===========================================================================

/// Opens the composer modal for a new annotation with the prepared shape and
/// style (already in user space).
fn open_composer_add(doc: Doc, title: &str, page: usize, shape: Shape, style: Style) {
    let ui = ui();
    COMPOSER_DOC.with(|d| *d.borrow_mut() = Some(doc));
    COMPOSER.with(|c| *c.borrow_mut() = Some(Composer::Add { page, shape, style: Box::new(style) }));
    untrack(|| {
        ui.composer_title.set(title.to_string());
        ui.composer_text.set(String::new());
        ui.composer_error.set(String::new());
        ui.composer_open.set(true);
    });
}

/// Opens the composer modal to edit the text of an existing annotation.
pub fn open_edit(doc: Doc, page: usize, index: usize) -> Result<(), String> {
    let annotations = doc.annotations.get_untracked();
    let a = annotations
        .iter()
        .find(|a| a.page == page && a.index == index)
        .ok_or_else(|| "The annotation no longer exists".to_string())?;
    let title = if a.type_name() == "note" { "Edit sticky note" } else { "Edit comment" };
    let text = a.contents.clone().unwrap_or_default();
    let ui = ui();
    COMPOSER_DOC.with(|d| *d.borrow_mut() = Some(doc));
    COMPOSER.with(|c| *c.borrow_mut() = Some(Composer::Edit { page, index }));
    untrack(|| {
        ui.composer_title.set(title.to_string());
        ui.composer_text.set(text);
        ui.composer_error.set(String::new());
        ui.composer_open.set(true);
    });
    Ok(())
}

/// Opens the composer modal to reply to an existing annotation.
fn open_composer_reply(doc: Doc, page: usize, index: usize) -> Result<(), String> {
    let annotations = doc.annotations.get_untracked();
    if !annotations.iter().any(|a| a.page == page && a.index == index) {
        return Err("The annotation no longer exists".to_string());
    }
    let ui = ui();
    COMPOSER_DOC.with(|d| *d.borrow_mut() = Some(doc));
    COMPOSER.with(|c| *c.borrow_mut() = Some(Composer::Reply { page, index }));
    untrack(|| {
        ui.composer_title.set("Reply".to_string());
        ui.composer_text.set(String::new());
        ui.composer_error.set(String::new());
        ui.composer_open.set(true);
    });
    Ok(())
}

fn close_composer() {
    let ui = ui();
    untrack(|| {
        ui.composer_open.set(false);
        ui.composer_error.set(String::new());
    });
    COMPOSER.with(|c| *c.borrow_mut() = None);
    COMPOSER_DOC.with(|d| *d.borrow_mut() = None);
}

fn confirm_composer() {
    let ui = ui();
    let Some(doc) = COMPOSER_DOC.with(|d| *d.borrow()) else {
        close_composer();
        return;
    };
    let Some(composer) = COMPOSER.with(|c| c.borrow().clone()) else {
        close_composer();
        return;
    };
    // A text box or reply without text would be there without being seen.
    let needs_text = match &composer {
        Composer::Add { shape, .. } => matches!(shape, Shape::TextBox { .. }),
        Composer::Reply { .. } => true,
        _ => false,
    };
    if needs_text && ui.composer_text.with_untracked(|t| t.trim().is_empty()) {
        close_composer();
        return;
    }
    let before: HashSet<(usize, usize)> = doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
    let is_new = matches!(composer, Composer::Add { .. } | Composer::Reply { .. });
    match doc.apply(composer_edit(&composer, ui.composer_text.get_untracked())) {
        Ok(()) => {
            if is_new {
                let after = doc.annotations.get_untracked();
                let mut added: Vec<(usize, usize)> =
                    after.iter().filter(|a| !before.contains(&a.key())).map(|a| a.key()).collect();
                added.sort_unstable();
                if let Some(&key) = added.last() {
                    doc.selected_annot.set(Some(key));
                }
            }
            close_composer();
        }
        Err(e) => {
            ui.composer_error.set(e);
        }
    }
}

/// The edit that OK in the comment box makes.
fn composer_edit(composer: &Composer, text: String) -> Edit {
    match composer {
        Composer::Add { page, shape, style } => Edit::AddAnnotation(NewAnnotation {
            page: *page,
            shape: shape.clone(),
            style: (**style).clone(),
            contents: text.trim_end_matches(['\n', '\r']).to_string(),
            author: author(),
        }),
        Composer::Edit { page, index } => Edit::SetAnnotationContents { page: *page, index: *index, text },
        Composer::Reply { page, index } => {
            Edit::ReplyToAnnotation { page: *page, index: *index, text, author: author() }
        }
        Composer::Replace { page, quads } => {
            let strike =
                Style::default_for(&Shape::TextMarkup { kind: Markup::StrikeOut, quads: Vec::new() });
            let caret = Style::default_for(&Shape::Caret { rect: [0.0; 4] });
            Edit::ReplaceText { page: *page, quads: quads.clone(), text, author: author(), strike, caret }
        }
    }
}

/// Whether the comment box is open for `doc` with something typed (tracked).
pub fn has_open_text(doc: Doc) -> bool {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return false };
    if !ui.composer_open.get() || COMPOSER_DOC.with(|d| d.borrow().is_none_or(|d| d.id != doc.id)) {
        return false;
    }
    let text = ui.composer_text.get();
    COMPOSER.with(|c| match c.borrow().as_ref() {
        Some(Composer::Edit { page, index }) => doc.annotations.with(|all| {
            all.iter()
                .any(|a| a.key() == (*page, *index) && a.contents.as_deref().unwrap_or_default() != text)
        }),
        Some(_) => !text.trim().is_empty(),
        None => false,
    })
}

/// What OK in the comment box would do to `doc`, for a backup.
pub fn draft_edit(doc: Doc) -> Option<Edit> {
    let ui = UI.with(|slot| *slot.borrow()).filter(|_| untrack(|| has_open_text(doc)))?;
    COMPOSER.with(|c| c.borrow().as_ref().map(|c| composer_edit(c, ui.composer_text.get_untracked())))
}

/// Presses OK in the comment box if something is typed there, so that saving
/// or quitting doesn't miss it. If it can't be written, the box stays open.
pub fn commit_open(doc: Doc) -> Result<(), String> {
    if !untrack(|| has_open_text(doc)) {
        return Ok(());
    }
    confirm_composer();
    let ui = ui();
    if ui.composer_open.get_untracked() { Err(ui.composer_error.get_untracked()) } else { Ok(()) }
}

/// The app-wide comment composer modal, shown while it is open.
pub fn dialog() -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else {
        return div().into_any_element();
    };
    let title = ui.composer_title.get();
    div()
        .child(crate::view::dialog(ui.composer_open, title, move || composer_body(ui)))
        .child(crate::view::dialog(ui.stamp_open, "Add a stamp", move || stamp_body(ui)))
        .into_any_element()
}

fn composer_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.composer_error.get();
    let (is_edit, is_reply, is_replace) = COMPOSER.with(|c| match &*c.borrow() {
        Some(Composer::Edit { .. }) => (true, false, false),
        Some(Composer::Reply { .. }) => (false, true, false),
        Some(Composer::Replace { .. }) => (false, false, true),
        _ => (false, false, false),
    });
    let hint = if is_replace {
        "Replacement text"
    } else if is_edit {
        "Comment text"
    } else if is_reply {
        "Reply text"
    } else {
        "Add a comment"
    };
    let submit = if is_replace {
        "Replace"
    } else if is_edit {
        "Save"
    } else if is_reply {
        "Reply"
    } else {
        "Add"
    };
    div()
        .w(px(400.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(hint))
        .child(
            text_area(ui.composer_text)
                .key("annot-composer-text")
                .autofocus()
                .rows(4, 10)
                .text_size(t.scaled(13.))
                .placeholder("Type your comment"),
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
                    button("annot-composer-cancel", "Cancel", Variant::Ghost)
                        .on_click(|_, _, _| close_composer()),
                )
                .child(
                    button("annot-composer-ok", submit, Variant::Primary)
                        .on_click(|_, _, _| confirm_composer()),
                ),
        )
}

// ===========================================================================
// Draft gestures and creation
// ===========================================================================

/// Starts a drawing/placing gesture for `doc` on `page`, at a view-space point.
pub fn draft_start(doc: Doc, page: usize, tool: AnnotTool, view_pt: [f32; 2]) {
    DRAFT.with(|d| {
        *d.borrow_mut() = Some(Draft {
            doc: doc.id,
            page,
            tool,
            points: vec![view_pt],
            hover: None,
            look: doc.look.get_untracked(),
        });
    });
}

/// Extends the current gesture to the pointer's content point, mapped to
/// its page's view space and clamped to the page.
pub fn draft_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    DRAFT.with(|d| {
        let mut guard = d.borrow_mut();
        let Some(draft) = guard.as_mut() else { return };
        if draft.doc != doc.id {
            return;
        }
        let Some(info) = pages.get(draft.page) else { return };
        let Some(mut view_pt) = content_to_view(layout, draft.page, info, content_x, content_y) else {
            return;
        };
        view_pt[0] = view_pt[0].clamp(0.0, info.width);
        view_pt[1] = view_pt[1].clamp(0.0, info.height);
        match draft.tool {
            tool if tool.collects_path() => {
                let far =
                    draft.points.last().is_none_or(|p| (p[0] - view_pt[0]).hypot(p[1] - view_pt[1]) > 1.0);
                if far {
                    draft.points.push(view_pt);
                }
            }
            AnnotTool::Note => {}
            tool if tool.has_corners() => draft.hover = Some(view_pt),
            _ => {
                if draft.points.len() < 2 {
                    draft.points.push(view_pt);
                } else {
                    let last = draft.points.len() - 1;
                    draft.points[last] = view_pt;
                }
            }
        }
    });
}

/// Cancels any drawing gesture in progress.
pub fn cancel_draft() {
    DRAFT.with(|d| *d.borrow_mut() = None);
}

/// Finishes the current gesture, applying the edit or opening the composer.
pub fn draft_finish(doc: Doc) -> Result<Option<Value>, String> {
    if with_corners(doc, |_| ()).is_none() {
        return finish_draft(doc);
    }
    // One corner is placed; a drag placed two.
    with_corners(doc, |draft| {
        if let (Some(at), Some(last)) = (draft.hover, draft.points.last())
            && (at[0] - last[0]).hypot(at[1] - last[1]) > 4.0
        {
            draft.points.push(at);
        }
    });
    Ok(None)
}

/// Runs `f` with the shape whose corners are being placed, if there is one
/// for the tool in use. A changed page or another tool ends it.
fn with_corners<R>(doc: Doc, f: impl FnOnce(&mut Draft) -> R) -> Option<R> {
    let commenting = crate::view::state().tool.get_untracked() == crate::view::Tool::Comment;
    DRAFT.with(|d| {
        let mut slot = d.borrow_mut();
        let draft = slot.as_mut().filter(|d| d.tool.has_corners() && d.doc == doc.id)?;
        if !commenting || draft.tool != active_tool() || draft.look != doc.look.get_untracked() {
            *slot = None;
            return None;
        }
        Some(f(draft))
    })
}

/// Whether a shape's corners are being placed.
pub fn placing_corners(doc: Doc) -> bool {
    with_corners(doc, |_| ()).is_some()
}

/// A press with a tool whose corners are clicked. A double click, or one on
/// the first corner, ends the shape.
pub fn corner_pressed(
    doc: Doc,
    page: usize,
    tool: AnnotTool,
    at: [f32; 2],
    clicks: usize,
    zoom: f32,
) -> Result<(), String> {
    let near = |p: [f32; 2]| (p[0] - at[0]).hypot(p[1] - at[1]) * zoom <= 8.0;
    let ends = with_corners(doc, |draft| {
        if draft.page != page {
            return None;
        }
        let closes = tool != AnnotTool::PolyLine && draft.points.len() >= 3 && near(draft.points[0]);
        if clicks < 2 && !closes {
            draft.points.push(at);
        }
        draft.hover = None;
        Some(clicks >= 2 || closes)
    });
    match ends.flatten() {
        Some(true) => finish_corners(doc),
        Some(false) => Ok(()),
        None => {
            draft_start(doc, page, tool, at);
            Ok(())
        }
    }
}

/// Makes the shape of the corners placed so far.
pub fn finish_corners(doc: Doc) -> Result<(), String> {
    let few = with_corners(doc, |draft| {
        let least = if draft.tool == AnnotTool::PolyLine { 2 } else { 3 };
        (draft.points.len() < least).then_some(least)
    });
    match few {
        None => Ok(()),
        Some(Some(least)) => Err(format!("It needs at least {least} corners")),
        Some(None) => finish_draft(doc).map(|_| ()),
    }
}

/// Takes the last corner back.
pub fn undo_corner(doc: Doc) -> bool {
    let left = with_corners(doc, |draft| {
        draft.points.pop();
        draft.points.len()
    });
    if left == Some(0) {
        cancel_corners();
    }
    left.is_some()
}

/// Gives up the shape whose corners are being placed.
pub fn cancel_corners() {
    DRAFT.with(|d| _ = d.borrow_mut().take_if(|d| d.tool.has_corners()));
}

fn finish_draft(doc: Doc) -> Result<Option<Value>, String> {
    let Some(draft) = DRAFT.with(|d| d.borrow_mut().take()) else { return Ok(None) };
    if draft.doc != doc.id {
        return Ok(None);
    }
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    let Some(info) = pages.get(draft.page).cloned() else {
        return Err("The page no longer exists".to_string());
    };
    let points = draft.points;
    let Some(&first) = points.first() else { return Ok(None) };
    let last = *points.last().unwrap_or(&first);
    match draft.tool {
        AnnotTool::Note => {
            let at = view_point_to_user(&info, first);
            let shape = Shape::Note { at, icon: NoteIcon::Comment };
            let style = style_from_ui(&shape);
            open_composer_add(doc, "Add sticky note", draft.page, shape, style);
            Ok(Some(json!({ "prompted": true, "type": "note", "page": draft.page + 1 })))
        }
        AnnotTool::Rectangle | AnnotTool::Ellipse | AnnotTool::FreeText => {
            let mut r =
                [first[0].min(last[0]), first[1].min(last[1]), first[0].max(last[0]), first[1].max(last[1])];
            if draft.tool == AnnotTool::FreeText && (r[2] - r[0] < 8.0 || r[3] - r[1] < 8.0) {
                let right = (first[0] + 180.0).min(info.width);
                let bottom = (first[1] + 44.0).min(info.height);
                r = [first[0], first[1], right, bottom];
            }
            if r[2] - r[0] < 2.0 || r[3] - r[1] < 2.0 {
                return Ok(None);
            }
            let rect = view_rect_to_user(&info, r);
            let shape = match draft.tool {
                AnnotTool::Rectangle => Shape::Rectangle { rect },
                AnnotTool::Ellipse => Shape::Oval { rect },
                AnnotTool::FreeText => Shape::TextBox { rect, font_size: 12.0 },
                _ => unreachable!(),
            };
            if draft.tool == AnnotTool::FreeText {
                let style = style_from_ui(&shape);
                open_composer_add(doc, "Add text box", draft.page, shape, style);
                return Ok(Some(json!({ "prompted": true, "type": "freetext", "page": draft.page + 1 })));
            }
            let style = style_from_ui(&shape);
            let before: HashSet<(usize, usize)> =
                doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
            doc.apply(Edit::AddAnnotation(NewAnnotation {
                page: draft.page,
                shape,
                style,
                contents: String::new(),
                author: author(),
            }))?;
            Ok(Some(added_result(doc, draft.page, &before)?.unwrap_or(Value::Null)))
        }
        AnnotTool::Line | AnnotTool::Arrow => {
            if (first[0] - last[0]).hypot(first[1] - last[1]) < 2.0 {
                return Ok(None);
            }
            let from = view_point_to_user(&info, first);
            let to = view_point_to_user(&info, last);
            let end = if draft.tool == AnnotTool::Arrow { LineEnding::OpenArrow } else { LineEnding::None };
            let shape = Shape::Line { from, to, start: LineEnding::None, end };
            let style = style_from_ui(&shape);
            let before: HashSet<(usize, usize)> =
                doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
            doc.apply(Edit::AddAnnotation(NewAnnotation {
                page: draft.page,
                shape,
                style,
                contents: String::new(),
                author: author(),
            }))?;
            Ok(Some(added_result(doc, draft.page, &before)?.unwrap_or(Value::Null)))
        }
        AnnotTool::Ink | AnnotTool::FreehandHighlight => {
            if points.len() < 2 {
                return Ok(None);
            }
            let mut stroke: Vec<[f64; 2]> = points.iter().map(|p| view_point_to_user(&info, *p)).collect();
            stroke.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3);
            if stroke.len() < 2 {
                return Ok(None);
            }
            let shape = if draft.tool == AnnotTool::FreehandHighlight {
                Shape::FreehandHighlight { strokes: vec![stroke] }
            } else {
                Shape::Ink { strokes: vec![stroke] }
            };
            let style = style_from_ui(&shape);
            let before: HashSet<(usize, usize)> =
                doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
            doc.apply(Edit::AddAnnotation(NewAnnotation {
                page: draft.page,
                shape,
                style,
                contents: String::new(),
                author: author(),
            }))?;
            Ok(Some(added_result(doc, draft.page, &before)?.unwrap_or(Value::Null)))
        }
        AnnotTool::Polygon | AnnotTool::Cloud | AnnotTool::PolyLine => {
            let mut vertices: Vec<[f64; 2]> = points.iter().map(|p| view_point_to_user(&info, *p)).collect();
            vertices.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3);
            let min = if draft.tool == AnnotTool::PolyLine { 2 } else { 3 };
            if vertices.len() < min {
                return Ok(None);
            }
            let shape = match draft.tool {
                AnnotTool::Polygon => Shape::Polygon { vertices, cloud: false },
                AnnotTool::Cloud => Shape::Polygon { vertices, cloud: true },
                AnnotTool::PolyLine => {
                    Shape::PolyLine { vertices, start: LineEnding::None, end: LineEnding::None }
                }
                _ => unreachable!(),
            };
            let style = style_from_ui(&shape);
            let before: HashSet<(usize, usize)> =
                doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
            doc.apply(Edit::AddAnnotation(NewAnnotation {
                page: draft.page,
                shape,
                style,
                contents: String::new(),
                author: author(),
            }))?;
            Ok(Some(added_result(doc, draft.page, &before)?.unwrap_or(Value::Null)))
        }
        AnnotTool::Callout => {
            upright(&info, "A callout")?;
            let mut r =
                [first[0].min(last[0]), first[1].min(last[1]), first[0].max(last[0]), first[1].max(last[1])];
            if r[2] - r[0] < 12.0 || r[3] - r[1] < 12.0 {
                let right = (first[0] + 190.0).min(info.width);
                let bottom = (first[1] + 48.0).min(info.height);
                r = [first[0], first[1], right, bottom];
            }
            if r[2] - r[0] < 4.0 || r[3] - r[1] < 4.0 {
                return Ok(None);
            }
            let rect = view_rect_to_user(&info, r);
            let point_view = [r[0] - 28.0, r[3] + 28.0];
            let point_view = [point_view[0].max(0.0), point_view[1].min(info.height)];
            let knee_view = [(r[0] + point_view[0]) / 2.0, r[3]];
            let point = view_point_to_user(&info, point_view);
            let knee = view_point_to_user(&info, knee_view);
            let shape = Shape::Callout { rect, knee, point, font_size: 12.0, ending: LineEnding::OpenArrow };
            let style = style_from_ui(&shape);
            open_composer_add(doc, "Add callout", draft.page, shape, style);
            Ok(Some(json!({ "prompted": true, "type": "callout", "page": draft.page + 1 })))
        }
        AnnotTool::Caret => {
            let mut r =
                [first[0].min(last[0]), first[1].min(last[1]), first[0].max(last[0]), first[1].max(last[1])];
            if r[2] - r[0] < 6.0 {
                r[2] = (r[0] + 10.0).min(info.width);
            }
            if r[3] - r[1] < 10.0 {
                r[3] = (r[1] + 18.0).min(info.height);
            }
            let rect = view_rect_to_user(&info, r);
            let shape = Shape::Caret { rect };
            let style = style_from_ui(&shape);
            open_composer_add(doc, "Insert text", draft.page, shape, style);
            Ok(Some(json!({ "prompted": true, "type": "caret", "page": draft.page + 1 })))
        }
        AnnotTool::Attach => {
            let at = view_point_to_user(&info, first);
            let page = draft.page;
            let look = doc.look.get_untracked();
            spawn_local(async move {
                let Some(paths) =
                    crate::doc::ask_open(doc, ripplet::dialogs::OpenDialog::files().prompt("Attach File"))
                        .await
                else {
                    return;
                };
                let Some(path) = paths.first() else { return };
                if doc.look.get_untracked() != look {
                    toast::error("The document changed in the meantime: attach the file again");
                    return;
                }
                if let Err(error) = attach_file(doc, page, at, path) {
                    toast::error(error);
                }
            })
            .detach();
            Ok(None)
        }
        AnnotTool::Eraser => {
            if points.len() < 2 {
                return Ok(None);
            }
            let path: Vec<[f64; 2]> = points.iter().map(|p| view_point_to_user(&info, *p)).collect();
            let radius = f64::from(eraser_radius());
            let annotations = doc.annotations.get_untracked();
            let targets: Vec<usize> = annotations
                .iter()
                .filter(|a| {
                    a.page == draft.page
                        && !a.locked
                        && matches!(a.subtype.as_str(), "Ink" | "FreehandHighlight")
                        && stroke_near(&points, &[annotation_view_rect(a, &info)], radius as f32)
                })
                .map(|a| a.index)
                .collect();
            // Text highlights, underlines and strike-outs the stroke crosses
            // go as a whole (they have no strokes to rub out).
            let reach = radius as f32;
            let markups: Vec<usize> = annotations
                .iter()
                .filter(|a| {
                    a.page == draft.page
                        && !a.locked
                        && matches!(a.subtype.as_str(), "Highlight" | "Underline" | "StrikeOut" | "Squiggly")
                        && stroke_touches(&points, a, &info, reach)
                })
                .map(|a| a.index)
                .collect();
            if targets.is_empty() && markups.is_empty() {
                return Ok(Some(json!({ "erased": 0 })));
            }
            // From the highest down, as one that goes shifts those after it:
            // a drawing rubbed out whole goes too.
            let mut edits: Vec<(usize, Edit)> = targets
                .iter()
                .map(|&index| (index, Edit::EraseInk { page: draft.page, index, path: path.clone(), radius }))
                .chain(
                    markups.iter().map(|&index| (index, Edit::DeleteAnnotation { page: draft.page, index })),
                )
                .collect();
            edits.sort_by_key(|(index, _)| std::cmp::Reverse(*index));
            let edits: Vec<Edit> = edits.into_iter().map(|(_, edit)| edit).collect();
            let erased = targets.len() + markups.len();
            if edits.len() == 1 {
                if let Some(edit) = edits.into_iter().next() {
                    doc.apply(edit)?;
                }
            } else {
                doc.apply(Edit::Batch { label: "Erase".to_string(), edits })?;
            }
            Ok(Some(json!({ "erased": erased, "page": draft.page + 1 })))
        }
        AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut | AnnotTool::Squiggly => Ok(None),
    }
}

/// The JSON of the annotation just added on `page`, relative to `before`.
pub(crate) fn added_result(
    doc: Doc,
    page: usize,
    before: &HashSet<(usize, usize)>,
) -> Result<Option<Value>, String> {
    let annotations = doc.annotations.get_untracked();
    let pages = doc.pages.get_untracked();
    let Some(a) =
        annotations.iter().filter(|a| a.page == page && !before.contains(&a.key())).max_by_key(|a| a.index)
    else {
        return Ok(None);
    };
    let mut value = annot_json(a, &pages);
    if let Some(obj) = value.as_object_mut() {
        obj.insert("added".into(), json!(true));
    }
    Ok(Some(value))
}

// ===========================================================================
// Automation and commands
// ===========================================================================

fn rgb_json(c: [f32; 3]) -> Value {
    json!([c[0], c[1], c[2]])
}

/// The automation JSON for one annotation.
fn annot_json(a: &AnnotInfo, pages: &[PageInfo]) -> Value {
    let rect = pages.get(a.page).map_or(a.rect, |p| annotation_view_rect(a, p));
    let reply_to = a.parent.map(|(p, i)| format!("{}:{}", p + 1, i));
    json!({
        "id": a.id(),
        "page": a.page + 1,
        "index": a.index,
        "type": a.type_name(),
        "subtype": a.subtype,
        "kind": a.kind,
        "author": a.author,
        "date": a.modified,
        "modified": a.modified_pdf,
        "text": a.contents.clone().unwrap_or_default(),
        "contents": a.contents,
        "color": a.color.map(rgb_json),
        "color_hex": a.color.map(|c| color_hex(c.map(f64::from))),
        "rect": rect,
        "pdf_rect": a.rect,
        "quads": a.quads,
        "reply_to": reply_to,
        "parent": a.parent.map(|(p, i)| json!([p + 1, i])),
        "is_comment": a.is_comment(),
        "is_reply": a.is_reply(),
        "is_reply_shown": a.is_reply_shown(),
        "grouped": a.grouped,
        "locked": a.locked,
        "state": a.state,
        "name": a.name,
    })
}

/// A map from each reply's key to its parent's key.
fn parent_map(all: &[AnnotInfo]) -> HashMap<(usize, usize), (usize, usize)> {
    all.iter().filter_map(|a| a.parent.map(|p| (a.key(), p))).collect()
}

/// The replies below each comment, by its key: in listing order, with their
/// depth. All at once, as finding them takes a look at every annotation.
fn threads(all: &[AnnotInfo]) -> HashMap<(usize, usize), Vec<(&AnnotInfo, usize)>> {
    let parents = parent_map(all);
    let mut replies: Vec<&AnnotInfo> = all.iter().filter(|a| a.is_reply_shown()).collect();
    replies.sort_by_key(|a| (a.page, a.index));
    let mut threads: HashMap<_, Vec<_>> = HashMap::new();
    for reply in replies {
        let mut at = reply.key();
        // A damaged file may have replies that go round in a circle.
        let mut above = Vec::new();
        while let Some(&parent) = parents.get(&at)
            && above.len() < 64
            && !above.contains(&parent)
        {
            above.push(parent);
            threads.entry(parent).or_default().push((reply, above.len()));
            at = parent;
        }
    }
    threads
}

/// Parses an annotation id: `"PAGE:INDEX"` (page from 1, index from 0),
/// `"pPAGE-iINDEX"`, `[page, index]` or `{"page": 1, "index": 0}`.
fn parse_id(doc: Doc, value: &Value) -> Result<(usize, usize), String> {
    let n = doc.page_count();
    let (page, index) = match value {
        Value::String(text) => {
            let text = text.trim();
            let parsed = if let Some((p, i)) = text.split_once(':') {
                Some((p.trim(), i.trim()))
            } else if let Some(rest) = text.strip_prefix('p')
                && let Some((p, i)) = rest.split_once("-i")
            {
                Some((p, i))
            } else {
                None
            };
            let Some((p, i)) = parsed else {
                return Err(format!("invalid annotation id `{text}` (expected PAGE:INDEX)"));
            };
            let page: usize = p.parse().map_err(|_| format!("invalid page in annotation id `{text}`"))?;
            let index: usize = i.parse().map_err(|_| format!("invalid index in annotation id `{text}`"))?;
            (page, index)
        }
        Value::Array(items) if items.len() == 2 => {
            let page =
                items[0].as_u64().ok_or_else(|| "annotation id page must be a number".to_string())? as usize;
            let index =
                items[1].as_u64().ok_or_else(|| "annotation id index must be a number".to_string())? as usize;
            (page, index)
        }
        Value::Object(map) => {
            let page = map
                .get("page")
                .and_then(Value::as_u64)
                .ok_or_else(|| "annotation id needs a page".to_string())? as usize;
            let index = map
                .get("index")
                .and_then(Value::as_u64)
                .ok_or_else(|| "annotation id needs an index".to_string())? as usize;
            (page, index)
        }
        _ => return Err("annotation id must be a string \"PAGE:INDEX\"".to_string()),
    };
    if page == 0 || page > n {
        return Err(format!("The document has pages 1 to {n}"));
    }
    Ok((page - 1, index))
}

/// Resolves an optional `id` argument, else the selected annotation.
fn target_key(doc: Doc, value: Option<&Value>) -> Result<(usize, usize), String> {
    let key = match value {
        Some(v) => parse_id(doc, v)?,
        None => doc.selected_annot.get_untracked().ok_or_else(|| "Select an annotation first".to_string())?,
    };
    let exists = doc.annotations.get_untracked().iter().any(|a| a.key() == key);
    if !exists {
        return Err(format!("There is no annotation with id {}:{}", key.0 + 1, key.1));
    }
    Ok(key)
}

/// Parses a JSON point array `[x, y]` in page view space.
fn parse_point(value: &Value, what: &str) -> Result<[f32; 2], String> {
    let items = value.as_array().ok_or_else(|| format!("{what} must be [x, y]"))?;
    if items.len() != 2 {
        return Err(format!("{what} must be [x, y]"));
    }
    let x = items[0].as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))?;
    let y = items[1].as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))?;
    Ok([x as f32, y as f32])
}

/// Parses an optional `[x0, y0, x1, y1]` rectangle in page view space.
fn parse_rect(value: Option<&Value>, what: &str) -> Result<Option<[f32; 4]>, String> {
    let Some(value) = value else { return Ok(None) };
    let items = value.as_array().ok_or_else(|| format!("{what} must be [x0, y0, x1, y1]"))?;
    if items.len() != 4 {
        return Err(format!("{what} must be [x0, y0, x1, y1]"));
    }
    let mut r = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        r[i] = item.as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))? as f32;
    }
    let n = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
    if !n.iter().all(|v| v.is_finite()) {
        return Err(format!("{what} coordinates must be finite"));
    }
    Ok(Some(n))
}

/// Parses `quads`: each quad is 8 numbers `[x0,y0,x1,y1,x2,y2,x3,y3]` or
/// four `[x, y]` points, in page view space.
fn parse_quads(value: &Value) -> Result<Vec<[f32; 8]>, String> {
    let list = value.as_array().ok_or_else(|| "quads must be an array of quadrilaterals".to_string())?;
    let mut out = Vec::with_capacity(list.len());
    for (n, item) in list.iter().enumerate() {
        let q = if let Some(flat) = item.as_array().filter(|a| a.len() == 8 && a.iter().all(Value::is_number))
        {
            let mut q = [0f32; 8];
            for (i, v) in flat.iter().enumerate() {
                q[i] = v.as_f64().unwrap_or(f64::NAN) as f32;
            }
            q
        } else if let Some(points) = item.as_array().filter(|a| a.len() == 4) {
            let mut q = [0f32; 8];
            for (i, p) in points.iter().enumerate() {
                let xy = parse_point(p, "quad point")?;
                q[2 * i] = xy[0];
                q[2 * i + 1] = xy[1];
            }
            q
        } else {
            return Err(format!("quad {} must be 8 numbers or 4 [x, y] points", n + 1));
        };
        if !q.iter().all(|v| v.is_finite()) {
            return Err(format!("quad {} has non-finite coordinates", n + 1));
        }
        out.push(q);
    }
    Ok(out)
}

/// Parses a palette of view-space point arrays for ink strokes.
fn parse_points(value: &Value, what: &str) -> Result<Vec<[f32; 2]>, String> {
    let list = value.as_array().ok_or_else(|| format!("{what} must be an array of [x, y] points"))?;
    list.iter().map(|p| parse_point(p, what)).collect()
}

/// The `annot.list` command.
fn command_list(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let pages = doc.pages.get_untracked();
    let annotations = doc.annotations.get_untracked();
    let mut list: Vec<&AnnotInfo> = annotations.iter().filter(|a| a.subtype != "Popup").collect();
    list.sort_by_key(|a| (a.page, a.index));
    let items: Vec<Value> = list.iter().map(|a| annot_json(a, &pages)).collect();
    let mut roots: Vec<&AnnotInfo> =
        annotations.iter().filter(|a| a.is_comment() && !a.is_group_member()).collect();
    roots.sort_by_key(|a| (a.page, a.index));
    let mut replies_of = threads(&annotations);
    let threads: Vec<Value> = roots
        .into_iter()
        .map(|root| {
            let replies: Vec<Value> = replies_of
                .remove(&root.key())
                .unwrap_or_default()
                .into_iter()
                .map(|(r, depth)| {
                    json!({
                        "id": r.id(),
                        "depth": depth,
                        "author": r.author,
                        "date": r.modified,
                        "text": r.contents.clone().unwrap_or_default(),
                    })
                })
                .collect();
            json!({ "id": root.id(), "page": root.page + 1, "root": root.id(), "replies": replies })
        })
        .collect();
    let selected = doc.selected_annot.get_untracked().map(|(p, i)| format!("{}:{}", p + 1, i));
    Ok(json!({
        "count": items.len(),
        "selected": selected,
        "annotations": items,
        "threads": threads,
    }))
}

/// Adds a FileAttachment annotation at `at` in PDF user space on `page`.
fn attach_file(doc: Doc, page: usize, at: [f64; 2], path: &std::path::Path) -> Result<Value, String> {
    ensure_editable(doc)?;
    let data = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let file =
        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let shape = Shape::Attachment { at, icon: AttachIcon::PushPin, file: file.clone(), data };
    let style = Style::default_for(&shape);
    let before: HashSet<(usize, usize)> = doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
    doc.apply(Edit::AddAnnotation(NewAnnotation {
        page,
        shape,
        style,
        contents: String::new(),
        author: author(),
    }))?;
    match added_result(doc, page, &before)? {
        Some(value) => Ok(value),
        None => Ok(json!({ "added": true, "type": "attachment", "file": file, "page": page + 1 })),
    }
}

/// The `annot.add` command: creates one annotation from JSON arguments.
fn command_add(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let type_name: String = args.get("type")?;
    let tool =
        AnnotTool::parse(&type_name).ok_or_else(|| format!("unknown annotation type `{type_name}`"))?;
    let pages = doc.pages.get_untracked();
    let page = match args.opt::<Value>("page")? {
        Some(spec) => crate::doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len().saturating_sub(1)),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The document has no pages".to_string())?;
    let rect = parse_rect(args.opt::<Value>("rect")?.as_ref(), "rect")?;
    let text = match args.opt::<String>("text")? {
        Some(t) => t,
        None => args.opt::<String>("contents")?.unwrap_or_default(),
    };
    let font_size = args.opt::<f64>("font_size")?.unwrap_or(12.0);
    let shape = match tool {
        AnnotTool::Note => {
            let view_at = match args.opt::<Value>("at")?.as_ref() {
                Some(v) => parse_point(v, "at")?,
                None => rect.map(|r| [r[0], r[1]]).ok_or_else(|| "note needs rect or at".to_string())?,
            };
            Shape::Note { at: view_point_to_user(&info, view_at), icon: NoteIcon::Comment }
        }
        AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut | AnnotTool::Squiggly => {
            let kind = tool.markup_kind().expect("markup tool");
            let quads: Vec<[f64; 8]> = if let Some(value) = args.opt::<Value>("quads")? {
                let parsed = parse_quads(&value)?;
                if parsed.is_empty() {
                    return Err("quads must not be empty".to_string());
                }
                parsed.iter().map(|q| view_quad_to_user(&info, q)).collect()
            } else if let Some(r) = rect {
                vec![info.view_rect_to_quad(r)]
            } else {
                return Err("text markup needs rect or quads".to_string());
            };
            Shape::TextMarkup { kind, quads }
        }
        AnnotTool::Rectangle | AnnotTool::Ellipse => {
            let r = rect.ok_or_else(|| format!("{} needs rect", tool.as_str()))?;
            let rect_user = view_rect_to_user(&info, r);
            if rect_user[2] - rect_user[0] < 1.0 || rect_user[3] - rect_user[1] < 1.0 {
                return Err("rect is too small".to_string());
            }
            if tool == AnnotTool::Rectangle {
                Shape::Rectangle { rect: rect_user }
            } else {
                Shape::Oval { rect: rect_user }
            }
        }
        AnnotTool::Line | AnnotTool::Arrow => {
            let (from_view, to_view) = match (args.opt::<Value>("from")?, args.opt::<Value>("to")?) {
                (Some(a), Some(b)) => (parse_point(&a, "from")?, parse_point(&b, "to")?),
                _ => {
                    if let Some(value) = args.opt::<Value>("points")? {
                        let pts = parse_points(&value, "points")?;
                        if pts.len() < 2 {
                            return Err("points must hold at least two [x, y] points".to_string());
                        }
                        (*pts.first().unwrap_or(&[0.; 2]), *pts.last().unwrap_or(&[0.; 2]))
                    } else {
                        let r = rect.ok_or_else(|| format!("{} needs rect or from/to", tool.as_str()))?;
                        ([r[0], r[1]], [r[2], r[3]])
                    }
                }
            };
            let from = view_point_to_user(&info, from_view);
            let to = view_point_to_user(&info, to_view);
            if (from[0] - to[0]).hypot(from[1] - to[1]) < 1.0 {
                return Err("line is too short".to_string());
            }
            let end = if tool == AnnotTool::Arrow { LineEnding::OpenArrow } else { LineEnding::None };
            Shape::Line { from, to, start: LineEnding::None, end }
        }
        AnnotTool::Ink | AnnotTool::FreehandHighlight => {
            let strokes: Vec<Vec<[f64; 2]>> = if let Some(value) = args.opt::<Value>("strokes")? {
                let lists =
                    value.as_array().ok_or_else(|| "strokes must be an array of point arrays".to_string())?;
                let mut out = Vec::new();
                for list in lists {
                    let stroke: Vec<[f64; 2]> = parse_points(list, "stroke")?
                        .into_iter()
                        .map(|p| view_point_to_user(&info, p))
                        .collect();
                    if stroke.len() >= 2 {
                        out.push(stroke);
                    }
                }
                out
            } else if let Some(value) = args.opt::<Value>("points")? {
                let stroke: Vec<[f64; 2]> = parse_points(&value, "points")?
                    .into_iter()
                    .map(|p| view_point_to_user(&info, p))
                    .collect();
                if stroke.len() >= 2 { vec![stroke] } else { Vec::new() }
            } else if let Some(r) = rect {
                vec![vec![view_point_to_user(&info, [r[0], r[1]]), view_point_to_user(&info, [r[2], r[3]])]]
            } else {
                return Err("ink needs points, strokes or rect".to_string());
            };
            if strokes.is_empty() {
                return Err("ink needs at least one stroke of two or more points".to_string());
            }
            if tool == AnnotTool::FreehandHighlight {
                Shape::FreehandHighlight { strokes }
            } else {
                Shape::Ink { strokes }
            }
        }
        AnnotTool::FreeText => {
            let r = rect.unwrap_or([72.0, 72.0, 272.0, 132.0]);
            let rect_user = view_rect_to_user(&info, r);
            if rect_user[2] - rect_user[0] < 1.0 || rect_user[3] - rect_user[1] < 1.0 {
                return Err("rect is too small".to_string());
            }
            Shape::TextBox { rect: rect_user, font_size: font_size.clamp(1.0, 400.0) }
        }
        AnnotTool::Polygon | AnnotTool::Cloud | AnnotTool::PolyLine => {
            let view_points: Vec<[f32; 2]> =
                if let Some(value) = args.opt::<Value>("points")?.or(args.opt::<Value>("vertices")?) {
                    parse_points(&value, "points")?
                } else if let Some(r) = rect {
                    vec![[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]]
                } else {
                    return Err(format!("{} needs points or rect", tool.as_str()));
                };
            let min = if tool == AnnotTool::PolyLine { 2 } else { 3 };
            if view_points.len() < min {
                return Err(format!("{} needs at least {min} points", tool.as_str()));
            }
            let vertices: Vec<[f64; 2]> = view_points.iter().map(|p| view_point_to_user(&info, *p)).collect();
            match tool {
                AnnotTool::Polygon => Shape::Polygon { vertices, cloud: false },
                AnnotTool::Cloud => Shape::Polygon { vertices, cloud: true },
                _ => Shape::PolyLine { vertices, start: LineEnding::None, end: LineEnding::None },
            }
        }
        AnnotTool::Callout => {
            upright(&info, "A callout")?;
            let r = rect.unwrap_or([72.0, 72.0, 262.0, 132.0]);
            let rect_user = view_rect_to_user(&info, r);
            let point_view = match args.opt::<Value>("point")?.as_ref() {
                Some(v) => parse_point(v, "point")?,
                None => [r[0] - 28.0, r[3] + 28.0],
            };
            let knee_view = match args.opt::<Value>("knee")?.as_ref() {
                Some(v) => parse_point(v, "knee")?,
                None => [(r[0] + point_view[0]) / 2.0, r[3]],
            };
            Shape::Callout {
                rect: rect_user,
                knee: view_point_to_user(&info, knee_view),
                point: view_point_to_user(&info, point_view),
                font_size: font_size.clamp(1.0, 400.0),
                ending: LineEnding::OpenArrow,
            }
        }
        AnnotTool::Caret => {
            let r = rect.unwrap_or_else(|| {
                let at = args
                    .opt::<Value>("at")
                    .ok()
                    .flatten()
                    .and_then(|v| parse_point(&v, "at").ok())
                    .unwrap_or([72.0, 72.0]);
                [at[0], at[1], at[0] + 10.0, at[1] + 18.0]
            });
            Shape::Caret { rect: view_rect_to_user(&info, r) }
        }
        AnnotTool::Attach => {
            let at_view = match args.opt::<Value>("at")?.as_ref() {
                Some(v) => parse_point(v, "at")?,
                None => {
                    rect.map(|r| [r[0], r[1]]).ok_or_else(|| "attachment needs at or rect".to_string())?
                }
            };
            let path = args
                .opt::<String>("path")?
                .or(args.opt::<String>("file")?)
                .ok_or_else(|| "attachment needs path".to_string())?;
            let path = std::path::PathBuf::from(path);
            let data = std::fs::read(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
            let file = path
                .file_name()
                .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            Shape::Attachment {
                at: view_point_to_user(&info, at_view),
                icon: AttachIcon::PushPin,
                file,
                data,
            }
        }
        AnnotTool::Eraser => return Err("eraser is a tool, not an annotation type".to_string()),
    };
    let mut style = Style::default_for(&shape);
    if let Some(value) = args.opt::<Value>("color")? {
        style.color = parse_color(&value)?;
    }
    if let Some(opacity) = args.opt::<f64>("opacity")? {
        let opacity = if (0.0..=1.0).contains(&opacity) {
            opacity
        } else if (1.0..=100.0).contains(&opacity) {
            opacity / 100.0
        } else {
            return Err("opacity must be between 0 and 1".to_string());
        };
        style.opacity = opacity.clamp(0.1, 1.0);
    }
    if let Some(width) = args.opt::<f64>("width")? {
        if !width.is_finite() || width < 0.0 {
            return Err("width must be a positive number".to_string());
        }
        style.width = width;
    }
    let author = args.opt::<String>("author")?.unwrap_or_else(author);
    let before: HashSet<(usize, usize)> = doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
    doc.apply(Edit::AddAnnotation(NewAnnotation { page, shape, style, contents: text, author }))?;
    match added_result(doc, page, &before)? {
        Some(value) => Ok(value),
        None => Ok(json!({ "added": true, "page": page + 1 })),
    }
}

/// The `annot.delete` command.
fn command_delete(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let id_value = args.opt::<Value>("id")?;
    let (page, index) = target_key(doc, id_value.as_ref())?;
    let deletable = crate::doc::with_document(doc.id, |d| d.annotation_deletable(page, index));
    if deletable == Some(false) {
        return Err("The annotation is locked or has a locked reply".to_string());
    }
    let id = format!("{}:{}", page + 1, index);
    doc.apply(Edit::DeleteAnnotation { page, index })?;
    doc.selected_annot.set(None);
    Ok(json!({ "deleted": true, "id": id, "page": page + 1, "index": index }))
}

/// The `annot.edit` command: with `text`, applies the new text at once;
/// without it, opens the edit modal for the selected (or `id`) annotation.
fn command_edit(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let id_value = args.opt::<Value>("id")?;
    let (page, index) = target_key(doc, id_value.as_ref())?;
    if let Some(text) = args.opt::<String>("text")? {
        doc.apply(Edit::SetAnnotationContents { page, index, text })?;
        let annotations = doc.annotations.get_untracked();
        let pages = doc.pages.get_untracked();
        if let Some(a) = annotations.iter().find(|a| a.page == page && a.index == index) {
            let mut value = annot_json(a, &pages);
            if let Some(obj) = value.as_object_mut() {
                obj.insert("edited".into(), json!(true));
            }
            return Ok(value);
        }
        return Ok(json!({ "edited": true, "id": format!("{}:{}", page + 1, index) }));
    }
    open_edit(doc, page, index)?;
    Ok(json!({ "prompted": true, "id": format!("{}:{}", page + 1, index) }))
}

/// The `annot.reply` command: with `text`, posts a reply at once; without it,
/// opens the reply composer for the selected (or `id`) annotation.
fn command_reply(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let id_value = args.opt::<Value>("id")?;
    let (page, index) = target_key(doc, id_value.as_ref())?;
    if let Some(text) = args.opt::<String>("text")? {
        let author = args.opt::<String>("author")?.unwrap_or_else(author);
        let before: HashSet<(usize, usize)> =
            doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
        doc.apply(Edit::ReplyToAnnotation { page, index, text, author })?;
        let annotations = doc.annotations.get_untracked();
        let pages = doc.pages.get_untracked();
        if let Some(a) = annotations
            .iter()
            .filter(|a| a.page == page && !before.contains(&a.key()))
            .max_by_key(|a| a.index)
        {
            let mut value = annot_json(a, &pages);
            if let Some(obj) = value.as_object_mut() {
                obj.insert("added".into(), json!(true));
            }
            return Ok(value);
        }
        return Ok(json!({ "replied": true, "id": format!("{}:{}", page + 1, index) }));
    }
    open_composer_reply(doc, page, index)?;
    Ok(json!({ "prompted": true, "id": format!("{}:{}", page + 1, index) }))
}

// ===========================================================================
// Comment clipboard, flatten, hide, summarize, import/export and stamps
// ===========================================================================

/// Counts top-level comments and replies (everything except pop-ups).
fn comment_count(doc: Doc) -> usize {
    doc.annotations.with_untracked(|list| list.iter().filter(|a| a.subtype != "Popup").count())
}

/// The `comment.copy` command: copies the selected (or named) comment as XFDF.
fn command_copy(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let id_value = args.opt::<Value>("id")?;
    let key = target_key(doc, id_value.as_ref())?;
    let xfdf = crate::doc::with_session(|s| s.export_comments(doc.id, &[key])).map_err(|e| e.to_string())?;
    COMMENT_CLIP.with(|c| *c.borrow_mut() = Some(xfdf));
    Ok(json!({
        "copied": 1,
        "id": format!("{}:{}", key.0 + 1, key.1),
        "comment": true,
    }))
}

/// The `comment.paste` command: pastes copied comments onto a page as new
/// annotations, kept as copies under names of their own.
fn command_paste(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let Some(xfdf) = COMMENT_CLIP.with(|c| c.borrow().clone()) else {
        return Err("There are no copied comments to paste".to_string());
    };
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => crate::doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let offset = match args.opt::<Value>("offset")? {
        Some(value) => {
            let items = value.as_array().ok_or_else(|| "offset must be [dx, dy]".to_string())?;
            if items.len() != 2 {
                return Err("offset must be [dx, dy]".to_string());
            }
            let dx = items[0].as_f64().ok_or_else(|| "offset values must be numbers".to_string())?;
            let dy = items[1].as_f64().ok_or_else(|| "offset values must be numbers".to_string())?;
            Some([dx, dy])
        }
        None => None,
    };
    let before = comment_count(doc);
    doc.apply(Edit::PasteComments { xfdf, page, offset })?;
    let after = comment_count(doc);
    let pasted = after.saturating_sub(before);
    let added = doc
        .annotations
        .get_untracked()
        .iter()
        .filter(|a| a.page == page && a.index >= before.min(a.index))
        .max_by_key(|a| a.index)
        .map(|a| a.id());
    Ok(json!({
        "pasted": pasted,
        "page": page + 1,
        "selected": added,
        "comments": after,
    }))
}

/// The `comment.flatten` command: flattens every comment on every page into
/// page content as one undoable edit.
fn command_flatten(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let before = comment_count(doc);
    if before == 0 {
        return Err("This document has no comments to flatten".to_string());
    }
    doc.apply(Edit::Flatten { comments: true, fields: false })?;
    let after = comment_count(doc);
    doc.selected_annot.set(None);
    toast::success("Flattened comments into the page");
    Ok(json!({
        "flattened": true,
        "comments_before": before,
        "comments_after": after,
    }))
}

/// The `comment.hide_all` command: hides or shows every comment on the page.
fn command_hide_all(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let current = crate::doc::with_document(doc.id, |d| d.comments_hidden()).unwrap_or(false);
    let hide = args.opt::<bool>("hide")?.unwrap_or(!current);
    let changed = crate::doc::with_session(|s| s.set_hide_comments(doc.id, hide));
    doc.sync();
    Ok(json!({ "hidden": hide, "changed": changed }))
}

/// The `comment.summarize` command: makes a new PDF listing every comment,
/// off the UI thread with progress and cancel.
fn command_summarize(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let sort = match args.opt::<String>("sort")?.as_deref() {
        Some(name) => SummarySort::parse(name)
            .ok_or_else(|| format!("unknown sort `{name}` (use Page, Author, Date or Type)"))?,
        None => SummarySort::Page,
    };
    let (bytes, password) =
        crate::doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    jobs::run(
        "Summarizing comments…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(jobs::CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open("comments.pdf".to_string(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let out = session.summarize_comments(id, sort).map_err(|e| e.to_string())?;
            ctx.progress(0.9);
            if ctx.cancelled() {
                return Err(jobs::CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let value = json!({
                "summary": true,
                "sort": sort.name(),
                "source": name,
                "bytes": out.len(),
            });
            Ok(jobs::Outcome::open(
                "Summary of Comments.pdf",
                out,
                false,
                "Opened a summary of comments",
                value,
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Writes an export and reports its JSON.
fn start_comment_export(
    ws: Workspace,
    doc: Doc,
    path: Option<PathBuf>,
    format: pdfcraft_engine::DataFormat,
    format_name: &'static str,
) -> CommandResult {
    crate::export::ensure_copying(doc)?;
    let (bytes, password) =
        crate::doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let path_finish = path.clone();
    jobs::run(
        "Exporting comments…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(jobs::CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open("comments.pdf".to_string(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let data = session.export_data(id, format, true, false).map_err(|e| e.to_string())?;
            ctx.progress(0.8);
            if ctx.cancelled() {
                return Err(jobs::CANCELLED.to_string());
            }
            if let Some(path) = &path {
                crate::doc::write_atomically(path, &data)?;
                ctx.progress(1.0);
                let value = json!({
                    "exported": true,
                    "format": format_name,
                    "path": path.display().to_string(),
                    "bytes": data.len(),
                    "comments": true,
                    "source": name,
                });
                return Ok(jobs::Outcome::toast(format!("Exported comments to {}", path.display()), value));
            }
            let text = String::from_utf8_lossy(&data).into_owned();
            ctx.progress(1.0);
            Ok(jobs::Outcome::toast(
                format!("Exported {} comment data", format_name.to_uppercase()),
                json!({
                    "exported": true,
                    "format": format_name,
                    "bytes": data.len(),
                    "comments": true,
                    "source": name,
                    "data": text,
                }),
            ))
        },
        move |result| {
            if path_finish.is_some() || !command::from_automation() {
                jobs::finish(ws, result).map(|value| {
                    if let Some(p) = &path_finish {
                        let mut value = value;
                        if let Some(map) = value.as_object_mut() {
                            map.insert("path".into(), json!(p.display().to_string()));
                        }
                        value
                    } else {
                        value
                    }
                })
            } else {
                let outcome = result?;
                Ok(outcome.value)
            }
        },
    )
}

/// Parses a comment data format name.
fn parse_comment_format(name: &str) -> Result<(pdfcraft_engine::DataFormat, &'static str), String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "xfdf" => Ok((pdfcraft_engine::DataFormat::Xfdf, "xfdf")),
        "fdf" => Ok((pdfcraft_engine::DataFormat::Fdf, "fdf")),
        other => Err(format!("unknown comment format `{other}` (use xfdf or fdf)")),
    }
}

/// The `comment.export` command: exports every comment as XFDF or FDF, off the
/// UI thread with progress and cancel.
fn command_export(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let format_arg = args.opt::<String>("format")?.unwrap_or_else(|| "xfdf".to_string());
    let (format, format_name) = parse_comment_format(&format_arg)?;
    if let Some(path) = args.opt::<String>("path")? {
        return start_comment_export(ws, doc, Some(PathBuf::from(path)), format, format_name);
    }
    if command::from_automation() {
        return start_comment_export(ws, doc, None, format, format_name);
    }
    let dir = doc
        .path
        .get_untracked()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .or_else(crate::files::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = doc
        .name
        .get_untracked()
        .rsplit_once('.')
        .map_or_else(|| doc.name.get_untracked(), |(stem, _)| stem.to_string());
    let name = format!("{stem}.{format_name}");
    spawn_local(async move {
        if let Some(path) = crate::doc::ask_save(doc, dir, &name).await
            && let Err(error) = start_comment_export(ws, doc, Some(path), format, format_name)
        {
            toast::error(error);
        }
    })
    .detach();
    Ok(json!({ "prompted": true, "format": format_name }))
}

fn comments_text(n: usize) -> String {
    if n == 1 { "1 comment".to_string() } else { format!("{n} comments") }
}

/// Imports comments from XFDF/FDF files or another PDF onto `doc`.
fn import_comment_paths(doc: Doc, paths: &[std::path::PathBuf]) -> Result<Value, String> {
    ensure_editable(doc)?;
    if paths.is_empty() {
        return Err("Choose at least one comment file".to_string());
    }
    let mut imported = 0usize;
    let mut files = Vec::new();
    for path in paths {
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let before = comment_count(doc);
        let done =
            std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display())).and_then(
                |bytes| doc.apply(Edit::ImportData { name: name.clone(), bytes: std::sync::Arc::new(bytes) }),
            );
        if let Err(e) = done {
            // Those before it are in the document already.
            return Err(match files.len() {
                0 => e,
                _ => format!("{name}: {e}. Before it, {} came in", comments_text(imported)),
            });
        }
        let after = comment_count(doc);
        let added = after.saturating_sub(before);
        imported += added;
        files.push(json!({
            "path": path.display().to_string(),
            "name": name,
            "comments": added,
        }));
    }
    if imported > 0 {
        toast::success(format!("Imported {}", comments_text(imported)));
    } else {
        toast::info("There were no new comments to import");
    }
    Ok(json!({
        "imported": imported,
        "files": files,
        "comments": comment_count(doc),
    }))
}

/// The `comment.import` command: imports comments from XFDF/FDF files or
/// another PDF.
fn command_import(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(value) = args.opt::<Value>("paths")? {
        let list = value.as_array().ok_or_else(|| "paths must be an array of file paths".to_string())?;
        for item in list {
            let path = item.as_str().ok_or_else(|| "paths must hold strings".to_string())?;
            paths.push(PathBuf::from(path));
        }
    }
    if let Some(path) = args.opt::<String>("path")? {
        paths.push(PathBuf::from(path));
    }
    if !paths.is_empty() {
        return import_comment_paths(doc, &paths);
    }
    if command::from_automation() {
        return Err("Pass path or paths to import comments from automation".to_string());
    }
    spawn_local(async move {
        if let Some(paths) = crate::doc::ask_open(
            doc,
            ripplet::dialogs::OpenDialog::files().multiple().prompt("Import Comments"),
        )
        .await
            && let Err(error) = import_comment_paths(doc, &paths)
        {
            toast::error(error);
        }
    })
    .detach();
    Ok(json!({ "prompted": true }))
}

/// Finds a built-in stamp by its name or label, ignoring case, spaces and
/// punctuation.
fn find_stamp(name: &str) -> Result<StampKind, String> {
    let key = name.trim().to_ascii_lowercase().replace([' ', '_', '-'], "");
    let norm = |s: &str| s.to_ascii_lowercase().replace([' ', '_', '-'], "");
    StampKind::ALL
        .into_iter()
        .find(|k| {
            let name = norm(k.name());
            name == key || name.strip_prefix("pc") == Some(key.as_str()) || norm(k.label()) == key
        })
        .ok_or_else(|| {
            format!(
                "unknown stamp `{name}` ({})",
                StampKind::ALL.iter().map(|k| k.name()).collect::<Vec<_>>().join(", ")
            )
        })
}

/// The view-space rectangle of a built-in stamp centred at `center`.
fn stamp_view_rect(info: &PageInfo, kind: StampKind, center: [f32; 2]) -> [f32; 4] {
    let (w, h) = kind.size();
    let (w, h) = (w as f32, h as f32);
    let x = (center[0] - w / 2.0).clamp(0.0, (info.width - w).max(0.0));
    let y = (center[1] - h / 2.0).clamp(0.0, (info.height - h).max(0.0));
    [x, y, x + w, y + h]
}

fn add_builtin_stamp(
    doc: Doc,
    page: usize,
    kind: StampKind,
    rect_view: Option<[f32; 4]>,
    by: Option<String>,
    author_name: String,
) -> Result<Value, String> {
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    let info = pages.get(page).cloned().ok_or_else(|| "The document has no pages".to_string())?;
    let r = rect_view.unwrap_or_else(|| stamp_view_rect(&info, kind, [info.width / 2.0, info.height / 2.0]));
    let rect = view_rect_to_user(&info, r);
    let dynamic_line = if kind.group() == pdfcraft_engine::StampGroup::Dynamic {
        Some(by.unwrap_or_else(|| {
            let who = author_name.clone();
            crate::doc::with_session(|s| s.stamp_by_line(&who))
        }))
    } else {
        None
    };
    let shape = Shape::Stamp { rect, stamp: kind, by: dynamic_line };
    let style = Style::default_for(&shape);
    let before: HashSet<(usize, usize)> = doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
    doc.apply(Edit::AddAnnotation(NewAnnotation {
        page,
        shape,
        style,
        contents: String::new(),
        author: author_name,
    }))?;
    match added_result(doc, page, &before)? {
        Some(value) => Ok(value),
        None => Ok(json!({ "added": true, "type": "stamp", "page": page + 1 })),
    }
}

/// The `comment.stamp` command: places a built-in or custom stamp.
fn command_stamp(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let stamp_arg =
        args.opt::<String>("stamp")?.or(args.opt::<String>("kind")?.or(args.opt::<String>("type")?));
    let path_arg = args.opt::<String>("path")?.or(args.opt::<String>("file")?);
    let has_placement = args.opt::<Value>("page")?.is_some()
        || args.opt::<Value>("rect")?.is_some()
        || args.opt::<Value>("at")?.is_some();
    if command::from_automation() && stamp_arg.is_none() && path_arg.is_none() {
        let stamps: Vec<Value> = StampKind::ALL
            .into_iter()
            .map(|k| {
                json!({ "name": k.name(), "label": k.label(), "group": match k.group() {
                pdfcraft_engine::StampGroup::StandardBusiness => "standard",
                pdfcraft_engine::StampGroup::SignHere => "sign-here",
                pdfcraft_engine::StampGroup::Dynamic => "dynamic",
            } })
            })
            .collect();
        return Ok(json!({ "stamps": stamps, "count": stamps.len(), "prompted": false }));
    }
    if !command::from_automation() && !has_placement && stamp_arg.is_none() && path_arg.is_none() {
        open_stamp(doc);
        return Ok(json!({ "prompted": true }));
    }
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => crate::doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
    let center = match args.opt::<Value>("at")?.as_ref() {
        Some(v) => parse_point(v, "at")?,
        None => [info.width / 2.0, info.height / 2.0],
    };
    let rect_view = match args.opt::<Value>("rect")?.as_ref() {
        Some(v) => parse_rect(Some(v), "rect")?,
        None => None,
    };
    let author_name = args.opt::<String>("author")?.unwrap_or_else(author);
    if let Some(path) = path_arg {
        ensure_editable(doc)?;
        let path = PathBuf::from(path);
        let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let rect_user = match rect_view {
            Some(r) => view_rect_to_user(&info, r),
            None => {
                let point = view_point_to_user(&info, center);
                [point[0], point[1], point[0], point[1]]
            }
        };
        let before: HashSet<(usize, usize)> =
            doc.annotations.get_untracked().iter().map(|a| a.key()).collect();
        doc.apply(Edit::AddCustomStamp {
            page,
            rect: rect_user,
            name: name.clone(),
            file: pdfcraft_engine::MarkFile {
                name: name.clone(),
                bytes: std::sync::Arc::new(bytes),
                page: 0,
            },
            author: author_name,
            line: args.opt::<String>("line")?,
        })?;
        return match added_result(doc, page, &before)? {
            Some(value) => Ok(value),
            None => Ok(json!({ "added": true, "type": "custom-stamp", "name": name, "page": page + 1 })),
        };
    }
    let kind = match stamp_arg.as_deref() {
        Some(name) => find_stamp(name)?,
        None => StampKind::Approved,
    };
    let by = args.opt::<String>("by")?;
    add_builtin_stamp(doc, page, kind, rect_view, by, author_name)
}

/// Opens the built-in stamp chooser for the current page.
fn open_stamp(doc: Doc) {
    let ui = ui();
    untrack(|| {
        batch(|| {
            ui.stamp_doc.set(Some(doc));
            ui.stamp_choice.set(0);
            ui.stamp_open.set(true);
        });
    });
}

fn confirm_stamp(ui_handle: Ui) {
    let Some(doc) = ui_handle.stamp_doc.get_untracked() else {
        ui_handle.stamp_open.set(false);
        return;
    };
    let kind =
        StampKind::ALL.get(ui_handle.stamp_choice.get_untracked()).copied().unwrap_or(StampKind::Approved);
    let page = doc.current.get_untracked();
    match add_builtin_stamp(doc, page, kind, None, None, author()) {
        Ok(_) => ui_handle.stamp_open.set(false),
        Err(error) => {
            toast::error(error);
        }
    }
}

fn stamp_body(ui_handle: Ui) -> impl IntoElement {
    let t = use_theme();
    let choices: Vec<(usize, SharedString)> = StampKind::ALL
        .iter()
        .enumerate()
        .map(|(i, k)| (i, SharedString::from(format!("{} ({})", k.label(), k.name()))))
        .collect();
    div()
        .w(px(420.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Choose a stamp to place in the middle of the current page."),
        )
        .child(select("stamp-choice", ui_handle.stamp_choice, choices))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("stamp-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui_handle.stamp_open.set(false)),
                )
                .child(
                    button("stamp-place", "Place", Variant::Primary)
                        .on_click(move |_, _, _| confirm_stamp(ui_handle)),
                ),
        )
}

/// The `annot.replace` command: replaces selected text (or given quads/rect)
/// with a grouped strikeout and caret holding replacement text.
/// An error on turned pages, for what would be turned with them.
fn upright(info: &PageInfo, what: &str) -> Result<(), String> {
    match info.rotation % 360 {
        0 => Ok(()),
        _ => Err(format!(
            "{what} would lie on its side on this turned page. Use a text box, or strike-out with a note"
        )),
    }
}

fn command_replace(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let text = args.opt::<String>("text")?;
    let height = args.opt::<f64>("height")?;
    let _ = height;
    let (page, quads) = if let Some(value) = args.opt::<Value>("quads")? {
        let parsed = parse_quads(&value)?;
        if parsed.is_empty() {
            return Err("quads must not be empty".to_string());
        }
        let page = match args.opt::<Value>("page")? {
            Some(spec) => crate::doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
            None => doc.current.get_untracked().min(pages.len() - 1),
        };
        let info = pages.get(page).cloned().ok_or_else(|| "The document has no pages".to_string())?;
        let quads = parsed.iter().map(|q| view_quad_to_user(&info, q)).collect();
        (page, quads)
    } else if let Some(r) = parse_rect(args.opt::<Value>("rect")?.as_ref(), "rect")? {
        let page = match args.opt::<Value>("page")? {
            Some(spec) => crate::doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
            None => doc.current.get_untracked().min(pages.len() - 1),
        };
        let info = pages.get(page).cloned().ok_or_else(|| "The document has no pages".to_string())?;
        (page, vec![info.view_rect_to_quad(r)])
    } else {
        let selection =
            doc.selection.get_untracked().ok_or_else(|| "Select some text to replace".to_string())?;
        let (start, end) = selection.ordered();
        if start.page != end.page {
            return Err("Replace text works on one page: select text on a single page".to_string());
        }
        let page = start.page;
        let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
        let texts = text::ensure_pages_sync(doc, &[page])?;
        let Some(page_text) = texts.first() else {
            return Err("Couldn't read the page's text".to_string());
        };
        let Some(range) = selection.range_on(page, page_text.glyphs.len()) else {
            return Err("Select some text to replace".to_string());
        };
        let rects = page_text.line_rects(range);
        let quads: Vec<[f64; 8]> = rects.iter().map(|r| info.view_rect_to_quad(*r)).collect();
        if quads.is_empty() {
            return Err("Select some text to replace".to_string());
        }
        (page, quads)
    };
    if let Some(info) = pages.get(page) {
        upright(info, "Replacement text")?;
    }
    if let Some(text) = text {
        let strike = Style::default_for(&Shape::TextMarkup { kind: Markup::StrikeOut, quads: Vec::new() });
        let caret = Style::default_for(&Shape::Caret { rect: [0.0; 4] });
        let author_name = args.opt::<String>("author")?.unwrap_or_else(author);
        doc.apply(Edit::ReplaceText { page, quads, text: text.clone(), author: author_name, strike, caret })?;
        return Ok(json!({
            "replaced": true,
            "page": page + 1,
            "text": text,
        }));
    }
    if command::from_automation() {
        return Err("Pass text to replace from automation".to_string());
    }
    let ui_handle = ui();
    COMPOSER_DOC.with(|d| *d.borrow_mut() = Some(doc));
    COMPOSER.with(|c| *c.borrow_mut() = Some(Composer::Replace { page, quads }));
    untrack(|| {
        ui_handle.composer_title.set("Replace Text".to_string());
        ui_handle.composer_text.set(String::new());
        ui_handle.composer_error.set(String::new());
        ui_handle.composer_open.set(true);
    });
    Ok(json!({ "prompted": true, "page": page + 1 }))
}

/// Selects a commenting tool, switches to the Comment tool, and applies text
/// markup at once when text is selected.
fn select_tool(ws: Workspace, tool: AnnotTool) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    set_active_tool(tool);
    view::set_tool(Tool::Comment);
    cancel_draft();
    if tool.markup_kind().is_some() && doc.selection.get_untracked().is_some() {
        let ids = apply_markup(doc, tool)?;
        return Ok(json!({
            "tool": tool.as_str(),
            "active": true,
            "applied": ids.len(),
            "ids": ids,
        }));
    }
    Ok(json!({ "tool": tool.as_str(), "active": true, "applied": 0 }))
}

/// Registers every annotation command on the app's workspace. Call from the
/// app's command registration setup.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("annot.list", "List Annotations")
            .category("Comment")
            .description("List the document's annotations and comment threads as JSON")
            .hide_from_palette()
            .run_with(move |_| command_list(ws)),
    );
    command::register(
        Command::new("annot.add", "Add Annotation")
            .category("Comment")
            .description("Add a comment or annotation by type, page, geometry, text and colour")
            .param(Param::string(
                "type",
                "Type: note, highlight, underline, strikeout, rectangle, ellipse, line, arrow, ink or freetext",
            ))
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .param(Param::json("quads", "Text-markup quads in page points (8 numbers or 4 [x,y] points each)").optional())
            .param(Param::string("text", "Comment text").optional())
            .param(Param::json("color", "Colour as #rrggbb or [r, g, b] (0–1 or 0–255)").optional())
            .param(Param::number("opacity", "Opacity from 0 to 1").optional())
            .param(Param::number("width", "Border or stroke width in points").optional())
            .param(Param::number("font_size", "Free-text font size in points").optional())
            .param(Param::string("author", "Comment author").optional())
            .param(Param::json("at", "Sticky-note top-left [x, y] in page points").optional())
            .param(Param::json("from", "Line start [x, y] in page points").optional())
            .param(Param::json("to", "Line end [x, y] in page points").optional())
            .param(Param::json("points", "Ink points or line endpoints [[x, y], ...] in page points").optional())
            .param(Param::json("strokes", "Ink strokes: arrays of [x, y] page points").optional())
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_add(ws, args)),
    );
    command::register(
        Command::new("annot.delete", "Delete Annotation")
            .category("Comment")
            .description("Delete the selected annotation, or the one named by id")
            .keys("delete")
            .yield_to_text_input()
            .param(
                Param::json("id", "Annotation id \"PAGE:INDEX\" from annot.list (defaults to selection)")
                    .optional(),
            )
            .enabled_when(move || {
                ws.doc().is_some_and(|d| {
                    d.read_only.get().is_none()
                        && (command::from_automation()
                            || (!d.organize.get_untracked() && d.selected_annot.get_untracked().is_some()))
                })
            })
            .run_with(move |args| command_delete(ws, args)),
    );
    command::register(
        Command::new("annot.edit", "Edit Annotation Text")
            .category("Comment")
            .description("Edit the selected annotation's text, or set it at once with text")
            .param(Param::json("id", "Annotation id \"PAGE:INDEX\" (defaults to selection)").optional())
            .param(Param::string("text", "New text (opens the edit dialog when left out)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_edit(ws, args)),
    );
    command::register(
        Command::new("annot.reply", "Reply to Annotation")
            .category("Comment")
            .description("Reply to an annotation, or open the reply composer with no text")
            .param(Param::json("id", "Annotation id \"PAGE:INDEX\" (defaults to selection)").optional())
            .param(Param::string("text", "Reply text (opens the reply dialog when left out)").optional())
            .param(Param::string("author", "Reply author").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_reply(ws, args)),
    );
    command::register(
        Command::new("annot.replace", "Replace Text")
            .category("Comment")
            .description("Replace selected text (or rect/quads) with a grouped strikeout and caret holding replacement text")
            .param(Param::string("text", "Replacement text (opens the composer when left out)").optional())
            .param(Param::json("page", "Page number from 1 or label").optional())
            .param(Param::json("rect", "Text box [x0, y0, x1, y1] in displayed page points").optional())
            .param(Param::json("quads", "Text quads in displayed page points, as annot.add takes them").optional())
            .param(Param::string("author", "Author name").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_replace(ws, args)),
    );
    command::register(
        Command::new("comment.copy", "Copy comments")
            .category("Comment")
            .description("Copy the selected comment, or the one named by id, as XFDF")
            .param(Param::json("id", "Annotation id \"PAGE:INDEX\" (defaults to the selection)").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_copy(ws, args)),
    );
    command::register(
        Command::new("comment.paste", "Paste comments")
            .category("Comment")
            .description("Paste copied comments onto a page as new comments")
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("offset", "Offset [dx, dy] in PDF user-space points").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_paste(ws, args)),
    );
    command::register(
        Command::new("comment.flatten", "Flatten comments")
            .category("Comment")
            .description("Flatten every comment on every page into page content, as one undoable edit")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| command_flatten(ws)),
    );
    command::register(
        Command::new("comment.hide_all", "Hide all comments")
            .category("Comment")
            .description("Hide or show every comment on the page; form fields and links still draw")
            .param(Param::boolean("hide", "Hide comments (default toggles)").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_hide_all(ws, args)),
    );
    command::register(
        Command::new("comment.summarize", "Summarize comments")
            .category("Comment")
            .description("Create a new PDF listing every comment with author, type, date, text and replies, off the UI thread with progress and cancel")
            .param(Param::string("sort", "Sort order: Page (default), Author, Date or Type").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_summarize(ws, args)),
    );
    command::register(
        Command::new("comment.export", "Export all comments to data file…")
            .category("Comment")
            .description("Export every comment as XFDF or FDF, off the UI thread with progress and cancel; returns the data inline under automation when no path is given")
            .param(Param::string("path", "The file to write (asks when left out)").optional())
            .param(Param::string("format", "Data format: xfdf (default) or fdf").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_export(ws, args)),
    );
    command::register(
        Command::new("comment.import", "Import comments…")
            .category("Comment")
            .description("Import comments from XFDF or FDF files, or from another PDF, as undoable edits")
            .param(Param::string("path", "Comment file to import").optional())
            .param(Param::json("paths", "Comment files to import, as a JSON array").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_import(ws, args)),
    );
    command::register(
        Command::new("comment.stamp", "Add a stamp")
            .category("Comment")
            .description("Place a built-in or custom stamp on a page; lists the built-in stamps under automation when called with no arguments")
            .param(Param::string("stamp", "Built-in stamp name (e.g. Approved, Draft, Confidential, SignHere, DynApproved)").optional())
            .param(Param::string("kind", "Alias for stamp").optional())
            .param(Param::string("path", "Custom stamp picture or PDF file").optional())
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in displayed page points").optional())
            .param(Param::json("at", "Centre [x, y] in displayed page points").optional())
            .param(Param::string("by", "Dynamic stamp's second line").optional())
            .param(Param::string("line", "Custom stamp's text line template").optional())
            .param(Param::string("author", "Author name").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_stamp(ws, args)),
    );
    for tool in AnnotTool::ALL {
        let description = match tool {
            AnnotTool::Note => "Place a sticky note by clicking the page, then type its text".to_string(),
            AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut | AnnotTool::Squiggly => {
                format!("Mark the selected text, or drag over text to {}", tool.label().to_lowercase())
            }
            AnnotTool::Rectangle => "Drag a rectangle on the page".to_string(),
            AnnotTool::Ellipse => "Drag an oval on the page".to_string(),
            AnnotTool::Line => "Drag a line on the page".to_string(),
            AnnotTool::Arrow => "Drag an arrow on the page".to_string(),
            AnnotTool::Polygon => {
                "Click the corners of a polygon; a double click or Enter ends it".to_string()
            }
            AnnotTool::PolyLine => {
                "Click the points of connected lines; a double click or Enter ends them".to_string()
            }
            AnnotTool::Cloud => "Click the corners of a cloud; a double click or Enter ends it".to_string(),
            AnnotTool::Ink => "Draw freehand on the page".to_string(),
            AnnotTool::FreehandHighlight => "Sweep a translucent highlight across the page".to_string(),
            AnnotTool::FreeText => "Drag a box and type text in it".to_string(),
            AnnotTool::Callout => "Drag a box to place a callout with a leader line".to_string(),
            AnnotTool::Caret => "Click where text should be inserted, then type it".to_string(),
            AnnotTool::Attach => "Click the page and choose a file to attach".to_string(),
            AnnotTool::Eraser => "Drag over freehand drawings to erase them".to_string(),
        };
        let mut cmd = Command::new(tool.command_id(), tool.label())
            .category("Comment")
            .description(description)
            .enabled_when(move || ws.doc().is_some());
        if tool == AnnotTool::Attach {
            cmd = cmd
                .param(
                    Param::string("path", "File to attach (omitted: click the page and pick a file)")
                        .optional(),
                )
                .param(
                    Param::json("page", "Page number from 1 or label (defaults to the shown page)")
                        .optional(),
                )
                .param(Param::json("at", "Icon top-left [x, y] in displayed page points").optional());
        }
        if tool == AnnotTool::Eraser {
            cmd = cmd
                .param(
                    Param::json("id", "Drawing annotation id \"PAGE:INDEX\" (defaults to the selection)")
                        .optional(),
                )
                .param(Param::json("points", "Eraser path [[x, y], …] in displayed page points").optional())
                .param(Param::json("path", "Alias for points").optional())
                .param(Param::number("radius", "Eraser radius in PDF points (default 8)").optional());
        }
        command::register(cmd.run_with(move |args| {
            if tool == AnnotTool::Attach && args.opt::<String>("path")?.is_some() {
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
                let at_view = match args.opt::<Value>("at")?.as_ref() {
                    Some(value) => parse_point(value, "at")?,
                    None => [36.0, 36.0],
                };
                let path = args.opt::<String>("path")?.unwrap_or_default();
                return attach_file(
                    doc,
                    page,
                    view_point_to_user(&info, at_view),
                    std::path::Path::new(&path),
                );
            }
            if tool == AnnotTool::Eraser
                && (args.opt::<Value>("id")?.is_some()
                    || args.opt::<Value>("points")?.is_some()
                    || args.opt::<Value>("path")?.is_some())
            {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                let id_value = args.opt::<Value>("id")?;
                let (page, index) = target_key(doc, id_value.as_ref())?;
                let info = doc
                    .pages
                    .get_untracked()
                    .get(page)
                    .cloned()
                    .ok_or_else(|| "The page no longer exists".to_string())?;
                let points_value = args
                    .opt::<Value>("points")?
                    .or(args.opt::<Value>("path")?)
                    .ok_or_else(|| "pass points or path to erase a drawing from automation".to_string())?;
                let path: Vec<[f64; 2]> = parse_points(&points_value, "points")?
                    .into_iter()
                    .map(|p| view_point_to_user(&info, p))
                    .collect();
                if path.len() < 2 {
                    return Err("The eraser path needs at least two points".to_string());
                }
                let radius = args.opt::<f64>("radius")?.unwrap_or(8.0);
                if !radius.is_finite() || radius <= 0.0 || radius > 500.0 {
                    return Err("radius must be a positive number up to 500".to_string());
                }
                doc.apply(Edit::EraseInk { page, index, path, radius })?;
                return Ok(json!({
                    "erased": true,
                    "id": format!("{}:{}", page + 1, index),
                    "page": page + 1,
                }));
            }
            select_tool(ws, tool)
        }));
    }
}

// ===========================================================================
// Painting the selection frame, handles and live draft
// ===========================================================================

/// Paints the selection outline and eight handles of the selected annotation
/// on `page`, if it belongs to this page.
#[allow(clippy::too_many_arguments)]
pub fn paint_selection(
    window: &mut Window,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    annotations: &[AnnotInfo],
    selected: Option<(usize, usize)>,
    accent: Hsla,
) {
    let Some((sp, si)) = selected else { return };
    if sp != page {
        return;
    }
    let Some(a) = annotations.iter().find(|a| a.page == page && a.index == si) else { return };
    let (vr, dragging) = selection_rect(a, info);
    let r = viewer::rotate_rect(vr, info.width, info.height, rotation);
    let (ox, oy) = (f32::from(page_bounds.origin.x), f32::from(page_bounds.origin.y));
    let x = ox + r[0] * zoom;
    let y = oy + r[1] * zoom;
    let w = ((r[2] - r[0]) * zoom).max(1.0);
    let h = ((r[3] - r[1]) * zoom).max(1.0);
    let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let tint = if dragging { 0.12 } else { 0.0 };
    window.paint_quad(fill(bounds, Hsla { a: tint, ..accent }).border_widths(px(1.5)).border_color(accent));
    if !resizable(&a.subtype) {
        return;
    }
    // Eight handles: corners and edge midpoints.
    let hs = 7.0;
    let points = [
        (x, y),
        (x + w / 2., y),
        (x + w, y),
        (x + w, y + h / 2.),
        (x + w, y + h),
        (x + w / 2., y + h),
        (x, y + h),
        (x, y + h / 2.),
    ];
    for (hx, hy) in points {
        let hb = Bounds::new(point(px(hx - hs / 2.), px(hy - hs / 2.)), size(px(hs), px(hs)));
        window.paint_quad(
            fill(hb, Hsla { h: 0.0, s: 0.0, l: 1.0, a: 0.96 }).border_widths(px(1.5)).border_color(accent),
        );
    }
}

/// A point in page view space as window pixels.
fn view_point_screen(
    p: [f32; 2],
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
) -> (f32, f32) {
    let (rx, ry) = viewer::rotate_point(p[0], p[1], info.width, info.height, rotation);
    (f32::from(page_bounds.origin.x) + rx * zoom, f32::from(page_bounds.origin.y) + ry * zoom)
}

/// Paints a small filled square/dot at window coordinates.
/// How far the eraser reaches, in points.
fn eraser_radius() -> f32 {
    (ui().width.get_untracked() / 2.).max(4.0)
}

fn paint_dot(window: &mut Window, x: f32, y: f32, radius: f32, color: Hsla) {
    let b = Bounds::new(point(px(x - radius), px(y - radius)), size(px(radius * 2.), px(radius * 2.)));
    window.paint_quad(fill(b, color));
}

/// Paints an outline rectangle at window coordinates.
fn paint_outline(window: &mut Window, x: f32, y: f32, w: f32, h: f32, color: Hsla, line: f32) {
    if w <= 0. || h <= 0. {
        return;
    }
    let b = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    window.paint_quad(fill(b, Hsla { a: 0.0, ..color }).border_widths(px(line)).border_color(color));
}

/// Paints the live preview of the drawing gesture on `page`.
pub fn paint_draft(
    window: &mut Window,
    doc: Doc,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
) {
    let draft = DRAFT.with(|d| d.borrow().clone());
    let Some(draft) = draft else { return };
    if draft.doc != doc.id || draft.page != page {
        return;
    }
    let Some(&first) = draft.points.first() else { return };
    let ui = ui();
    let color = ui.color.get_untracked();
    let opacity = ui.opacity.get_untracked().clamp(0.1, 1.0);
    let preview = Hsla { a: (color.a * opacity).clamp(0.1, 1.0), ..color };
    let line = (ui.width.get_untracked().max(1.0) * zoom).max(1.5);
    match draft.tool {
        AnnotTool::Ink | AnnotTool::FreehandHighlight | AnnotTool::Eraser => {
            // As wide as what it takes away.
            let line = if draft.tool == AnnotTool::Eraser { eraser_radius() * 2. * zoom } else { line };
            if draft.points.len() < 2 {
                let (x, y) = view_point_screen(first, page_bounds, zoom, rotation, info);
                paint_dot(window, x, y, (line / 2.).max(1.5), preview);
                return;
            }
            for pair in draft.points.windows(2) {
                let (x0, y0) = view_point_screen(pair[0], page_bounds, zoom, rotation, info);
                let (x1, y1) = view_point_screen(pair[1], page_bounds, zoom, rotation, info);
                let dist = (x1 - x0).hypot(y1 - y0);
                let steps = ((dist / 2.0).ceil() as usize).clamp(1, 400);
                for step in 0..=steps {
                    let t = step as f32 / steps as f32;
                    paint_dot(window, x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, (line / 2.).max(1.5), preview);
                }
            }
        }
        tool if tool.has_corners() && !placing_corners(doc) => {}
        AnnotTool::Line | AnnotTool::Arrow | AnnotTool::Polygon | AnnotTool::PolyLine | AnnotTool::Cloud => {
            let mut corners = draft.points.clone();
            corners.extend(draft.hover);
            let screen: Vec<(f32, f32)> =
                corners.iter().map(|p| view_point_screen(*p, page_bounds, zoom, rotation, info)).collect();
            let mut side = |(x0, y0): (f32, f32), (x1, y1): (f32, f32), color: Hsla| {
                let steps = (((x1 - x0).hypot(y1 - y0) / 2.0).ceil() as usize).clamp(1, 600);
                for step in 0..=steps {
                    let t = step as f32 / steps as f32;
                    paint_dot(window, x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, (line / 2.).max(1.5), color);
                }
            };
            for pair in screen.windows(2) {
                side(pair[0], pair[1], preview);
            }
            // How it would close if it ended here.
            if matches!(draft.tool, AnnotTool::Polygon | AnnotTool::Cloud) && screen.len() > 2 {
                side(screen[screen.len() - 1], screen[0], Hsla { a: preview.a * 0.35, ..preview });
            }
            if draft.tool.has_corners() {
                for &(x, y) in &screen[..draft.points.len()] {
                    paint_dot(window, x, y, (line / 2.).max(3.), preview);
                }
            }
        }
        AnnotTool::Rectangle
        | AnnotTool::Ellipse
        | AnnotTool::FreeText
        | AnnotTool::Callout
        | AnnotTool::Caret => {
            let last = *draft.points.last().unwrap_or(&first);
            let r =
                [first[0].min(last[0]), first[1].min(last[1]), first[0].max(last[0]), first[1].max(last[1])];
            let rr = viewer::rotate_rect(r, info.width, info.height, rotation);
            let x = f32::from(page_bounds.origin.x) + rr[0] * zoom;
            let y = f32::from(page_bounds.origin.y) + rr[1] * zoom;
            let w = (rr[2] - rr[0]) * zoom;
            let h = (rr[3] - rr[1]) * zoom;
            if draft.tool == AnnotTool::Ellipse && w > 2. && h > 2. {
                let (cx, cy) = (x + w / 2., y + h / 2.);
                let (rx, ry) = (w / 2., h / 2.);
                for step in 0..48 {
                    let a = step as f32 / 48. * std::f32::consts::TAU;
                    paint_dot(window, cx + rx * a.cos(), cy + ry * a.sin(), (line / 2.).max(1.25), preview);
                }
            } else {
                paint_outline(window, x, y, w, h, preview, line);
            }
        }
        AnnotTool::Note => {
            let (x, y) = view_point_screen(first, page_bounds, zoom, rotation, info);
            paint_outline(window, x, y, 20.0 * zoom, 20.0 * zoom, preview, line);
        }
        AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::StrikeOut | AnnotTool::Squiggly => {}
        AnnotTool::Attach => {}
    }
}

// ===========================================================================
// Comments panel
// ===========================================================================

/// A row of the Comments panel.
#[derive(Clone, PartialEq)]
enum CommentRow {
    /// The page the comments below are on, and its label.
    Page(usize, String),
    /// An annotation by its place in the document's list, and how deep in its
    /// thread it is.
    Comment(usize, usize),
}

fn comment_rows(annotations: &[AnnotInfo], pages: &[crate::doc::PageInfo]) -> Vec<CommentRow> {
    let places: HashMap<_, _> = annotations.iter().enumerate().map(|(i, a)| (a.key(), i)).collect();
    let threads = threads(annotations);
    let mut comments: Vec<&AnnotInfo> =
        annotations.iter().filter(|a| a.is_comment() && !a.is_group_member()).collect();
    comments.sort_by_key(|a| (a.page, a.index));
    let mut rows = Vec::new();
    let mut last_page = None;
    for a in comments {
        if last_page != Some(a.page) {
            last_page = Some(a.page);
            rows.push(CommentRow::Page(a.page, crate::doc::page_label(pages, a.page)));
        }
        rows.push(CommentRow::Comment(places[&a.key()], 0));
        for (reply, depth) in threads.get(&a.key()).into_iter().flatten() {
            rows.push(CommentRow::Comment(places[&reply.key()], *depth));
        }
    }
    rows
}

/// The Comments sidebar panel: top-level comments grouped by page, with
/// their replies indented beneath them.
pub fn comments_panel(doc: Doc) -> Component {
    component(move || {
        let list = ripplet::ListHandle::new();
        let rows = derived(move || comment_rows(&doc.annotations.get(), &doc.pages.get()));
        move |_, _| {
            let t = use_theme();
            let annotations = doc.annotations.get();
            let selected = doc.selected_annot.get();
            let read_only = doc.read_only.get().is_some();
            let count = rows.with(|r| r.iter().filter(|r| matches!(r, CommentRow::Comment(_, 0))).count());
            let header = div().text_size(t.scaled(11.)).text_color(t.muted).child(format!("{count}"));
            let empty = count == 0;
            let body: AnyElement = if empty {
                div()
                    .id("comments-empty")
                    .debug_selector(|| "comments-empty".into())
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(
                        div()
                            .text_size(t.scaled(13.))
                            .text_color(t.muted)
                            .text_center()
                            .child("This document has no comments"),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("comments-list")
                    .debug_selector(|| "comments-list".into())
                    .size_full()
                    .child(
                        variable_list(rows, &list, move |_, row: &CommentRow| {
                            let body = match row {
                                CommentRow::Page(page, label) => div()
                                    .id(("comments-page", *page))
                                    .px_2()
                                    .pt_2()
                                    .text_size(t.scaled(11.))
                                    .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.muted)
                                    .child(format!("PAGE {label}"))
                                    .into_any_element(),
                                CommentRow::Comment(at, depth) => match annotations.get(*at) {
                                    Some(a) => {
                                        comment_card(doc, a, *depth, selected == Some(a.key()), read_only)
                                            .into_any_element()
                                    }
                                    None => div().into_any_element(),
                                },
                            };
                            div().px_2().pb_1().child(body)
                        })
                        .size_full(),
                    )
                    .into_any_element()
            };
            sidebar::panel_frame(sidebar::COMMENTS, Some(header.into_any_element()), body)
        }
    })
    .key(("comments", doc.id.0 as usize))
}

/// One comment or reply card in the Comments panel.
fn comment_card(doc: Doc, a: &AnnotInfo, depth: usize, selected: bool, read_only: bool) -> impl IntoElement {
    let t = use_theme();
    let page = a.page;
    let index = a.index;
    let id = a.id();
    let color = a.color.map(|c| rgb_to_hsla(c.map(f64::from))).unwrap_or(t.accent);
    let kind = a.kind.clone();
    let author = a.author.clone().unwrap_or_default();
    let author = if author.is_empty() { "Unknown author".to_string() } else { author };
    let date = a.modified.clone().or_else(|| a.modified_pdf.clone()).unwrap_or_default();
    let text = a.contents.clone().unwrap_or_default();
    let has_text = !text.trim().is_empty();
    let edit_id = id.clone();
    let reply_id = id.clone();
    let delete_id = id.clone();
    let card = div()
        .id(SharedString::from(format!("comment-card-{page}-{index}")))
        .debug_selector(move || format!("comment-{page}-{index}"))
        .role(ripplet::gpui::Role::Button)
        .aria_label(format!("{kind}, page {}, {author}: {text}", page + 1))
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded_md()
        .border_1()
        .cursor_pointer()
        .map(|d| {
            if selected {
                d.bg(t.accent.opacity(0.16)).border_color(t.accent)
            } else {
                d.bg(t.surface).border_color(t.border).hover(move |s| s.bg(t.border.opacity(0.35)))
            }
        })
        .on_click(move |_, _, _| focus_annotation(doc, page, index))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(div().size(px(8.)).flex_none().rounded_full().bg(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(t.scaled(11.))
                        .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                        .text_color(t.muted)
                        .child(kind),
                )
                .when(!read_only, |d| {
                    d.child(
                        icon_button(
                            SharedString::from(format!("annot-card-reply-{page}-{index}")),
                            Icon::MessageSquare,
                            "Reply",
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            command::trigger("annot.reply", Args::new().with("id", reply_id.clone()));
                        }),
                    )
                })
                .when(!read_only && text_editable(a), |d| {
                    d.child(
                        icon_button(
                            SharedString::from(format!("annot-card-edit-{page}-{index}")),
                            Icon::Pencil,
                            "Edit text",
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            command::trigger("annot.edit", Args::new().with("id", edit_id.clone()));
                        }),
                    )
                })
                .when(!read_only, |d| {
                    d.child(
                        icon_button(
                            SharedString::from(format!("annot-card-delete-{page}-{index}")),
                            Icon::Trash2,
                            "Delete annotation",
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            doc.selected_annot.set(Some((page, index)));
                            command::trigger("annot.delete", Args::new().with("id", delete_id.clone()));
                        }),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child(div().truncate().max_w(px(110.)).text_color(t.text).child(author))
                .when(!date.is_empty(), |d| d.child(div().truncate().child(date))),
        )
        .when(has_text, |d| d.child(div().text_size(t.scaled(12.)).text_color(t.text).child(text)))
        .when(!has_text, |d| d.child(div().text_size(t.scaled(12.)).text_color(t.muted).child("(no text)")));
    div()
        .id(SharedString::from(format!("comment-thread-{page}-{index}-{depth}")))
        .w_full()
        .pl(px((depth.min(6) as f32) * 12.))
        .when(depth > 0, |d| d.border_l_2().border_color(t.accent.opacity(0.35)))
        .child(card)
}

// ===========================================================================
// Comment toolbar
// ===========================================================================

/// The small annotation toolbar shown above the page view while the Comment
/// tool is active, with the tool buttons and the colour/opacity controls.
pub fn toolbar(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let ui = ui();
            let active = ui.active.get();
            let color = ui.color.get();
            let opacity = ui.opacity.get();
            let width = ui.width.get();
            let color_open = ui.color_open.get();
            let mut root = div()
                .id("annot-toolbar")
                .debug_selector(|| "annot-toolbar".into())
                .flex_none()
                .flex()
                .flex_col()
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
                        .gap_1()
                        .px_2()
                        .h(px(crate::view::TOOL_ROW_HEIGHT))
                        .flex_none()
                        .children(AnnotTool::ALL.iter().map(|&tool| {
                            let on = active == tool;
                            let cmd = tool.command_id();
                            let tip = format!("{} tool", tool.label());
                            icon_button(
                                SharedString::from(format!("annot-tool-{}", tool.as_str())),
                                tool.icon(),
                                tip,
                                on,
                            )
                            .on_click(move |_, _, _| command::trigger(cmd, Args::new()))
                        }))
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(t.scaled(11.))
                                .text_color(t.muted)
                                .child(format!("{}%", (opacity * 100.).round())),
                        )
                        .child(
                            div()
                                .id("annot-color-toggle")
                                .debug_selector(|| "annot-color-toggle".into())
                                .focusable()
                                .tab_stop(true)
                                .role(ripplet::gpui::Role::Button)
                                .aria_label("Colour and opacity")
                                .tooltip(tooltip("Colour, opacity and stroke width"))
                                .size(t.scaled(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .map(|d| {
                                    if color_open {
                                        d.bg(t.accent.opacity(0.22)).text_color(t.accent)
                                    } else {
                                        d.text_color(t.muted)
                                            .hover(move |s| s.bg(t.border.opacity(0.7)).text_color(t.text))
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
                        ),
                );
            if color_open {
                root = root.child(
                    div()
                        .id("annot-style-panel")
                        .debug_selector(|| "annot-style-panel".into())
                        .flex()
                        .items_start()
                        .gap_4()
                        .px_3()
                        .pb_3()
                        .pt_1()
                        .border_t_1()
                        .border_color(t.border)
                        .child(
                            div()
                                .w(px(230.))
                                .flex_none()
                                .child(color_picker("annot-color", ui.color).no_alpha()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .w(px(180.))
                                .child(div().text_size(t.scaled(11.)).text_color(t.muted).child("OPACITY"))
                                .child(slider("annot-opacity", ui.opacity, 0.1..=1.0).step(0.01))
                                .child(
                                    div().text_size(t.scaled(11.)).text_color(t.muted).child("STROKE WIDTH"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(slider("annot-width", ui.width, 0.0..=20.0).step(0.5)),
                                        )
                                        .child(
                                            div()
                                                .w(px(38.))
                                                .text_size(t.scaled(11.))
                                                .text_color(t.muted)
                                                .child(format!("{:.1}", width)),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(t.scaled(11.))
                                        .text_color(t.muted)
                                        .child(format!("Tool: {}", active.label())),
                                ),
                        ),
                );
            }
            let _ = doc;
            root
        }
    })
    .key(("annot-toolbar", doc.id.0 as usize))
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn page(w: f32, h: f32) -> PageInfo {
        PageInfo { width: w, height: h, label: String::new(), crop: [0., 0., w, h], rotation: 0 }
    }

    #[test]
    fn segment_distance_measures_to_the_nearest_point_of_the_segment() {
        use super::segment_distance;
        assert!((segment_distance([5., 3.], [0., 0.], [10., 0.]) - 3.).abs() < 1e-5);
        assert!((segment_distance([-4., 3.], [0., 0.], [10., 0.]) - 5.).abs() < 1e-5, "past the start");
        assert!((segment_distance([13., 4.], [0., 0.], [10., 0.]) - 5.).abs() < 1e-5, "past the end");
        assert!((segment_distance([1., 1.], [1., 1.], [1., 1.])).abs() < 1e-5, "a point");
    }

    #[test]
    fn handles_get_arrows_that_match_their_direction() {
        use ripplet::gpui::CursorStyle;
        assert_eq!(super::handle_cursor(0), CursorStyle::ResizeUpLeftDownRight);
        assert_eq!(super::handle_cursor(4), CursorStyle::ResizeUpLeftDownRight);
        assert_eq!(super::handle_cursor(2), CursorStyle::ResizeUpRightDownLeft);
        assert_eq!(super::handle_cursor(6), CursorStyle::ResizeUpRightDownLeft);
        assert_eq!(super::handle_cursor(1), CursorStyle::ResizeUpDown);
        assert_eq!(super::handle_cursor(5), CursorStyle::ResizeUpDown);
        assert_eq!(super::handle_cursor(3), CursorStyle::ResizeLeftRight);
        assert_eq!(super::handle_cursor(7), CursorStyle::ResizeLeftRight);
    }

    #[test]
    fn view_and_user_space_round_trip() {
        let p = page(200., 300.);
        let [ux, uy] = p.view_to_user_f64(10., 20.);
        assert!((ux - 10.).abs() < 1e-4 && (uy - 280.).abs() < 1e-4);
        let [vx, vy] = p.user_to_view_f64(ux, uy);
        assert!((vx - 10.).abs() < 1e-4 && (vy - 20.).abs() < 1e-4);
    }

    #[test]
    fn colour_parsing_handles_hex_and_arrays() {
        assert_eq!(parse_color(&json!("#ff8000")).unwrap(), [1.0, 128.0 / 255.0, 0.0]);
        assert_eq!(parse_color(&json!([255, 0, 0])).unwrap(), [1.0, 0.0, 0.0]);
        assert_eq!(parse_color(&json!([0.0, 0.5, 1.0])).unwrap(), [0.0, 0.5, 1.0]);
        assert!(parse_color(&json!("nope")).is_err());
    }

    #[test]
    fn annotation_ids_round_trip() {
        let a = AnnotInfo {
            page: 2,
            index: 5,
            subtype: "Text".into(),
            kind: "Sticky Note".into(),
            intent: None,
            author: None,
            contents: None,
            modified: None,
            modified_pdf: None,
            name: None,
            parent: None,
            grouped: false,
            rect: [0.; 4],
            color: None,
            quads: Vec::new(),
            locked: false,
            points: Vec::new(),
            text_box: None,
            no_rotate: false,
            state: None,
        };
        assert_eq!(a.id(), "3:5");
        assert_eq!(a.type_name(), "note");
        assert!(a.is_comment());
    }
}

// ===========================================================================
// Moving and resizing the selected annotation
// ===========================================================================

/// A drag on an annotation: moving it, or resizing it by one of the eight
/// selection handles. While it runs only this small state changes (the
/// selection frame follows the pointer); the document gets one engine edit
/// when the drag ends.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Gesture {
    key: (usize, usize),
    /// The handle being dragged (0 = top-left, clockwise to 7 = left edge),
    /// or `None` to move the whole annotation.
    handle: Option<u8>,
    /// The annotation's view-space rect when the drag started.
    rect: [f32; 4],
    start: [f32; 2],
    now: [f32; 2],
}

thread_local! {
    static GESTURE: std::cell::Cell<Option<Gesture>> = const { std::cell::Cell::new(None) };
}

/// Marks that belong to words of the page.
fn on_text(a: &AnnotInfo) -> bool {
    matches!(a.subtype.as_str(), "Highlight" | "Underline" | "StrikeOut" | "Squiggly")
}

/// Forgets a running drag, changing nothing.
pub fn cancel_gesture() {
    GESTURE.set(None);
}

/// Subtypes the engine can resize (`Edit::ResizeAnnotation`).
fn resizable(subtype: &str) -> bool {
    matches!(subtype, "Square" | "Circle" | "FreeText")
}

fn handle_points(r: [f32; 4]) -> [[f32; 2]; 8] {
    let (mx, my) = ((r[0] + r[2]) / 2., (r[1] + r[3]) / 2.);
    [[r[0], r[1]], [mx, r[1]], [r[2], r[1]], [r[2], my], [r[2], r[3]], [mx, r[3]], [r[0], r[3]], [r[0], my]]
}

/// Starts moving or resizing an annotation when the press lands on the
/// selected one (or, with `any`, on any annotation, which it selects).
/// Returns whether a gesture started.
pub fn gesture_start(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
    any: bool,
) -> bool {
    if doc.read_only.get_untracked().is_some() {
        return false;
    }
    let Some(page) = layout.page_at_point(content_x, content_y) else { return false };
    let Some(info) = pages.get(page) else { return false };
    let Some(pt) = content_to_view(layout, page, info, content_x, content_y) else { return false };
    let annotations = doc.annotations.get_untracked();
    let find = |key: (usize, usize)| annotations.iter().find(|a| a.page == key.0 && a.index == key.1);
    let tolerance = 6.0 / layout.zoom.max(0.05);
    if let Some(key) = doc.selected_annot.get_untracked().filter(|k| k.0 == page)
        && let Some(a) = find(key)
        && !a.locked
        && !on_text(a)
    {
        let rect = annotation_view_rect(a, info);
        if resizable(&a.subtype) {
            for (i, h) in handle_points(rect).iter().enumerate() {
                if (pt[0] - h[0]).abs() <= tolerance && (pt[1] - h[1]).abs() <= tolerance {
                    GESTURE.set(Some(Gesture { key, handle: Some(i as u8), rect, start: pt, now: pt }));
                    return true;
                }
            }
        }
        if pt[0] >= rect[0] - 2. && pt[0] <= rect[2] + 2. && pt[1] >= rect[1] - 2. && pt[1] <= rect[3] + 2. {
            GESTURE.set(Some(Gesture { key, handle: None, rect, start: pt, now: pt }));
            return true;
        }
    }
    if !any {
        return false;
    }
    let Some(key) = annotation_at(doc, layout, pages, content_x, content_y) else { return false };
    let Some(a) = find(key) else { return false };
    doc.selected_annot.set(Some(key));
    if doc.current.get_untracked() != key.0 {
        doc.current.set(key.0);
    }
    // Text marks stay on their words: a drag there selects text.
    if a.locked || on_text(a) {
        return false;
    }
    let rect = annotation_view_rect(a, info);
    GESTURE.set(Some(Gesture { key, handle: None, rect, start: pt, now: pt }));
    true
}

/// The cursor for an annotation drag at a content point: while a drag runs,
/// a closed hand (moving) or the handle's resize arrows; otherwise resize
/// arrows over the selected annotation's handles and an open hand over one
/// that can be moved (with `any`, over any annotation, as `gesture_start`
/// would grab). `None` where a press would not start a drag.
pub fn drag_cursor(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
    any: bool,
) -> Option<ripplet::gpui::CursorStyle> {
    use ripplet::gpui::CursorStyle;
    if let Some(g) = GESTURE.get() {
        return Some(g.handle.map_or(CursorStyle::ClosedHand, handle_cursor));
    }
    if doc.read_only.get_untracked().is_some() {
        return None;
    }
    let page = layout.page_at_point(content_x, content_y)?;
    let info = pages.get(page)?;
    let pt = content_to_view(layout, page, info, content_x, content_y)?;
    let annotations = doc.annotations.get_untracked();
    let find = |key: (usize, usize)| annotations.iter().find(|a| a.page == key.0 && a.index == key.1);
    let tolerance = 6.0 / layout.zoom.max(0.05);
    if let Some(key) = doc.selected_annot.get_untracked().filter(|k| k.0 == page)
        && let Some(a) = find(key)
        && !a.locked
        && !on_text(a)
    {
        let rect = annotation_view_rect(a, info);
        if resizable(&a.subtype) {
            for (i, h) in handle_points(rect).iter().enumerate() {
                if (pt[0] - h[0]).abs() <= tolerance && (pt[1] - h[1]).abs() <= tolerance {
                    return Some(handle_cursor(i as u8));
                }
            }
        }
        if pt[0] >= rect[0] - 2. && pt[0] <= rect[2] + 2. && pt[1] >= rect[1] - 2. && pt[1] <= rect[3] + 2. {
            return Some(CursorStyle::OpenHand);
        }
    }
    if !any {
        return None;
    }
    let key = annotation_at(doc, layout, pages, content_x, content_y)?;
    find(key).filter(|a| !a.locked && !on_text(a)).map(|_| CursorStyle::OpenHand)
}

/// The resize arrows for a selection handle (0 = top-left, clockwise).
fn handle_cursor(handle: u8) -> ripplet::gpui::CursorStyle {
    use ripplet::gpui::CursorStyle;
    match handle {
        0 | 4 => CursorStyle::ResizeUpLeftDownRight,
        2 | 6 => CursorStyle::ResizeUpRightDownLeft,
        1 | 5 => CursorStyle::ResizeUpDown,
        _ => CursorStyle::ResizeLeftRight,
    }
}

/// Follows the pointer during a gesture. Constant time: it only stores the
/// point; painting reads it.
pub fn gesture_move(layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    let Some(mut g) = GESTURE.get() else { return };
    let Some(info) = pages.get(g.key.0) else { return };
    if let Some(pt) = content_to_view(layout, g.key.0, info, content_x, content_y) {
        g.now = kept_on_page(&g, pt, info);
        GESTURE.set(Some(g));
    }
}

/// The point `to` moved so that what is dragged stays on its page.
fn kept_on_page(g: &Gesture, to: [f32; 2], info: &PageInfo) -> [f32; 2] {
    if g.handle.is_some() {
        return [to[0].clamp(0., info.width), to[1].clamp(0., info.height)];
    }
    let keep = |from: f32, to: f32, low: f32, high: f32, size: f32| {
        // One that is over the edge already may stay so, but not go farther.
        let (least, most) = ((-low).min(0.), (size - high).max(0.));
        from + (to - from).clamp(least, most)
    };
    [
        keep(g.start[0], to[0], g.rect[0], g.rect[2], info.width),
        keep(g.start[1], to[1], g.rect[1], g.rect[3], info.height),
    ]
}

/// The view-space rect the gesture would give its annotation now.
fn gesture_rect(g: &Gesture) -> [f32; 4] {
    let (dx, dy) = (g.now[0] - g.start[0], g.now[1] - g.start[1]);
    let mut r = g.rect;
    match g.handle {
        None => return [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy],
        Some(h) => {
            if matches!(h, 0 | 6 | 7) {
                r[0] += dx;
            }
            if matches!(h, 2..=4) {
                r[2] += dx;
            }
            if matches!(h, 0..=2) {
                r[1] += dy;
            }
            if matches!(h, 4..=6) {
                r[3] += dy;
            }
        }
    }
    const MIN: f32 = 4.0;
    let (x0, x1) = (r[0].min(r[2]), r[0].max(r[2]).max(r[0].min(r[2]) + MIN));
    let (y0, y1) = (r[1].min(r[3]), r[1].max(r[3]).max(r[1].min(r[3]) + MIN));
    [x0, y0, x1, y1]
}

/// Ends the gesture with one undoable edit; a press without movement only
/// selects.
pub fn gesture_end(doc: Doc) -> Result<(), String> {
    let Some(g) = GESTURE.take() else { return Ok(()) };
    if (g.now[0] - g.start[0]).hypot(g.now[1] - g.start[1]) < 0.75 {
        return Ok(());
    }
    let pages = doc.pages.get_untracked();
    let Some(info) = pages.get(g.key.0) else { return Ok(()) };
    let (page, index) = g.key;
    let user = |p: [f32; 2]| info.view_to_user_f64(f64::from(p[0]), f64::from(p[1]));
    let edit = match g.handle {
        None => {
            let (a, b) = (user(g.start), user(g.now));
            Edit::MoveAnnotation { page, index, dx: b[0] - a[0], dy: b[1] - a[1] }
        }
        Some(_) => {
            let r = gesture_rect(&g);
            let (a, b) = (user([r[0], r[1]]), user([r[2], r[3]]));
            Edit::ResizeAnnotation {
                page,
                index,
                rect: [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])],
            }
        }
    };
    doc.apply(edit)?;
    doc.selected_annot.set(Some(g.key));
    Ok(())
}

/// The selected annotation's view rect, following a running gesture.
fn selection_rect(a: &AnnotInfo, info: &PageInfo) -> ([f32; 4], bool) {
    match GESTURE.get() {
        Some(g) if g.key == (a.page, a.index) => (gesture_rect(&g), true),
        _ => (annotation_view_rect(a, info), false),
    }
}

#[cfg(test)]
mod gesture_tests {
    use super::{Gesture, gesture_rect, handle_points};

    fn g(handle: Option<u8>, to: [f32; 2]) -> Gesture {
        Gesture { key: (0, 0), handle, rect: [10., 20., 110., 70.], start: [50., 40.], now: to }
    }

    #[test]
    fn moving_shifts_the_whole_rect() {
        assert_eq!(gesture_rect(&g(None, [80., 30.])), [40., 10., 140., 60.]);
    }

    #[test]
    fn handles_move_their_own_edges() {
        // Bottom-right corner (4) grows the box; top-left (0) moves its origin.
        assert_eq!(gesture_rect(&g(Some(4), [70., 60.])), [10., 20., 130., 90.]);
        assert_eq!(gesture_rect(&g(Some(0), [40., 50.])), [0., 30., 110., 70.]);
        // Edge midpoints only move one edge.
        assert_eq!(gesture_rect(&g(Some(1), [90., 45.])), [10., 25., 110., 70.]);
        assert_eq!(gesture_rect(&g(Some(7), [20., 99.])), [-20., 20., 110., 70.]);
    }

    #[test]
    fn dragging_a_handle_past_the_other_side_flips_without_collapsing() {
        let r = gesture_rect(&g(Some(3), [-100., 40.]));
        assert!(r[0] < r[2] && r[1] < r[3], "{r:?}");
        let r = gesture_rect(&g(Some(5), [50., 40. - 50.]));
        assert!(r[3] - r[1] >= 4., "{r:?}");
    }

    #[test]
    fn handle_points_go_clockwise_from_top_left() {
        let h = handle_points([0., 0., 10., 20.]);
        assert_eq!(h[0], [0., 0.]);
        assert_eq!(h[2], [10., 0.]);
        assert_eq!(h[4], [10., 20.]);
        assert_eq!(h[7], [0., 10.]);
    }
}
