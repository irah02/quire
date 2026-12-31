//! Prepare a form: the field-type toolbar, adding fields by drawing a rectangle, selecting,
//! moving, resizing and deleting widgets, Field Properties, text-field tables, calculation
//! order, detection, data import/export/merge and flattening.
//!
//! Page gestures keep their state in signals and commit one engine edit when the gesture ends;
//! pointer movement never touches the document. Detection, export and merge run on a worker
//! thread with progress and cancel through [`crate::jobs`]. Every edit goes through
//! [`Doc::apply`] so it is undoable.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pdfcraft_engine::field_table::{self, FieldTable, TableColumn};
use pdfcraft_engine::form_scripts::{CalcOp, Calculate, Format, Validate, format_value};
use pdfcraft_engine::{
    CheckStyle, DataFormat, DocId, Edit, FieldLookPatch, FieldProps, NewField, TabOrder, field_flags as ff,
};
use ripplet::command::{self, Command, CommandResult, Param};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::gpui::{
    Bounds, Font, Hsla, Pixels, SharedString, TextAlign, TextRun, Window, fill, point, px, size,
};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, PageInfo, Workspace, with_document};
use crate::forms::{self, FormFieldInfo, FormKind, FormWidgetInfo};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::sidebar::{self, Sidebar};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// Screen pixels a press may travel and still count as a click.
const CLICK_PX: f32 = 4.0;
/// Pointer travel before a press becomes a drag rather than a click.
const DRAG_PX: f32 = 3.0;
/// Size of a resize handle in logical pixels.
const HANDLE: f32 = 8.0;
/// How close a press must be to a corner handle, in logical pixels: less in
/// a field so small that nothing else of it would be left.
const HIT: f32 = 9.0;
/// Smallest field side in points the engine accepts.
const MIN_SIDE: f64 = 4.0;
/// Most field name tags painted on one page in Prepare mode.
const MAX_TAGS: usize = 80;

// ===========================================================================
// Field tools
// ===========================================================================

/// The field-type tools of Prepare a form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldTool {
    Text,
    TextTable,
    CheckBox,
    Radio,
    Combo,
    List,
    Button,
    Image,
    Date,
    Signature,
}

impl FieldTool {
    /// Every tool in toolbar order.
    pub const ALL: [FieldTool; 10] = [
        FieldTool::Text,
        FieldTool::TextTable,
        FieldTool::CheckBox,
        FieldTool::Radio,
        FieldTool::Combo,
        FieldTool::List,
        FieldTool::Button,
        FieldTool::Image,
        FieldTool::Date,
        FieldTool::Signature,
    ];

    /// The command that arms this tool.
    pub fn command(self) -> &'static str {
        match self {
            FieldTool::Text => "form.add.text",
            FieldTool::TextTable => "form.add.text_table",
            FieldTool::CheckBox => "form.add.checkbox",
            FieldTool::Radio => "form.add.radio",
            FieldTool::Combo => "form.add.combo",
            FieldTool::List => "form.add.list",
            FieldTool::Button => "form.add.button",
            FieldTool::Image => "form.add.image",
            FieldTool::Date => "form.add.date",
            FieldTool::Signature => "form.add.signature",
        }
    }

    /// Parses a command id or short name.
    pub fn from_name(name: &str) -> Option<FieldTool> {
        match name.trim().trim_start_matches("form.add.") {
            "text" => Some(FieldTool::Text),
            "text_table" | "table" => Some(FieldTool::TextTable),
            "checkbox" => Some(FieldTool::CheckBox),
            "radio" => Some(FieldTool::Radio),
            "combo" => Some(FieldTool::Combo),
            "list" => Some(FieldTool::List),
            "button" => Some(FieldTool::Button),
            "image" => Some(FieldTool::Image),
            "date" => Some(FieldTool::Date),
            "signature" => Some(FieldTool::Signature),
            _ => None,
        }
    }

    /// Its name in results and hints.
    pub fn as_str(self) -> &'static str {
        match self {
            FieldTool::Text => "text",
            FieldTool::TextTable => "text_table",
            FieldTool::CheckBox => "checkbox",
            FieldTool::Radio => "radio",
            FieldTool::Combo => "combo",
            FieldTool::List => "list",
            FieldTool::Button => "button",
            FieldTool::Image => "image",
            FieldTool::Date => "date",
            FieldTool::Signature => "signature",
        }
    }

    /// The tool's label.
    pub fn label(self) -> &'static str {
        match self {
            FieldTool::Text => "Text field",
            FieldTool::TextTable => "Text field table",
            FieldTool::CheckBox => "Checkbox",
            FieldTool::Radio => "Radio button",
            FieldTool::Combo => "Drop-down list",
            FieldTool::List => "List box",
            FieldTool::Button => "Button",
            FieldTool::Image => "Image field",
            FieldTool::Date => "Date field",
            FieldTool::Signature => "Digital signature",
        }
    }

    /// The toolbar icon.
    pub fn icon(self) -> Icon {
        match self {
            FieldTool::Text => Icon::Type,
            FieldTool::TextTable => Icon::Grid2x2,
            FieldTool::CheckBox => Icon::Check,
            FieldTool::Radio => Icon::Circle,
            FieldTool::Combo => Icon::ChevronDown,
            FieldTool::List => Icon::Menu,
            FieldTool::Button => Icon::Square,
            FieldTool::Image => Icon::Image,
            FieldTool::Date => Icon::Calendar,
            FieldTool::Signature => Icon::Pen,
        }
    }

    /// Width and height in points of a field placed with a single click.
    pub fn default_size(self) -> (f64, f64) {
        match self {
            FieldTool::TextTable => (180.0, 110.0),
            FieldTool::CheckBox | FieldTool::Radio => (14.0, 14.0),
            FieldTool::List => (144.0, 54.0),
            FieldTool::Button => (72.0, 22.0),
            FieldTool::Image => (144.0, 108.0),
            FieldTool::Signature => (180.0, 36.0),
            FieldTool::Date => (108.0, 22.0),
            FieldTool::Text | FieldTool::Combo => (144.0, 22.0),
        }
    }

    /// The engine field a click or drag creates. A radio button dropped while a radio group is
    /// selected joins it with the next free choice.
    pub fn new_field(self, join: Option<&FormFieldInfo>) -> NewField {
        match self {
            FieldTool::Text | FieldTool::TextTable => NewField::Text { multiline: false },
            FieldTool::CheckBox => NewField::CheckBox,
            FieldTool::Radio => match join.filter(|f| f.kind == FormKind::Radio) {
                Some(group) => {
                    let taken: Vec<&str> =
                        group.widgets.iter().filter_map(|w| w.on_state.as_deref()).collect();
                    let export = (1..=10_000u64)
                        .map(|i| format!("Choice{i}"))
                        .find(|c| !taken.contains(&c.as_str()))
                        .unwrap_or_else(|| "Choice".into());
                    NewField::Radio { group: Some(group.name.clone()), export }
                }
                None => NewField::Radio { group: None, export: "Choice1".into() },
            },
            FieldTool::Combo => NewField::Combo { options: Vec::new(), editable: false },
            FieldTool::List => NewField::List { options: Vec::new(), multi: false },
            FieldTool::Button => NewField::Button { caption: String::new() },
            FieldTool::Image => NewField::Image,
            FieldTool::Date => NewField::Date,
            FieldTool::Signature => NewField::Signature,
        }
    }
}

// ===========================================================================
// UI state
// ===========================================================================

/// The selected form widget in Prepare mode.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Selected {
    doc: DocId,
    name: String,
    widget: usize,
}

/// A drag in progress on the page, in view-space points (top-left origin, before layout
/// rotation) or user space. Updated in a signal on every move; one edit is committed on release.
#[derive(Clone, Debug, PartialEq)]
enum Gesture {
    Draw {
        doc: DocId,
        page: usize,
        tool: FieldTool,
        start: [f32; 2],
        current: [f32; 2],
    },
    Move {
        doc: DocId,
        page: usize,
        name: String,
        widget: usize,
        start_view: [f32; 2],
        start_user: [f64; 2],
        original: [f64; 4],
        preview: [f64; 4],
        moved: bool,
    },
    Resize {
        doc: DocId,
        page: usize,
        name: String,
        widget: usize,
        original: [f64; 4],
        preview: [f64; 4],
        x_high: bool,
        y_high: bool,
    },
}

/// Sections of the Field Properties dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropsTab {
    General,
    Options,
    Format,
    Validate,
    Calculate,
}

/// The signals shared by the prepare toolbar, overlays and dialogs.
#[derive(Clone, Copy)]
struct Ui {
    /// Armed field tool, or `None` for select/move.
    tool: Signal<Option<FieldTool>>,
    selected: Signal<Option<Selected>>,
    gesture: Signal<Option<Gesture>>,
    // Field Properties dialog.
    props_open: Signal<bool>,
    props_tab: Signal<PropsTab>,
    props_name: Signal<String>,
    props_tooltip: Signal<String>,
    props_required: Signal<bool>,
    props_read_only: Signal<bool>,
    props_multiline: Signal<bool>,
    props_password: Signal<bool>,
    props_comb: Signal<bool>,
    props_limit: Signal<bool>,
    props_max_len: Signal<String>,
    props_default: Signal<String>,
    props_default_checked: Signal<bool>,
    props_options: Signal<String>,
    props_caption: Signal<String>,
    props_export: Signal<String>,
    props_align: Signal<usize>,
    props_editable: Signal<bool>,
    props_multi_select: Signal<bool>,
    props_sort: Signal<bool>,
    props_fmt_cat: Signal<usize>,
    props_fmt_decimals: Signal<String>,
    props_fmt_sep: Signal<usize>,
    props_fmt_neg: Signal<usize>,
    props_fmt_currency: Signal<String>,
    props_fmt_prepend: Signal<bool>,
    props_fmt_pattern: Signal<String>,
    props_fmt_special: Signal<usize>,
    props_fmt_mask: Signal<String>,
    props_val_on: Signal<bool>,
    props_val_min_on: Signal<bool>,
    props_val_min: Signal<String>,
    props_val_max_on: Signal<bool>,
    props_val_max: Signal<String>,
    props_calc_mode: Signal<usize>,
    props_calc_op: Signal<usize>,
    props_calc_fields: Signal<String>,
    props_calc_notation: Signal<String>,
    props_calc_custom: Signal<String>,
    props_error: Signal<String>,
    // Text field table dialog.
    table_open: Signal<bool>,
    table_rows: Signal<String>,
    table_cols: Signal<String>,
    table_first: Signal<String>,
    table_row_gap: Signal<String>,
    table_col_gap: Signal<String>,
    table_patterns: Signal<String>,
    table_widths: Signal<String>,
    table_error: Signal<String>,
    // Calculation order dialog.
    calc_open: Signal<bool>,
    calc_names: Signal<Vec<String>>,
    calc_error: Signal<String>,
}

/// The field the Properties dialog edits.
#[derive(Clone, Debug)]
struct PropsTarget {
    doc: DocId,
    field: String,
    widget: usize,
}

/// The field's values when the Properties dialog opened, for a minimal change set.
#[derive(Clone)]
struct PropsOrigin {
    field: FormFieldInfo,
    widget: usize,
}

/// The table being set up in the Text Field Table dialog.
#[derive(Clone, Debug)]
struct TableTarget {
    doc: DocId,
    page: usize,
    /// View-space rectangle (points from the top-left of the displayed page).
    rect: [f64; 4],
    base: String,
    source: Option<(String, usize)>,
}

/// One row of the Calculation Order dialog.
#[derive(Clone, Debug, PartialEq)]
struct CalcRow {
    name: String,
    formula: String,
    value: String,
    reads: Vec<String>,
    listed: bool,
    issues: Vec<String>,
}

/// The calculation order snapshot shown by the dialog.
#[derive(Clone, Debug, PartialEq)]
struct CalcSnapshot {
    doc: DocId,
    rows: Vec<CalcRow>,
    extra: Vec<String>,
    fixed: Vec<String>,
    fixable: bool,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static PROPS_TARGET: RefCell<Option<PropsTarget>> = const { RefCell::new(None) };
    static PROPS_ORIGIN: RefCell<Option<PropsOrigin>> = const { RefCell::new(None) };
    static TABLE_TARGET: RefCell<Option<TableTarget>> = const { RefCell::new(None) };
    static CALC_SNAPSHOT: RefCell<Option<CalcSnapshot>> = const { RefCell::new(None) };
    static DOC_FOR_DIALOG: RefCell<Option<Doc>> = const { RefCell::new(None) };
}

/// Creates the form authoring signals. Call once in the app's root setup.
pub fn init() {
    let ui = Ui {
        tool: signal(None),
        selected: signal(None),
        gesture: signal(None),
        props_open: signal(false),
        props_tab: signal(PropsTab::General),
        props_name: signal(String::new()),
        props_tooltip: signal(String::new()),
        props_required: signal(false),
        props_read_only: signal(false),
        props_multiline: signal(false),
        props_password: signal(false),
        props_comb: signal(false),
        props_limit: signal(false),
        props_max_len: signal(String::new()),
        props_default: signal(String::new()),
        props_default_checked: signal(false),
        props_options: signal(String::new()),
        props_caption: signal(String::new()),
        props_export: signal(String::new()),
        props_align: signal(0usize),
        props_editable: signal(false),
        props_multi_select: signal(false),
        props_sort: signal(false),
        props_fmt_cat: signal(0usize),
        props_fmt_decimals: signal("2".to_string()),
        props_fmt_sep: signal(0usize),
        props_fmt_neg: signal(0usize),
        props_fmt_currency: signal(String::new()),
        props_fmt_prepend: signal(true),
        props_fmt_pattern: signal("mm/dd/yyyy".to_string()),
        props_fmt_special: signal(0usize),
        props_fmt_mask: signal("999-999".to_string()),
        props_val_on: signal(false),
        props_val_min_on: signal(false),
        props_val_min: signal(String::new()),
        props_val_max_on: signal(false),
        props_val_max: signal(String::new()),
        props_calc_mode: signal(0usize),
        props_calc_op: signal(0usize),
        props_calc_fields: signal(String::new()),
        props_calc_notation: signal(String::new()),
        props_calc_custom: signal(String::new()),
        props_error: signal(String::new()),
        table_open: signal(false),
        table_rows: signal("4".to_string()),
        table_cols: signal("1".to_string()),
        table_first: signal("1".to_string()),
        table_row_gap: signal("0".to_string()),
        table_col_gap: signal("0".to_string()),
        table_patterns: signal(String::new()),
        table_widths: signal("1".to_string()),
        table_error: signal(String::new()),
        calc_open: signal(false),
        calc_names: signal(Vec::new()),
        calc_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    // Each kind of format starts from a pattern of its own.
    effect(move || {
        let (from, to) = match ui.props_fmt_cat.get() {
            3 => (TIME_PATTERN, DATE_PATTERN),
            4 => (DATE_PATTERN, TIME_PATTERN),
            _ => return,
        };
        untrack(|| {
            if ui.props_fmt_pattern.with(|p| p == from) {
                ui.props_fmt_pattern.set(to.into());
            }
        });
    });
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("forms_author::init was not called"))
}

/// Drops transient form authoring state for a closed document.
pub fn forget(doc: DocId) {
    let Some(ui) = try_ui() else { return };
    untrack(|| {
        if ui.selected.get_untracked().is_some_and(|s| s.doc == doc) {
            ui.selected.set(None);
        }
        if ui.gesture.get_untracked().is_some_and(|g| match &g {
            Gesture::Draw { doc: d, .. } | Gesture::Move { doc: d, .. } | Gesture::Resize { doc: d, .. } => {
                *d == doc
            }
        }) {
            ui.gesture.set(None);
        }
        if PROPS_TARGET.with(|t| t.borrow().as_ref().is_some_and(|t| t.doc == doc)) {
            PROPS_TARGET.with(|t| *t.borrow_mut() = None);
            PROPS_ORIGIN.with(|t| *t.borrow_mut() = None);
            ui.props_open.set(false);
        }
        if TABLE_TARGET.with(|t| t.borrow().as_ref().is_some_and(|t| t.doc == doc)) {
            TABLE_TARGET.with(|t| *t.borrow_mut() = None);
            ui.table_open.set(false);
        }
        if CALC_SNAPSHOT.with(|s| s.borrow().as_ref().is_some_and(|s| s.doc == doc)) {
            CALC_SNAPSHOT.with(|s| *s.borrow_mut() = None);
            ui.calc_open.set(false);
        }
    });
}

/// Clears transient Prepare state when another page tool takes over.
pub fn leave_tool() {
    if let Some(ui) = try_ui() {
        untrack(|| {
            ui.tool.set(None);
            ui.gesture.set(None);
            ui.selected.set(None);
        });
    }
}

/// Whether Prepare mode is active.
pub fn active() -> bool {
    view::tool() == Tool::PrepareForm
}

/// Selects a field widget from the Fields panel while preparing.
pub fn select_from_panel(
    doc: Doc,
    field_index: usize,
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
) -> bool {
    if !active() {
        return false;
    }
    let fields = doc.forms.get_untracked();
    let Some(field) = fields.get(field_index) else { return true };
    let current = doc.current.get_untracked();
    let widget = field
        .widgets
        .iter()
        .position(|w| w.page == Some(current))
        .or_else(|| field.widgets.iter().position(|w| w.page.is_some()))
        .unwrap_or(0);
    let ui = ui();
    untrack(|| ui.selected.set(Some(Selected { doc: doc.id, name: field.name.clone(), widget })));
    if let Some(w) = field.widgets.get(widget)
        && let Some(page) = w.page
        && let Some(info) = doc.pages.get_untracked().get(page).cloned()
    {
        if doc.organize.get_untracked() {
            doc.organize.set(false);
        }
        viewer::reveal(doc, page, forms::widget_page_rect(&info, w.rect));
        viewer::focus_page(window, cx);
    }
    window.refresh();
    true
}

// ===========================================================================
// Geometry helpers
// ===========================================================================

fn normalize_rect(r: [f64; 4]) -> [f64; 4] {
    [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
}

/// A view-space rectangle (page points, top-left origin) in PDF user space.
fn view_rect_to_user(info: &PageInfo, r: [f32; 4]) -> [f64; 4] {
    let a = info.view_to_user_f64(f64::from(r[0]), f64::from(r[1]));
    let b = info.view_to_user_f64(f64::from(r[2]), f64::from(r[3]));
    normalize_rect([a[0], a[1], b[0], b[1]])
}

/// A user-space point as final-view points (after the page's `/Rotate` and the view's rotation).
fn user_point_view(info: &PageInfo, x: f64, y: f64, rotation: u16) -> [f32; 2] {
    let [vx, vy] = info.user_to_view(x as f32, y as f32);
    let (rx, ry) = viewer::rotate_point(vx, vy, info.width, info.height, rotation);
    [rx, ry]
}

/// The four user-rect corners as final-view points, in the order top-left, top-right,
/// bottom-right, bottom-left of the unrotated page.
fn rect_view_corners(info: &PageInfo, rect: [f64; 4], rotation: u16) -> [[f32; 2]; 4] {
    let r = normalize_rect(rect);
    [
        user_point_view(info, r[0], r[3], rotation),
        user_point_view(info, r[2], r[3], rotation),
        user_point_view(info, r[2], r[1], rotation),
        user_point_view(info, r[0], r[1], rotation),
    ]
}

/// Which user-space sides (`x_high`, `y_high`) a corner index moves.
fn corner_sides(corner: usize) -> (bool, bool) {
    match corner {
        0 => (false, true),
        1 => (true, true),
        2 => (true, false),
        _ => (false, false),
    }
}

/// The final-view point of a content point relative to its page rect.
fn content_view_point(layout: &Layout, page: usize, content_x: f32, content_y: f32) -> Option<[f32; 2]> {
    let r = layout.rects.get(page)?;
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    Some([(content_x - r[0]) / zoom, (content_y - r[1]) / zoom])
}

/// The corner of `rect` near final-view point `at`, if any.
fn corner_at(info: &PageInfo, rect: [f64; 4], rotation: u16, at: [f32; 2], radius: f32) -> Option<usize> {
    rect_view_corners(info, rect, rotation)
        .iter()
        .enumerate()
        .filter(|(_, c)| (c[0] - at[0]).hypot(c[1] - at[1]) <= radius)
        .min_by(|a, b| {
            let da = (a.1[0] - at[0]).hypot(a.1[1] - at[1]);
            let db = (b.1[0] - at[0]).hypot(b.1[1] - at[1]);
            da.total_cmp(&db)
        })
        .map(|(i, _)| i)
}

/// Finds the selected widget and its page in the live form.
fn selected_widget(
    doc: Doc,
    pages: &[PageInfo],
    sel: &Selected,
) -> Option<(usize, PageInfo, FormFieldInfo, usize, FormWidgetInfo)> {
    if sel.doc != doc.id || pages.is_empty() {
        return None;
    }
    let fields = doc.forms.get_untracked();
    let field = fields.iter().find(|f| f.name == sel.name)?.clone();
    let widget = field.widgets.get(sel.widget)?.clone();
    let page = widget.page?;
    let info = pages.get(page)?.clone();
    Some((page, info, field, sel.widget, widget))
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

// ===========================================================================
// Pointer gestures
// ===========================================================================

/// Starts a pointer gesture in Prepare mode: draws a field, selects a widget, or starts a
/// move or resize. One double-click opens Field Properties.
pub fn pointer_down(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content: (f32, f32),
    click_count: usize,
) -> Result<(), String> {
    let ui = ui();
    if let Some(active_tool) = ui.tool.get_untracked() {
        let Some(page) = layout.page_at_point(content.0, content.1) else { return Ok(()) };
        let Some(info) = pages.get(page) else { return Ok(()) };
        let Some(view_pt) = crate::annot::content_to_view_point(layout, page, info, content.0, content.1)
        else {
            return Ok(());
        };
        let start = [view_pt[0].clamp(0.0, info.width), view_pt[1].clamp(0.0, info.height)];
        untrack(|| {
            ui.gesture.set(Some(Gesture::Draw {
                doc: doc.id,
                page,
                tool: active_tool,
                start,
                current: start,
            }));
        });
        return Ok(());
    }
    // Resize handle of the selected widget.
    if let Some(sel) = ui.selected.get_untracked().filter(|s| s.doc == doc.id)
        && let Some((page, info, field, widget, w)) = selected_widget(doc, pages, &sel)
        && click_count < 2
        && layout.page_at_point(content.0, content.1) == Some(page)
        && let Some(at) = content_view_point(layout, page, content.0, content.1)
        && let short = (w.rect[2] - w.rect[0]).min(w.rect[3] - w.rect[1])
        && let reach = (HIT / layout.zoom).min(short / 4.)
        && let Some(corner) = corner_at(&info, w.rect.map(f64::from), layout.rotation, at, reach)
    {
        ensure_editable(doc)?;
        let (x_high, y_high) = corner_sides(corner);
        untrack(|| {
            ui.gesture.set(Some(Gesture::Resize {
                doc: doc.id,
                page,
                name: field.name.clone(),
                widget,
                original: w.rect.map(f64::from),
                preview: w.rect.map(f64::from),
                x_high,
                y_high,
            }));
        });
        return Ok(());
    }
    let Some((field_idx, widget_idx)) = forms::widget_at(doc, layout, pages, content.0, content.1) else {
        untrack(|| ui.selected.set(None));
        return Ok(());
    };
    let fields = doc.forms.get_untracked();
    let Some(field) = fields.get(field_idx).cloned() else { return Ok(()) };
    let Some(widget) = field.widgets.get(widget_idx).cloned() else { return Ok(()) };
    let Some(page) = widget.page else { return Ok(()) };
    let Some(info) = pages.get(page) else { return Ok(()) };
    let Some(view_pt) = crate::annot::content_to_view_point(layout, page, info, content.0, content.1) else {
        return Ok(());
    };
    let sel = Selected { doc: doc.id, name: field.name.clone(), widget: widget_idx };
    untrack(|| ui.selected.set(Some(sel)));
    if click_count >= 2 {
        open_properties(doc, &field.name, widget_idx);
        return Ok(());
    }
    ensure_editable(doc)?;
    let start_user = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
    untrack(|| {
        ui.gesture.set(Some(Gesture::Move {
            doc: doc.id,
            page,
            name: field.name.clone(),
            widget: widget_idx,
            start_view: view_pt,
            start_user,
            original: widget.rect.map(f64::from),
            preview: widget.rect.map(f64::from),
            moved: false,
        }));
    });
    Ok(())
}

/// Extends the active Prepare gesture, updating only the gesture signal.
pub fn pointer_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content: (f32, f32)) {
    let ui = ui();
    let Some(mut gesture) = ui.gesture.get_untracked() else { return };
    let doc_matches = match &gesture {
        Gesture::Draw { doc: d, .. } | Gesture::Move { doc: d, .. } | Gesture::Resize { doc: d, .. } => {
            *d == doc.id
        }
    };
    if !doc_matches {
        return;
    }
    match &mut gesture {
        Gesture::Draw { page, current, .. } => {
            let Some(info) = pages.get(*page) else { return };
            let Some(view_pt) =
                crate::annot::content_to_view_point(layout, *page, info, content.0, content.1)
            else {
                return;
            };
            *current = [view_pt[0].clamp(0.0, info.width), view_pt[1].clamp(0.0, info.height)];
        }
        Gesture::Move { page, start_view, start_user, original, preview, moved, .. } => {
            let Some(info) = pages.get(*page) else { return };
            let Some(view_pt) =
                crate::annot::content_to_view_point(layout, *page, info, content.0, content.1)
            else {
                return;
            };
            let zoom = layout.zoom.max(f32::MIN_POSITIVE);
            let travel = (view_pt[0] - start_view[0]).hypot(view_pt[1] - start_view[1]) * zoom;
            if !*moved && travel > DRAG_PX {
                *moved = true;
            }
            if *moved {
                let user = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
                let (dx, dy) = (user[0] - start_user[0], user[1] - start_user[1]);
                *preview = [original[0] + dx, original[1] + dy, original[2] + dx, original[3] + dy];
            }
        }
        Gesture::Resize { page, original, preview, x_high, y_high, .. } => {
            let Some(info) = pages.get(*page) else { return };
            let Some(view_pt) =
                crate::annot::content_to_view_point(layout, *page, info, content.0, content.1)
            else {
                return;
            };
            let user = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
            let mut r = *original;
            if *x_high {
                r[2] = user[0].max(r[0] + MIN_SIDE);
            } else {
                r[0] = user[0].min(r[2] - MIN_SIDE);
            }
            if *y_high {
                r[3] = user[1].max(r[1] + MIN_SIDE);
            } else {
                r[1] = user[1].min(r[3] - MIN_SIDE);
            }
            *preview = r;
        }
    }
    if ui.gesture.get_untracked() != Some(gesture.clone()) {
        ui.gesture.set(Some(gesture));
    }
}

/// Ends the active Prepare gesture, committing one engine edit when it produced a change.
pub fn pointer_up(doc: Doc, layout: &Layout) -> Result<(), String> {
    let ui = ui();
    let Some(gesture) = ui.gesture.get_untracked() else { return Ok(()) };
    untrack(|| ui.gesture.set(None));
    let doc_matches = match &gesture {
        Gesture::Draw { doc: d, .. } | Gesture::Move { doc: d, .. } | Gesture::Resize { doc: d, .. } => {
            *d == doc.id
        }
    };
    if !doc_matches {
        return Ok(());
    }
    match gesture {
        Gesture::Draw { page, tool, start, current, .. } => {
            let pages = doc.pages.get_untracked();
            let Some(info) = pages.get(page).cloned() else {
                return Ok(());
            };
            let r = [
                start[0].min(current[0]),
                start[1].min(current[1]),
                start[0].max(current[0]),
                start[1].max(current[1]),
            ];
            let zoom = layout.zoom.max(f32::MIN_POSITIVE);
            let click = (r[2] - r[0]) * zoom < CLICK_PX || (r[3] - r[1]) * zoom < CLICK_PX;
            if tool == FieldTool::TextTable {
                let area = if click {
                    let (w, h) = tool.default_size();
                    let x = f64::from(start[0]).min(f64::from(info.width) - w).max(0.0);
                    let y = f64::from(start[1]).min(f64::from(info.height) - h).max(0.0);
                    [x, y, x + w, y + h]
                } else {
                    [f64::from(r[0]), f64::from(r[1]), f64::from(r[2]), f64::from(r[3])]
                };
                open_table_dialog(doc, page, area);
                untrack(|| ui.tool.set(None));
                return Ok(());
            }
            ensure_editable(doc)?;
            let view_rect = if click {
                let (w, h) = tool.default_size();
                let x = f64::from(start[0]).min(f64::from(info.width) - w).max(0.0);
                let y = f64::from(start[1]).min(f64::from(info.height) - h).max(0.0);
                [x as f32, y as f32, (x + w) as f32, (y + h) as f32]
            } else {
                r
            };
            let user = view_rect_to_user(&info, view_rect);
            if user[2] - user[0] < MIN_SIDE || user[3] - user[1] < MIN_SIDE {
                return Err("The field is too small: draw a larger rectangle".to_string());
            }
            let join = match tool {
                FieldTool::Radio => ui.selected.get_untracked().and_then(|s| {
                    doc.forms
                        .get_untracked()
                        .iter()
                        .find(|f| f.name == s.name && f.kind == FormKind::Radio)
                        .cloned()
                }),
                _ => None,
            };
            let join_name = join.as_ref().map(|f| f.name.clone());
            let kind = tool.new_field(join.as_ref());
            let before: Vec<String> = doc.forms.get_untracked().iter().map(|f| f.name.clone()).collect();
            doc.apply(Edit::AddField { page, rect: user, kind, name: None })?;
            if let Some(name) = join_name {
                let fields = doc.forms.get_untracked();
                if let Some(f) = fields.iter().find(|f| f.name == name) {
                    let widget = f.widgets.len().saturating_sub(1);
                    untrack(|| ui.selected.set(Some(Selected { doc: doc.id, name: name.clone(), widget })));
                }
            } else {
                let fields = doc.forms.get_untracked();
                if let Some(f) = fields.iter().rev().find(|f| !before.contains(&f.name)) {
                    let widget = f.widgets.len().saturating_sub(1);
                    untrack(|| ui.selected.set(Some(Selected { doc: doc.id, name: f.name.clone(), widget })));
                }
            }
            untrack(|| ui.tool.set(None));
        }
        Gesture::Move { name, widget, original, preview, moved, .. } => {
            if !moved || preview.iter().zip(original).all(|(a, b)| (a - b).abs() < 1e-4) {
                return Ok(());
            }
            ensure_editable(doc)?;
            doc.apply(Edit::SetFieldProps {
                name,
                props: Box::new(FieldProps { rect: Some((widget, preview)), ..Default::default() }),
            })?;
        }
        Gesture::Resize { name, widget, original, preview, .. } => {
            if preview.iter().zip(original).all(|(a, b)| (a - b).abs() < 1e-4) {
                return Ok(());
            }
            ensure_editable(doc)?;
            doc.apply(Edit::SetFieldProps {
                name,
                props: Box::new(FieldProps { rect: Some((widget, preview)), ..Default::default() }),
            })?;
        }
    }
    Ok(())
}

/// Handles Delete, Escape and Enter while preparing; returns whether the key was consumed.
pub fn key_pressed(doc: Doc, key: &str) -> Result<bool, String> {
    let ui = ui();
    match key {
        "escape" => {
            if ui.gesture.get_untracked().is_some() {
                untrack(|| ui.gesture.set(None));
                return Ok(true);
            }
            if ui.tool.get_untracked().is_some() {
                untrack(|| ui.tool.set(None));
                return Ok(true);
            }
            if ui.selected.get_untracked().is_some() {
                untrack(|| ui.selected.set(None));
                return Ok(true);
            }
            Ok(false)
        }
        "delete" | "backspace" => {
            if ui.selected.get_untracked().filter(|s| s.doc == doc.id).is_none() {
                return Ok(false);
            }
            delete_selected(doc)?;
            Ok(true)
        }
        "enter" | "return" => {
            if let Some(sel) = ui.selected.get_untracked().filter(|s| s.doc == doc.id) {
                open_properties(doc, &sel.name, sel.widget);
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// The cursor over the page in Prepare mode.
pub fn cursor_at(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
) -> ripplet::gpui::CursorStyle {
    let Some(ui) = try_ui() else { return ripplet::gpui::CursorStyle::Arrow };
    if ui.tool.get_untracked().is_some() {
        return ripplet::gpui::CursorStyle::Crosshair;
    }
    if let Some(sel) = ui.selected.get_untracked().filter(|s| s.doc == doc.id)
        && let Some((page, info, _, _, w)) = selected_widget(doc, pages, &sel)
        && layout.page_at_point(content_x, content_y) == Some(page)
        && let Some(at) = content_view_point(layout, page, content_x, content_y)
        && corner_at(&info, w.rect.map(f64::from), layout.rotation, at, HIT).is_some()
    {
        return ripplet::gpui::CursorStyle::ResizeUpLeftDownRight;
    }
    if forms::widget_at(doc, layout, pages, content_x, content_y).is_some() {
        ripplet::gpui::CursorStyle::OpenHand
    } else {
        ripplet::gpui::CursorStyle::Arrow
    }
}

// ===========================================================================
// Painting the prepare overlay
// ===========================================================================

/// Paints field outlines, name tags, selection handles and the live draw/move/resize preview
/// over page `page` while Prepare mode is active.
#[allow(clippy::too_many_arguments)]
pub fn paint_overlay(
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
    doc: Doc,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    fields: &[FormFieldInfo],
    accent: Hsla,
) {
    let Some(ui) = try_ui() else { return };
    if !active() {
        return;
    }
    let selected = ui.selected.get_untracked().filter(|s| s.doc == doc.id);
    let gesture = ui.gesture.get_untracked();
    let ox = f32::from(page_bounds.origin.x);
    let oy = f32::from(page_bounds.origin.y);
    let screen_rect = |view: [f32; 4]| -> [f32; 4] {
        let r = viewer::rotate_rect(view, info.width, info.height, rotation);
        [ox + r[0] * zoom, oy + r[1] * zoom, ox + r[2] * zoom, oy + r[3] * zoom]
    };
    let mut tags = 0usize;
    for field in fields {
        for (wi, widget) in field.widgets.iter().enumerate() {
            if widget.hidden || widget.page != Some(page) {
                continue;
            }
            let mut user_rect = widget.rect;
            let mut dragging = false;
            match &gesture {
                Some(Gesture::Move { doc: d, page: p, name, widget: w, preview, moved, .. })
                    if *d == doc.id && *p == page && *name == field.name && *w == wi && *moved =>
                {
                    user_rect = preview.map(|v| v as f32);
                    dragging = true;
                }
                Some(Gesture::Resize { doc: d, page: p, name, widget: w, preview, .. })
                    if *d == doc.id && *p == page && *name == field.name && *w == wi =>
                {
                    user_rect = preview.map(|v| v as f32);
                    dragging = true;
                }
                _ => {}
            }
            let view = forms::widget_page_rect(info, user_rect);
            let r = screen_rect(view);
            let w = (r[2] - r[0]).max(1.0);
            let h = (r[3] - r[1]).max(1.0);
            let bounds = Bounds::new(point(px(r[0]), px(r[1])), size(px(w), px(h)));
            let is_selected = selected.as_ref().is_some_and(|s| s.name == field.name && s.widget == wi);
            if is_selected {
                window.paint_quad(fill(bounds, accent.opacity(0.18)));
                window.paint_quad(
                    fill(bounds, Hsla { a: 0.0, ..accent }).border_widths(px(2.)).border_color(accent),
                );
            } else {
                let c = if dragging { accent } else { accent.opacity(0.75) };
                window.paint_quad(fill(bounds, accent.opacity(if dragging { 0.16 } else { 0.09 })));
                window.paint_quad(fill(bounds, Hsla { a: 0.0, ..c }).border_widths(px(1.2)).border_color(c));
            }
            if tags < MAX_TAGS && (is_selected || field.widgets.len() <= 4) {
                tags += 1;
                let label = SharedString::from(field.name.clone());
                let white = Hsla { h: 0.0, s: 0.0, l: 1.0, a: 0.95 };
                let line = window.text_system().shape_line(
                    label.clone(),
                    px(10.),
                    &[TextRun {
                        len: label.len(),
                        font: Font::default(),
                        color: white,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }],
                    None,
                );
                let tw = f32::from(line.width()) + 8.0;
                let th = 14.0;
                let tx = r[0];
                let ty = (r[1] - th - 1.0).max(oy + 1.0);
                let plate = Bounds::new(point(px(tx), px(ty)), size(px(tw), px(th)));
                window.paint_quad(fill(plate, if is_selected { accent } else { accent.opacity(0.85) }));
                let _ =
                    line.paint(point(px(tx + 4.0), px(ty + 1.0)), px(th), TextAlign::Left, None, window, cx);
            }
            if is_selected {
                for (hx, hy) in [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])] {
                    let hb = Bounds::new(
                        point(px(hx - HANDLE / 2.0), px(hy - HANDLE / 2.0)),
                        size(px(HANDLE), px(HANDLE)),
                    );
                    let white = Hsla { h: 0.0, s: 0.0, l: 1.0, a: 0.96 };
                    window.paint_quad(fill(hb, white).border_widths(px(1.5)).border_color(accent));
                }
            }
        }
    }
    if let Some(Gesture::Draw { doc: d, page: p, start, current, .. }) = gesture
        && d == doc.id
        && p == page
    {
        let r = [
            start[0].min(current[0]),
            start[1].min(current[1]),
            start[0].max(current[0]),
            start[1].max(current[1]),
        ];
        let rr = screen_rect(r);
        let w = (rr[2] - rr[0]).max(1.0);
        let h = (rr[3] - rr[1]).max(1.0);
        let bounds = Bounds::new(point(px(rr[0]), px(rr[1])), size(px(w), px(h)));
        window.paint_quad(fill(bounds, accent.opacity(0.14)));
        window
            .paint_quad(fill(bounds, Hsla { a: 0.0, ..accent }).border_widths(px(1.5)).border_color(accent));
    }
}

// ===========================================================================
// Prepare toolbar
// ===========================================================================

/// The toolbar shown above the page view while Prepare a form is active.
pub fn toolbar(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let ui = ui();
            let active_tool = ui.tool.get();
            let selected = ui.selected.get().filter(|s| s.doc == doc.id);
            let read_only = doc.read_only.get();
            let mut row = div()
                .id("form-toolbar")
                .debug_selector(|| "form-toolbar".into())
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
                        .child(
                            icon_button(
                                "form-toolbar-select",
                                Icon::MousePointer2,
                                "Select and move fields (Esc)",
                                active_tool.is_none(),
                            )
                            .on_click(move |_, _, _| {
                                ui.tool.set(None);
                                ui.gesture.set(None);
                            }),
                        )
                        .child(div().w(px(1.)).h(px(18.)).bg(t.border))
                        .children(FieldTool::ALL.iter().map(|&tool| {
                            let on = active_tool == Some(tool);
                            icon_button(
                                SharedString::from(format!("form-tool-{}", tool.as_str())),
                                tool.icon(),
                                tool.label(),
                                on,
                            )
                            .on_click(move |_, _, _| command::trigger(tool.command(), Args::new()))
                        }))
                        .child(div().w(px(1.)).h(px(18.)).bg(t.border))
                        .child(
                            icon_button("form-toolbar-detect", Icon::Scan, "Detect form fields", false)
                                .on_click(|_, _, _| command::trigger("form.detect", Args::new())),
                        )
                        .child(
                            icon_button("form-toolbar-props", Icon::Settings2, "Field properties…", false)
                                .on_click(|_, _, _| command::trigger("form.field.properties", Args::new())),
                        )
                        .child(
                            icon_button("form-toolbar-delete", Icon::Trash2, "Delete selected field", false)
                                .on_click(|_, _, _| command::trigger("form.delete", Args::new())),
                        )
                        .child(div().flex_1())
                        .child(
                            div().text_size(t.scaled(11.)).text_color(t.muted).child(match active_tool {
                                Some(tool) => format!("Click or drag to add: {}", tool.label()),
                                None if selected.is_some() => {
                                    "Drag to move · corner handles resize · double-click for properties"
                                        .to_string()
                                }
                                None => "Select a field type to add fields, or click a field to select it"
                                    .to_string(),
                            }),
                        )
                        .child(
                            button("form-toolbar-done", "Done", Variant::Ghost)
                                .on_click(|_, _, _| command::trigger("view.select-tool", Args::new())),
                        ),
                );
            if let Some(reason) = read_only {
                row = row
                    .child(div().px_2().pb_1().text_size(t.scaled(11.)).text_color(t.danger).child(reason));
            }
            row
        }
    })
    .key(("form-toolbar", doc.id.0 as usize))
}

// ===========================================================================
// Text field table dialog
// ===========================================================================

fn open_table_dialog(doc: Doc, page: usize, rect: [f64; 4]) {
    let fields = doc.forms.get_untracked();
    let base = field_table::free_base(fields.iter().map(|f| f.name.as_str()));
    let ui = ui();
    let patterns = field_table::column_pattern(&base, 1);
    untrack(|| {
        TABLE_TARGET
            .with(|t| *t.borrow_mut() = Some(TableTarget { doc: doc.id, page, rect, base, source: None }));
        batch(|| {
            ui.table_error.set(String::new());
            ui.table_rows.set("4".to_string());
            ui.table_cols.set("1".to_string());
            ui.table_first.set("1".to_string());
            ui.table_row_gap.set("0".to_string());
            ui.table_col_gap.set("0".to_string());
            ui.table_patterns.set(patterns);
            ui.table_widths.set("1".to_string());
            ui.table_open.set(true);
        });
    });
}

fn close_table() {
    let ui = ui();
    untrack(|| {
        ui.table_open.set(false);
        ui.table_error.set(String::new());
    });
    TABLE_TARGET.with(|t| *t.borrow_mut() = None);
}

fn apply_table_dialog(doc: Doc) {
    let ui = ui();
    let Some(target) = TABLE_TARGET.with(|t| t.borrow().clone()) else {
        close_table();
        return;
    };
    if target.doc != doc.id {
        close_table();
        return;
    }
    match build_table(&target, &ui, doc) {
        Ok((_, edit)) => {
            let fields = match &edit {
                Edit::Batch { edits, .. } => edits
                    .iter()
                    .filter_map(|e| match e {
                        Edit::AddField { name, .. } => name.clone(),
                        Edit::CopyField { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            if let Err(err) = ensure_editable(doc).and_then(|_| doc.apply(edit)) {
                ui.table_error.set(err);
                return;
            }
            if let Some(first) = fields.first()
                && let Some(f) = doc.forms.get_untracked().iter().find(|f| &f.name == first)
            {
                untrack(|| ui.selected.set(Some(Selected { doc: doc.id, name: f.name.clone(), widget: 0 })));
            }
            close_table();
        }
        Err(err) => ui.table_error.set(err),
    }
}

fn build_table(target: &TableTarget, ui: &Ui, doc: Doc) -> Result<(FieldTable, Edit), String> {
    let rows = parse_usize(&ui.table_rows.get_untracked(), "Rows")?;
    let columns = parse_usize(&ui.table_cols.get_untracked(), "Columns")?;
    if !(1..=field_table::MAX_COLUMNS).contains(&columns) {
        return Err(field_table::TableError::Columns.to_string());
    }
    let patterns: Vec<String> = ui
        .table_patterns
        .get_untracked()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let widths: Vec<f64> = ui
        .table_widths
        .get_untracked()
        .split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f64>().map_err(|_| "Widths must be numbers".to_string()))
        .collect::<Result<_, _>>()?;
    if patterns.len() > columns {
        return Err("Patterns must have at most one line per column".to_string());
    }
    if widths.len() > columns {
        return Err("Widths must have at most one number per column".to_string());
    }
    let mut table = FieldTable::new(target.rect, &target.base);
    table.rows = rows;
    table.columns = (0..columns)
        .map(|c| TableColumn {
            pattern: patterns
                .get(c)
                .cloned()
                .unwrap_or_else(|| field_table::column_pattern(&target.base, c + 1)),
            width: widths.get(c).copied().unwrap_or(1.0),
        })
        .collect();
    table.row_gap = parse_f64_opt(&ui.table_row_gap.get_untracked(), 0.0, "Row spacing")?;
    table.column_gap = parse_f64_opt(&ui.table_col_gap.get_untracked(), 0.0, "Column spacing")?;
    table.first_row = parse_usize(&ui.table_first.get_untracked(), "First row number")?;
    let (info, form) =
        with_document(doc.id, |d| Some((d.info.pages.get(target.page)?.clone(), d.form.clone())))
            .flatten()
            .ok_or_else(|| "The page no longer exists".to_string())?;
    let edit = match &target.source {
        Some((name, widget)) => field_table::copy_edit(&table, target.page, &info, &form, name, *widget),
        None => field_table::edit(&table, target.page, &info, &form),
    }
    .map_err(|e| e.to_string())?;
    Ok((table, edit))
}

fn parse_usize(text: &str, label: &str) -> Result<usize, String> {
    let s = text.trim();
    if s.is_empty() {
        return Err(format!("{label} must be a whole number"));
    }
    s.parse::<usize>().map_err(|_| format!("{label} must be a whole number"))
}

fn parse_f64_opt(text: &str, default: f64, label: &str) -> Result<f64, String> {
    let s = text.trim();
    if s.is_empty() {
        return Ok(default);
    }
    let v = s.parse::<f64>().map_err(|_| format!("{label} must be a number"))?;
    if !v.is_finite() {
        return Err(format!("{label} must be a finite number"));
    }
    Ok(v)
}

fn table_body(ui: Ui) -> AnyElement {
    let t = use_theme();
    let error = ui.table_error.get();
    let _ = ui.table_patterns.get();
    let doc = DOC_FOR_DIALOG.with(|d| *d.borrow());
    div()
        .w(px(430.))
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row(
            "Rows and columns",
            div()
                .flex()
                .gap_2()
                .child(div().w(px(72.)).child(
                    text_input(ui.table_rows).key("table-rows").text_size(t.scaled(12.)).placeholder("Rows"),
                ))
                .child(
                    div().w(px(72.)).child(
                        text_input(ui.table_cols)
                            .key("table-cols")
                            .text_size(t.scaled(12.))
                            .placeholder("Columns"),
                    ),
                ),
        ))
        .child(label_row(
            "First row number",
            div().w(px(96.)).child(text_input(ui.table_first).key("table-first").text_size(t.scaled(12.))),
        ))
        .child(label_row(
            "Spacing",
            div()
                .flex()
                .gap_2()
                .child(
                    div().w(px(72.)).child(
                        text_input(ui.table_row_gap)
                            .key("table-rgap")
                            .text_size(t.scaled(12.))
                            .placeholder("Row"),
                    ),
                )
                .child(
                    div().w(px(72.)).child(
                        text_input(ui.table_col_gap)
                            .key("table-cgap")
                            .text_size(t.scaled(12.))
                            .placeholder("Col"),
                    ),
                ),
        ))
        .child(label_row(
            "Column patterns",
            text_area(ui.table_patterns)
                .key("table-patterns")
                .rows(2, 5)
                .text_size(t.scaled(12.))
                .placeholder("One pattern per column, e.g. Table1_N"),
        ))
        .child(label_row(
            "Column widths",
            text_input(ui.table_widths)
                .key("table-widths")
                .text_size(t.scaled(12.))
                .placeholder("Optional: one number per column"),
        ))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("table-cancel", "Cancel", Variant::Ghost).on_click(|_, _, _| close_table()))
                .child(button("table-add", "Add fields", Variant::Primary).on_click(move |_, _, _| {
                    if let Some(doc) = doc {
                        apply_table_dialog(doc);
                    }
                })),
        )
        .into_any_element()
}

// ===========================================================================
// Field Properties dialog
// ===========================================================================

fn effective_calculate(field: &FormFieldInfo) -> Calculate {
    match (&field.actions.calculate, &field.actions.scripts.calculate) {
        (Calculate::Custom(js), _) | (Calculate::None, Some(js)) => Calculate::Custom(js.clone()),
        (c, _) => c.clone(),
    }
}

fn field_title(kind: FormKind) -> &'static str {
    match kind {
        FormKind::Text => "Text Field Properties",
        FormKind::CheckBox => "Check Box Properties",
        FormKind::Radio => "Radio Button Properties",
        FormKind::Combo => "Dropdown Properties",
        FormKind::List => "List Box Properties",
        FormKind::PushButton => "Button Properties",
        FormKind::Signature => "Digital Signature Properties",
    }
}

const DATE_PATTERN: &str = "mm/dd/yyyy";
const TIME_PATTERN: &str = "HH:MM";

fn format_parts(f: &Format) -> (usize, String, usize, usize, String, bool, String, usize, String) {
    match f {
        Format::None => (0, "2".into(), 0, 0, String::new(), true, "mm/dd/yyyy".into(), 0, "999-999".into()),
        Format::Number { decimals, sep, neg, currency, prepend } => (
            1,
            decimals.to_string(),
            *sep as usize,
            *neg as usize,
            currency.clone(),
            *prepend,
            "mm/dd/yyyy".into(),
            0,
            "999-999".into(),
        ),
        Format::Percent { decimals, sep } => (
            2,
            decimals.to_string(),
            *sep as usize,
            0,
            String::new(),
            true,
            "mm/dd/yyyy".into(),
            0,
            "999-999".into(),
        ),
        Format::Date(p) => (3, "2".into(), 0, 0, String::new(), true, p.clone(), 0, "999-999".into()),
        Format::Time(p) => (4, "2".into(), 0, 0, String::new(), true, p.clone(), 0, "999-999".into()),
        Format::Special(n) => (
            5,
            "2".into(),
            0,
            0,
            String::new(),
            true,
            "mm/dd/yyyy".into(),
            (*n).min(3) as usize,
            "999-999".into(),
        ),
        Format::Mask(m) => (6, "2".into(), 0, 0, String::new(), true, "mm/dd/yyyy".into(), 0, m.clone()),
    }
}

/// Opens the Field Properties dialog for `name`'s widget `widget`.
pub fn open_properties(doc: Doc, name: &str, widget: usize) {
    let fields = doc.forms.get_untracked();
    let Some(field) = fields.iter().find(|f| f.name == name).cloned() else {
        toast::error(format!("There is no form field named \"{name}\""));
        return;
    };
    let widget = widget.min(field.widgets.len().saturating_sub(1));
    populate_props_ui(&field, widget);
    PROPS_TARGET
        .with(|t| *t.borrow_mut() = Some(PropsTarget { doc: doc.id, field: field.name.clone(), widget }));
    PROPS_ORIGIN.with(|o| *o.borrow_mut() = Some(PropsOrigin { field, widget }));
    let ui = ui();
    untrack(|| {
        ui.props_error.set(String::new());
        ui.props_tab.set(PropsTab::General);
        ui.props_open.set(true);
    });
}

fn close_props() {
    let ui = ui();
    untrack(|| {
        ui.props_open.set(false);
        ui.props_error.set(String::new());
    });
    PROPS_TARGET.with(|t| *t.borrow_mut() = None);
    PROPS_ORIGIN.with(|o| *o.borrow_mut() = None);
}

fn populate_props_ui(field: &FormFieldInfo, widget: usize) {
    let ui = ui();
    let w = field.widgets.get(widget).cloned().unwrap_or(FormWidgetInfo {
        page: None,
        rect: [0.0; 4],
        on_state: None,
        export: None,
        tab: 0,
        hidden: false,
        read_only: false,
        rotation: 0,
        caption: None,
        checked: false,
    });
    let calc = effective_calculate(field);
    let (fmt_cat, fmt_dec, fmt_sep, fmt_neg, fmt_cur, fmt_prep, fmt_pat, fmt_spec, fmt_mask) =
        format_parts(&field.actions.format);
    let (val_on, min_on, min_s, max_on, max_s) = match &field.actions.validate {
        Validate::None => (false, false, String::new(), false, String::new()),
        Validate::Range { min, max } => (
            true,
            min.is_some(),
            min.map(|v| v.to_string()).unwrap_or_default(),
            max.is_some(),
            max.map(|v| v.to_string()).unwrap_or_default(),
        ),
    };
    let (calc_mode, calc_op, calc_fields, calc_notation, calc_custom) = match &calc {
        Calculate::None => (0usize, 0usize, String::new(), String::new(), String::new()),
        Calculate::Simple { op, fields } => {
            let idx = CalcOp::ALL.iter().position(|o| o == op).unwrap_or(0);
            (1, idx, fields.join(", "), String::new(), String::new())
        }
        Calculate::Notation(n) => (2, 0, String::new(), n.clone(), String::new()),
        Calculate::Custom(js) => (3, 0, String::new(), String::new(), js.clone()),
    };
    let default_text = field.default.first().cloned().unwrap_or_default();
    let checked_default = if matches!(field.kind, FormKind::CheckBox | FormKind::Radio) {
        w.on_state.as_deref().is_some_and(|s| field.default.iter().any(|d| d == s))
    } else {
        false
    };
    let options_text = field.options.iter().map(|(_, d)| d.as_str()).collect::<Vec<_>>().join("\n");
    let tooltip = field.tooltip.clone().unwrap_or_default();
    let caption = w.caption.clone().unwrap_or_else(|| field.caption.clone().unwrap_or_default());
    let export = w.export.clone().unwrap_or_default();
    let align = field.quadding.clamp(0, 2) as usize;
    let editable = field.flags & ff::EDIT != 0;
    let multi_select = field.flags & ff::MULTI_SELECT != 0;
    let sort = field.flags & ff::SORT != 0;
    let password = field.flags & ff::PASSWORD != 0;
    let comb = field.flags & ff::COMB != 0;
    let limit = field.max_len.is_some();
    let max_len = field.max_len.unwrap_or(0);
    let multiline = field.multiline;
    let name = field.name.clone();
    untrack(|| {
        batch(|| {
            ui.props_name.set(name);
            ui.props_tooltip.set(tooltip);
            ui.props_required.set(field.required);
            ui.props_read_only.set(field.read_only);
            ui.props_multiline.set(multiline);
            ui.props_password.set(password);
            ui.props_comb.set(comb);
            ui.props_limit.set(limit);
            ui.props_max_len.set(if max_len > 0 { max_len.to_string() } else { String::new() });
            ui.props_default.set(default_text);
            ui.props_default_checked.set(checked_default);
            ui.props_options.set(options_text);
            ui.props_caption.set(caption);
            ui.props_export.set(export);
            ui.props_align.set(align);
            ui.props_editable.set(editable);
            ui.props_multi_select.set(multi_select);
            ui.props_sort.set(sort);
            ui.props_fmt_cat.set(fmt_cat);
            ui.props_fmt_decimals.set(fmt_dec);
            ui.props_fmt_sep.set(fmt_sep);
            ui.props_fmt_neg.set(fmt_neg);
            ui.props_fmt_currency.set(fmt_cur);
            ui.props_fmt_prepend.set(fmt_prep);
            ui.props_fmt_pattern.set(fmt_pat);
            ui.props_fmt_special.set(fmt_spec);
            ui.props_fmt_mask.set(fmt_mask);
            ui.props_val_on.set(val_on);
            ui.props_val_min_on.set(min_on);
            ui.props_val_min.set(min_s);
            ui.props_val_max_on.set(max_on);
            ui.props_val_max.set(max_s);
            ui.props_calc_mode.set(calc_mode);
            ui.props_calc_op.set(calc_op);
            ui.props_calc_fields.set(calc_fields);
            ui.props_calc_notation.set(calc_notation);
            ui.props_calc_custom.set(calc_custom);
        });
    });
}

fn props_tabs_for(kind: FormKind) -> Vec<(PropsTab, &'static str)> {
    let mut tabs = vec![(PropsTab::General, "General")];
    if kind != FormKind::Signature {
        tabs.push((PropsTab::Options, "Options"));
    }
    if matches!(kind, FormKind::Text | FormKind::Combo) {
        tabs.extend([
            (PropsTab::Format, "Format"),
            (PropsTab::Validate, "Validate"),
            (PropsTab::Calculate, "Calculate"),
        ]);
    }
    tabs
}

fn label_row(label: &str, control: impl IntoElement) -> Div {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(112.))
                .flex_none()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child(label.to_string()),
        )
        .child(div().flex_1().min_w_0().child(ripplet::labelled(label.to_string(), control)))
}

fn props_body(ui: Ui) -> AnyElement {
    let t = use_theme();
    let Some(target) = PROPS_TARGET.with(|p| p.borrow().clone()) else {
        return div().into_any_element();
    };
    let Some(origin) = PROPS_ORIGIN.with(|o| o.borrow().clone()) else {
        return div().into_any_element();
    };
    let field = &origin.field;
    let tab = ui.props_tab.get();
    let tabs = props_tabs_for(field.kind);
    let tab = if tabs.iter().any(|(t, _)| *t == tab) { tab } else { PropsTab::General };
    let error = ui.props_error.get();
    let mut body = div()
        .w(px(540.))
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(format!(
            "{} · {}",
            field_title(field.kind),
            field.name
        )))
        .child(tab_bar("field-props-tabs", ui.props_tab, tabs.iter().map(|(tab, label)| (*tab, *label))));
    let panel: AnyElement = match tab {
        PropsTab::General => props_general(ui).into_any_element(),
        PropsTab::Options => props_options(ui, &origin).into_any_element(),
        PropsTab::Format => props_format(ui).into_any_element(),
        PropsTab::Validate => props_validate(ui).into_any_element(),
        PropsTab::Calculate => props_calculate(ui).into_any_element(),
    };
    body = body.child(div().id("field-props-scroll").max_h(px(460.)).overflow_y_scroll().child(panel));
    if !error.is_empty() {
        body = body.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error));
    }
    let doc = DOC_FOR_DIALOG.with(|d| *d.borrow());
    let ui_apply = ui;
    body.child(
        div()
            .flex()
            .justify_end()
            .gap_2()
            .child(button("field-props-cancel", "Cancel", Variant::Ghost).on_click(|_, _, _| close_props()))
            .child(button("field-props-ok", "OK", Variant::Primary).on_click(move |_, _, _| {
                if let Some(doc) = doc {
                    apply_props_dialog(doc, ui_apply, &target);
                }
            })),
    )
    .into_any_element()
}

fn props_general(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row(
            "Name",
            text_input(ui.props_name).key("props-name").text_size(t.scaled(12.)).autofocus(),
        ))
        .child(label_row(
            "Tooltip",
            text_input(ui.props_tooltip).key("props-tooltip").text_size(t.scaled(12.)),
        ))
        .child(label_row("", checkbox("props-read-only", ui.props_read_only, "Read Only")))
        .child(label_row("", checkbox("props-required", ui.props_required, "Required")))
}

fn props_options(ui: Ui, origin: &PropsOrigin) -> impl IntoElement {
    let t = use_theme();
    let kind = origin.field.kind;
    let widget = origin.widget;
    let mut body = div().flex().flex_col().gap_2();
    match kind {
        FormKind::Text => {
            let align_options: Vec<(usize, SharedString)> = ["Left", "Center", "Right"]
                .iter()
                .enumerate()
                .map(|(i, s)| (i, SharedString::from(*s)))
                .collect();
            body = body
                .child(label_row("Alignment", select("props-align", ui.props_align, align_options)))
                .child(label_row(
                    "Default value",
                    text_input(ui.props_default).key("props-default").text_size(t.scaled(12.)),
                ))
                .child(label_row("", checkbox("props-multiline", ui.props_multiline, "Multi-line")))
                .child(label_row("", checkbox("props-limit", ui.props_limit, "Limit of characters")))
                .child(label_row(
                    "Max length",
                    div()
                        .w(px(96.))
                        .child(text_input(ui.props_max_len).key("props-max-len").text_size(t.scaled(12.))),
                ))
                .child(label_row("", checkbox("props-password", ui.props_password, "Password")))
                .child(label_row("", checkbox("props-comb", ui.props_comb, "Comb of characters")));
        }
        FormKind::CheckBox | FormKind::Radio => {
            let on_state = origin.field.widgets.get(widget).and_then(|w| w.on_state.clone());
            let checked_label = if kind == FormKind::CheckBox {
                "Check box is checked by default"
            } else {
                "Button is checked by default"
            };
            body = body
                .child(label_row(
                    "Export value",
                    text_input(ui.props_export).key("props-export").text_size(t.scaled(12.)),
                ))
                .child(label_row(
                    "",
                    checkbox("props-default-checked", ui.props_default_checked, checked_label)
                        .when(on_state.is_none(), |d| d.opacity(0.5)),
                ));
        }
        FormKind::Combo | FormKind::List => {
            let align_options: Vec<(usize, SharedString)> = ["Left", "Center", "Right"]
                .iter()
                .enumerate()
                .map(|(i, s)| (i, SharedString::from(*s)))
                .collect();
            body = body
                .child(label_row("Alignment", select("props-align", ui.props_align, align_options)))
                .child(label_row(
                    "Items (one per line)",
                    text_area(ui.props_options).key("props-options").rows(4, 10).text_size(t.scaled(12.)),
                ))
                .child(label_row(
                    "Default value",
                    text_input(ui.props_default).key("props-default").text_size(t.scaled(12.)),
                ))
                .child(label_row("", checkbox("props-sort", ui.props_sort, "Sort items")));
            if kind == FormKind::Combo {
                body = body.child(label_row(
                    "",
                    checkbox("props-editable", ui.props_editable, "Allow user to enter custom text"),
                ));
            } else {
                body = body.child(label_row(
                    "",
                    checkbox("props-multi", ui.props_multi_select, "Multiple selection"),
                ));
            }
        }
        FormKind::PushButton => {
            body = body.child(label_row(
                "Caption",
                text_input(ui.props_caption).key("props-caption").text_size(t.scaled(12.)),
            ));
        }
        FormKind::Signature => {
            body = body.child(
                div()
                    .text_size(t.scaled(12.))
                    .text_color(t.muted)
                    .child("A digital signature field has no fill options here."),
            );
        }
    }
    body
}

fn props_format(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let cat = ui.props_fmt_cat.get();
    let cats: Vec<(usize, SharedString)> =
        ["None", "Number", "Percentage", "Date", "Time", "Special", "Mask"]
            .iter()
            .enumerate()
            .map(|(i, s)| (i, SharedString::from(*s)))
            .collect();
    let mut body = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row("Format category", select("props-fmt-cat", ui.props_fmt_cat, cats)));
    match cat {
        1 => {
            let seps: Vec<(usize, SharedString)> = ["1,234.56", "1234.56", "1.234,56", "1234,56", "1'234.56"]
                .iter()
                .enumerate()
                .map(|(i, s)| (i, SharedString::from(*s)))
                .collect();
            let negs: Vec<(usize, SharedString)> =
                ["-1,234.01", "1,234.01 (red)", "(1,234.01)", "(1,234.01) (red)"]
                    .iter()
                    .enumerate()
                    // Nothing is drawn in red yet, and without the red "1,234.01"
                    // reads as a positive number. A field that has one keeps it.
                    .filter(|(i, _)| i % 2 == 0 || *i == ui.props_fmt_neg.get())
                    .map(|(i, s)| (i, SharedString::from(*s)))
                    .collect();
            let currencies: Vec<(String, SharedString)> = ["", "$", "€", "£", "¥", "CHF "]
                .iter()
                .map(|s| (s.to_string(), if s.is_empty() { "None".into() } else { SharedString::from(*s) }))
                .collect();
            body = body
                .child(label_row(
                    "Decimals",
                    div().w(px(80.)).child(
                        text_input(ui.props_fmt_decimals).key("props-fmt-dec").text_size(t.scaled(12.)),
                    ),
                ))
                .child(label_row("Separator", select("props-fmt-sep", ui.props_fmt_sep, seps)))
                .child(label_row("Negative", select("props-fmt-neg", ui.props_fmt_neg, negs)))
                .child(label_row("Currency", select("props-fmt-currency", ui.props_fmt_currency, currencies)))
                .child(label_row(
                    "",
                    checkbox("props-fmt-prepend", ui.props_fmt_prepend, "Before the number"),
                ));
        }
        2 => {
            let seps: Vec<(usize, SharedString)> = ["1,234.56", "1234.56", "1.234,56", "1234,56", "1'234.56"]
                .iter()
                .enumerate()
                .map(|(i, s)| (i, SharedString::from(*s)))
                .collect();
            body = body
                .child(label_row(
                    "Decimals",
                    div().w(px(80.)).child(
                        text_input(ui.props_fmt_decimals).key("props-fmt-dec").text_size(t.scaled(12.)),
                    ),
                ))
                .child(label_row("Separator", select("props-fmt-sep", ui.props_fmt_sep, seps)));
        }
        3 | 4 => {
            body = body.child(label_row(
                "Pattern",
                text_input(ui.props_fmt_pattern)
                    .key("props-fmt-pattern")
                    .text_size(t.scaled(12.))
                    .placeholder(if cat == 3 { DATE_PATTERN } else { TIME_PATTERN }),
            ));
        }
        5 => {
            let specials: Vec<(usize, SharedString)> =
                ["Zip Code", "Zip Code + 4", "Phone Number", "Social Security Number"]
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (i, SharedString::from(*s)))
                    .collect();
            body =
                body.child(label_row("Special", select("props-fmt-special", ui.props_fmt_special, specials)));
        }
        6 => {
            body = body.child(label_row(
                "Mask",
                text_input(ui.props_fmt_mask).key("props-fmt-mask").text_size(t.scaled(12.)),
            ));
        }
        _ => {
            body = body.child(
                div().text_size(t.scaled(12.)).text_color(t.muted).child("The value is shown as typed."),
            );
        }
    }
    body
}

fn props_validate(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let on = ui.props_val_on.get();
    let mut body = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row("", checkbox("props-val-on", ui.props_val_on, "Field value is in range")));
    if on {
        let _ = (ui.props_val_min_on.get(), ui.props_val_max_on.get());
        body = body
            .child(label_row(
                "From",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(checkbox("props-val-min-on", ui.props_val_min_on, ""))
                    .child(
                        div().w(px(120.)).child(
                            text_input(ui.props_val_min).key("props-val-min").text_size(t.scaled(12.)),
                        ),
                    ),
            ))
            .child(label_row(
                "To",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(checkbox("props-val-max-on", ui.props_val_max_on, ""))
                    .child(
                        div().w(px(120.)).child(
                            text_input(ui.props_val_max).key("props-val-max").text_size(t.scaled(12.)),
                        ),
                    ),
            ))
            .child(
                div()
                    .text_size(t.scaled(11.))
                    .text_color(t.muted)
                    .child("Tick From and/or To to set that bound."),
            );
    }
    body
}

fn props_calculate(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let mode = ui.props_calc_mode.get();
    let modes: Vec<(usize, SharedString)> =
        ["Value is not calculated", "Value is the", "Simplified field notation", "Custom calculation script"]
            .iter()
            .enumerate()
            .map(|(i, s)| (i, SharedString::from(*s)))
            .collect();
    let mut body = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row("Calculation", select("props-calc-mode", ui.props_calc_mode, modes)));
    match mode {
        1 => {
            let ops: Vec<(usize, SharedString)> = ["Sum", "Product", "Average", "Minimum", "Maximum"]
                .iter()
                .enumerate()
                .map(|(i, s)| (i, SharedString::from(*s)))
                .collect();
            body = body
                .child(label_row("Operation", select("props-calc-op", ui.props_calc_op, ops)))
                .child(label_row(
                    "Fields",
                    text_input(ui.props_calc_fields)
                        .key("props-calc-fields")
                        .text_size(t.scaled(12.))
                        .placeholder("a, b, c"),
                ))
                .child(
                    div()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child("Names of the fields to calculate from, separated by commas."),
                );
        }
        2 => {
            body = body
                .child(label_row(
                    "Notation",
                    text_input(ui.props_calc_notation)
                        .key("props-calc-notation")
                        .text_size(t.scaled(12.))
                        .placeholder("Price * Quantity"),
                ))
                .child(
                    div()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child("Field names with + - * / and parentheses; put \\ before spaces in names."),
                );
        }
        3 => {
            body = body.child(label_row(
                "Script",
                text_area(ui.props_calc_custom)
                    .key("props-calc-custom")
                    .rows(4, 10)
                    .text_size(t.scaled(12.))
                    .placeholder("event.value = …;"),
            ));
        }
        _ => {}
    }
    body
}

fn format_from_ui(ui: &Ui) -> Result<Format, String> {
    let cat = ui.props_fmt_cat.get_untracked();
    let decimals = || -> Result<u8, String> {
        let n = parse_usize(&ui.props_fmt_decimals.get_untracked(), "Decimal places")?;
        if n > 10 { Err("Decimal places must be 0 to 10".to_string()) } else { Ok(n as u8) }
    };
    Ok(match cat {
        0 => Format::None,
        1 => Format::Number {
            decimals: decimals()?,
            sep: ui.props_fmt_sep.get_untracked().min(4) as u8,
            neg: ui.props_fmt_neg.get_untracked().min(3) as u8,
            currency: ui.props_fmt_currency.get_untracked(),
            prepend: ui.props_fmt_prepend.get_untracked(),
        },
        2 => Format::Percent { decimals: decimals()?, sep: ui.props_fmt_sep.get_untracked().min(4) as u8 },
        3 => Format::Date(ui.props_fmt_pattern.get_untracked()),
        4 => Format::Time(ui.props_fmt_pattern.get_untracked()),
        5 => Format::Special(ui.props_fmt_special.get_untracked().min(3) as u8),
        6 => Format::Mask(ui.props_fmt_mask.get_untracked()),
        _ => Format::None,
    })
}

fn validate_from_ui(ui: &Ui) -> Result<Validate, String> {
    if !ui.props_val_on.get_untracked() {
        return Ok(Validate::None);
    }
    let parse_bound = |on: bool, text: &str, label: &str| -> Result<Option<f64>, String> {
        if !on {
            return Ok(None);
        }
        let s = text.trim();
        if s.is_empty() {
            return Err(format!("{label} must be a number"));
        }
        let v = s.parse::<f64>().map_err(|_| format!("{label} must be a number"))?;
        if !v.is_finite() {
            return Err(format!("{label} must be a finite number"));
        }
        Ok(Some(v))
    };
    let min = parse_bound(ui.props_val_min_on.get_untracked(), &ui.props_val_min.get_untracked(), "From")?;
    let max = parse_bound(ui.props_val_max_on.get_untracked(), &ui.props_val_max.get_untracked(), "To")?;
    if min.is_none() && max.is_none() {
        return Err("Tick From and/or To to set a range bound".to_string());
    }
    if let (Some(a), Some(b)) = (min, max)
        && a > b
    {
        return Err("From must not be greater than To".to_string());
    }
    Ok(Validate::Range { min, max })
}

fn calculate_from_ui(ui: &Ui) -> Result<Calculate, String> {
    Ok(match ui.props_calc_mode.get_untracked() {
        0 => Calculate::None,
        1 => {
            let op = CalcOp::ALL.get(ui.props_calc_op.get_untracked()).copied().unwrap_or(CalcOp::Sum);
            let fields: Vec<String> = ui
                .props_calc_fields
                .get_untracked()
                .split([',', ';', '\n'])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if fields.is_empty() {
                return Err("Enter at least one field name for the calculation".to_string());
            }
            Calculate::Simple { op, fields }
        }
        2 => {
            let n = ui.props_calc_notation.get_untracked();
            if n.trim().is_empty() {
                return Err("Enter a simplified field notation".to_string());
            }
            Calculate::Notation(n)
        }
        3 => Calculate::Custom(ui.props_calc_custom.get_untracked()),
        _ => Calculate::None,
    })
}

/// Builds the minimal `FieldProps` change from the dialog signals against the values it opened with.
fn props_dialog_diff(origin: &PropsOrigin) -> Result<Option<FieldProps>, String> {
    let ui = ui();
    let field = &origin.field;
    let widget = origin.widget;
    let mut props = FieldProps::default();
    let name = ui.props_name.get_untracked().trim().to_string();
    if !name.is_empty() && name != field.name {
        props.name = Some(name);
    }
    let tooltip = ui.props_tooltip.get_untracked();
    if tooltip != field.tooltip.clone().unwrap_or_default() {
        props.tooltip = Some(tooltip);
    }
    let read_only = ui.props_read_only.get_untracked();
    if read_only != field.read_only {
        props.read_only = Some(read_only);
    }
    let required = ui.props_required.get_untracked();
    if required != field.required {
        props.required = Some(required);
    }
    let mut flags: Vec<(u32, bool)> = Vec::new();
    let mut flag = |bit: u32, on: bool| {
        if on != (field.flags & bit != 0) {
            flags.push((bit, on));
        }
    };
    match field.kind {
        FormKind::Text => {
            let multiline = ui.props_multiline.get_untracked();
            if multiline != field.multiline {
                props.multiline = Some(multiline);
            }
            let limit = ui.props_limit.get_untracked();
            let max_len = if limit {
                let n = parse_usize(&ui.props_max_len.get_untracked(), "Max length")?;
                if n == 0 {
                    return Err("Max length must be at least 1".to_string());
                }
                Some(n)
            } else {
                None
            };
            if max_len != field.max_len {
                props.max_len = Some(max_len);
            }
            flag(ff::PASSWORD, ui.props_password.get_untracked());
            let comb = ui.props_comb.get_untracked();
            flag(ff::COMB, comb);
            if comb && max_len.is_none() {
                return Err(
                    "A comb needs a limit of characters: it says how many boxes there are".to_string()
                );
            }
            let default = ui.props_default.get_untracked();
            let orig_default = field.default.first().cloned().unwrap_or_default();
            if default != orig_default {
                props.default_value = Some((!default.is_empty()).then_some(default));
            }
            let align = ui.props_align.get_untracked().min(2) as i64;
            if align != field.quadding {
                props.quadding = Some(align);
            }
            let fmt = format_from_ui(&ui)?;
            if fmt != field.actions.format {
                props.format = Some(fmt);
            }
            let val = validate_from_ui(&ui)?;
            if val != field.actions.validate {
                props.validate = Some(val);
            }
            let calc = calculate_from_ui(&ui)?;
            if calc != effective_calculate(field) {
                props.calculate = Some(calc);
            }
        }
        FormKind::CheckBox | FormKind::Radio => {
            let export = ui.props_export.get_untracked().trim().to_string();
            let orig_export = field.widgets.get(widget).and_then(|w| w.export.clone()).unwrap_or_default();
            if export != orig_export {
                if export.is_empty() {
                    return Err("Export value must not be empty".to_string());
                }
                props.export_value = Some((widget, export));
            }
            let on_state = field.widgets.get(widget).and_then(|w| w.on_state.clone());
            if let Some(on_state) = on_state {
                let checked = ui.props_default_checked.get_untracked();
                let orig_checked = field.default.iter().any(|d| d == &on_state);
                if checked != orig_checked {
                    props.default_value = Some(checked.then_some(on_state));
                }
            }
        }
        FormKind::Combo | FormKind::List => {
            let options: Vec<String> = ui
                .props_options
                .get_untracked()
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            let orig: Vec<String> = field.options.iter().map(|(_, d)| d.clone()).collect();
            if options != orig {
                if options.is_empty() {
                    return Err("A list needs at least one option".to_string());
                }
                props.options = Some(options);
            }
            flag(ff::SORT, ui.props_sort.get_untracked());
            if field.kind == FormKind::Combo {
                flag(ff::EDIT, ui.props_editable.get_untracked());
            } else {
                flag(ff::MULTI_SELECT, ui.props_multi_select.get_untracked());
            }
            let default = ui.props_default.get_untracked();
            let orig_default = field.default.first().cloned().unwrap_or_default();
            if default != orig_default {
                props.default_value = Some((!default.is_empty()).then_some(default));
            }
            let align = ui.props_align.get_untracked().min(2) as i64;
            if align != field.quadding {
                props.quadding = Some(align);
            }
            let fmt = format_from_ui(&ui)?;
            if fmt != field.actions.format {
                props.format = Some(fmt);
            }
            let val = validate_from_ui(&ui)?;
            if val != field.actions.validate {
                props.validate = Some(val);
            }
            let calc = calculate_from_ui(&ui)?;
            if calc != effective_calculate(field) {
                props.calculate = Some(calc);
            }
        }
        FormKind::PushButton => {
            let caption = ui.props_caption.get_untracked();
            let orig = field
                .widgets
                .get(widget)
                .and_then(|w| w.caption.clone())
                .or_else(|| field.caption.clone())
                .unwrap_or_default();
            if caption != orig {
                props.caption = Some((widget, caption));
            }
        }
        FormKind::Signature => {}
    }
    if !flags.is_empty() {
        props.flags = flags;
    }
    Ok((props != FieldProps::default()).then_some(props))
}

fn apply_props_dialog(doc: Doc, ui: Ui, target: &PropsTarget) {
    let Some(origin) = PROPS_ORIGIN.with(|o| o.borrow().clone()) else {
        close_props();
        return;
    };
    if target.doc != doc.id {
        close_props();
        return;
    }
    let props = match props_dialog_diff(&origin) {
        Ok(Some(props)) => props,
        Ok(None) => {
            close_props();
            return;
        }
        Err(err) => {
            ui.props_error.set(err);
            return;
        }
    };
    if let Err(err) = ensure_editable(doc)
        .and_then(|_| doc.apply(Edit::SetFieldProps { name: target.field.clone(), props: Box::new(props) }))
    {
        ui.props_error.set(err);
        return;
    }
    let wanted = ui.props_name.get_untracked().trim().to_string();
    let new_name = doc
        .forms
        .get_untracked()
        .iter()
        .find(|f| f.name == target.field || f.name == wanted)
        .map(|f| f.name.clone())
        .unwrap_or_else(|| target.field.clone());
    untrack(|| ui.selected.set(Some(Selected { doc: doc.id, name: new_name, widget: target.widget })));
    close_props();
}

// ===========================================================================
// Calculation order dialog
// ===========================================================================

fn calc_issue_text(issue: &pdfcraft_engine::CalculationIssue) -> String {
    use pdfcraft_engine::CalculationIssue as I;
    match issue {
        I::MissingField { field } => format!("reads missing field {field}"),
        I::RunsTooEarly { field } => format!("calculates before {field}"),
        I::Cycle { fields } => format!("cycle with {}", fields.join(", ")),
        I::NotInOrder => "not listed in the calculation order".to_string(),
        I::BuiltNames => "script builds field names at run time".to_string(),
    }
}

fn calc_snapshot(doc: &pdfcraft_engine::Document, doc_id: DocId) -> CalcSnapshot {
    let order = doc.calculation_order();
    let rows = order
        .fields
        .iter()
        .map(|f| {
            let field = doc.form.iter().find(|x| x.obj == f.obj);
            let formula = match field.map(|x| (&x.actions.calculate, x.actions.scripts.calculate.as_deref()))
            {
                Some((Calculate::Simple { op, fields }, _)) => {
                    let name = match op {
                        CalcOp::Sum => "sum",
                        CalcOp::Product => "product",
                        CalcOp::Average => "average",
                        CalcOp::Minimum => "min",
                        CalcOp::Maximum => "max",
                    };
                    format!("= {name}({})", fields.join(", "))
                }
                Some((Calculate::Notation(n), _)) => format!("= {n}"),
                Some((Calculate::Custom(js), _)) => js.lines().next().unwrap_or("").to_string(),
                Some((Calculate::None, Some(js))) => js.lines().next().unwrap_or("").to_string(),
                _ => String::new(),
            };
            let value = match field {
                Some(x) if x.kind == pdfcraft_engine::FormFieldKind::Text => {
                    x.value.first().map(|v| format_value(&x.actions.format, v)).unwrap_or_default()
                }
                Some(x) => x.display_value(),
                None => String::new(),
            };
            CalcRow {
                name: f.name.clone(),
                formula,
                value,
                reads: f.reads.clone(),
                listed: f.listed,
                issues: f.issues.iter().map(calc_issue_text).collect(),
            }
        })
        .collect();
    CalcSnapshot {
        doc: doc_id,
        rows,
        extra: order.extra.clone(),
        fixed: order.fixed(),
        fixable: order.fixable(),
    }
}

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: Workspace) {
    crate::doc::close_with_document(
        ws,
        || CALC_SNAPSHOT.with(|s| s.borrow().as_ref().map(|s| s.doc)),
        close_calc,
    );
}

fn open_calc_dialog(doc: Doc) {
    let Some(snapshot) = with_document(doc.id, |d| calc_snapshot(d, doc.id)) else {
        toast::error("No document is open");
        return;
    };
    let names: Vec<String> = snapshot.rows.iter().map(|r| r.name.clone()).collect();
    CALC_SNAPSHOT.with(|s| *s.borrow_mut() = Some(snapshot));
    let ui = ui();
    untrack(|| {
        batch(|| {
            ui.calc_error.set(String::new());
            ui.calc_names.set(names);
            ui.calc_open.set(true);
        });
    });
}

fn close_calc() {
    let ui = ui();
    untrack(|| {
        ui.calc_open.set(false);
        ui.calc_error.set(String::new());
    });
    CALC_SNAPSHOT.with(|s| *s.borrow_mut() = None);
}

fn apply_calc_dialog(doc: Doc, ui: Ui) {
    let names = ui.calc_names.get_untracked();
    if names.is_empty() {
        close_calc();
        return;
    }
    if let Err(err) = ensure_editable(doc).and_then(|_| doc.apply(Edit::SetCalculationOrder { names })) {
        ui.calc_error.set(err);
        return;
    }
    close_calc();
}

fn calc_body(ui: Ui) -> AnyElement {
    let t = use_theme();
    let Some(snapshot) = CALC_SNAPSHOT.with(|s| s.borrow().clone()) else {
        return div().into_any_element();
    };
    let names = ui.calc_names.get();
    let error = ui.calc_error.get();
    let doc = DOC_FOR_DIALOG.with(|d| *d.borrow());
    let mut list = div().flex().flex_col().gap_1().w_full();
    for (i, name) in names.iter().enumerate() {
        let row = snapshot.rows.iter().find(|r| &r.name == name);
        let mut row_el = div()
            .id(("calc-row", i))
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(t.background)
            .border_1()
            .border_color(t.border)
            .child(
                div()
                    .w(px(22.))
                    .flex_none()
                    .text_size(t.scaled(11.))
                    .text_color(t.muted)
                    .child(format!("{}", i + 1)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().text_size(t.scaled(12.)).text_color(t.text).child(name.clone()))
                    .when_some(row, |d, r| {
                        let issue = r.issues.first().cloned().unwrap_or_default();
                        d.when(!r.formula.is_empty(), |d| {
                            d.child(
                                div()
                                    .truncate()
                                    .text_size(t.scaled(11.))
                                    .text_color(t.muted)
                                    .child(r.formula.clone()),
                            )
                        })
                        .when(!issue.is_empty(), |d| {
                            d.child(
                                div().truncate().text_size(t.scaled(11.)).text_color(t.danger).child(issue),
                            )
                        })
                    }),
            );
        if i > 0 {
            let ui_up = ui;
            row_el =
                row_el.child(icon_button(("calc-up", i), Icon::ChevronUp, "Move earlier", false).on_click(
                    move |_, _, _| {
                        ui_up.calc_names.update(|n| {
                            if i < n.len() {
                                n.swap(i - 1, i);
                            }
                        });
                    },
                ));
        } else {
            row_el = row_el.child(div().size(px(28.)).flex_none());
        }
        if i + 1 < names.len() {
            let ui_down = ui;
            row_el =
                row_el.child(icon_button(("calc-down", i), Icon::ChevronDown, "Move later", false).on_click(
                    move |_, _, _| {
                        ui_down.calc_names.update(|n| {
                            if i + 1 < n.len() {
                                n.swap(i, i + 1);
                            }
                        });
                    },
                ));
        } else {
            row_el = row_el.child(div().size(px(28.)).flex_none());
        }
        list = list.child(row_el);
    }
    let mut body = div()
        .w(px(500.))
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(
            "Calculated fields run in this order; move fields earlier or later, or let Quire order them.",
        ))
        .child(div().id("calc-scroll").max_h(px(360.)).overflow_y_scroll().child(list));
    if !snapshot.extra.is_empty() {
        body = body.child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child(format!("Entries in /CO that calculate nothing: {}", snapshot.extra.join(", "))),
        );
    }
    if snapshot.fixable {
        let fixed = snapshot.fixed.clone();
        let ui_fix = ui;
        body = body.child(div().flex().justify_end().child(
            button("calc-fix", "Fix order", Variant::Ghost).on_click(move |_, _, _| {
                ui_fix.calc_names.set(fixed.clone());
            }),
        ));
    }
    if !error.is_empty() {
        body = body.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error));
    }
    let doc_for_apply = doc;
    body.child(
        div()
            .flex()
            .justify_end()
            .gap_2()
            .child(button("calc-cancel", "Cancel", Variant::Ghost).on_click(|_, _, _| close_calc()))
            .child(button("calc-ok", "OK", Variant::Primary).on_click(move |_, _, _| {
                if let Some(doc) = doc_for_apply {
                    apply_calc_dialog(doc, ui);
                }
            })),
    )
    .into_any_element()
}

// ===========================================================================
// App-wide dialogs
// ===========================================================================

/// The app-wide form dialogs: Field Properties, Text Field Table and Calculation Order.
pub fn dialogs(ws: Workspace) -> AnyElement {
    if try_ui().is_none() {
        return div().into_any_element();
    }
    let doc = ws.doc();
    DOC_FOR_DIALOG.with(|d| *d.borrow_mut() = doc);
    let ui = ui();
    div()
        .child(crate::view::dialog(ui.props_open, "Field Properties", move || props_body(ui)))
        .child(crate::view::dialog(ui.table_open, "Text Field Table", move || table_body(ui)))
        .child(crate::view::dialog(ui.calc_open, "Calculation Order", move || calc_body(ui)))
        .into_any_element()
}

// ===========================================================================
// Shared actions
// ===========================================================================

fn delete_selected(doc: Doc) -> Result<Value, String> {
    let ui = ui();
    let Some(sel) = ui.selected.get_untracked().filter(|s| s.doc == doc.id) else {
        return Err("No form field is selected".to_string());
    };
    ensure_editable(doc)?;
    let fields = doc.forms.get_untracked();
    let Some(field) = fields.iter().find(|f| f.name == sel.name) else {
        untrack(|| ui.selected.set(None));
        return Err("The form field no longer exists".to_string());
    };
    if sel.widget >= field.widgets.len() {
        untrack(|| ui.selected.set(None));
        return Err("The form widget no longer exists".to_string());
    }
    doc.apply(Edit::DeleteWidget { name: sel.name.clone(), widget: sel.widget })?;
    untrack(|| ui.selected.set(None));
    Ok(
        json!({ "deleted": true, "field": sel.name, "widget": sel.widget + 1, "remaining": doc.forms.get_untracked().len() }),
    )
}

fn view_rect_from_args(value: &Value) -> Result<[f32; 4], String> {
    let items = value.as_array().ok_or_else(|| "rect must be [x0, y0, x1, y1]".to_string())?;
    if items.len() != 4 {
        return Err("rect must be [x0, y0, x1, y1]".to_string());
    }
    let mut out = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        let v = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())?;
        if !v.is_finite() {
            return Err("rect coordinates must be finite numbers".to_string());
        }
        out[i] = v as f32;
    }
    Ok([out[0].min(out[2]), out[1].min(out[3]), out[0].max(out[2]), out[1].max(out[3])])
}

fn opt_f64(args: &Args, key: &str) -> Result<Option<f64>, String> {
    match args.opt::<Value>(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_f64().map(Some).ok_or_else(|| format!("{key} must be a number")),
        Some(Value::String(s)) => {
            s.trim().parse::<f64>().map(Some).map_err(|_| format!("{key} must be a number"))
        }
        Some(_) => Err(format!("{key} must be a number")),
    }
}

fn opt_i64(args: &Args, key: &str) -> Result<Option<i64>, String> {
    match args.opt::<Value>(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .map(Some)
            .ok_or_else(|| format!("{key} must be a whole number")),
        Some(Value::String(s)) => {
            s.trim().parse::<i64>().map(Some).map_err(|_| format!("{key} must be a whole number"))
        }
        Some(_) => Err(format!("{key} must be a whole number")),
    }
}

fn opt_strs(args: &Args, key: &str) -> Result<Option<Vec<String>>, String> {
    match args.opt::<Value>(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(s) => out.push(s),
                    Value::Number(n) => out.push(n.to_string()),
                    _ => return Err(format!("{key} must be an array of strings")),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!("{key} must be an array of strings")),
    }
}

fn has_any(args: &Args, keys: &[&str]) -> bool {
    keys.iter().any(|k| args.as_map().get(*k).is_some_and(|v| !v.is_null()))
}

fn paths_from_args(args: &Args, keys: &[&str]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for key in keys {
        if let Some(value) = args.opt::<Value>(key)? {
            match value {
                Value::String(s) => out.push(PathBuf::from(s)),
                Value::Array(items) => {
                    for item in items {
                        let s = item.as_str().ok_or_else(|| format!("{key} must be file paths"))?;
                        out.push(PathBuf::from(s));
                    }
                }
                _ => return Err(format!("{key} must be a file path or an array of paths")),
            }
        }
    }
    Ok(out)
}

fn default_dir(doc: Option<Doc>) -> PathBuf {
    doc.and_then(|d| d.path.get_untracked())
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(crate::files::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn file_stem(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".pdf") {
        name[..name.len() - 4].to_string()
    } else {
        Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name).to_string()
    }
}

fn write_output(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
    }
    crate::doc::write_atomically(path, bytes)
}

// ===========================================================================
// Field detection
// ===========================================================================

#[derive(Clone, Debug)]
enum DetectedKind {
    Text,
    CheckBox,
    Comb { cells: usize },
}

#[derive(Clone, Debug)]
struct DetectedField {
    page: usize,
    name: String,
    kind: DetectedKind,
    rect: [f64; 4],
}

fn unique_field_name(base: &str, taken: &[String]) -> String {
    let base = base.trim();
    let base = if base.is_empty() { "Field" } else { base };
    if !taken.iter().any(|t| t == base) {
        return base.to_string();
    }
    for i in 2..=100_000u32 {
        let candidate = format!("{base}{i}");
        if !taken.iter().any(|t| t == &candidate) {
            return candidate;
        }
    }
    format!("{base}_new")
}

fn start_detect(ws: Workspace, doc: Doc, pages: Vec<usize>) -> CommandResult {
    ensure_editable(doc)?;
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let existing: Vec<String> = doc.forms.get_untracked().iter().map(|f| f.name.clone()).collect();
    let doc_id = doc.id;
    let source = bytes.clone();
    let total = pages.len().max(1);
    let slot: Arc<Mutex<Option<Vec<DetectedField>>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Detecting form fields…",
        move |ctx| {
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name, None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let mut taken = existing;
            let mut found = Vec::new();
            for (i, &page) in pages.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                ctx.progress(i as f32 / total as f32);
                for (p, c) in session.detect_fields(id, &[page]) {
                    let fallback = match c.kind {
                        pdfcraft_engine::detect::Kind::CheckBox => "Check Box",
                        _ => "Text",
                    };
                    let raw = if c.name.trim().is_empty() { fallback.to_string() } else { c.name.clone() };
                    let name = unique_field_name(&raw, &taken);
                    taken.push(name.clone());
                    let kind = match c.kind {
                        pdfcraft_engine::detect::Kind::Text => DetectedKind::Text,
                        pdfcraft_engine::detect::Kind::CheckBox => DetectedKind::CheckBox,
                        pdfcraft_engine::detect::Kind::Comb { cells } => DetectedKind::Comb { cells },
                    };
                    found.push(DetectedField { page: p, name, kind, rect: c.rect });
                }
                ctx.progress((i + 1) as f32 / total as f32);
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            doc::ensure_unchanged(doc_id, &source)?;
            let found = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            if found.is_empty() {
                toast::info("No form fields were detected");
                return Ok(json!({ "detected": 0, "fields": [], "names": [] }));
            }
            let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
            if doc.id != doc_id {
                return Err("The document changed while detecting fields".to_string());
            }
            ensure_editable(doc)?;
            let mut edits = Vec::with_capacity(found.len() * 2);
            for f in &found {
                let (kind, comb) = match f.kind {
                    DetectedKind::Text => {
                        let tall = f.rect[3] - f.rect[1] > 30.0;
                        (NewField::Text { multiline: tall }, None)
                    }
                    DetectedKind::CheckBox => (NewField::CheckBox, None),
                    DetectedKind::Comb { cells } => (NewField::Text { multiline: false }, Some(cells)),
                };
                let mut props = FieldProps {
                    appearance: Some(FieldLookPatch {
                        border: Some(None),
                        fill: Some(None),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                if let Some(cells) = comb {
                    props.max_len = Some(Some(cells));
                    props.flags = vec![(ff::COMB, true)];
                }
                edits.push(Edit::AddField { page: f.page, rect: f.rect, kind, name: Some(f.name.clone()) });
                edits.push(Edit::SetFieldProps { name: f.name.clone(), props: Box::new(props) });
            }
            doc.apply(Edit::Batch { label: "Detect form fields".to_string(), edits })?;
            let names: Vec<String> = found.iter().map(|f| f.name.clone()).collect();
            let fields: Vec<FormFieldInfo> =
                doc.forms.get_untracked().iter().filter(|f| names.contains(&f.name)).cloned().collect();
            let message =
                format!("Detected {} form field{}", names.len(), if names.len() == 1 { "" } else { "s" });
            toast::success(message);
            Ok(json!({
                "detected": names.len(),
                "names": names,
                "fields": fields.iter().map(FormFieldInfo::json).collect::<Vec<_>>(),
            }))
        },
    )
}

// ===========================================================================
// Export, import and merge
// ===========================================================================

fn data_format_name(format: DataFormat) -> &'static str {
    match format {
        DataFormat::Xfdf => "xfdf",
        DataFormat::Fdf => "fdf",
        DataFormat::Xml => "xml",
        DataFormat::Csv => "csv",
        DataFormat::Txt => "txt",
        DataFormat::Xdp => "xdp",
    }
}

fn parse_data_format(raw: Option<&str>, path: Option<&Path>) -> Result<DataFormat, String> {
    if let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.trim_start_matches('.').to_ascii_lowercase();
        return DataFormat::from_extension(&lower)
            .ok_or_else(|| format!("Unknown data format `{raw}` (use xfdf, fdf, xml, xdp, csv or txt)"));
    }
    if let Some(ext) = path.and_then(Path::extension).and_then(|e| e.to_str()) {
        return DataFormat::from_extension(ext)
            .ok_or_else(|| "The output file must end in .xfdf, .fdf, .xml, .xdp, .csv or .txt".to_string());
    }
    Ok(DataFormat::Xfdf)
}

fn start_export_data(
    ws: Workspace,
    doc: Doc,
    path: PathBuf,
    format: DataFormat,
    comments: bool,
    fields: bool,
) -> CommandResult {
    let allowed = with_document(doc.id, |d| d.allows_copying())
        .ok_or_else(|| "The document is no longer open".to_string())?;
    if !allowed {
        return Err("This document's security settings don't allow copying form data".to_string());
    }
    if comments && !matches!(format, DataFormat::Xfdf | DataFormat::Fdf) {
        return Err("Comments travel as .xfdf or .fdf; .xml, .csv and .txt hold form data".to_string());
    }
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let path_display = path.display().to_string();
    let format_name = data_format_name(format).to_string();
    jobs::run(
        "Exporting form data…",
        move |ctx| {
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name, None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            ctx.progress(0.2);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let data = session.export_data(id, format, comments, fields).map_err(|e| e.to_string())?;
            ctx.progress(0.7);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            write_output(&path, &data)?;
            ctx.progress(1.0);
            Ok(Outcome::toast(
                format!("Exported form data to {path_display}"),
                json!({
                    "exported": true,
                    "path": path_display,
                    "bytes": data.len(),
                    "format": format_name,
                    "comments": comments,
                    "fields": fields,
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

fn import_data_paths(doc: Doc, paths: &[PathBuf]) -> CommandResult {
    if paths.is_empty() {
        return Err("Choose at least one data file".to_string());
    }
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let mut reports = Vec::with_capacity(paths.len());
    let mut total_comments: i64 = 0;
    let mut total_rejected: usize = 0;
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
        let before = with_document(doc.id, |d| {
            (
                d.repair_log().len(),
                d.info.annotations.len(),
                d.form.iter().filter(|f| !f.value.is_empty()).count(),
            )
        })
        .unwrap_or_default();
        doc.apply(Edit::ImportData { name: name.clone(), bytes: Arc::new(bytes) })?;
        let after = with_document(doc.id, |d| {
            (
                d.repair_log().iter().skip(before.0).cloned().collect::<Vec<_>>(),
                d.info.annotations.len(),
                d.form.iter().filter(|f| !f.value.is_empty()).count(),
            )
        })
        .unwrap_or_default();
        let (repairs, annotations, filled) = after;
        let comments = annotations as i64 - before.1 as i64;
        total_comments += comments;
        total_rejected += repairs.len();
        reports.push(json!({
            "path": path.display().to_string(),
            "name": name,
            "comments": comments,
            "filled_fields": filled,
            "import_repairs": repairs,
        }));
    }
    let count = reports.len();
    toast::success(format!("Imported data from {count} file{}", if count == 1 { "" } else { "s" }));
    Ok(json!({
        "imported": count,
        "files": reports,
        "comments": total_comments,
        "filled_fields": doc.forms.get_untracked().iter().filter(|f| !f.value.is_empty()).count(),
        "import_repairs": total_rejected,
    }))
}

fn start_merge_data(ws: Workspace, paths: Vec<PathBuf>, output: Option<PathBuf>) -> CommandResult {
    if paths.is_empty() {
        return Err("Choose at least one data file to merge".to_string());
    }
    let count = paths.len();
    let output_display = output.as_ref().map(|p| p.display().to_string());
    let has_output = output_display.is_some();
    jobs::run(
        "Merging form data…",
        move |ctx| {
            let mut files = Vec::with_capacity(count);
            for (i, path) in paths.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                ctx.progress(0.8 * i as f32 / count as f32);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let bytes =
                    std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
                files.push((name, bytes));
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.85);
            let (csv, columns) =
                pdfcraft_engine::merge_data_files_with_columns(&files).map_err(|e| e.to_string())?;
            let rows = csv.lines().count().saturating_sub(1);
            if let Some(path) = &output {
                write_output(path, csv.as_bytes())?;
            }
            ctx.progress(1.0);
            let value = if let Some(path) = output_display {
                json!({
                    "merged": count,
                    "columns": columns,
                    "rows": rows,
                    "path": path,
                    "bytes": csv.len(),
                })
            } else {
                json!({
                    "merged": count,
                    "columns": columns,
                    "rows": rows,
                    "csv": csv,
                })
            };
            let message = if has_output {
                format!("Merged {count} data file{} into the spreadsheet", if count == 1 { "" } else { "s" })
            } else {
                format!("Merged {count} data file{}", if count == 1 { "" } else { "s" })
            };
            Ok(Outcome { value, open: None, toast: Some(message) })
        },
        move |result| jobs::finish(ws, result),
    )
}

// ===========================================================================
// Commands
// ===========================================================================

fn resolve_page_arg(doc: Doc, args: &Args) -> Result<usize, String> {
    let pages = doc.pages.get_untracked();
    match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec),
        None => Ok(doc.current.get_untracked().min(pages.len().saturating_sub(1))),
    }
}

fn arm_tool(doc: Doc, tool: FieldTool) -> Value {
    view::set_tool(Tool::PrepareForm);
    let ui = ui();
    untrack(|| {
        batch(|| {
            ui.tool.set(Some(tool));
            ui.gesture.set(None);
        });
    });
    toast::info(format!(
        "Click on the page to add a {}, or drag to set its size",
        tool.label().to_lowercase()
    ));
    let _ = doc;
    json!({ "tool": "prepare-form", "field_tool": tool.as_str(), "armed": true })
}

fn add_field_from_args(doc: Doc, tool: FieldTool, args: &Args) -> CommandResult {
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    if tool == FieldTool::TextTable {
        return add_table_from_args(doc, args);
    }
    let page = resolve_page_arg(doc, args)?;
    let pages = doc.pages.get_untracked();
    let info = pages.get(page).ok_or_else(|| "The page no longer exists".to_string())?.clone();
    let view_rect = match args.opt::<Value>("rect")? {
        Some(value) => view_rect_from_args(&value)?,
        None => {
            return Err(format!(
                "pass rect [x0, y0, x1, y1] in page points to add a {} from automation",
                tool.label().to_lowercase()
            ));
        }
    };
    if view_rect[2] - view_rect[0] < 1.0 || view_rect[3] - view_rect[1] < 1.0 {
        return Err("rect is empty".to_string());
    }
    let user = view_rect_to_user(&info, view_rect);
    if user[2] - user[0] < MIN_SIDE || user[3] - user[1] < MIN_SIDE {
        return Err("The field is too small: draw a larger rectangle".to_string());
    }
    let before: Vec<String> = doc.forms.get_untracked().iter().map(|f| f.name.clone()).collect();
    let kind = match tool {
        FieldTool::Text => NewField::Text { multiline: args.opt::<bool>("multiline")?.unwrap_or(false) },
        FieldTool::Date => NewField::Date,
        FieldTool::CheckBox => NewField::CheckBox,
        FieldTool::Radio => NewField::Radio {
            group: args.opt::<String>("group")?,
            export: args.opt::<String>("export")?.unwrap_or_else(|| "Choice1".to_string()),
        },
        FieldTool::Combo => NewField::Combo {
            options: opt_strs(args, "options")?.unwrap_or_default(),
            editable: args.opt::<bool>("editable")?.unwrap_or(false),
        },
        FieldTool::List => NewField::List {
            options: opt_strs(args, "options")?.unwrap_or_default(),
            multi: args.opt::<bool>("multi_select")?.or(args.opt::<bool>("multi")?).unwrap_or(false),
        },
        FieldTool::Button => NewField::Button { caption: args.opt::<String>("caption")?.unwrap_or_default() },
        FieldTool::Image => NewField::Image,
        FieldTool::Signature => NewField::Signature,
        FieldTool::TextTable => unreachable!(),
    };
    let name = args.opt::<String>("name")?;
    doc.apply(Edit::AddField { page, rect: user, kind, name })?;
    let fields = doc.forms.get_untracked();
    let added = fields
        .iter()
        .rev()
        .find(|f| !before.contains(&f.name))
        .or_else(|| {
            args.opt::<String>("group").ok().flatten().and_then(|g| fields.iter().find(|f| f.name == g))
        })
        .cloned();
    if let Some(f) = &added {
        let widget = f.widgets.len().saturating_sub(1);
        let ui = ui();
        untrack(|| ui.selected.set(Some(Selected { doc: doc.id, name: f.name.clone(), widget })));
    }
    let mut result = added.as_ref().map(FormFieldInfo::json).unwrap_or_else(|| json!({}));
    if let Some(map) = result.as_object_mut() {
        map.insert("added".into(), json!(true));
        map.insert("field".into(), json!(added.as_ref().map(|f| f.name.clone())));
        map.insert("page".into(), json!(page + 1));
        map.insert("rect".into(), json!(view_rect));
    }
    Ok(result)
}

fn add_table_from_args(doc: Doc, args: &Args) -> CommandResult {
    let page = resolve_page_arg(doc, args)?;
    let rect_value =
        args.opt::<Value>("rect")?.ok_or_else(|| "rect is required to add a field table".to_string())?;
    let r = view_rect_from_args(&rect_value)?;
    let rect = [f64::from(r[0]), f64::from(r[1]), f64::from(r[2]), f64::from(r[3])];
    let names = opt_strs(args, "names")?;
    let widths: Option<Vec<f64>> = match args.opt::<Value>("widths")? {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .map(|v| v.as_f64().ok_or_else(|| "widths must be numbers".to_string()))
                .collect::<Result<_, _>>()?,
        ),
        Some(_) => return Err("widths must be an array of numbers".to_string()),
    };
    let counts = [
        opt_i64(args, "columns")?.map(|n| usize::try_from(n).unwrap_or(0)),
        names.as_ref().map(Vec::len),
        widths.as_ref().map(Vec::len),
    ];
    let mut given = counts.into_iter().flatten();
    let columns = given.next().unwrap_or(1);
    if given.any(|n| n != columns) {
        return Err("columns, names and widths must agree on the number of columns".to_string());
    }
    if !(1..=field_table::MAX_COLUMNS).contains(&columns) {
        return Err(field_table::TableError::Columns.to_string());
    }
    let (info, form) = with_document(doc.id, |d| Some((d.info.pages.get(page)?.clone(), d.form.clone())))
        .flatten()
        .ok_or_else(|| "The page no longer exists".to_string())?;
    let base = field_table::free_base(form.iter().map(|f| f.name.as_str()));
    let mut table = FieldTable::new(rect, &base);
    table.rows = usize::try_from(opt_i64(args, "rows")?.unwrap_or(4)).unwrap_or(0);
    table.columns = (0..columns)
        .map(|c| TableColumn {
            pattern: names
                .as_ref()
                .and_then(|n| n.get(c))
                .cloned()
                .unwrap_or_else(|| field_table::column_pattern(&base, c + 1)),
            width: widths.as_ref().and_then(|w| w.get(c)).copied().unwrap_or(1.0),
        })
        .collect();
    table.row_gap = opt_f64(args, "row_gap")?.unwrap_or(0.0);
    table.column_gap = opt_f64(args, "column_gap")?.unwrap_or(0.0);
    table.first_row = usize::try_from(opt_i64(args, "first_row")?.unwrap_or(1)).unwrap_or(1);
    let source = args.opt::<String>("source_field")?;
    let edit = match source.as_deref() {
        Some(source) => {
            let widget =
                usize::try_from(opt_i64(args, "source_widget")?.unwrap_or(1).max(1) - 1).unwrap_or(0);
            field_table::copy_edit(&table, page, &info, &form, source, widget).map_err(|e| e.to_string())?
        }
        None => field_table::edit(&table, page, &info, &form).map_err(|e| e.to_string())?,
    };
    let fields: Vec<String> = match &edit {
        Edit::Batch { edits, .. } => edits
            .iter()
            .filter_map(|e| match e {
                Edit::AddField { name, .. } => name.clone(),
                Edit::CopyField { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    doc.apply(edit)?;
    let after = doc.forms.get_untracked();
    if let Some(first) = fields.first()
        && let Some(f) = after.iter().find(|f| &f.name == first)
    {
        let ui = ui();
        untrack(|| ui.selected.set(Some(Selected { doc: doc.id, name: f.name.clone(), widget: 0 })));
    }
    Ok(
        json!({ "added": true, "page": page + 1, "rows": table.rows, "columns": columns, "fields": fields, "count": fields.len() }),
    )
}

fn tab_sequence_json(doc: Doc) -> Value {
    let fields = doc.forms.get_untracked();
    let mut seq: Vec<(usize, String)> = fields
        .iter()
        .flat_map(|f| f.widgets.iter().filter(|w| w.page.is_some()).map(move |w| (w.tab, f.name.clone())))
        .collect();
    seq.sort_by_key(|(tab, _)| *tab);
    let mut seen = HashSet::new();
    let names: Vec<String> =
        seq.into_iter().filter(|(_, n)| seen.insert(n.clone())).map(|(_, n)| n).collect();
    json!(names)
}

fn page_tabs_json(doc: Doc) -> Value {
    let orders = with_document(doc.id, |d| d.tab_orders()).unwrap_or_default();
    let names: Vec<&str> = orders
        .into_iter()
        .map(|o| match o {
            TabOrder::Row => "row",
            TabOrder::Column => "column",
            TabOrder::Structure => "structure",
            TabOrder::Annotations => "annotations",
        })
        .collect();
    json!(names)
}

fn command_tab_order(ws: Workspace, args: &Args, order: TabOrder) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let pages = match args.opt::<Value>("pages")? {
        Some(value) => {
            doc::parse_page_selection(&doc.pages.get_untracked(), doc.current.get_untracked(), &value)?
        }
        None => (0..doc.page_count()).collect(),
    };
    doc.apply(Edit::SetTabOrder { pages: pages.clone(), order })?;
    let order_name = match order {
        TabOrder::Row => "row",
        TabOrder::Column => "column",
        TabOrder::Structure => "structure",
        TabOrder::Annotations => "annotations",
    };
    Ok(json!({
        "order": order_name,
        "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
        "page_tabs": page_tabs_json(doc),
        "tab_order": tab_sequence_json(doc),
    }))
}

fn calc_order_json(doc: Doc) -> Value {
    let snapshot = with_document(doc.id, |d| calc_snapshot(d, doc.id)).unwrap_or(CalcSnapshot {
        doc: doc.id,
        rows: Vec::new(),
        extra: Vec::new(),
        fixed: Vec::new(),
        fixable: false,
    });
    let order_names: Vec<String> = snapshot.rows.iter().map(|r| r.name.clone()).collect();
    json!({
        "calculation_order": order_names,
        "fields": snapshot.rows.iter().map(|r| json!({
            "name": r.name,
            "formula": r.formula,
            "value": r.value,
            "reads": r.reads,
            "listed": r.listed,
            "issues": r.issues,
        })).collect::<Vec<_>>(),
        "extra": snapshot.extra,
        "fixable": snapshot.fixable,
        "fixed": snapshot.fixed,
    })
}

fn command_calculation_order(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let field = args.opt::<String>("field")?.or(args.opt::<String>("name")?);
    let order = opt_strs(args, "order")?.or(opt_strs(args, "names")?);
    let fix = args.opt::<bool>("fix")?.unwrap_or(false);
    let changes = usize::from(order.is_some()) + usize::from(field.is_some()) + usize::from(fix);
    if changes > 1 {
        return Err("Give one change at a time: order/names, field with move, or fix".to_string());
    }
    if changes == 0 {
        if command::from_automation() {
            return Ok(calc_order_json(doc));
        }
        open_calc_dialog(doc);
        let mut value = calc_order_json(doc);
        if let Some(map) = value.as_object_mut() {
            map.insert("open".into(), json!(true));
            map.insert("prompted".into(), json!(true));
        }
        return Ok(value);
    }
    ensure_editable(doc)?;
    let current = with_document(doc.id, |d| d.calculation_order())
        .ok_or_else(|| "The document is no longer open".to_string())?;
    let names: Option<Vec<String>> = if let Some(order) = order {
        Some(order)
    } else if let Some(field) = field {
        let earlier = match args.opt::<String>("move")?.as_deref().unwrap_or("earlier") {
            "earlier" => true,
            "later" => false,
            other => return Err(format!("move must be earlier or later, not {other:?}")),
        };
        let mut names: Vec<String> = current.fields.iter().map(|f| f.name.clone()).collect();
        let Some(i) = names.iter().position(|n| n == &field) else {
            return Err(format!("{field:?} is not a calculated field"));
        };
        let j = if earlier { i.checked_sub(1) } else { Some(i + 1).filter(|j| *j < names.len()) };
        j.map(|j| {
            names.swap(i, j);
            names
        })
    } else if fix && current.fixable() {
        Some(current.fixed())
    } else {
        None
    };
    let changed = names.is_some();
    if let Some(names) = names {
        doc.apply(Edit::SetCalculationOrder { names })?;
    }
    let mut value = calc_order_json(doc);
    if let Some(map) = value.as_object_mut() {
        map.insert("changed".into(), json!(changed));
    }
    Ok(value)
}

fn field_properties_json(f: &FormFieldInfo, widget: usize) -> Value {
    let fmt = match &f.actions.format {
        Format::None => Value::Null,
        Format::Number { decimals, sep, neg, currency, prepend } => json!({
            "type": "number", "decimals": decimals, "separator": sep, "negative": neg,
            "currency": currency, "prepend": prepend
        }),
        Format::Percent { decimals, sep } => {
            json!({ "type": "percent", "decimals": decimals, "separator": sep })
        }
        Format::Date(p) => json!({ "type": "date", "pattern": p }),
        Format::Time(p) => json!({ "type": "time", "pattern": p }),
        Format::Special(n) => {
            let special = match (*n).min(3) {
                0 => "zip",
                1 => "zip4",
                2 => "phone",
                _ => "ssn",
            };
            json!({ "type": special })
        }
        Format::Mask(m) => json!({ "type": "mask", "mask": m }),
    };
    let validate = match &f.actions.validate {
        Validate::None => Value::Null,
        Validate::Range { min, max } => json!({ "min": min, "max": max }),
    };
    let calculate = match effective_calculate(f) {
        Calculate::None => Value::Null,
        Calculate::Simple { op, fields } => {
            let op = match op {
                CalcOp::Sum => "sum",
                CalcOp::Product => "product",
                CalcOp::Average => "average",
                CalcOp::Minimum => "min",
                CalcOp::Maximum => "max",
            };
            json!({ "op": op, "fields": fields })
        }
        Calculate::Notation(n) => json!({ "notation": n }),
        Calculate::Custom(js) => json!({ "script": js }),
    };
    let w = f.widgets.get(widget);
    json!({
        "name": f.name,
        "type": f.kind.as_str(),
        "tooltip": f.tooltip,
        "required": f.required,
        "read_only": f.read_only,
        "multiline": f.multiline,
        "max_length": f.max_len,
        "default": f.default,
        "options": f.options.iter().map(|(e, d)| json!({"export": e, "display": d})).collect::<Vec<_>>(),
        "export_value": w.and_then(|w| w.export.clone()),
        "caption": w.and_then(|w| w.caption.clone()).or_else(|| f.caption.clone()),
        "flags": f.flags,
        "format": fmt,
        "validate": validate,
        "calculate": calculate,
        "quadding": f.quadding,
        "rotation": w.map(|w| w.rotation).unwrap_or(0),
        "rect": w.map(|w| w.rect),
        "unsupported_scripts": f.actions.unsupported,
    })
}

fn command_properties(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let fields = doc.forms.get_untracked();
    let field_arg = args.opt::<String>("field")?;
    let name_arg = args.opt::<String>("name")?;
    let new_name = args.opt::<String>("new_name")?;
    // With `field` present, `name` is the new name (PdfCraft's form_set_props style). Without
    // `field`, `name` names the field to read or change.
    let (target, rename) = match (&field_arg, &name_arg) {
        (Some(field), name) => (field.clone(), new_name.or_else(|| name.clone())),
        (None, Some(name)) => (name.clone(), new_name),
        (None, None) => {
            let selected = ui().selected.get_untracked().filter(|s| s.doc == doc.id);
            match selected {
                Some(sel) => (sel.name, new_name),
                None if !command::from_automation() && !fields.is_empty() => {
                    (fields[0].name.clone(), new_name)
                }
                None if fields.is_empty() => {
                    return Err("This document has no form fields".to_string());
                }
                None => return Err("Pass field/name to choose a form field".to_string()),
            }
        }
    };
    let Some(field_info) = fields.iter().find(|f| f.name == target).cloned() else {
        return Err(format!("The document has no form field named \"{target}\""));
    };
    let widget = match opt_i64(args, "widget")? {
        Some(w) if w >= 1 => usize::try_from(w - 1).unwrap_or(0),
        Some(_) => return Err("widget must be a positive 1-based index".to_string()),
        None => ui()
            .selected
            .get_untracked()
            .filter(|s| s.doc == doc.id && s.name == target)
            .map(|s| s.widget)
            .unwrap_or(0),
    };
    let widget = widget.min(field_info.widgets.len().saturating_sub(1));
    let prop_keys = [
        "tooltip",
        "caption",
        "read_only",
        "required",
        "multiline",
        "max_length",
        "options",
        "export_value",
        "font_size",
        "format",
        "validate",
        "calculate",
        "align",
        "default",
        "flags",
        "rotation",
        "check_style",
        "locked",
        "rect",
        "appearance",
        "new_name",
    ];
    let has_change = has_any(args, &prop_keys) || (field_arg.is_some() && name_arg.is_some());
    if !has_change {
        if !command::from_automation() {
            open_properties(doc, &field_info.name, widget);
            return Ok(json!({
                "prompted": true,
                "open": true,
                "field": field_info.name,
                "widget": widget + 1,
                "properties": field_properties_json(&field_info, widget),
            }));
        }
        let mut value = field_info.json();
        if let Some(map) = value.as_object_mut() {
            map.insert("field".into(), json!(field_info.name));
            map.insert("widget".into(), json!(widget + 1));
            map.insert("properties".into(), field_properties_json(&field_info, widget));
        }
        return Ok(value);
    }
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let props = parse_field_props_args(&doc, args, &field_info, widget, rename.clone())?;
    if props == FieldProps::default() {
        return Ok(json!({ "updated": false, "field": target, "unchanged": true }));
    }
    doc.apply(Edit::SetFieldProps { name: target.clone(), props: Box::new(props) })?;
    let after = doc.forms.get_untracked();
    let updated = after
        .iter()
        .find(|f| f.name == target)
        .or_else(|| after.iter().find(|f| rename.as_ref().is_some_and(|n| f.name == *n)))
        .cloned();
    let mut value = updated.as_ref().map(FormFieldInfo::json).unwrap_or_else(|| json!({}));
    if let Some(map) = value.as_object_mut() {
        map.insert("updated".into(), json!(true));
        map.insert("field".into(), json!(updated.as_ref().map(|f| f.name.clone()).unwrap_or(target)));
        if let Some(f) = &updated {
            map.insert("properties".into(), field_properties_json(f, widget));
        }
    }
    Ok(value)
}

fn parse_field_props_args(
    doc: &Doc,
    args: &Args,
    field: &FormFieldInfo,
    widget: usize,
    rename: Option<String>,
) -> Result<FieldProps, String> {
    let mut props = FieldProps::default();
    if let Some(name) = rename
        && !name.trim().is_empty()
        && name.trim() != field.name
    {
        props.name = Some(name.trim().to_string());
    }
    if let Some(tooltip) = args.opt::<String>("tooltip")? {
        props.tooltip = Some(tooltip);
    }
    if let Some(v) = args.opt::<bool>("read_only")? {
        props.read_only = Some(v);
    }
    if let Some(v) = args.opt::<bool>("required")? {
        props.required = Some(v);
    }
    if let Some(v) = args.opt::<bool>("multiline")? {
        props.multiline = Some(v);
    }
    if let Some(v) = args.opt::<bool>("locked")? {
        props.locked = Some(v);
    }
    if let Some(v) = opt_f64(args, "font_size")? {
        props.font_size = Some(v);
    }
    if let Some(v) = args.opt::<String>("default")? {
        props.default_value = Some((!v.is_empty()).then_some(v));
    }
    if let Some(options) = opt_strs(args, "options")? {
        props.options = Some(options);
    }
    if let Some(value) = args.opt::<String>("export_value")? {
        let index = opt_i64(args, "widget")?.unwrap_or(1);
        let index = usize::try_from(index)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| "widget must be a positive 1-based index".to_string())?;
        props.export_value = Some((index, value));
    }
    if let Some(caption) = args.opt::<String>("caption")? {
        let wi = opt_i64(args, "widget")?.unwrap_or(1);
        let wi = usize::try_from(wi)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| "widget must be a positive 1-based index".to_string())?;
        props.caption = Some((wi, caption));
    }
    if let Some(max) = opt_i64(args, "max_length")? {
        if max < 0 {
            return Err("max_length must be 0 (no limit) or more".to_string());
        }
        props.max_len = Some(if max == 0 { None } else { Some(max as usize) });
    }
    if let Some(align) = args.opt::<String>("align")? {
        props.quadding = Some(match align.trim().to_ascii_lowercase().as_str() {
            "left" => 0,
            "center" | "centre" => 1,
            "right" => 2,
            other => return Err(format!("unknown alignment {other:?} (left, center, right)")),
        });
    }
    if let Some(value) = args.opt::<Value>("flags")? {
        let obj = value.as_object().ok_or_else(|| "flags must be an object of booleans".to_string())?;
        let mut flags = Vec::new();
        for (key, on) in obj {
            let on = on.as_bool().ok_or_else(|| format!("flags.{key} must be true or false"))?;
            let (bit, inverted) = match key.as_str() {
                "scroll" => (ff::DO_NOT_SCROLL, true),
                "rich_text" => (ff::RICH_TEXT, false),
                "password" => (ff::PASSWORD, false),
                "file_select" => (ff::FILE_SELECT, false),
                "spell_check" => (ff::DO_NOT_SPELL_CHECK, true),
                "comb" => (ff::COMB, false),
                "sort" => (ff::SORT, false),
                "editable" => (ff::EDIT, false),
                "multi_select" => (ff::MULTI_SELECT, false),
                "commit_immediately" => (ff::COMMIT_ON_SEL_CHANGE, false),
                "radios_in_unison" => (ff::RADIOS_IN_UNISON, false),
                other => return Err(format!("unknown flag {other:?}")),
            };
            flags.push((bit, on != inverted));
        }
        props.flags = flags;
    }
    if let Some(rotation) = opt_i64(args, "rotation")? {
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(format!("rotation must be 0, 90, 180 or 270, not {rotation}"));
        }
        props.rotation = Some((widget, rotation));
    }
    if let Some(style) = args.opt::<String>("check_style")? {
        let style =
            CheckStyle::ALL.into_iter().find(|c| c.label().eq_ignore_ascii_case(style.trim())).ok_or_else(
                || format!("unknown check style {style:?} (check, circle, cross, diamond, square, star)"),
            )?;
        props.check_style = Some(style);
    }
    if let Some(value) = args.opt::<Value>("rect")? {
        let r = view_rect_from_args(&value)?;
        let page = field
            .widgets
            .get(widget)
            .and_then(|w| w.page)
            .ok_or_else(|| format!("{} is not on a page", field.name))?;
        let info = doc
            .pages
            .get_untracked()
            .get(page)
            .cloned()
            .ok_or_else(|| "The page no longer exists".to_string())?;
        props.rect = Some((widget, view_rect_to_user(&info, r)));
    }
    if let Some(value) = args.opt::<Value>("format")? {
        props.format = Some(parse_format_arg(&value)?);
    }
    if let Some(value) = args.opt::<Value>("validate")? {
        props.validate = Some(parse_validate_arg(&value)?);
    }
    if let Some(value) = args.opt::<Value>("calculate")? {
        props.calculate = Some(parse_calculate_arg(&value)?);
    }
    if let Some(value) = args.opt::<Value>("appearance")? {
        let patch = parse_look_patch(&value)?;
        if patch != FieldLookPatch::default() {
            props.appearance = Some(patch);
        }
    }
    Ok(props)
}

fn parse_format_arg(v: &Value) -> Result<Format, String> {
    if v.as_str() == Some("none") {
        return Ok(Format::None);
    }
    let o = v.as_object().ok_or_else(|| {
        "format must be an object such as {\"type\": \"number\", \"decimals\": 2}, or \"none\"".to_string()
    })?;
    let num = |k: &str, d: u64| o.get(k).and_then(Value::as_u64).unwrap_or(d).min(255) as u8;
    let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
    Ok(match o.get("type").and_then(Value::as_str).unwrap_or("") {
        "none" => Format::None,
        "number" => Format::Number {
            decimals: num("decimals", 2),
            sep: num("separator", 0).min(4),
            neg: num("negative", 0).min(3),
            currency: s("currency").unwrap_or_default(),
            prepend: match o.get("prepend") {
                Some(v) => v.as_bool().unwrap_or(true),
                None => !o.get("currency_after").and_then(Value::as_bool).unwrap_or(false),
            },
        },
        "percent" => Format::Percent { decimals: num("decimals", 2), sep: num("separator", 0).min(4) },
        "date" => Format::Date(s("pattern").unwrap_or_else(|| "mm/dd/yyyy".into())),
        "time" => Format::Time(s("pattern").unwrap_or_else(|| "HH:MM".into())),
        "zip" => Format::Special(0),
        "zip4" => Format::Special(1),
        "phone" => Format::Special(2),
        "ssn" => Format::Special(3),
        "mask" => Format::Mask(s("mask").ok_or_else(|| "mask needs \"mask\"".to_string())?),
        t => {
            return Err(format!(
                "unknown format type {t:?} (none, number, percent, date, time, zip, zip4, phone, ssn, mask)"
            ));
        }
    })
}

fn parse_validate_arg(v: &Value) -> Result<Validate, String> {
    if v.as_str() == Some("none") {
        return Ok(Validate::None);
    }
    let o =
        v.as_object().ok_or_else(|| "validate must be {\"min\": …, \"max\": …} or \"none\"".to_string())?;
    if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "min" | "max")) {
        return Err(format!("unknown key {k:?} in validate (min, max)"));
    }
    let bound = |k: &str| match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => x.as_f64().map(Some).ok_or_else(|| format!("validate {k} must be a number")),
    };
    let (min, max) = (bound("min")?, bound("max")?);
    if min.is_none() && max.is_none() {
        return Err("validate needs min, max or both".to_string());
    }
    Ok(Validate::Range { min, max })
}

fn parse_calculate_arg(v: &Value) -> Result<Calculate, String> {
    if v.as_str() == Some("none") {
        return Ok(Calculate::None);
    }
    let o = v.as_object().ok_or_else(|| {
        "calculate must be {\"op\": …, \"fields\": […]}, {\"notation\": …} or \"none\"".to_string()
    })?;
    if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "op" | "fields" | "notation" | "script")) {
        return Err(format!("unknown key {k:?} in calculate (op and fields, notation or script)"));
    }
    let get = |k: &str| o.get(k).filter(|v| !v.is_null());
    if let Some(s) = get("script").and_then(Value::as_str) {
        return Ok(Calculate::Custom(s.to_string()));
    }
    if let Some(n) = get("notation") {
        if get("op").is_some() || get("fields").is_some() {
            return Err("calculate takes a notation, or op and fields, not both".to_string());
        }
        let n = n.as_str().ok_or_else(|| "notation must be a string such as \"Price * Qty\"".to_string())?;
        if !pdfcraft_engine::form_scripts::notation_storable(n) {
            return Err(pdfcraft_engine::form_scripts::NOTATION_NOT_STORABLE.to_string());
        }
        return Ok(Calculate::Notation(n.to_string()));
    }
    let op = get("op").ok_or_else(|| "calculate needs op and fields, or a notation".to_string())?;
    let op =
        match op.as_str().ok_or_else(|| "op must be one of sum, product, average, min, max".to_string())? {
            "sum" => CalcOp::Sum,
            "product" => CalcOp::Product,
            "average" => CalcOp::Average,
            "min" | "minimum" => CalcOp::Minimum,
            "max" | "maximum" => CalcOp::Maximum,
            other => return Err(format!("unknown op {other:?} (sum, product, average, min, max)")),
        };
    let fields = get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| "calculate fields must be a list of field names".to_string())?;
    let fields: Vec<String> = fields
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_owned)
                .ok_or_else(|| "calculate fields must be field names (strings)".to_string())
        })
        .collect::<Result<Vec<String>, String>>()?;
    if fields.is_empty() {
        return Err("calculate needs fields".to_string());
    }
    Ok(Calculate::Simple { op, fields })
}

fn parse_look_patch(v: &Value) -> Result<FieldLookPatch, String> {
    let o = v.as_object().ok_or_else(|| "appearance must be an object".to_string())?;
    for key in o.keys() {
        if !["border", "fill", "text_color", "width", "style", "font"].contains(&key.as_str()) {
            return Err(format!("unknown appearance property {key:?}"));
        }
    }
    let colour = |k: &str| -> Result<Option<Option<[f64; 3]>>, String> {
        match o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s == "none" => Ok(Some(None)),
            Some(v) => Ok(Some(Some(crate::annot::parse_color(v)?))),
        }
    };
    let style = match o.get("style").and_then(Value::as_str) {
        None => None,
        Some(s) => Some(match s {
            "solid" => pdfcraft_engine::BorderStyle::Solid,
            "dashed" => pdfcraft_engine::BorderStyle::Dashed,
            "beveled" => pdfcraft_engine::BorderStyle::Beveled,
            "inset" => pdfcraft_engine::BorderStyle::Inset,
            "underline" => pdfcraft_engine::BorderStyle::Underline,
            x => return Err(format!("unknown style {x:?}")),
        }),
    };
    let font = match o.get("font").and_then(Value::as_str) {
        None => None,
        Some(s) => Some(match s.to_ascii_lowercase().as_str() {
            "helvetica" => pdfcraft_engine::FieldFont::Helvetica,
            "times" => pdfcraft_engine::FieldFont::Times,
            "courier" => pdfcraft_engine::FieldFont::Courier,
            x => return Err(format!("unknown font {x:?} (helvetica, times, courier)")),
        }),
    };
    let width = match o.get("width") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|v| v.is_finite() && (0.0..=12.0).contains(v))
                .ok_or_else(|| "appearance.width must be between 0 and 12 points".to_string())?,
        ),
    };
    Ok(FieldLookPatch {
        border: colour("border")?,
        fill: colour("fill")?,
        text: colour("text_color")?.map(|c| c.unwrap_or([0.0; 3])),
        width,
        style,
        font,
    })
}

/// Registers the form authoring commands.
pub fn register_commands(ws: Workspace, side: Sidebar) {
    command::register(
        Command::new("form.prepare", "Prepare a form")
            .category("Forms")
            .description("Enter Prepare a form mode: a toolbar of field types, field selection, move/resize and Field Properties")
            .param(Param::string("tool", "Field tool to arm: select/none, text, text_table, checkbox, radio, combo, list, button, image, date or signature").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                view::set_tool(Tool::PrepareForm);
                side.panel.set(Some(sidebar::FIELDS));
                let ui = ui();
                let tool = match args.opt::<String>("tool")? {
                    Some(name) if matches!(name.trim().to_ascii_lowercase().as_str(), "none" | "select" | "") => None,
                    Some(name) => Some(FieldTool::from_name(&name).ok_or_else(|| format!("Unknown field tool {name:?}"))?),
                    None => None,
                };
                untrack(|| {
                    batch(|| {
                        ui.tool.set(tool);
                        ui.gesture.set(None);
                    });
                });
                let should_detect = !command::from_automation()
                    && tool.is_none()
                    && doc.forms.get_untracked().is_empty()
                    && doc.read_only.get_untracked().is_none();
                if should_detect {
                    let pages: Vec<usize> = (0..doc.page_count()).collect();
                    if let Err(err) = start_detect(ws, doc, pages) {
                        toast::error(err);
                    }
                    return Ok(json!({
                        "tool": "prepare-form",
                        "field_tool": null,
                        "preparing": true,
                        "detecting": true,
                    }));
                }
                Ok(json!({
                    "tool": "prepare-form",
                    "field_tool": tool.map(FieldTool::as_str),
                    "preparing": true,
                }))
            }),
    );

    for tool in FieldTool::ALL {
        let mut cmd = Command::new(tool.command(), tool.label())
            .category("Forms")
            .description(format!(
                "Add a {} by drawing a rectangle on the page, or pass page and rect [x0, y0, x1, y1] in page points",
                tool.label().to_lowercase()
            ))
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Box [x0, y0, x1, y1] in page points from the top-left of the displayed page").optional())
            .param(Param::string("name", "Field name (defaults to the engine's next free name)").optional());
        cmd = match tool {
            FieldTool::Text => cmd.param(Param::boolean("multiline", "Text field is multi-line").optional()),
            FieldTool::Radio => cmd
                .param(Param::string("group", "Existing radio group to join").optional())
                .param(Param::string("export", "Export value of the new radio button").optional()),
            FieldTool::Combo => cmd
                .param(Param::json("options", "Option display texts, as a JSON array").optional())
                .param(Param::boolean("editable", "Allow custom text (editable drop-down)").optional()),
            FieldTool::List => cmd
                .param(Param::json("options", "Option display texts, as a JSON array").optional())
                .param(Param::boolean("multi_select", "Allow multiple selection").optional()),
            FieldTool::Button => cmd.param(Param::string("caption", "Button caption").optional()),
            FieldTool::TextTable => cmd
                .param(Param::integer("rows", "Number of rows (default 4)").optional())
                .param(Param::integer("columns", "Number of columns (default 1)").optional())
                .param(
                    Param::json("names", "Column name patterns, one per column, as a JSON array").optional(),
                )
                .param(Param::json("widths", "Column width shares, as a JSON array").optional())
                .param(Param::integer("first_row", "Number the first row counts from (default 1)").optional())
                .param(Param::number("row_gap", "Points between rows").optional())
                .param(Param::number("column_gap", "Points between columns").optional())
                .param(
                    Param::string(
                        "source_field",
                        "Copy this field into the grid cells instead of new text fields",
                    )
                    .optional(),
                )
                .param(
                    Param::integer("source_widget", "1-based widget of source_field to copy (default 1)")
                        .optional(),
                ),
            _ => cmd,
        };
        cmd = cmd.enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none())).run_with(
            move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let has_placement =
                    args.opt::<Value>("page")?.is_some() || args.opt::<Value>("rect")?.is_some();
                if has_placement || command::from_automation() {
                    add_field_from_args(doc, tool, args)
                } else {
                    Ok(arm_tool(doc, tool))
                }
            },
        );
        command::register(cmd);
    }

    command::register(
        Command::new("form.field.properties", "Field properties…")
            .category("Forms")
            .description("Open Field Properties for a field, or read/change its properties from automation (name, tooltip, required, read-only, default, options, format, validation, calculation)")
            .param(Param::string("field", "The field to edit").optional())
            .param(Param::string("name", "The field to edit, or the new name when field is given").optional())
            .param(Param::string("new_name", "New field name").optional())
            .param(Param::string("tooltip", "Tooltip").optional())
            .param(Param::string("caption", "Push button caption").optional())
            .param(Param::boolean("read_only", "Read only").optional())
            .param(Param::boolean("required", "Required").optional())
            .param(Param::boolean("multiline", "Multi-line text field").optional())
            .param(Param::integer("max_length", "Maximum characters (0 for no limit)").optional())
            .param(Param::json("options", "Choice display texts, as a JSON array").optional())
            .param(Param::string("export_value", "Check box or radio export value").optional())
            .param(Param::integer("widget", "1-based widget index").optional())
            .param(Param::json("format", "Format object or \"none\"").optional())
            .param(Param::json("validate", "Validation object or \"none\"").optional())
            .param(Param::json("calculate", "Calculation object or \"none\"").optional())
            .param(Param::string("default", "Default value").optional())
            .param(Param::string("align", "Alignment: left, center or right").optional())
            .param(Param::json("flags", "Option flags object of booleans").optional())
            .param(Param::number("font_size", "Font size in points (0 auto)").optional())
            .param(Param::integer("rotation", "Rotation: 0, 90, 180 or 270").optional())
            .param(Param::string("check_style", "Check style: check, circle, cross, diamond, square or star").optional())
            .param(Param::boolean("locked", "Locked").optional())
            .param(Param::json("rect", "Position [x0, y0, x1, y1] in page points").optional())
            .param(Param::json("appearance", "Appearance patch object").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_properties(ws, args)),
    );

    command::register(
        Command::new("form.detect", "Detect form fields")
            .category("Forms")
            .description("Automatically detect form fields from printed lines, boxes and labels, off the UI thread with progress and cancel")
            .param(Param::json("pages", "Pages to scan as a range or JSON array (default all)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let pages = match args.opt::<Value>("pages")? {
                    Some(value) => doc::parse_page_selection(&doc.pages.get_untracked(), doc.current.get_untracked(), &value)?,
                    None => (0..doc.page_count()).collect(),
                };
                start_detect(ws, doc, pages)
            }),
    );

    command::register(
        Command::new("form.fields", "Form fields panel")
            .category("Forms")
            .description("Show or hide the form fields panel")
            .run(move || side.toggle(sidebar::FIELDS)),
    );

    command::register(
        Command::new("form.clear", "Clear form")
            .category("Forms")
            .description("Clear every form field back to its default value")
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                if doc.forms.get_untracked().is_empty() {
                    forms::blur(doc);
                    return Ok(json!({ "cleared": true, "reset": true, "count": 0, "fields": [] }));
                }
                let mut value = forms::command_reset(doc, None)?;
                if let Some(map) = value.as_object_mut() {
                    map.insert("cleared".into(), json!(true));
                }
                Ok(value)
            }),
    );

    for (id, label, order) in [
        ("form.tab_order.row", "Tab order: by rows", TabOrder::Row),
        ("form.tab_order.column", "Tab order: by columns", TabOrder::Column),
        ("form.tab_order.structure", "Tab order: by document structure", TabOrder::Structure),
    ] {
        command::register(
            Command::new(id, label)
                .category("Forms")
                .description("Set the page tab order of form widgets")
                .param(
                    Param::json("pages", "Pages to change as a range or JSON array (default all)").optional(),
                )
                .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
                .run_with(move |args| command_tab_order(ws, args, order)),
        );
    }
    command::register(
        Command::new("form.tab_order.move", "Move field in tab order")
            .category("Forms")
            .description("Order tabs manually: move a field one place earlier or later on its page")
            .param(Param::string("field", "Field name").optional())
            .param(Param::string("name", "Alias for field").optional())
            .param(Param::string("move", "earlier (default) or later").optional())
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                let name = args
                    .opt::<String>("field")?
                    .or(args.opt::<String>("name")?)
                    .ok_or_else(|| "Pass field to move in the tab order".to_string())?;
                let earlier = match args.opt::<String>("move")?.as_deref().unwrap_or("earlier") {
                    "earlier" => true,
                    "later" => false,
                    other => return Err(format!("move must be earlier or later, not {other:?}")),
                };
                doc.apply(Edit::MoveInTabOrder { name: name.clone(), earlier })?;
                Ok(json!({
                    "moved": name,
                    "move": if earlier { "earlier" } else { "later" },
                    "page_tabs": page_tabs_json(doc),
                    "tab_order": tab_sequence_json(doc),
                }))
            }),
    );

    command::register(
        Command::new("form.calculation_order", "Calculation order")
            .category("Forms")
            .description("Show or change the order calculated fields calculate in; opens the Calculation Order dialog when no arguments are given")
            .param(Param::json("order", "New calculation order, as a JSON array of field names").optional())
            .param(Param::json("names", "Alias for order").optional())
            .param(Param::string("field", "Move this calculated field earlier or later").optional())
            .param(Param::string("move", "earlier (default) or later").optional())
            .param(Param::boolean("fix", "Use the dependency-fixed order").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_calculation_order(ws, args)),
    );

    command::register(
        Command::new("form.delete", "Delete form field")
            .category("Forms")
            .description("Delete the selected form widget, or a named field or widget")
            .param(Param::string("field", "Field name (defaults to the selected field)").optional())
            .param(Param::string("name", "Alias for field").optional())
            .param(
                Param::integer("widget", "1-based widget index; omit to delete the whole field").optional(),
            )
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let field = args.opt::<String>("field")?.or(args.opt::<String>("name")?);
                let widget = opt_i64(args, "widget")?;
                if let Some(name) = field {
                    ensure_editable(doc)?;
                    let fields = doc.forms.get_untracked();
                    let Some(f) = fields.iter().find(|f| f.name == name) else {
                        return Err(format!("There is no form field named \"{name}\""));
                    };
                    match widget {
                        Some(w) => {
                            if w < 1 || w as usize > f.widgets.len() {
                                return Err(format!(
                                    "widget must be 1 to {}: {name} has {} widgets",
                                    f.widgets.len(),
                                    f.widgets.len()
                                ));
                            }
                            doc.apply(Edit::DeleteWidget { name: name.clone(), widget: w as usize - 1 })?;
                        }
                        None => doc.apply(Edit::DeleteField { name: name.clone() })?,
                    }
                    let ui = ui();
                    untrack(|| {
                        if ui.selected.get_untracked().is_some_and(|s| s.doc == doc.id && s.name == name) {
                            ui.selected.set(None);
                        }
                    });
                    return Ok(json!({
                        "deleted": true,
                        "field": name,
                        "widget": widget,
                        "remaining": doc.forms.get_untracked().len(),
                    }));
                }
                delete_selected(doc)
            }),
    );

    command::register(
        Command::new("form.move", "Move form field")
            .category("Forms")
            .description("Move a form widget by dx/dy points on the displayed page")
            .param(Param::string("field", "Field name (defaults to the selected field)").optional())
            .param(Param::string("name", "Alias for field").optional())
            .param(Param::integer("widget", "1-based widget index").optional())
            .param(Param::number("dx", "Points right on the displayed page").optional())
            .param(Param::number("dy", "Points down on the displayed page").optional())
            .param(Param::json("rect", "Or an absolute box [x0, y0, x1, y1] in page points").optional())
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                let (name, widget_idx) = target_widget(&doc, args)?;
                let fields = doc.forms.get_untracked();
                let field = fields
                    .iter()
                    .find(|f| f.name == name)
                    .ok_or_else(|| format!("There is no form field named \"{name}\""))?;
                let widget = field
                    .widgets
                    .get(widget_idx)
                    .ok_or_else(|| "The form widget no longer exists".to_string())?;
                let page = widget.page.ok_or_else(|| "The form widget is not on a page".to_string())?;
                let info = doc
                    .pages
                    .get_untracked()
                    .get(page)
                    .cloned()
                    .ok_or_else(|| "The page no longer exists".to_string())?;
                let (dx, dy) = (opt_f64(args, "dx")?.unwrap_or(0.0), opt_f64(args, "dy")?.unwrap_or(0.0));
                let rect: [f64; 4] = if let Some(value) = args.opt::<Value>("rect")? {
                    view_rect_to_user(&info, view_rect_from_args(&value)?)
                } else {
                    let a = info.view_to_user_f64(0.0, 0.0);
                    let b = info.view_to_user_f64(dx, dy);
                    let (udx, udy) = (b[0] - a[0], b[1] - a[1]);
                    let r: [f64; 4] = widget.rect.map(f64::from);
                    [r[0] + udx, r[1] + udy, r[2] + udx, r[3] + udy]
                };
                doc.apply(Edit::SetFieldProps {
                    name: name.clone(),
                    props: Box::new(FieldProps { rect: Some((widget_idx, rect)), ..Default::default() }),
                })?;
                Ok(json!({
                    "moved": true,
                    "field": name,
                    "widget": widget_idx + 1,
                    "dx": dx,
                    "dy": dy,
                    "rect": widget_json(&doc, &name, widget_idx),
                }))
            }),
    );
    command::register(
        Command::new("form.resize", "Resize form field")
            .category("Forms")
            .description("Set a form widget's rectangle [x0, y0, x1, y1] in page points")
            .param(Param::string("field", "Field name (defaults to the selected field)").optional())
            .param(Param::string("name", "Alias for field").optional())
            .param(Param::integer("widget", "1-based widget index").optional())
            .param(Param::json(
                "rect",
                "Box [x0, y0, x1, y1] in page points from the top-left of the displayed page",
            ))
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                let rect_value = args
                    .opt::<Value>("rect")?
                    .ok_or_else(|| "rect is required to resize a field".to_string())?;
                let r = view_rect_from_args(&rect_value)?;
                let (name, widget_idx) = target_widget(&doc, args)?;
                let fields = doc.forms.get_untracked();
                let field = fields
                    .iter()
                    .find(|f| f.name == name)
                    .ok_or_else(|| format!("There is no form field named \"{name}\""))?;
                let widget = field
                    .widgets
                    .get(widget_idx)
                    .ok_or_else(|| "The form widget no longer exists".to_string())?;
                let page = widget.page.ok_or_else(|| "The form widget is not on a page".to_string())?;
                let info = doc
                    .pages
                    .get_untracked()
                    .get(page)
                    .cloned()
                    .ok_or_else(|| "The page no longer exists".to_string())?;
                let user = view_rect_to_user(&info, r);
                if user[2] - user[0] < MIN_SIDE || user[3] - user[1] < MIN_SIDE {
                    return Err("The field is too small: use a larger rectangle".to_string());
                }
                doc.apply(Edit::SetFieldProps {
                    name: name.clone(),
                    props: Box::new(FieldProps { rect: Some((widget_idx, user)), ..Default::default() }),
                })?;
                Ok(json!({
                    "resized": true,
                    "field": name,
                    "widget": widget_idx + 1,
                    "rect": widget_json(&doc, &name, widget_idx),
                }))
            }),
    );

    command::register(
        Command::new("form.flatten", "Flatten form fields")
            .category("Forms")
            .description("Flatten form fields on every page into page content, as one undoable edit")
            .param(Param::boolean("comments", "Also flatten comments").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                let comments = args.opt::<bool>("comments")?.unwrap_or(false);
                let before = doc.forms.get_untracked().len();
                if before == 0 && !comments {
                    return Err("This document has no form fields to flatten".to_string());
                }
                doc.apply(Edit::Flatten { comments, fields: true })?;
                forms::blur(doc);
                let ui = ui();
                untrack(|| ui.selected.set(None));
                toast::success("Flattened form fields into the page");
                Ok(json!({
                    "flattened": true,
                    "fields_before": before,
                    "form_fields": doc.forms.get_untracked().len(),
                    "comments": comments,
                }))
            }),
    );

    command::register(
        Command::new("form.import_data", "Import form data…")
            .category("Forms")
            .description("Import form data (XFDF, FDF, XML, XDP, CSV, text) or comments from another PDF, as an undoable edit")
            .param(Param::string("path", "Data file to import").optional())
            .param(Param::json("paths", "Data files to import, as a JSON array").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let paths = paths_from_args(args, &["path", "paths"])?;
                if !paths.is_empty() {
                    return import_data_paths(doc, &paths);
                }
                if command::from_automation() {
                    return Err("Pass path or paths to import form data from automation".to_string());
                }
                spawn_local(async move {
                    if let Some(paths) = crate::doc::ask_open(doc, OpenDialog::files().multiple().prompt("Import data")).await {
                        match import_data_paths(doc, &paths) {
                            // It has said how many.
                            Ok(_) => {}
                            Err(err) => _ = toast::error(err),
                        }
                    }
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );

    command::register(
        Command::new("form.export_data", "Export form data…")
            .category("Forms")
            .description("Export form data as XFDF, FDF, XML, XDP, CSV or text, off the UI thread with progress and cancel")
            .param(Param::string("path", "Output file path; the format follows the extension unless format is given").optional())
            .param(Param::string("format", "Data format: xfdf, fdf, xml, xdp, csv or txt").optional())
            .param(Param::string("what", "What to export: fields (default), comments or all").optional())
            .param(Param::boolean("comments", "Include comments (XFDF/FDF only)").optional())
            .param(Param::boolean("fields", "Include form fields").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let what = args.opt::<String>("what")?.unwrap_or_else(|| "fields".to_string());
                let (mut comments, mut fields) = match what.trim().to_ascii_lowercase().as_str() {
                    "fields" | "field" => (false, true),
                    "comments" | "comment" => (true, false),
                    "all" | "both" => (true, true),
                    other => return Err(format!("unknown what {other:?} (fields, comments or all)")),
                };
                if let Some(v) = args.opt::<bool>("comments")? {
                    comments = v;
                }
                if let Some(v) = args.opt::<bool>("fields")? {
                    fields = v;
                }
                if !comments && !fields {
                    return Err("Choose comments and/or fields to export".to_string());
                }
                let format_arg = args.opt::<String>("format")?;
                if let Some(path) = args.opt::<String>("path")? {
                    let path = PathBuf::from(path);
                    let format = parse_data_format(format_arg.as_deref(), Some(&path))?;
                    return start_export_data(ws, doc, path, format, comments, fields);
                }
                if command::from_automation() {
                    return Err("Pass path to export form data from automation".to_string());
                }
                let format = parse_data_format(format_arg.as_deref(), None)?;
                let ext = data_format_name(format);
                let dir = default_dir(Some(doc));
                let name = format!("{}.{ext}", file_stem(&doc.name.get_untracked()));
                spawn_local(async move {
                    if let Some(path) = crate::doc::ask_save(doc, &dir, &name).await {
                        let format = parse_data_format(None, Some(&path)).unwrap_or(format);
                        if let Err(err) = start_export_data(ws, doc, path, format, comments, fields) {
                            toast::error(err);
                        }
                    }
                })
                .detach();
                Ok(json!({ "prompted": true, "format": data_format_name(format) }))
            }),
    );

    command::register(
        Command::new("form.merge_data", "Merge data files into spreadsheet…")
            .category("Forms")
            .description("Merge exported form data files (FDF, XFDF or filled-in PDF forms) into a CSV spreadsheet, off the UI thread")
            .param(Param::json("paths", "Data files to merge, as a JSON array").optional())
            .param(Param::json("files", "Alias for paths").optional())
            .param(Param::string("output", "Where to save the CSV (omit in automation to return the CSV inline)").optional())
            .param(Param::string("path", "Alias for output").optional())
            .run_with(move |args| {
                let output = args.opt::<String>("output")?.or(args.opt::<String>("path")?).map(PathBuf::from);
                let paths = paths_from_args(args, &["paths", "files"])?;
                if !paths.is_empty() {
                    if output.is_none() && !command::from_automation() {
                        let dir = default_dir(ws.doc());
                        spawn_local(async move {
                            if let Some(path) = dialogs::save(&dir, Some("report.csv")).await
                                && let Err(err) = start_merge_data(ws, paths, Some(path))
                            {
                                toast::error(err);
                            }
                        })
                        .detach();
                        return Ok(json!({ "prompted": true }));
                    }
                    return start_merge_data(ws, paths, output);
                }
                if command::from_automation() {
                    return Err("Pass paths to merge data files from automation".to_string());
                }
                spawn_local(async move {
                    let Some(paths) = dialogs::open(OpenDialog::files().multiple().prompt("Merge data")).await else {
                        return;
                    };
                    let dir = default_dir(ws.doc());
                    if let Some(path) = dialogs::save(&dir, Some("report.csv")).await
                        && let Err(err) = start_merge_data(ws, paths, Some(path))
                    {
                        toast::error(err);
                    }
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );
}

fn target_widget(doc: &Doc, args: &Args) -> Result<(String, usize), String> {
    let ui = ui();
    let selected = ui.selected.get_untracked().filter(|s| s.doc == doc.id);
    let name = args
        .opt::<String>("field")?
        .or(args.opt::<String>("name")?)
        .or_else(|| selected.as_ref().map(|s| s.name.clone()))
        .ok_or_else(|| "Pass field/name or select a form field first".to_string())?;
    let fields = doc.forms.get_untracked();
    let field = fields
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| format!("There is no form field named \"{name}\""))?;
    let widget = match opt_i64(args, "widget")? {
        Some(w) if w >= 1 => usize::try_from(w - 1).unwrap_or(0),
        Some(_) => return Err("widget must be a positive 1-based index".to_string()),
        None => selected.filter(|s| s.name == name).map(|s| s.widget).unwrap_or(0),
    };
    if widget >= field.widgets.len() {
        return Err(format!("{name} has no widget {}", widget + 1));
    }
    Ok((name, widget))
}

fn widget_json(doc: &Doc, name: &str, widget: usize) -> Value {
    let fields = doc.forms.get_untracked();
    let Some(field) = fields.iter().find(|f| f.name == name) else { return json!(null) };
    let Some(w) = field.widgets.get(widget) else { return json!(null) };
    let page = w.page;
    let view = page.and_then(|p| {
        let pages = doc.pages.get_untracked();
        let info = pages.get(p)?;
        Some(forms::widget_page_rect(info, w.rect))
    });
    json!({
        "field": name,
        "widget": widget + 1,
        "page": page.map(|p| p + 1),
        "rect": w.rect,
        "view_rect": view,
        "export": w.export,
        "on_state": w.on_state,
    })
}
