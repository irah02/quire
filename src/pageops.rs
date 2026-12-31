//! Page operations beyond reordering: Set Page Boxes and Crop Pages, Number
//! Pages, Rotate Pages by range, Page Properties (tab order) and Replace Pages.
//!
//! Every operation is an automation-friendly command that goes through
//! [`Doc::apply`] as one undoable engine edit, and opens a modal with the
//! same options when run interactively without arguments.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use pdfcraft_engine::{BoxSpec, Edit, LabelStyle, PageBox, TabOrder};
use ripplet::command::CommandResult;
use ripplet::dialogs::OpenDialog;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace, with_document};
use crate::view::use_theme;

/// A box on a page, in the order the engine lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoxKind {
    Media,
    Crop,
    Bleed,
    Trim,
    Art,
}

impl BoxKind {
    const ALL: [BoxKind; 5] = [BoxKind::Crop, BoxKind::Trim, BoxKind::Bleed, BoxKind::Art, BoxKind::Media];

    fn as_str(self) -> &'static str {
        match self {
            BoxKind::Media => "media",
            BoxKind::Crop => "crop",
            BoxKind::Bleed => "bleed",
            BoxKind::Trim => "trim",
            BoxKind::Art => "art",
        }
    }

    fn label(self) -> &'static str {
        match self {
            BoxKind::Media => "MediaBox",
            BoxKind::Crop => "CropBox",
            BoxKind::Bleed => "BleedBox",
            BoxKind::Trim => "TrimBox",
            BoxKind::Art => "ArtBox",
        }
    }

    fn engine(self) -> PageBox {
        match self {
            BoxKind::Media => PageBox::Media,
            BoxKind::Crop => PageBox::Crop,
            BoxKind::Bleed => PageBox::Bleed,
            BoxKind::Trim => PageBox::Trim,
            BoxKind::Art => PageBox::Art,
        }
    }

    fn parse(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        let key = lower.strip_suffix("box").unwrap_or(&lower);
        Self::ALL.into_iter().find(|b| b.as_str() == key)
    }

    fn index(self) -> usize {
        match self {
            BoxKind::Media => 0,
            BoxKind::Crop => 1,
            BoxKind::Bleed => 2,
            BoxKind::Trim => 3,
            BoxKind::Art => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoxMode {
    Margins,
    Rect,
    Remove,
}

impl BoxMode {
    fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().replace(['_', '-', ' '], "").as_str() {
            "margins" | "margin" => Some(BoxMode::Margins),
            "rect" | "rectangle" | "box" => Some(BoxMode::Rect),
            "remove" | "reset" | "default" | "none" => Some(BoxMode::Remove),
            _ => None,
        }
    }
}

/// A page-numbering style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumberStyle {
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
    None,
}

impl NumberStyle {
    const ALL: [NumberStyle; 6] = [
        NumberStyle::Decimal,
        NumberStyle::LowerRoman,
        NumberStyle::UpperRoman,
        NumberStyle::LowerAlpha,
        NumberStyle::UpperAlpha,
        NumberStyle::None,
    ];

    fn as_str(self) -> &'static str {
        match self {
            NumberStyle::Decimal => "decimal",
            NumberStyle::LowerRoman => "lower_roman",
            NumberStyle::UpperRoman => "upper_roman",
            NumberStyle::LowerAlpha => "lower_alpha",
            NumberStyle::UpperAlpha => "upper_alpha",
            NumberStyle::None => "none",
        }
    }

    fn label(self) -> &'static str {
        match self {
            NumberStyle::Decimal => "1, 2, 3",
            NumberStyle::LowerRoman => "i, ii, iii",
            NumberStyle::UpperRoman => "I, II, III",
            NumberStyle::LowerAlpha => "a, b, c",
            NumberStyle::UpperAlpha => "A, B, C",
            NumberStyle::None => "None (prefix only)",
        }
    }

    fn engine(self) -> LabelStyle {
        match self {
            NumberStyle::Decimal => LabelStyle::Decimal,
            NumberStyle::LowerRoman => LabelStyle::LowerRoman,
            NumberStyle::UpperRoman => LabelStyle::UpperRoman,
            NumberStyle::LowerAlpha => LabelStyle::LowerAlpha,
            NumberStyle::UpperAlpha => LabelStyle::UpperAlpha,
            NumberStyle::None => LabelStyle::None,
        }
    }

    fn parse(name: &str) -> Option<Self> {
        let key = name.trim().to_ascii_lowercase().replace(['_', '-', ' '], "");
        Self::ALL.into_iter().find(|s| s.as_str().replace('_', "") == key)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RotateChoice {
    Cw90,
    Ccw90,
    Half,
}

impl RotateChoice {
    fn degrees(self) -> i64 {
        match self {
            RotateChoice::Cw90 => 90,
            RotateChoice::Ccw90 => -90,
            RotateChoice::Half => 180,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrientationChoice {
    Both,
    Landscape,
    Portrait,
}

impl OrientationChoice {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubsetChoice {
    All,
    Odd,
    Even,
}

impl SubsetChoice {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabOrderChoice {
    Row,
    Column,
    Structure,
    Annotations,
}

impl TabOrderChoice {
    const ALL: [TabOrderChoice; 4] =
        [TabOrderChoice::Row, TabOrderChoice::Column, TabOrderChoice::Structure, TabOrderChoice::Annotations];

    fn as_str(self) -> &'static str {
        match self {
            TabOrderChoice::Row => "row",
            TabOrderChoice::Column => "column",
            TabOrderChoice::Structure => "structure",
            TabOrderChoice::Annotations => "annotations",
        }
    }

    fn label(self) -> &'static str {
        match self {
            TabOrderChoice::Row => "Use Row Order",
            TabOrderChoice::Column => "Use Column Order",
            TabOrderChoice::Structure => "Use Document Structure",
            TabOrderChoice::Annotations => "Unspecified",
        }
    }

    fn engine(self) -> TabOrder {
        match self {
            TabOrderChoice::Row => TabOrder::Row,
            TabOrderChoice::Column => TabOrder::Column,
            TabOrderChoice::Structure => TabOrder::Structure,
            TabOrderChoice::Annotations => TabOrder::Annotations,
        }
    }

    fn from_engine(order: TabOrder) -> Self {
        match order {
            TabOrder::Row => TabOrderChoice::Row,
            TabOrder::Column => TabOrderChoice::Column,
            TabOrder::Structure => TabOrderChoice::Structure,
            TabOrder::Annotations => TabOrderChoice::Annotations,
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().replace(['_', '-', ' '], "").as_str() {
            "row" | "rows" => Some(TabOrderChoice::Row),
            "column" | "columns" | "col" => Some(TabOrderChoice::Column),
            "structure" | "document" => Some(TabOrderChoice::Structure),
            "annotations" | "unspecified" | "none" => Some(TabOrderChoice::Annotations),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Ui {
    boxes_open: Signal<bool>,
    number_open: Signal<bool>,
    rotate_open: Signal<bool>,
    props_open: Signal<bool>,
    replace_open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    /// Range text shared by page dialogs.
    pages: Signal<String>,
    // Set Page Boxes / Crop
    box_kind: Signal<BoxKind>,
    box_mode: Signal<BoxMode>,
    margin_left: Signal<String>,
    margin_bottom: Signal<String>,
    margin_right: Signal<String>,
    margin_top: Signal<String>,
    rect_x0: Signal<String>,
    rect_y0: Signal<String>,
    rect_x1: Signal<String>,
    rect_y1: Signal<String>,
    // Number pages
    number_from: Signal<String>,
    number_to: Signal<String>,
    number_style: Signal<NumberStyle>,
    number_prefix: Signal<String>,
    number_start: Signal<String>,
    // Rotate pages
    rotate_choice: Signal<RotateChoice>,
    rotate_orientation: Signal<OrientationChoice>,
    rotate_subset: Signal<SubsetChoice>,
    // Page properties
    tab_order: Signal<TabOrderChoice>,
    // Replace pages
    replace_path: Signal<String>,
    replace_src_from: Signal<String>,
    error: Signal<String>,
}

/// The file a Replace Pages dialog was opened with.
#[derive(Clone)]
struct ReplaceSource {
    doc: pdfcraft_engine::DocId,
    path: String,
    name: String,
    bytes: Arc<Vec<u8>>,
    source_pages: usize,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static REPLACE: RefCell<Option<ReplaceSource>> = const { RefCell::new(None) };
}

/// Creates the page operation dialogs' signals.
pub fn init() {
    let ui = Ui {
        boxes_open: signal(false),
        number_open: signal(false),
        rotate_open: signal(false),
        props_open: signal(false),
        replace_open: signal(false),
        doc: signal(None),
        pages: signal(String::new()),
        box_kind: signal(BoxKind::Crop),
        box_mode: signal(BoxMode::Margins),
        margin_left: signal("0".to_string()),
        margin_bottom: signal("0".to_string()),
        margin_right: signal("0".to_string()),
        margin_top: signal("0".to_string()),
        rect_x0: signal("0".to_string()),
        rect_y0: signal("0".to_string()),
        rect_x1: signal("0".to_string()),
        rect_y1: signal("0".to_string()),
        number_from: signal("1".to_string()),
        number_to: signal("1".to_string()),
        number_style: signal(NumberStyle::Decimal),
        number_prefix: signal(String::new()),
        number_start: signal("1".to_string()),
        rotate_choice: signal(RotateChoice::Cw90),
        rotate_orientation: signal(OrientationChoice::Both),
        rotate_subset: signal(SubsetChoice::All),
        tab_order: signal(TabOrderChoice::Row),
        replace_path: signal(String::new()),
        replace_src_from: signal("1".to_string()),
        error: signal(String::new()),
    };
    // Another box has other numbers.
    effect(move || {
        ui.box_kind.get();
        if ui.boxes_open.get_untracked() {
            untrack(|| show_box(ui));
        }
    });
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

fn pages_json(pages: &[usize]) -> Vec<usize> {
    pages.iter().map(|p| p + 1).collect()
}

/// The 1-based pages selected or the current page.
fn default_targets(doc: Doc) -> Vec<usize> {
    crate::organize::targets(doc)
}

/// Parses a page range field; blank means all pages, as the field says.
fn parse_range(doc: Doc, text: &str) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if text.trim().is_empty() {
        return Ok((0..pages.len()).collect());
    }
    doc::parse_page_range_text(&pages, text)
}

/// Reads page arguments from automation (`pages`, `page` or `range`).
fn pages_from_args(doc: Doc, args: &Args, default_all: bool) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if let Some(value) = args.opt::<Value>("pages")? {
        return doc::parse_page_selection(&pages, doc.current.get_untracked(), &value);
    }
    if let Some(value) = args.opt::<Value>("page")? {
        let page = doc::resolve_page(&pages, doc.current.get_untracked(), &value)?;
        return Ok(vec![page]);
    }
    if let Some(range) = args.opt::<String>("range")?
        && !range.trim().is_empty()
    {
        return doc::parse_page_range_text(&pages, &range);
    }
    Ok(if default_all { (0..pages.len()).collect() } else { default_targets(doc) })
}

/// Parses a finite number from a dialog field.
fn field_number(signal: Signal<String>, what: &str) -> Result<f64, String> {
    let raw = signal.get_untracked();
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("Enter a number for {what}"))
}

/// Parses a non-negative integer from a dialog field.
fn field_u32(signal: Signal<String>, what: &str) -> Result<u32, String> {
    let raw = signal.get_untracked();
    let value: i64 = raw.trim().parse().map_err(|_| format!("Enter a whole number for {what}"))?;
    if value < 1 {
        return Err(format!("{what} must be 1 or more"));
    }
    u32::try_from(value).map_err(|_| format!("{what} is too large"))
}

/// Parses a 1-based page number from a dialog field.
fn field_page(signal: Signal<String>, what: &str, count: usize) -> Result<usize, String> {
    let raw = signal.get_untracked();
    let value: i64 = raw.trim().parse().map_err(|_| format!("Enter a page number for {what}"))?;
    if value < 1 || value as usize > count {
        return Err(format!("{what} must be between 1 and {count}"));
    }
    Ok(value as usize - 1)
}

/// Parses a JSON 4-number rectangle.
fn parse_rect_values(value: &Value, what: &str) -> Result<[f64; 4], String> {
    let items = value.as_array().ok_or_else(|| format!("{what} must be an array [x0, y0, x1, y1]"))?;
    if items.len() != 4 {
        return Err(format!("{what} must be an array [x0, y0, x1, y1]"));
    }
    let mut out = [0.0; 4];
    for (i, item) in items.iter().enumerate() {
        out[i] = item
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("{what} values must be numbers"))?;
    }
    Ok(out)
}

/// Reads margins from automation as `margins` ([left, bottom, right, top]) or
/// individual `left`, `bottom`, `right`, `top`, in the given unit.
fn margins_from_args(args: &Args) -> Result<Option<[f64; 4]>, String> {
    let unit =
        match args.opt::<String>("unit")?.as_deref().unwrap_or("pt").trim().to_ascii_lowercase().as_str() {
            "pt" | "point" | "points" => 1.0,
            "in" | "inch" | "inches" => 72.0,
            "mm" => 72.0 / 25.4,
            "cm" => 72.0 / 2.54,
            other => return Err(format!("unknown unit `{other}` (use pt, in, mm or cm)")),
        };
    if let Some(value) = args.opt::<Value>("margins")? {
        let mut m = parse_rect_values(&value, "margins")?;
        m = m.map(|v| v * unit);
        if m.iter().any(|v| *v < 0.0) {
            return Err("margins must be zero or more".to_string());
        }
        return Ok(Some(m));
    }
    if args.opt::<f64>("left")?.is_some()
        || args.opt::<f64>("bottom")?.is_some()
        || args.opt::<f64>("right")?.is_some()
        || args.opt::<f64>("top")?.is_some()
    {
        let m = [
            args.opt::<f64>("left")?.unwrap_or(0.0) * unit,
            args.opt::<f64>("bottom")?.unwrap_or(0.0) * unit,
            args.opt::<f64>("right")?.unwrap_or(0.0) * unit,
            args.opt::<f64>("top")?.unwrap_or(0.0) * unit,
        ];
        if m.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err("margins must be zero or more".to_string());
        }
        return Ok(Some(m));
    }
    Ok(None)
}

// ===========================================================================
// Set Page Boxes and Crop
// ===========================================================================

/// The JSON of one page's five boxes (media, crop, bleed, trim, art).
fn boxes_json(boxes: &[[f64; 4]; 5]) -> Value {
    json!({
        "media": boxes[0],
        "crop": boxes[1],
        "bleed": boxes[2],
        "trim": boxes[3],
        "art": boxes[4],
    })
}

/// Applies a box edit to `pages` and returns the result JSON.
fn apply_boxes(doc: Doc, pages: Vec<usize>, kind: BoxKind, spec: BoxSpec) -> Result<Value, String> {
    ensure_editable(doc)?;
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    doc.apply(Edit::SetPageBox { pages: pages.clone(), which: kind.engine(), spec })?;
    let all = with_document(doc.id, |d| d.page_boxes()).unwrap_or_default();
    let after: Vec<Value> = pages
        .iter()
        .filter_map(|&p| all.get(p).map(|b| json!({ "page": p + 1, "boxes": boxes_json(b) })))
        .collect();
    let mode = match spec {
        BoxSpec::Remove => "remove",
        BoxSpec::Rect(_) => "rect",
        BoxSpec::Margins(_) => "margins",
    };
    Ok(json!({
        "box": kind.as_str(),
        "mode": mode,
        "pages": pages_json(&pages),
        "after": after,
    }))
}

/// Applies margins to the box kind for `doc`, treating all-zero margins like
/// the engine's default (remove the box) for boxes other than media.
fn apply_box_margins(doc: Doc, pages: Vec<usize>, kind: BoxKind, margins: [f64; 4]) -> Result<Value, String> {
    let spec = if margins.iter().all(|m| *m == 0.0) && kind != BoxKind::Media {
        BoxSpec::Remove
    } else {
        BoxSpec::Margins(margins)
    };
    apply_boxes(doc, pages, kind, spec)
}

/// The `page.boxes` command: sets (or removes) a page box by arguments or
/// opens the Set Page Boxes dialog.
fn command_boxes(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let has_args = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("range")?.is_some()
        || args.opt::<String>("box")?.is_some()
        || args.opt::<String>("mode")?.is_some()
        || args.opt::<Value>("rect")?.is_some()
        || args.opt::<Value>("margins")?.is_some()
        || args.opt::<f64>("left")?.is_some()
        || args.opt::<f64>("bottom")?.is_some()
        || args.opt::<f64>("right")?.is_some()
        || args.opt::<f64>("top")?.is_some()
        || args.opt::<bool>("remove")?.is_some();
    if command::from_automation() && !has_args {
        let current = doc.current.get_untracked().min(doc.page_count().saturating_sub(1));
        let all = with_document(doc.id, |d| d.page_boxes()).unwrap_or_default();
        let boxes: Vec<Value> =
            all.iter().enumerate().map(|(p, b)| json!({ "page": p + 1, "boxes": boxes_json(b) })).collect();
        return Ok(json!({
            "page_count": all.len(),
            "current_page": current + 1,
            "pages": boxes,
        }));
    }
    if command::from_automation() {
        let pages = pages_from_args(doc, args, false)?;
        let kind = match args.opt::<String>("box")?.or(args.opt::<String>("which")?) {
            Some(name) => BoxKind::parse(&name)
                .ok_or_else(|| format!("unknown box `{name}` (use crop, trim, bleed, art or media)"))?,
            None => BoxKind::Crop,
        };
        let mode = match args.opt::<String>("mode")?.or(args.opt::<String>("spec")?) {
            Some(name) => Some(
                BoxMode::parse(&name)
                    .ok_or_else(|| format!("unknown mode `{name}` (use margins, rect or remove)"))?,
            ),
            None => None,
        };
        let remove = args.opt::<bool>("remove")?.or(args.opt::<bool>("reset")?).unwrap_or(false);
        let spec = if remove || mode == Some(BoxMode::Remove) {
            if kind == BoxKind::Media {
                return Err("The media box can't be removed".to_string());
            }
            BoxSpec::Remove
        } else if let Some(value) = args.opt::<Value>("rect")? {
            let r = parse_rect_values(&value, "rect")?;
            BoxSpec::Rect([r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])])
        } else if let Some(margins) = margins_from_args(args)? {
            if margins.iter().all(|m| *m == 0.0) && kind != BoxKind::Media {
                BoxSpec::Remove
            } else {
                BoxSpec::Margins(margins)
            }
        } else if mode == Some(BoxMode::Margins) {
            BoxSpec::Margins([0.0; 4])
        } else {
            return Err("pass rect, margins (or left/bottom/right/top), or remove: true".to_string());
        };
        return apply_boxes(doc, pages, kind, spec);
    }
    open_boxes(doc, BoxKind::Crop, None);
    let mut value = json!({ "prompted": true, "box": "crop" });
    if let Some(map) = value.as_object_mut() {
        map.insert("boxes".into(), current_boxes_json(doc));
    }
    Ok(value)
}

fn current_boxes_json(doc: Doc) -> Value {
    let current = doc.current.get_untracked();
    let all = with_document(doc.id, |d| d.page_boxes()).unwrap_or_default();
    all.get(current).map_or(Value::Null, boxes_json)
}

/// The `page.crop` command: crops a page to a rectangle drawn in displayed
/// page points, sets crop margins, or opens the crop dialog.
fn command_crop(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let rect = args.opt::<Value>("rect")?;
    if let Some(value) = rect {
        let pages = doc.pages.get_untracked();
        if pages.is_empty() {
            return Err("The document has no pages".to_string());
        }
        let page = match args.opt::<Value>("page")? {
            Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
            None if args.opt::<Value>("pages")?.is_some() => {
                let chosen = pages_from_args(doc, args, false)?;
                if chosen.len() != 1 {
                    return Err("page.crop with rect takes one page".to_string());
                }
                chosen[0]
            }
            None => doc.current.get_untracked().min(pages.len() - 1),
        };
        let r = parse_rect_values(&value, "rect")?;
        let r = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
        let info = pages.get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())?;
        let a = info.view_to_user_f64(r[0], r[1]);
        let b = info.view_to_user_f64(r[2], r[3]);
        let user = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
        return apply_boxes(doc, vec![page], BoxKind::Crop, BoxSpec::Rect(user));
    }
    if command::from_automation() {
        let has_args = args.opt::<Value>("pages")?.is_some()
            || args.opt::<Value>("page")?.is_some()
            || args.opt::<String>("range")?.is_some()
            || args.opt::<Value>("margins")?.is_some()
            || args.opt::<f64>("left")?.is_some()
            || args.opt::<f64>("bottom")?.is_some()
            || args.opt::<f64>("right")?.is_some()
            || args.opt::<f64>("top")?.is_some()
            || args.opt::<bool>("remove")?.is_some()
            || args.opt::<bool>("reset")?.is_some();
        if !has_args {
            return Ok(json!({
                "current_page": doc.current.get_untracked() + 1,
                "boxes": current_boxes_json(doc),
            }));
        }
        let pages = pages_from_args(doc, args, false)?;
        if args.opt::<bool>("remove")?.or(args.opt::<bool>("reset")?).unwrap_or(false) {
            return apply_boxes(doc, pages, BoxKind::Crop, BoxSpec::Remove);
        }
        let margins = margins_from_args(args)?.ok_or_else(|| {
            "pass rect [x0, y0, x1, y1] in displayed page points, margins, or remove: true".to_string()
        })?;
        return apply_box_margins(doc, pages, BoxKind::Crop, margins);
    }
    open_boxes(doc, BoxKind::Crop, Some(BoxMode::Margins));
    Ok(json!({ "prompted": true, "box": "crop" }))
}

/// Opens the Set Page Boxes dialog for `doc`, optionally preselecting a box
/// kind and mode.
fn open_boxes(doc: Doc, kind: BoxKind, mode: Option<BoxMode>) {
    let Some(ui) = try_ui() else { return };
    let pages = default_targets(doc);
    let range = doc::page_range_text(&doc.pages.get_untracked(), &pages);
    untrack(|| {
        batch(|| {
            ui.doc.set(Some(doc));
            ui.pages.set(range);
            ui.box_kind.set(kind);
            ui.box_mode.set(mode.unwrap_or(BoxMode::Margins));
            ui.error.set(String::new());
            ui.boxes_open.set(true);
        });
        show_box(ui);
    });
}

/// Fills the margins and the rectangle with the chosen box of the page being
/// read.
fn show_box(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else { return };
    let kind = ui.box_kind.get_untracked();
    let all = with_document(doc.id, |d| d.page_boxes()).unwrap_or_default();
    let boxes = all.get(doc.current.get_untracked()).copied().unwrap_or([[0.0; 4]; 5]);
    let (media, chosen) = (boxes[0], boxes[kind.index()]);
    let margins = [chosen[0] - media[0], chosen[1] - media[1], media[2] - chosen[2], media[3] - chosen[3]];
    let fmt = |v: f64| if (v - v.round()).abs() < 1e-6 { format!("{v:.0}") } else { format!("{v:.2}") };
    let fields = [ui.margin_left, ui.margin_bottom, ui.margin_right, ui.margin_top];
    let corners = [ui.rect_x0, ui.rect_y0, ui.rect_x1, ui.rect_y1];
    batch(|| {
        for (field, margin) in fields.iter().zip(margins) {
            field.set(fmt(margin.max(0.0)));
        }
        for (field, corner) in corners.iter().zip(chosen) {
            field.set(fmt(corner));
        }
    });
}

/// The margins and the rectangle the Set Page Boxes dialog shows.
#[cfg(test)]
pub fn box_fields() -> ([f64; 4], [f64; 4]) {
    let ui = try_ui().unwrap();
    let read = |fields: [Signal<String>; 4]| fields.map(|f| f.get_untracked().parse().unwrap());
    (
        read([ui.margin_left, ui.margin_bottom, ui.margin_right, ui.margin_top]),
        read([ui.rect_x0, ui.rect_y0, ui.rect_x1, ui.rect_y1]),
    )
}

#[cfg(test)]
pub fn choose_trim() {
    try_ui().unwrap().box_kind.set(BoxKind::Trim);
}

fn confirm_boxes(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.boxes_open.set(false);
        return;
    };
    let result = (|| -> Result<Value, String> {
        ensure_editable(doc)?;
        let pages = parse_range(doc, &ui.pages.get_untracked())?;
        let kind = ui.box_kind.get_untracked();
        let mode = ui.box_mode.get_untracked();
        match mode {
            BoxMode::Remove => {
                if kind == BoxKind::Media {
                    return Err("The media box can't be removed".to_string());
                }
                apply_boxes(doc, pages, kind, BoxSpec::Remove)
            }
            BoxMode::Rect => {
                let r = [
                    field_number(ui.rect_x0, "x0")?,
                    field_number(ui.rect_y0, "y0")?,
                    field_number(ui.rect_x1, "x1")?,
                    field_number(ui.rect_y1, "y1")?,
                ];
                apply_boxes(
                    doc,
                    pages,
                    kind,
                    BoxSpec::Rect([r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]),
                )
            }
            BoxMode::Margins => {
                let margins = [
                    field_number(ui.margin_left, "left")?,
                    field_number(ui.margin_bottom, "bottom")?,
                    field_number(ui.margin_right, "right")?,
                    field_number(ui.margin_top, "top")?,
                ];
                if margins.iter().any(|m| *m < 0.0) {
                    return Err("Margins must be zero or more".to_string());
                }
                apply_box_margins(doc, pages, kind, margins)
            }
        }
    })();
    match result {
        Ok(_) => ui.boxes_open.set(false),
        Err(error) => ui.error.set(error),
    }
}

fn boxes_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let kind = ui.box_kind.get();
    let mode = ui.box_mode.get();
    let error = ui.error.get();
    let number_row = |label: &'static str, field: Signal<String>| {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(64.)).text_size(t.scaled(12.)).text_color(t.muted).child(label))
            .child(
                div()
                    .flex_1()
                    .child(text_input(field).aria_label(label).text_size(t.scaled(13.)).placeholder("0")),
            )
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Set a page box for the chosen pages. Margins are measured inward from the media box, in PDF points; rectangles are in PDF user space."),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(64.)).text_size(t.scaled(12.)).text_color(t.muted).child("Box"))
                .child(div().w(px(180.)).child(ripplet::labelled("Box", select(
                    "page-box-box",
                    ui.box_kind,
                    BoxKind::ALL.into_iter().map(|b| (b, SharedString::from(b.label()))).collect(),
                )))),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(64.)).text_size(t.scaled(12.)).text_color(t.muted).child("Set by"))
                .child(segmented(
                    "page-box-mode",
                    ui.box_mode,
                    [(BoxMode::Margins, "Margins"), (BoxMode::Rect, "Rectangle"), (BoxMode::Remove, "Remove")],
                )),
        )
        .when(mode == BoxMode::Margins, |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(number_row("Left", ui.margin_left)))
                            .child(div().flex_1().child(number_row("Bottom", ui.margin_bottom))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(number_row("Right", ui.margin_right)))
                            .child(div().flex_1().child(number_row("Top", ui.margin_top))),
                    ),
            )
        })
        .when(mode == BoxMode::Rect, |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(number_row("x0", ui.rect_x0)))
                            .child(div().flex_1().child(number_row("y0", ui.rect_y0))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(number_row("x1", ui.rect_x1)))
                            .child(div().flex_1().child(number_row("y1", ui.rect_y1))),
                    ),
            )
        })
        .when(mode == BoxMode::Remove, |d| {
            d.child(
                div()
                    .text_size(t.scaled(12.))
                    .text_color(t.muted)
                    .child(format!("Remove the {}. The box falls back to its default.", kind.label())),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(64.)).text_size(t.scaled(12.)).text_color(t.muted).child("Pages"))
                .child(
                    div().flex_1().child(
                        text_input(ui.pages)
                            .key("page-box-pages")
                            .text_size(t.scaled(13.))
                            .placeholder("All pages (e.g. 1-3, 5)")
                            .on_submit(move |_| confirm_boxes(ui)),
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
                .child(button("page-box-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| ui.boxes_open.set(false)))
                .child(button("page-box-ok", "Apply", Variant::Primary).on_click(move |_, _, _| confirm_boxes(ui))),
        )
}

// ===========================================================================
// Number Pages
// ===========================================================================

fn apply_number(
    doc: Doc,
    from: usize,
    to: usize,
    style: NumberStyle,
    prefix: String,
    first: u32,
) -> Result<Value, String> {
    ensure_editable(doc)?;
    let n = doc.page_count();
    if n == 0 {
        return Err("The document has no pages".to_string());
    }
    if from == 0 || to == 0 || from > n || to > n {
        return Err(format!("The document has pages 1 to {n}"));
    }
    if from > to {
        return Err("The first page must not come after the last".to_string());
    }
    if first < 1 {
        return Err("The starting number must be 1 or more".to_string());
    }
    doc.apply(Edit::NumberPages {
        from: from - 1,
        to: to - 1,
        style: style.engine(),
        prefix: prefix.clone(),
        first,
    })?;
    let pages = doc.pages.get_untracked();
    let labels: Vec<Value> = (from - 1..to)
        .filter_map(|p| pages.get(p).map(|info| json!({ "page": p + 1, "label": info.label.clone() })))
        .collect();
    Ok(json!({
        "numbered": to - from + 1,
        "from": from,
        "to": to,
        "style": style.as_str(),
        "prefix": prefix,
        "start": first,
        "labels": labels,
    }))
}

/// The `page.number` command: numbers pages from automation or opens the
/// Number Pages dialog.
fn command_number(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let n = doc.page_count();
    if n == 0 {
        return Err("The document has no pages".to_string());
    }
    let has_args = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("range")?.is_some()
        || args.opt::<i64>("from")?.is_some()
        || args.opt::<i64>("to")?.is_some()
        || args.opt::<String>("style")?.is_some()
        || args.opt::<String>("prefix")?.is_some()
        || args.opt::<i64>("start")?.is_some()
        || args.opt::<i64>("first")?.is_some();
    if !has_args {
        if command::from_automation() {
            let pages = doc.pages.get_untracked();
            return Ok(json!({
                "page_count": n,
                "labels": pages.iter().enumerate().map(|(i, _)| json!({ "page": i + 1, "label": doc::page_label(&pages, i) })).collect::<Vec<_>>(),
            }));
        }
        open_number(doc);
        return Ok(json!({ "prompted": true, "pages": n }));
    }
    let style = match args.opt::<String>("style")? {
        Some(name) => NumberStyle::parse(&name)
            .ok_or_else(|| format!("unknown style `{name}` (use decimal, lower_roman, upper_roman, lower_alpha, upper_alpha or none)"))?,
        None => NumberStyle::Decimal,
    };
    let prefix = args.opt::<String>("prefix")?.unwrap_or_default();
    let first = args.opt::<i64>("start")?.or(args.opt::<i64>("first")?).unwrap_or(1);
    if first < 1 || first > i64::from(u32::MAX) {
        return Err("start must be a positive whole number".to_string());
    }
    let (from, to) = if args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("range")?.is_some()
    {
        let pages = pages_from_args(doc, args, false)?;
        let first_page = pages.iter().copied().min().unwrap_or(0) + 1;
        let last_page = pages.iter().copied().max().unwrap_or(0) + 1;
        (first_page as i64, last_page as i64)
    } else {
        let from = args.opt::<i64>("from")?.unwrap_or(1);
        let to = args.opt::<i64>("to")?.unwrap_or(n as i64);
        (from, to)
    };
    if from < 1 || to < 1 || from as usize > n || to as usize > n {
        return Err(format!("The document has pages 1 to {n}"));
    }
    apply_number(doc, from as usize, to as usize, style, prefix, first as u32)
}

fn open_number(doc: Doc) {
    let Some(ui) = try_ui() else { return };
    let n = doc.page_count().max(1);
    let targets = default_targets(doc);
    let from = targets.iter().copied().min().unwrap_or(0) + 1;
    let to = targets.iter().copied().max().unwrap_or(0) + 1;
    let current = doc.current.get_untracked();
    untrack(|| {
        batch(|| {
            ui.doc.set(Some(doc));
            ui.pages.set(doc::page_range_text(&doc.pages.get_untracked(), &targets));
            ui.number_from.set(from.to_string());
            ui.number_to.set((to.max(from)).min(n).to_string());
            ui.number_style.set(NumberStyle::Decimal);
            ui.number_prefix.set(String::new());
            ui.number_start.set("1".to_string());
            ui.error.set(String::new());
            let _ = current;
            ui.number_open.set(true);
        });
    });
}

fn confirm_number(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.number_open.set(false);
        return;
    };
    let result = (|| -> Result<Value, String> {
        let n = doc.page_count();
        let from = field_page(ui.number_from, "From", n)? + 1;
        let to = field_page(ui.number_to, "To", n)? + 1;
        let start = field_u32(ui.number_start, "Start")?;
        let style = ui.number_style.get_untracked();
        let prefix = ui.number_prefix.get_untracked();
        apply_number(doc, from, to, style, prefix, start)
    })();
    match result {
        Ok(_) => {
            ui.number_open.set(false);
            toast::success("Page labels updated");
        }
        Err(error) => ui.error.set(error),
    }
}

fn number_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    let row = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(80.)).text_size(t.scaled(12.)).text_color(t.muted).child(label))
            .child(div().flex_1().child(ripplet::labelled(label, control)))
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Relabel the pages in a range. Later pages keep their existing labels."),
        )
        .child(row(
            "First page",
            text_input(ui.number_from)
                .key("number-from")
                .text_size(t.scaled(13.))
                .placeholder("1")
                .into_any_element(),
        ))
        .child(row(
            "Last page",
            text_input(ui.number_to)
                .key("number-to")
                .text_size(t.scaled(13.))
                .placeholder("1")
                .into_any_element(),
        ))
        .child(row(
            "Style",
            select(
                "number-style",
                ui.number_style,
                NumberStyle::ALL.into_iter().map(|s| (s, SharedString::from(s.label()))).collect(),
            )
            .into_any_element(),
        ))
        .child(row(
            "Prefix",
            text_input(ui.number_prefix)
                .key("number-prefix")
                .text_size(t.scaled(13.))
                .placeholder("Optional prefix")
                .into_any_element(),
        ))
        .child(row(
            "Start at",
            text_input(ui.number_start)
                .key("number-start")
                .text_size(t.scaled(13.))
                .placeholder("1")
                .into_any_element(),
        ))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("number-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.number_open.set(false)),
                )
                .child(
                    button("number-ok", "Number pages", Variant::Primary)
                        .on_click(move |_, _, _| confirm_number(ui)),
                ),
        )
}

// ===========================================================================
// Rotate Pages dialog
// ===========================================================================

fn orientation_of(info: &doc::PageInfo) -> bool {
    info.width > info.height + 0.5
}

fn apply_rotate(
    doc: Doc,
    pages: Vec<usize>,
    degrees: i64,
    orientation: OrientationChoice,
    subset: SubsetChoice,
) -> Result<Value, String> {
    ensure_editable(doc)?;
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let infos = doc.pages.get_untracked();
    let chosen: Vec<usize> = pages
        .iter()
        .copied()
        .filter(|&p| {
            let Some(info) = infos.get(p) else { return false };
            let orient_ok = match orientation {
                OrientationChoice::Both => true,
                OrientationChoice::Landscape => orientation_of(info),
                OrientationChoice::Portrait => !orientation_of(info),
            };
            let subset_ok = match subset {
                SubsetChoice::All => true,
                SubsetChoice::Odd => (p + 1) % 2 == 1,
                SubsetChoice::Even => (p + 1) % 2 == 0,
            };
            orient_ok && subset_ok
        })
        .collect();
    if chosen.is_empty() {
        return Err("No pages match the chosen orientation and page subset".to_string());
    }
    doc.apply(Edit::RotatePages { pages: chosen.clone(), degrees })?;
    Ok(json!({
        "rotated": chosen.len(),
        "degrees": degrees,
        "pages": pages_json(&chosen),
    }))
}

fn parse_degrees(args: &Args) -> Result<i64, String> {
    if let Some(degrees) = args.opt::<i64>("degrees")? {
        return match degrees.rem_euclid(360) {
            90 => Ok(90),
            180 => Ok(180),
            270 => Ok(-90),
            other => Err(format!("degrees must be 90, 180 or 270 (got {other})")),
        };
    }
    if let Some(direction) = args.opt::<String>("direction")? {
        return match direction.trim().to_ascii_lowercase().replace(['_', '-', ' '], "").as_str() {
            "cw" | "clockwise" | "clockwise90" | "90" => Ok(90),
            "ccw" | "counterclockwise" | "counterclockwise90" | "270" | "-90" => Ok(-90),
            "180" | "half" => Ok(180),
            other => Err(format!("unknown direction `{other}` (use cw, ccw or 180)")),
        };
    }
    Ok(90)
}

/// The `page.rotate_dialog` command: rotates a page range by an angle,
/// optionally only odd/even or landscape/portrait pages, or opens the dialog.
fn command_rotate_dialog(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let has_args = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("range")?.is_some()
        || args.opt::<i64>("degrees")?.is_some()
        || args.opt::<String>("direction")?.is_some()
        || args.opt::<String>("orientation")?.is_some()
        || args.opt::<String>("subset")?.is_some()
        || args.opt::<String>("parity")?.is_some();
    if !has_args {
        if command::from_automation() {
            return Err("pass pages/range with degrees or direction, orientation and subset".to_string());
        }
        open_rotate(doc);
        return Ok(json!({ "prompted": true }));
    }
    let degrees = parse_degrees(args)?;
    let orientation = match args
        .opt::<String>("orientation")?
        .as_deref()
        .unwrap_or("both")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "both" | "all" | "auto" => OrientationChoice::Both,
        "landscape" => OrientationChoice::Landscape,
        "portrait" => OrientationChoice::Portrait,
        other => return Err(format!("unknown orientation `{other}` (use both, landscape or portrait)")),
    };
    let subset = match args
        .opt::<String>("subset")?
        .or(args.opt::<String>("parity")?)
        .as_deref()
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "all" | "both" => SubsetChoice::All,
        "odd" => SubsetChoice::Odd,
        "even" => SubsetChoice::Even,
        other => return Err(format!("unknown subset `{other}` (use all, odd or even)")),
    };
    let pages = pages_from_args(doc, args, true)?;
    apply_rotate(doc, pages, degrees, orientation, subset)
}

fn open_rotate(doc: Doc) {
    let Some(ui) = try_ui() else { return };
    let targets = default_targets(doc);
    let pages = if doc.selected.with_untracked(|s| s.is_empty()) {
        (0..doc.page_count()).collect::<Vec<_>>()
    } else {
        targets
    };
    untrack(|| {
        batch(|| {
            ui.doc.set(Some(doc));
            ui.pages.set(doc::page_range_text(&doc.pages.get_untracked(), &pages));
            ui.rotate_choice.set(RotateChoice::Cw90);
            ui.rotate_orientation.set(OrientationChoice::Both);
            ui.rotate_subset.set(SubsetChoice::All);
            ui.error.set(String::new());
            ui.rotate_open.set(true);
        });
    });
}

fn confirm_rotate(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.rotate_open.set(false);
        return;
    };
    let result = parse_range(doc, &ui.pages.get_untracked()).and_then(|pages| {
        apply_rotate(
            doc,
            pages,
            ui.rotate_choice.get_untracked().degrees(),
            ui.rotate_orientation.get_untracked(),
            ui.rotate_subset.get_untracked(),
        )
    });
    match result {
        Ok(_) => ui.rotate_open.set(false),
        Err(error) => ui.error.set(error),
    }
}

fn rotate_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    let row = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(80.)).text_size(t.scaled(12.)).text_color(t.muted).child(label))
            .child(div().flex_1().child(ripplet::labelled(label, control)))
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Rotate a range of pages, optionally only odd/even or landscape/portrait pages."),
        )
        .child(row(
            "Pages",
            text_input(ui.pages)
                .key("rotate-pages")
                .text_size(t.scaled(13.))
                .placeholder("All pages (e.g. 1-3, 5)")
                .into_any_element(),
        ))
        .child(row(
            "Direction",
            select(
                "rotate-direction",
                ui.rotate_choice,
                vec![
                    (RotateChoice::Cw90, SharedString::from("Clockwise 90°")),
                    (RotateChoice::Ccw90, SharedString::from("Counterclockwise 90°")),
                    (RotateChoice::Half, SharedString::from("180°")),
                ],
            )
            .into_any_element(),
        ))
        .child(row(
            "Pages of",
            select(
                "rotate-orientation",
                ui.rotate_orientation,
                vec![
                    (OrientationChoice::Both, SharedString::from("Landscape and portrait")),
                    (OrientationChoice::Landscape, SharedString::from("Landscape only")),
                    (OrientationChoice::Portrait, SharedString::from("Portrait only")),
                ],
            )
            .into_any_element(),
        ))
        .child(row(
            "Subset",
            segmented(
                "rotate-subset",
                ui.rotate_subset,
                [(SubsetChoice::All, "All"), (SubsetChoice::Odd, "Odd"), (SubsetChoice::Even, "Even")],
            )
            .into_any_element(),
        ))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("rotate-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.rotate_open.set(false)),
                )
                .child(
                    button("rotate-ok", "Rotate", Variant::Primary)
                        .on_click(move |_, _, _| confirm_rotate(ui)),
                ),
        )
}

// ===========================================================================
// Page Properties (tab order)
// ===========================================================================

fn apply_tab_order(doc: Doc, pages: Vec<usize>, order: TabOrderChoice) -> Result<Value, String> {
    ensure_editable(doc)?;
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    doc.apply(Edit::SetTabOrder { pages: pages.clone(), order: order.engine() })?;
    let orders = with_document(doc.id, |d| d.tab_orders()).unwrap_or_default();
    let after: Vec<Value> = pages
        .iter()
        .map(|&p| {
            json!({
                "page": p + 1,
                "tab_order": orders.get(p).copied().map(TabOrderChoice::from_engine).map_or("row", TabOrderChoice::as_str),
            })
        })
        .collect();
    Ok(json!({
        "tab_order": order.as_str(),
        "pages": pages_json(&pages),
        "after": after,
    }))
}

/// The `page.properties` command: reads or changes the page tab order, or
/// opens the Page Properties dialog.
fn command_properties(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let order_arg = args.opt::<String>("order")?.or(args.opt::<String>("tab_order")?);
    let has_pages = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("range")?.is_some();
    if let Some(name) = order_arg {
        let order = TabOrderChoice::parse(&name).ok_or_else(|| {
            format!("unknown tab order `{name}` (use row, column, structure or annotations)")
        })?;
        let pages = pages_from_args(doc, args, false)?;
        return apply_tab_order(doc, pages, order);
    }
    if command::from_automation() || has_pages {
        let pages = pages_from_args(doc, args, false)?;
        let orders = with_document(doc.id, |d| d.tab_orders()).unwrap_or_default();
        let after: Vec<Value> = pages
            .iter()
            .map(|&p| {
                json!({
                    "page": p + 1,
                    "tab_order": orders.get(p).copied().map(TabOrderChoice::from_engine).map_or("row", TabOrderChoice::as_str),
                })
            })
            .collect();
        return Ok(json!({ "pages": pages_json(&pages), "orders": after }));
    }
    open_properties(doc);
    Ok(json!({ "prompted": true }))
}

fn open_properties(doc: Doc) {
    let Some(ui) = try_ui() else { return };
    let pages = default_targets(doc);
    let orders = with_document(doc.id, |d| d.tab_orders()).unwrap_or_default();
    let order = pages
        .iter()
        .filter_map(|&p| orders.get(p).copied())
        .next()
        .map_or(TabOrderChoice::Row, TabOrderChoice::from_engine);
    untrack(|| {
        batch(|| {
            ui.doc.set(Some(doc));
            ui.pages.set(doc::page_range_text(&doc.pages.get_untracked(), &pages));
            ui.tab_order.set(order);
            ui.error.set(String::new());
            ui.props_open.set(true);
        });
    });
}

fn confirm_properties(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.props_open.set(false);
        return;
    };
    let result = parse_range(doc, &ui.pages.get_untracked())
        .and_then(|pages| apply_tab_order(doc, pages, ui.tab_order.get_untracked()));
    match result {
        Ok(_) => ui.props_open.set(false),
        Err(error) => ui.error.set(error),
    }
}

fn properties_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Choose the tab order for the pages' form fields and links."),
        )
        .child(
            select(
                "page-props-order",
                ui.tab_order,
                TabOrderChoice::ALL.into_iter().map(|o| (o, SharedString::from(o.label()))).collect(),
            )
            .aria_label("Tab order"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(64.)).text_size(t.scaled(12.)).text_color(t.muted).child("Pages"))
                .child(
                    div().flex_1().child(
                        text_input(ui.pages)
                            .key("page-props-pages")
                            .text_size(t.scaled(13.))
                            .placeholder("All pages (e.g. 1-3, 5)"),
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
                    button("page-props-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.props_open.set(false)),
                )
                .child(
                    button("page-props-ok", "Apply", Variant::Primary)
                        .on_click(move |_, _, _| confirm_properties(ui)),
                ),
        )
}

// ===========================================================================
// Replace Pages
// ===========================================================================

fn read_replace_source(path: &std::path::Path) -> Result<(String, Arc<Vec<u8>>, usize), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let name =
        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let bytes = Arc::new(bytes);
    let pages = crate::doc::worker_session().page_count_of(&name, &bytes).map_err(|e| e.to_string())?;
    Ok((name, bytes, pages))
}

fn apply_replace(
    doc: Doc,
    source: &ReplaceSource,
    pages: Vec<usize>,
    src_pages: Vec<usize>,
) -> Result<Value, String> {
    ensure_editable(doc)?;
    if source.doc != doc.id {
        return Err("The document changed since the replacement file was chosen".to_string());
    }
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    if src_pages.len() != pages.len() {
        return Err("The replacement must have as many pages as the original range".to_string());
    }
    if src_pages.iter().any(|p| *p >= source.source_pages) {
        return Err(format!(
            "{} has {} pages; pages {} to {} do not exist",
            source.name,
            source.source_pages,
            src_pages.first().copied().unwrap_or(0) + 1,
            src_pages.last().copied().unwrap_or(0) + 1
        ));
    }
    doc.apply(Edit::ReplacePages {
        pages: pages.clone(),
        name: source.name.clone(),
        bytes: source.bytes.clone(),
        src_pages: src_pages.clone(),
    })?;
    Ok(json!({
        "replaced": pages.len(),
        "pages": pages_json(&pages),
        "source": source.path,
        "source_name": source.name,
        "source_pages": pages_json(&src_pages),
        "page_count": doc.page_count(),
    }))
}

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = try_ui() else { return };
    crate::doc::close_with_document(
        ws,
        move || ui.doc.get_untracked().map(|d| d.id),
        move || {
            for open in [ui.boxes_open, ui.number_open, ui.rotate_open, ui.props_open, ui.replace_open] {
                open.set(false);
            }
            ui.doc.set(None);
        },
    );
    // However it is closed, the file to take pages from isn't kept.
    effect(move || {
        if !ui.replace_open.get() {
            REPLACE.with(|slot| *slot.borrow_mut() = None);
        }
    });
}

/// Opens the Replace Pages modal for `doc` with `source` already read.
fn open_replace_modal(doc: Doc, source: ReplaceSource, pages: Vec<usize>) {
    let Some(ui) = try_ui() else { return };
    let src_from = 1usize;
    let range = doc::page_range_text(&doc.pages.get_untracked(), &pages);
    REPLACE.with(|slot| *slot.borrow_mut() = Some(source.clone()));
    untrack(|| {
        batch(|| {
            ui.doc.set(Some(doc));
            ui.pages.set(range);
            ui.replace_path.set(format!("{} ({} pages)", source.path, source.source_pages));
            ui.replace_src_from.set(src_from.to_string());
            ui.error.set(String::new());
            ui.replace_open.set(true);
        });
    });
}

/// The `page.replace` command: replaces pages with pages from another PDF.
fn command_replace(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let source_count = doc.page_count();
    if source_count == 0 {
        return Err("The document has no pages".to_string());
    }
    if let Some(path) = args.opt::<String>("path")? {
        let path = PathBuf::from(path);
        let (name, bytes, source_pages) = read_replace_source(&path)?;
        let source =
            ReplaceSource { doc: doc.id, path: path.display().to_string(), name, bytes, source_pages };
        if command::from_automation()
            || args.opt::<Value>("pages")?.is_some()
            || args.opt::<Value>("page")?.is_some()
            || args.opt::<String>("range")?.is_some()
        {
            let pages = pages_from_args(doc, args, false)?;
            let src_from = args.opt::<i64>("src_from")?.unwrap_or(1);
            if src_from < 1 {
                return Err("src_from must be 1 or more".to_string());
            }
            let src_pages: Vec<usize> = if let Some(value) = args.opt::<Value>("src_pages")? {
                let items = value
                    .as_array()
                    .ok_or_else(|| "src_pages must be an array of 1-based page numbers".to_string())?;
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let n = item
                        .as_u64()
                        .filter(|n| *n >= 1)
                        .ok_or_else(|| "src_pages must hold positive page numbers".to_string())?;
                    out.push(n as usize - 1);
                }
                out
            } else {
                let start = src_from as usize - 1;
                (0..pages.len()).map(|i| start.saturating_add(i)).collect()
            };
            return apply_replace(doc, &source, pages, src_pages);
        }
        open_replace_modal(doc, source, default_targets(doc));
        return Ok(json!({ "prompted": true }));
    }
    if command::from_automation() {
        let pages = pages_from_args(doc, args, false).map(|p| pages_json(&p))?;
        return Err(format!("Pass path to replace pages {pages:?} from automation"));
    }
    spawn_local(async move {
        if let Some(paths) = crate::doc::ask_open(doc, OpenDialog::files().prompt("Replace Pages")).await
            && let Some(path) = paths.into_iter().next()
        {
            let from = path.clone();
            let read = spawn_background(async move { read_replace_source(&from) }).await;
            if !doc::still_open(doc) {
                return;
            }
            match read {
                Ok((name, bytes, source_pages)) => {
                    let source = ReplaceSource {
                        doc: doc.id,
                        path: path.display().to_string(),
                        name,
                        bytes,
                        source_pages,
                    };
                    let pages = default_targets(doc);
                    open_replace_modal(doc, source, pages);
                }
                Err(error) => {
                    toast::error(error);
                }
            }
        }
    })
    .detach();
    Ok(json!({ "prompted": true }))
}

fn confirm_replace(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.replace_open.set(false);
        return;
    };
    let result = (|| -> Result<Value, String> {
        let Some(source) = REPLACE.with(|slot| slot.borrow().clone()) else {
            return Err("Choose a replacement file first".to_string());
        };
        let pages = parse_range(doc, &ui.pages.get_untracked())?;
        let src_from: i64 = ui
            .replace_src_from
            .get_untracked()
            .trim()
            .parse()
            .map_err(|_| "Enter a starting page for the replacement".to_string())?;
        if src_from < 1 {
            return Err("The replacement start page must be 1 or more".to_string());
        }
        let start = src_from as usize - 1;
        let src_pages: Vec<usize> = (0..pages.len()).map(|i| start.saturating_add(i)).collect();
        apply_replace(doc, &source, pages, src_pages)
    })();
    match result {
        Ok(_) => {
            ui.replace_open.set(false);
            toast::success("Pages replaced");
        }
        Err(error) => ui.error.set(error),
    }
}

fn replace_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    let path = ui.replace_path.get();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Only the page content changes: links, comments, form fields and bookmarks on the original pages stay."),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(80.)).text_size(t.scaled(12.)).text_color(t.muted).child("Replacement"))
                .child(div().flex_1().text_size(t.scaled(13.)).child(path)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(80.)).text_size(t.scaled(12.)).text_color(t.muted).child("Pages"))
                .child(
                    div().flex_1().child(
                        text_input(ui.pages).key("replace-pages").text_size(t.scaled(13.)).placeholder("Original pages (e.g. 1-3)"),
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(80.)).text_size(t.scaled(12.)).text_color(t.muted).child("From page"))
                .child(
                    div().flex_1().child(
                        text_input(ui.replace_src_from)
                            .aria_label("From page").key("replace-src-from")
                            .text_size(t.scaled(13.))
                            .placeholder("1"),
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
                .child(button("replace-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| ui.replace_open.set(false)))
                .child(button("replace-ok", "Replace", Variant::Primary).on_click(move |_, _, _| confirm_replace(ui))),
        )
}

// ===========================================================================
// Modals and commands
// ===========================================================================

/// The app-wide page operation modals.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    div()
        .child(crate::view::dialog(ui.boxes_open, "Set Page Boxes", move || boxes_body(ui)))
        .child(crate::view::dialog(ui.number_open, "Number Pages", move || number_body(ui)))
        .child(crate::view::dialog(ui.rotate_open, "Rotate Pages", move || rotate_body(ui)))
        .child(crate::view::dialog(ui.props_open, "Page Properties", move || properties_body(ui)))
        .child(crate::view::dialog(ui.replace_open, "Replace Pages", move || replace_body(ui)))
        .into_any_element()
}

/// Registers the page operation commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("page.boxes", "Set page boxes…")
            .category("Pages")
            .description("Set or remove the crop, trim, bleed, art or media box on pages, by margins, a rectangle or back to default")
            .param(Param::json("pages", "Pages as a range or JSON array (default: selected or current page)").optional())
            .param(Param::json("page", "One page from 1 or label").optional())
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .param(Param::string("box", "Box: crop (default), trim, bleed, art or media").optional())
            .param(Param::string("mode", "Set by margins, rect or remove").optional())
            .param(Param::json("rect", "Absolute rectangle [x0, y0, x1, y1] in PDF user space").optional())
            .param(Param::json("margins", "Margins [left, bottom, right, top] from the media box").optional())
            .param(Param::number("left", "Left margin").optional())
            .param(Param::number("bottom", "Bottom margin").optional())
            .param(Param::number("right", "Right margin").optional())
            .param(Param::number("top", "Top margin").optional())
            .param(Param::string("unit", "Margin unit: pt (default), in, mm or cm").optional())
            .param(Param::boolean("remove", "Remove the box, back to its default").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_boxes(ws, args)),
    );
    command::register(
        Command::new("page.crop", "Crop pages…")
            .category("Pages")
            .description("Crop pages to a rectangle in displayed page points, set crop margins, remove cropping, or open the crop dialog")
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("pages", "Pages as a range or JSON array").optional())
            .param(Param::json("rect", "Crop rectangle [x0, y0, x1, y1] in displayed page points (top-left origin)").optional())
            .param(Param::json("margins", "Crop margins [left, bottom, right, top] from the media box").optional())
            .param(Param::number("left", "Left crop margin").optional())
            .param(Param::number("bottom", "Bottom crop margin").optional())
            .param(Param::number("right", "Right crop margin").optional())
            .param(Param::number("top", "Top crop margin").optional())
            .param(Param::boolean("remove", "Remove the crop box, restoring the whole page").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_crop(ws, args)),
    );
    command::register(
        Command::new("page.number", "Number pages…")
            .category("Pages")
            .description(
                "Give pages a numbering style, prefix and starting number; later pages keep their labels",
            )
            .param(Param::json("pages", "Pages as a range or JSON array").optional())
            .param(Param::json("page", "One page from 1 or label").optional())
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .param(Param::integer("from", "First page to number, from 1").optional())
            .param(Param::integer("to", "Last page to number, from 1").optional())
            .param(
                Param::string(
                    "style",
                    "Style: decimal, lower_roman, upper_roman, lower_alpha, upper_alpha or none",
                )
                .optional(),
            )
            .param(Param::string("prefix", "Label prefix").optional())
            .param(Param::integer("start", "Number the first page gets (default 1)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_number(ws, args)),
    );
    command::register(
        Command::new("page.rotate_dialog", "Rotate pages…")
            .category("Pages")
            .description("Rotate a range of pages by 90, 180 or 270 degrees, optionally only odd/even or landscape/portrait pages")
            .param(Param::json("pages", "Pages as a range or JSON array (default all)").optional())
            .param(Param::json("page", "One page from 1 or label").optional())
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .param(Param::string("direction", "Direction: cw (default), ccw or 180").optional())
            .param(Param::integer("degrees", "Degrees clockwise: 90, 180 or 270").optional())
            .param(Param::string("orientation", "Pages to rotate: both (default), landscape or portrait").optional())
            .param(Param::string("subset", "Page subset: all (default), odd or even").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_rotate_dialog(ws, args)),
    );
    command::register(
        Command::new("page.properties", "Page properties…")
            .category("Pages")
            .description("Read or set the tab order of pages' form fields and links, or open the Page Properties dialog")
            .param(Param::json("pages", "Pages as a range or JSON array (default: selected or current page)").optional())
            .param(Param::json("page", "One page from 1 or label").optional())
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .param(Param::string("order", "Tab order: row, column, structure or annotations").optional())
            .param(Param::string("tab_order", "Alias for order").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_properties(ws, args)),
    );
    command::register(
        Command::new("page.replace", "Replace pages…")
            .category("Pages")
            .description("Replace pages with pages from another PDF; only the page content changes")
            .param(Param::string("path", "Replacement PDF file").optional())
            .param(Param::json("pages", "Original pages to replace as a range or JSON array").optional())
            .param(Param::json("page", "One original page from 1 or label").optional())
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .param(Param::integer("src_from", "First page of the replacement, from 1 (default 1)").optional())
            .param(
                Param::json("src_pages", "Replacement pages as a JSON array of 1-based numbers").optional(),
            )
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_replace(ws, args)),
    );
}
