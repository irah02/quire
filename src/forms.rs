//! Interactive forms: the engine's AcroForm fields mirrored into signals,
//! the Fields sidebar panel, on-page filling overlays, highlight painting and
//! the `form.*` automation commands.
//!
//! Every value change goes through [`Doc::apply`] as an engine
//! `Edit::SetFieldValue` (or `Edit::ResetForm`), so filling is undoable and
//! the page re-renders from the engine's own appearance streams.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use pdfcraft_engine::form_scripts::Actions;
use pdfcraft_engine::{DocId, Document, Edit, FieldChange, FieldValue, FormFieldKind, field_flags};
use ripplet::command::{self, Args, Command, CommandResult, Param};
use ripplet::gpui::{Bounds, Hsla, KeyBinding, Pixels, Window, fill, point, px, size, uniform_list};
use ripplet::prelude::*;
use ripplet::ui::icon_button;
use serde_json::{Value, json};

use crate::doc::{Doc, PageInfo, Workspace, with_document};
use crate::sidebar::{FIELDS, panel_frame};
use crate::view::{self, use_theme};
use crate::viewer::{self, Layout};

// ===========================================================================
// Mirrored field data
// ===========================================================================

/// The kind of a form field, named for the UI and automation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormKind {
    Text,
    CheckBox,
    Radio,
    PushButton,
    Combo,
    List,
    Signature,
}

impl FormKind {
    /// The stable lowercase name used in automation results.
    pub fn as_str(self) -> &'static str {
        match self {
            FormKind::Text => "text",
            FormKind::CheckBox => "checkbox",
            FormKind::Radio => "radio",
            FormKind::PushButton => "push-button",
            FormKind::Combo => "combo",
            FormKind::List => "list",
            FormKind::Signature => "signature",
        }
    }

    /// The human label shown beside a field in the Fields panel.
    pub fn label(self) -> &'static str {
        match self {
            FormKind::Text => "Text",
            FormKind::CheckBox => "Check Box",
            FormKind::Radio => "Radio",
            FormKind::PushButton => "Push Button",
            FormKind::Combo => "Dropdown",
            FormKind::List => "List Box",
            FormKind::Signature => "Signature",
        }
    }

    fn from_engine(kind: FormFieldKind) -> Self {
        match kind {
            FormFieldKind::Text => FormKind::Text,
            FormFieldKind::CheckBox => FormKind::CheckBox,
            FormFieldKind::Radio => FormKind::Radio,
            FormFieldKind::PushButton => FormKind::PushButton,
            FormFieldKind::Combo => FormKind::Combo,
            FormFieldKind::List => FormKind::List,
            FormFieldKind::Signature => FormKind::Signature,
        }
    }
}

/// One widget of a form field as the UI sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct FormWidgetInfo {
    /// 0-based page index, when the widget is placed on a page.
    pub page: Option<usize>,
    /// The widget rectangle in PDF user space, normalized [x0, y0, x1, y1].
    pub rect: [f32; 4],
    /// Check boxes and radio buttons: the name of the "on" appearance.
    pub on_state: Option<String>,
    /// Check boxes and radio buttons: the export value.
    pub export: Option<String>,
    /// Position in the document's tab order.
    pub tab: usize,
    pub hidden: bool,
    pub read_only: bool,
    /// Rotation in degrees counterclockwise (`/MK /R`).
    pub rotation: i64,
    /// Push buttons: the widget's normal caption (`/MK /CA`).
    pub caption: Option<String>,
    /// Check boxes and radio buttons: whether this widget is currently on.
    pub checked: bool,
}

/// One form field as the UI sees it, copied from the engine by
/// [`Doc::sync`](crate::doc::Doc::sync).
#[derive(Clone, Debug, PartialEq)]
pub struct FormFieldInfo {
    pub name: String,
    pub kind: FormKind,
    /// Text: the text. Check box / radio: the selected state. Choice: selected
    /// export values.
    pub value: Vec<String>,
    pub default: Vec<String>,
    /// The value as one readable string (Yes/No for check boxes, the selected
    /// display texts for choice fields).
    pub display_value: String,
    pub read_only: bool,
    pub required: bool,
    pub multiline: bool,
    pub password: bool,
    pub editable_combo: bool,
    pub multi_select: bool,
    pub no_toggle_to_off: bool,
    /// Choice options: (export value, display text).
    pub options: Vec<(String, String)>,
    /// Choice fields: the selected options, as positions in `options`.
    pub selected: Vec<usize>,
    /// Choice fields: selected options in pick order.
    pub picked: Vec<usize>,
    pub tooltip: Option<String>,
    pub caption: Option<String>,
    /// The field's `/Ff` flags.
    pub flags: u32,
    /// Alignment (`/Q`): 0 left, 1 centre, 2 right.
    pub quadding: i64,
    /// Text fields: the maximum character count, when limited.
    pub max_len: Option<usize>,
    /// The field's format, validate and calculate actions as read from the engine.
    pub actions: Actions,
    pub widgets: Vec<FormWidgetInfo>,
}

impl FormFieldInfo {
    /// Whether the field can be filled in (not read-only, not a push button or
    /// signature).
    pub fn fillable(&self) -> bool {
        !self.read_only && !matches!(self.kind, FormKind::PushButton | FormKind::Signature)
    }

    /// A JSON description for automation.
    pub fn json(&self) -> Value {
        let mut pages: Vec<usize> = Vec::new();
        for page in self.widgets.iter().filter_map(|w| w.page.map(|p| p + 1)) {
            if !pages.contains(&page) {
                pages.push(page);
            }
        }
        let mut value = json!({
            "name": self.name,
            "type": self.kind.as_str(),
            "kind": self.kind.as_str(),
            "value": self.display_value,
            "values": self.value,
            "default": self.default,
            "read_only": self.read_only,
            "required": self.required,
            "page": pages.first().copied(),
            "pages": pages,
            "widgets": self.widgets.len(),
        });
        if let Some(map) = value.as_object_mut() {
            if self.multiline {
                map.insert("multiline".into(), json!(true));
            }
            if let Some(limit) = self.max_len {
                map.insert("max_length".into(), json!(limit));
            }
            if self.password {
                map.insert("password".into(), json!(true));
            }
            if self.editable_combo {
                map.insert("editable_combo".into(), json!(true));
            }
            if self.multi_select {
                map.insert("multi_select".into(), json!(true));
            }
            if !self.options.is_empty() {
                let options: Vec<Value> = self
                    .options
                    .iter()
                    .map(|(export, display)| json!({ "export": export, "display": display }))
                    .collect();
                map.insert("options".into(), json!(options));
                map.insert(
                    "selected".into(),
                    json!(
                        self.picked
                            .iter()
                            .map(|&i| self.options.get(i).map(|(_, d)| d.clone()).unwrap_or_default())
                            .collect::<Vec<_>>()
                    ),
                );
            }
            if let Some(tip) = &self.tooltip {
                map.insert("tooltip".into(), json!(tip));
            }
            if let Some(caption) = &self.caption {
                map.insert("caption".into(), json!(caption));
            }
        }
        value
    }
}

/// Copies the engine's form fields into the UI's mirror.
pub fn snapshot(doc: &Document) -> Vec<FormFieldInfo> {
    doc.form
        .iter()
        .map(|f| {
            let kind = FormKind::from_engine(f.kind);
            let widgets: Vec<FormWidgetInfo> = f
                .widgets
                .iter()
                .enumerate()
                .map(|(i, w)| FormWidgetInfo {
                    page: w.page,
                    rect: [w.rect[0] as f32, w.rect[1] as f32, w.rect[2] as f32, w.rect[3] as f32],
                    on_state: w.on_state.clone(),
                    export: f.export_of(i).map(str::to_owned),
                    tab: w.tab,
                    hidden: w.hidden,
                    read_only: w.read_only,
                    rotation: w.rotation,
                    caption: w.caption.clone(),
                    checked: f.widget_on(i),
                })
                .collect();
            let display_value = match kind {
                FormKind::CheckBox => {
                    if (0..f.widgets.len()).any(|i| f.widget_on(i)) {
                        "Yes".into()
                    } else {
                        "No".into()
                    }
                }
                FormKind::Radio => f
                    .widgets
                    .iter()
                    .enumerate()
                    .find(|(i, _)| f.widget_on(*i))
                    .and_then(|(i, _)| f.export_of(i).map(str::to_owned))
                    .or_else(|| f.value.first().cloned())
                    .unwrap_or_default(),
                FormKind::PushButton => f.widgets.iter().find_map(|w| w.caption.clone()).unwrap_or_default(),
                FormKind::Signature => String::new(),
                // Dots, as on the page.
                FormKind::Text if f.has(field_flags::PASSWORD) => {
                    "•".repeat(f.value.first().map_or(0, |v| v.chars().count()))
                }
                _ => f.display_value(),
            };
            FormFieldInfo {
                name: f.name.clone(),
                kind,
                value: f.value.clone(),
                default: f.default.clone(),
                display_value,
                read_only: f.read_only(),
                required: f.has(field_flags::REQUIRED),
                multiline: f.has(field_flags::MULTILINE),
                password: f.has(field_flags::PASSWORD),
                editable_combo: kind == FormKind::Combo && f.has(field_flags::EDIT),
                multi_select: kind == FormKind::List && f.has(field_flags::MULTI_SELECT),
                no_toggle_to_off: f.has(field_flags::NO_TOGGLE_TO_OFF),
                options: f.options.clone(),
                selected: f.selected.clone(),
                picked: f.picked_in_order(),
                tooltip: f.tooltip.clone(),
                caption: f.widgets.iter().find_map(|w| w.caption.clone()),
                flags: f.flags,
                quadding: f.quadding,
                max_len: f.max_len,
                actions: f.actions.clone(),
                widgets,
            }
        })
        .collect()
}

/// The form field `focus` names, if it still exists and is still the field at
/// that position.
fn field_at<'a>(fields: &'a [FormFieldInfo], focus: &Focus) -> Option<&'a FormFieldInfo> {
    fields.get(focus.field).filter(|f| f.name == focus.name)
}

// ===========================================================================
// UI state and key bindings
// ===========================================================================

/// The focused form widget.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Focus {
    doc: DocId,
    field: usize,
    widget: usize,
    name: String,
}

#[derive(Clone, Copy)]
struct Ui {
    focus: Signal<Option<Focus>>,
    /// The text being edited in the focused text field.
    draft: Signal<String>,
    /// Bumped when another field takes focus, so its editor is rebuilt focused.
    serial: Signal<u64>,
    /// Whether the focused combo or list box shows its option list.
    dropdown_open: Signal<bool>,
    /// The option the keyboard is on in that list.
    option: Signal<Option<usize>>,
}

thread_local! {
    /// Where the open option list is scrolled to.
    static OPTIONS: ripplet::gpui::UniformListScrollHandle = ripplet::gpui::UniformListScrollHandle::new();
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Creates the form UI signals. Call once in the app's root component setup.
pub fn init() {
    let ui = Ui {
        focus: signal(None),
        draft: signal(String::new()),
        serial: signal(0u64),
        dropdown_open: signal(false),
        option: signal(None),
    };
    // Each list starts with nothing marked.
    effect(move || {
        if !ui.dropdown_open.get() {
            untrack(|| ui.option.set(None));
        }
    });
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("forms::init was not called"))
}

/// Tab to the next form field (Shift+Tab to the previous one).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FormTab;

impl ripplet::gpui::Action for FormTab {
    fn boxed_clone(&self) -> Box<dyn ripplet::gpui::Action> {
        Box::new(self.clone())
    }

    fn partial_eq(&self, action: &dyn ripplet::gpui::Action) -> bool {
        action.as_any().is::<Self>()
    }

    fn name(&self) -> &'static str {
        "quire_forms::FormTab"
    }

    fn name_for_type() -> &'static str
    where
        Self: Sized,
    {
        "quire_forms::FormTab"
    }

    fn build(_value: serde_json::Value) -> ripplet::gpui::Result<Box<dyn ripplet::gpui::Action>> {
        Ok(Box::new(Self))
    }
}

/// Shift+Tab to the previous form field.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FormBackTab;

impl ripplet::gpui::Action for FormBackTab {
    fn boxed_clone(&self) -> Box<dyn ripplet::gpui::Action> {
        Box::new(self.clone())
    }

    fn partial_eq(&self, action: &dyn ripplet::gpui::Action) -> bool {
        action.as_any().is::<Self>()
    }

    fn name(&self) -> &'static str {
        "quire_forms::FormBackTab"
    }

    fn name_for_type() -> &'static str
    where
        Self: Sized,
    {
        "quire_forms::FormBackTab"
    }

    fn build(_value: serde_json::Value) -> ripplet::gpui::Result<Box<dyn ripplet::gpui::Action>> {
        Ok(Box::new(Self))
    }
}

/// Binds Tab and Shift+Tab in the page view and focused form editor to field
/// navigation.
pub fn bind_keys(cx: &mut ripplet::gpui::App) {
    cx.bind_keys([
        KeyBinding::new("tab", FormTab, Some("PageView")),
        KeyBinding::new("shift-tab", FormBackTab, Some("PageView")),
        KeyBinding::new("tab", FormTab, Some("FormField")),
        KeyBinding::new("shift-tab", FormBackTab, Some("FormField")),
    ]);
}

/// Drops a closed document's transient form UI state.
pub fn forget(doc: DocId) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    if ui.focus.get_untracked().is_some_and(|f| f.doc == doc) {
        ui.focus.set(None);
        ui.draft.set(String::new());
        ui.dropdown_open.set(false);
    }
    crate::forms_author::forget(doc);
}

// ===========================================================================
// Geometry
// ===========================================================================

/// A widget's rectangle in the page's displayed orientation (points, top-left
/// origin, after the page's `/Rotate`, before the view's rotation).
pub fn widget_page_rect(info: &PageInfo, rect: [f32; 4]) -> [f32; 4] {
    let [x0, y0, x1, y1] = rect;
    let [vx0, vy0] = info.user_to_view(x0, y1);
    let [vx1, vy1] = info.user_to_view(x1, y0);
    [vx0.min(vx1), vy0.min(vy1), vx0.max(vx1), vy0.max(vy1)]
}

/// A widget's screen rectangle [x0, y0, x1, y1] relative to the page view.
fn widget_screen_rect(
    layout: &Layout,
    page: usize,
    info: &PageInfo,
    widget: &FormWidgetInfo,
    scroll: (f32, f32),
) -> Option<[f32; 4]> {
    let r = *layout.rects.get(page)?;
    let page_rect = widget_page_rect(info, widget.rect);
    let rotated = viewer::rotate_rect(page_rect, info.width, info.height, layout.rotation);
    let zoom = layout.zoom.max(f32::MIN_POSITIVE);
    let x0 = r[0] + rotated[0] * zoom - scroll.0;
    let y0 = r[1] + rotated[1] * zoom - scroll.1;
    let x1 = r[0] + rotated[2] * zoom - scroll.0;
    let y1 = r[1] + rotated[3] * zoom - scroll.1;
    Some([x0, y0, x1, y1])
}

/// The form widget at a content point, if any.
pub fn widget_at(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
) -> Option<(usize, usize)> {
    let page = layout.page_at_point(content_x, content_y)?;
    let info = pages.get(page)?;
    let [vx, vy] = crate::annot::content_to_view_point(layout, page, info, content_x, content_y)?;
    let fields = doc.forms.get_untracked();
    for (fi, field) in fields.iter().enumerate() {
        for (wi, widget) in field.widgets.iter().enumerate() {
            if widget.hidden || widget.page != Some(page) {
                continue;
            }
            let r = widget_page_rect(info, widget.rect);
            if vx >= r[0] && vx <= r[2] && vy >= r[1] && vy <= r[3] {
                return Some((fi, wi));
            }
        }
    }
    None
}

/// Reveals a widget's page and position in the page view.
fn reveal_widget(doc: Doc, widget: &FormWidgetInfo) {
    let Some(page) = widget.page else { return };
    if doc.organize.get_untracked() {
        doc.organize.set(false);
    }
    let pages = doc.pages.get_untracked();
    let Some(info) = pages.get(page) else { return };
    let rect = widget_page_rect(info, widget.rect);
    viewer::reveal(doc, page, rect);
}

// ===========================================================================
// Focus, editing and tab order
// ===========================================================================

/// Whether focusing `field` opens the on-page text input overlay.
fn is_text_editor(field: &FormFieldInfo) -> bool {
    field.kind == FormKind::Text
}

/// Whether text can be typed into `field`: also into a dropdown that takes
/// more than its options.
fn takes_text(field: &FormFieldInfo) -> bool {
    is_text_editor(field) || field.editable_combo
}

/// The value typing `text` into `field` gives it.
fn typed_value(field: &FormFieldInfo, text: String) -> FieldValue {
    if !field.editable_combo {
        return FieldValue::Text(text);
    }
    match field.options.iter().position(|(_, label)| *label == text) {
        Some(option) => FieldValue::ChoiceIndices(vec![option]),
        None if text.is_empty() => FieldValue::Choice(Vec::new()),
        None => FieldValue::Choice(vec![text]),
    }
}

/// The text a text field's editor opens with.
fn draft_text(field: &FormFieldInfo) -> String {
    if field.editable_combo {
        return field.display_value.clone();
    }
    if field.kind != FormKind::Text {
        return String::new();
    }
    let value = field.value.first().cloned().unwrap_or_default();
    if field.multiline && value.contains('\r') {
        return value.replace("\r\n", "\n").replace('\r', "\n");
    }
    value
}

/// The edit that writes what a text field or list holds once more, to have it
/// drawn again.
pub fn same_value(field: &FormFieldInfo) -> Option<Edit> {
    let value = match field.kind {
        FormKind::Text => FieldValue::Text(field.value.first()?.clone()),
        FormKind::Combo | FormKind::List => FieldValue::Choice(field.value.clone()),
        _ => return None,
    };
    Some(Edit::SetFieldValue { name: field.name.clone(), value })
}

/// The widgets Tab and Shift+Tab visit, in the document's tab order.
fn tab_order(fields: &[FormFieldInfo]) -> Vec<(usize, usize)> {
    let mut order: Vec<(usize, usize, usize)> = Vec::new();
    for (fi, field) in fields.iter().enumerate() {
        if !field.fillable() {
            continue;
        }
        for (wi, widget) in field.widgets.iter().enumerate() {
            if widget.hidden || widget.read_only || widget.page.is_none() {
                continue;
            }
            order.push((widget.tab, fi, wi));
        }
    }
    order.sort_by_key(|(tab, _, _)| *tab);
    order.into_iter().map(|(_, fi, wi)| (fi, wi)).collect()
}

/// The focused field and widget, if it still exists on the active document.
pub fn focused_widget(doc: Doc) -> Option<(usize, usize)> {
    let ui = ui();
    let focus = ui.focus.get()?;
    if focus.doc != doc.id {
        return None;
    }
    let fields = doc.forms.get_untracked();
    field_at(&fields, &focus).map(|_| (focus.field, focus.widget))
}

/// Applies the focused text field's draft, if it changed.
fn commit_draft(doc: Doc) -> Result<bool, String> {
    let ui = ui();
    let Some(focus) = ui.focus.get_untracked() else { return Ok(false) };
    if focus.doc != doc.id {
        return Ok(false);
    }
    let fields = doc.forms.get_untracked();
    let Some(field) = field_at(&fields, &focus) else {
        return Ok(false);
    };
    if !takes_text(field) {
        return Ok(false);
    }
    let text = ui.draft.get_untracked();
    if text == draft_text(field) {
        return Ok(false);
    }
    doc.apply(Edit::SetFieldValue { name: field.name.clone(), value: typed_value(field, text) })?;
    if let Some(warning) = undrawn(doc) {
        toast::info(warning);
    }
    let fields = doc.forms.get_untracked();
    if let Some(field) = fields.get(focus.field).filter(|f| f.name == focus.name) {
        ui.draft.set(draft_text(field));
    }
    Ok(true)
}

/// What to say when the last edit wrote text that its font can't show.
fn undrawn(doc: Doc) -> Option<String> {
    with_document(doc.id, |d| {
        d.edit_notices.iter().find_map(|n| match n {
            pdfcraft_engine::EditNotice::Undrawn(text) => Some(if text.redrawn_elsewhere {
                format!(
                    "The font of this field has no \"{}\", so it shows as ? here. What you typed is saved, and \
                     other PDF apps may show it",
                    text.ch
                )
            } else {
                format!("The font of this field has no \"{}\", so it shows as ? on the page", text.ch)
            }),
            _ => None,
        })
    })
    .flatten()
}

/// Applies the text being typed into one of `doc`'s fields, if any. The
/// field stays focused.
pub fn commit_open(doc: Doc) -> Result<(), String> {
    if UI.with(|slot| slot.borrow().is_none()) {
        return Ok(());
    }
    commit_draft(doc).map(|_| ())
}

/// What applying the field being typed into would do to `doc`, for a backup.
/// A password isn't written to one.
pub fn draft_edit(doc: Doc) -> Option<Edit> {
    let ui = UI.with(|slot| *slot.borrow())?;
    let focus = ui.focus.get_untracked().filter(|_| untrack(|| has_open_edit(doc)))?;
    let draft = ui.draft.get_untracked();
    let value = doc.forms.with_untracked(|fields| {
        field_at(fields, &focus).filter(|f| !f.password).map(|f| typed_value(f, draft))
    })?;
    Some(Edit::SetFieldValue { name: focus.name, value })
}

/// Whether one of `doc`'s text fields holds typing that isn't applied yet
/// (tracked).
pub fn has_open_edit(doc: Doc) -> bool {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return false };
    let Some(focus) = ui.focus.get().filter(|f| f.doc == doc.id) else { return false };
    let draft = ui.draft.get();
    doc.forms.with(|fields| {
        field_at(fields, &focus).is_some_and(|field| takes_text(field) && draft != draft_text(field))
    })
}

/// Clears any focused form widget without committing an open draft.
pub(crate) fn blur(doc: Doc) {
    clear_focus(doc);
}

/// Clears the form focus when it belongs to `doc`, without committing.
fn clear_focus(doc: Doc) {
    let ui = ui();
    let belongs = ui.focus.get_untracked().is_some_and(|f| f.doc == doc.id);
    if belongs {
        batch(|| {
            ui.focus.set(None);
            ui.draft.set(String::new());
            ui.dropdown_open.set(false);
        });
    }
}

/// Blurs the focused form widget after a click elsewhere: commits an open
/// text edit, then drops focus and any open dropdown.
pub fn page_clicked(doc: Doc) {
    let ui = ui();
    let Some(focus) = ui.focus.get_untracked() else { return };
    if focus.doc != doc.id {
        return;
    }
    if let Err(err) = commit_draft(doc) {
        // What was typed stays, to be put right.
        toast::error(err);
        return;
    }
    if ui.focus.get_untracked().as_ref() == Some(&focus) {
        batch(|| {
            ui.focus.set(None);
            ui.draft.set(String::new());
            ui.dropdown_open.set(false);
        });
    }
}

/// Focuses the field called `name`, as a script asks for. One that isn't on a
/// page is left alone.
pub fn focus_named(doc: Doc, name: &str) {
    let fields = doc.forms.get_untracked();
    let Some((index, field)) = fields.iter().enumerate().find(|(_, f)| f.name == name && f.fillable()) else {
        return;
    };
    let Some((at, widget)) = field.widgets.iter().enumerate().find(|(_, w)| w.page.is_some() && !w.hidden)
    else {
        return;
    };
    if commit_draft(doc).is_err() {
        return;
    }
    reveal_widget(doc, widget);
    let ui = ui();
    batch(|| {
        ui.focus.set(Some(Focus { doc: doc.id, field: index, widget: at, name: name.to_string() }));
        ui.draft.set(if takes_text(field) { draft_text(field) } else { String::new() });
        ui.serial.update(|n| *n = n.wrapping_add(1));
        ui.dropdown_open.set(false);
    });
}

/// Focuses widget `widget_index` of field `field_index`, revealing it,
/// optionally opening a combo/list dropdown.
fn focus_widget(
    doc: Doc,
    field_index: usize,
    widget_index: usize,
    open_dropdown: bool,
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
) -> Result<(), String> {
    let ui = ui();
    let fields = doc.forms.get_untracked();
    let field = fields.get(field_index).ok_or_else(|| "The form field no longer exists".to_string())?;
    let widget =
        field.widgets.get(widget_index).ok_or_else(|| "The form widget no longer exists".to_string())?;
    let Some(page) = widget.page else {
        return Err("The form field is not placed on a page".to_string());
    };
    if doc.pages.with_untracked(|p| page >= p.len()) {
        return Err("The form field's page no longer exists".to_string());
    }
    let focus = Focus { doc: doc.id, field: field_index, widget: widget_index, name: field.name.clone() };
    if ui.focus.get_untracked().as_ref() != Some(&focus) {
        commit_draft(doc)?;
    }
    reveal_widget(doc, widget);
    let editor = is_text_editor(field);
    let draft = if takes_text(field) { draft_text(field) } else { String::new() };
    let dropdown = open_dropdown && matches!(field.kind, FormKind::Combo | FormKind::List);
    batch(|| {
        ui.focus.set(Some(focus));
        ui.draft.set(draft);
        ui.serial.update(|n| *n = n.wrapping_add(1));
        ui.dropdown_open.set(dropdown);
    });
    if !editor {
        viewer::focus_page(window, cx);
    }
    Ok(())
}

/// Moves focus to the next (`forward`) or previous field in tab order.
pub fn tab_move(doc: Doc, forward: bool, window: &mut Window, cx: &mut ripplet::gpui::App) {
    let ui = ui();
    let order = tab_order(&doc.forms.get_untracked());
    if order.is_empty() {
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        return;
    }
    if let Err(err) = commit_draft(doc) {
        toast::error(err);
        return;
    }
    let current = ui
        .focus
        .get_untracked()
        .filter(|f| f.doc == doc.id)
        .and_then(|f| order.iter().position(|&(field, widget)| field == f.field && widget == f.widget));
    // From nowhere, begin on the page being read.
    let here = doc.current.get_untracked();
    let page_of = |&(field, widget): &(usize, usize)| {
        doc.forms.with_untracked(|f| f.get(field).and_then(|f| f.widgets.get(widget)).and_then(|w| w.page))
    };
    let next = match current {
        Some(i) if forward => (i + 1) % order.len(),
        Some(i) => (i + order.len() - 1) % order.len(),
        None if forward => order.iter().position(|w| page_of(w) >= Some(here)).unwrap_or(0),
        None => order.iter().rposition(|w| page_of(w) <= Some(here)).unwrap_or(order.len() - 1),
    };
    let (field, widget) = order[next];
    if let Err(err) = focus_widget(doc, field, widget, false, window, cx) {
        toast::error(err);
    }
}

/// Handles a key while the list of a dropdown or list box is open: the arrows
/// move in it, a letter goes to the next option that begins with it, and
/// Enter picks. Returns whether the key was for the list.
pub fn list_key(doc: Doc, key: &str) -> bool {
    let ui = ui();
    let Some(focus) = ui.focus.get_untracked().filter(|f| f.doc == doc.id) else { return false };
    if !ui.dropdown_open.get_untracked() {
        return false;
    }
    let fields = doc.forms.get_untracked();
    let Some(field) = field_at(&fields, &focus).filter(|f| !f.options.is_empty()) else { return false };
    let last = field.options.len() - 1;
    let at = ui.option.get_untracked().or_else(|| field.picked.first().copied());
    let next = match key {
        "down" => at.map_or(0, |i| (i + 1).min(last)),
        "up" => at.map_or(last, |i| i.saturating_sub(1)),
        "home" => 0,
        "end" => last,
        "enter" | "space" => {
            let Some(i) = ui.option.get_untracked() else { return false };
            if let Err(e) = pick_option(doc, &focus, i) {
                toast::error(e);
            }
            return true;
        }
        _ if key.chars().count() == 1 => {
            let from = at.map_or(0, |i| i + 1);
            let begins = |i: &usize| field.options[*i].1.to_lowercase().starts_with(&key.to_lowercase());
            match (from..=last).chain(0..from.min(last + 1)).find(begins) {
                Some(i) => i,
                None => return true,
            }
        }
        _ => return false,
    };
    ui.option.set(Some(next));
    OPTIONS.with(|list| list.scroll_to_item(next, ripplet::gpui::ScrollStrategy::Top));
    ripplet::announce(field.options[next].1.clone());
    true
}

/// The keys of an open option list come before the commands on the same keys:
/// T goes to an option, not to the Add Text tool. Call after those commands
/// are registered.
pub fn list_shortcuts(ws: Workspace) {
    let shown = move || {
        let ui = ui();
        let doc = ws.doc()?;
        let focus = ui.focus.get_untracked().filter(|f| f.doc == doc.id)?;
        let fields = doc.forms.get_untracked();
        let list = field_at(&fields, &focus).is_some_and(|f| !f.options.is_empty());
        (ui.dropdown_open.get_untracked() && list).then_some(doc)
    };
    // Over the place to type in other text, too.
    for key in ["up", "down"] {
        let typing = move || {
            let focus = ui().focus.get_untracked();
            shown().filter(|doc| {
                let fields = doc.forms.get_untracked();
                focus.is_some_and(|f| field_at(&fields, &f).is_some_and(|f| f.editable_combo))
            })
        };
        ripplet::shortcut_while_typing(
            key,
            move || typing().is_some(),
            move |_, _| {
                if let Some(doc) = typing() {
                    list_key(doc, key);
                }
            },
        );
    }
    let letters = ('a'..='z').chain('0'..='9').map(|c| c.to_string());
    let others = ["up", "down", "home", "end", "enter", "space"].map(String::from);
    for key in letters.chain(others) {
        let pressed = key.clone();
        shortcut_when(
            &key,
            move || shown().is_some(),
            move |_, _| {
                if let Some(doc) = shown()
                    && !list_key(doc, &pressed)
                {
                    key_pressed(doc, &pressed);
                }
            },
        );
    }
}

/// Handles Space, Enter or Escape while a form field is focused in the page
/// view. Returns whether the key was consumed.
pub fn key_pressed(doc: Doc, key: &str) -> bool {
    let ui = ui();
    let Some(focus) = ui.focus.get_untracked() else { return false };
    if focus.doc != doc.id {
        return false;
    }
    match key {
        "escape" => {
            if let Err(err) = commit_draft(doc) {
                toast::error(err);
            }
            clear_focus(doc);
            true
        }
        "space" | "enter" => {
            let fields = doc.forms.get_untracked();
            let Some(field) = field_at(&fields, &focus).cloned() else { return false };
            let Some(widget) = field.widgets.get(focus.widget) else { return false };
            if matches!(field.kind, FormKind::PushButton | FormKind::Signature) {
                return true;
            }
            if field.read_only || widget.read_only {
                return true;
            }
            if doc.read_only.get_untracked().is_some() {
                return true;
            }
            match field.kind {
                FormKind::CheckBox | FormKind::Radio => {
                    if let Some(value) = toggle_value(&field, focus.widget)
                        && let Err(err) = doc.apply(Edit::SetFieldValue { name: field.name.clone(), value })
                    {
                        toast::error(err);
                    }
                    true
                }
                FormKind::Combo | FormKind::List => {
                    let open = !ui.dropdown_open.get_untracked();
                    ui.dropdown_open.set(open);
                    true
                }
                _ => true,
            }
        }
        _ => false,
    }
}

/// Does what a push button of the document says.
fn press_button(doc: Doc, name: &str) -> Result<(), String> {
    use pdfcraft_engine::form_scripts::ButtonAction as Action;
    let action =
        with_document(doc.id, |d| d.form.iter().find(|f| f.name == name).and_then(|f| f.button.clone()))
            .flatten();
    let Some(action) = action else { return Ok(()) };
    let page = doc.current.get_untracked();
    let last = doc.page_count().saturating_sub(1);
    // Fields are listed by name, or by the part of it that several share.
    let listed = |fields: &[String], name: &str| {
        fields.iter().any(|f| name == f || name.strip_prefix(f.as_str()).is_some_and(|r| r.starts_with('.')))
    };
    let names = |keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        doc.forms.with_untracked(|all| all.iter().filter(|f| keep(&f.name)).map(|f| f.name.clone()).collect())
    };
    match action {
        Action::Reset { fields, exclude } => {
            let names = (!fields.is_empty()).then(|| names(&|n| listed(&fields, n) != exclude));
            doc.apply(Edit::ResetForm { names })
        }
        Action::ShowHide { fields, hide } => {
            let changes: Vec<_> = names(&|n| listed(&fields, n))
                .into_iter()
                .map(|name| FieldChange { name, display: Some(i32::from(hide)), ..Default::default() })
                .collect();
            if changes.is_empty() {
                return Ok(());
            }
            doc.apply(Edit::Batch {
                label: if hide { "Hide a field" } else { "Show a field" }.into(),
                edits: vec![Edit::ApplyScriptChanges { changes }],
            })
        }
        Action::SetLayers { changes, preserve_rb } => {
            crate::layers::set_states(doc, &changes, preserve_rb);
            Ok(())
        }
        Action::GoTo(to) => {
            viewer::show_page(doc, to.min(last));
            Ok(())
        }
        Action::Named(what) => {
            match what.as_str() {
                "Print" => command::trigger("file.print", Args::new()),
                "SaveAs" => command::trigger("file.save-as", Args::new()),
                "NextPage" => viewer::show_page(doc, (page + 1).min(last)),
                "PrevPage" => viewer::show_page(doc, page.saturating_sub(1)),
                "FirstPage" => viewer::show_page(doc, 0),
                "LastPage" => viewer::show_page(doc, last),
                other => return Err(format!("Quire doesn't know what this button does: {other}")),
            }
            Ok(())
        }
        Action::Uri(address) => crate::links::follow_address(doc, &address),
        Action::Alert(message) => {
            toast::info(message);
            Ok(())
        }
        Action::Submit(address) => {
            toast::info(format!(
                "This button sends the form to {address}. Quire doesn't send forms: save the document and send it yourself"
            ));
            Ok(())
        }
        Action::ImportIcon => {
            choose_picture(doc, name.to_string());
            Ok(())
        }
        Action::Script(script) => crate::scripts::press_button(doc, &script, name),
    }
}

/// Asks for the picture an image field shows.
fn choose_picture(doc: Doc, name: String) {
    if let Some(reason) = doc.read_only.get_untracked() {
        toast::error(reason);
        return;
    }
    spawn_local(async move {
        let options = ripplet::dialogs::OpenDialog::files().prompt("Choose Picture");
        let Some(path) = crate::doc::ask_open(doc, options).await.and_then(|p| p.into_iter().next()) else {
            return;
        };
        let read = std::fs::read(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()));
        let set = read.and_then(|image| doc.apply(Edit::SetFieldImage { name, image: Arc::new(image) }));
        if let Err(e) = set {
            toast::error(e);
        }
    })
    .detach();
}

/// The value a click or Space on a check box or radio widget stores.
fn toggle_value(field: &FormFieldInfo, widget_index: usize) -> Option<FieldValue> {
    let widget = field.widgets.get(widget_index)?;
    match field.kind {
        FormKind::CheckBox => Some(match &widget.on_state {
            Some(state) if !widget.checked => FieldValue::Text(state.clone()),
            Some(_) => FieldValue::Check(false),
            None => FieldValue::Check(!widget.checked),
        }),
        FormKind::Radio if widget.checked => {
            if field.no_toggle_to_off {
                None
            } else {
                Some(FieldValue::Radio(None))
            }
        }
        FormKind::Radio if widget.on_state.is_some() => Some(FieldValue::Widget(widget_index)),
        _ => None,
    }
}

/// Handles a click on a form widget at a content point.
pub fn press_widget(
    doc: Doc,
    field_index: usize,
    widget_index: usize,
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
) -> Result<(), String> {
    let ui = ui();
    let fields = doc.forms.get_untracked();
    let Some(field) = fields.get(field_index).cloned() else {
        return Ok(());
    };
    let Some(widget) = field.widgets.get(widget_index).cloned() else {
        return Ok(());
    };
    if field.kind == FormKind::PushButton {
        page_clicked(doc);
        return press_button(doc, &field.name);
    }
    if field.kind == FormKind::Signature {
        page_clicked(doc);
        return crate::sign::press_field(doc, &field.name, widget.page);
    }
    if field.read_only || widget.read_only {
        toast::info(format!("{} is read-only", field.name));
        page_clicked(doc);
        return Ok(());
    }
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    if !field.fillable() {
        return Ok(());
    }
    let focus = Focus { doc: doc.id, field: field_index, widget: widget_index, name: field.name.clone() };
    let same = ui.focus.get_untracked().as_ref() == Some(&focus);
    if !same {
        commit_draft(doc)?;
    }
    match field.kind {
        FormKind::Text => {
            if same {
                return Ok(());
            }
            reveal_widget(doc, &widget);
            batch(|| {
                ui.focus.set(Some(focus));
                ui.draft.set(draft_text(&field));
                ui.serial.update(|n| *n = n.wrapping_add(1));
                ui.dropdown_open.set(false);
            });
        }
        FormKind::CheckBox | FormKind::Radio => {
            reveal_widget(doc, &widget);
            batch(|| {
                ui.focus.set(Some(focus));
                ui.draft.set(String::new());
                ui.serial.update(|n| *n = n.wrapping_add(1));
                ui.dropdown_open.set(false);
            });
            viewer::focus_page(window, cx);
            if let Some(value) = toggle_value(&field, widget_index) {
                doc.apply(Edit::SetFieldValue { name: field.name.clone(), value })?;
            }
        }
        FormKind::Combo | FormKind::List => {
            if same && ui.dropdown_open.get_untracked() {
                ui.dropdown_open.set(false);
                return Ok(());
            }
            reveal_widget(doc, &widget);
            batch(|| {
                ui.focus.set(Some(focus));
                ui.draft.set(if takes_text(&field) { draft_text(&field) } else { String::new() });
                ui.serial.update(|n| *n = n.wrapping_add(1));
                ui.dropdown_open.set(true);
            });
            viewer::focus_page(window, cx);
        }
        FormKind::PushButton | FormKind::Signature => {}
    }
    Ok(())
}

// ===========================================================================
// Fields sidebar panel
// ===========================================================================

/// The Fields sidebar panel.
pub fn fields_panel(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let fields = doc.forms.get();
            let pages = doc.pages.get();
            let focus = ui().focus.get();
            let selected = focus.as_ref().filter(|f| f.doc == doc.id).map(|f| f.field);
            let highlight = view::state().highlight_fields.get();
            let header = div().flex().items_center().gap_1().child(
                icon_button("fields-highlight", Icon::Eye, "Highlight form fields", highlight)
                    .on_click(|_, _, _| command::trigger("view.highlight-fields", Args::new())),
            );
            let body: AnyElement = if fields.is_empty() {
                div()
                    .id("fields-empty")
                    .debug_selector(|| "fields-empty".into())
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
                            .child("This document has no form fields"),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("fields-list")
                    .debug_selector(|| "fields-list".into())
                    .size_full()
                    .p_1()
                    .child(
                        uniform_list("fields-rows", fields.len(), move |range, _, _| {
                            let row = |i: usize| {
                                let field = &fields[i];
                                let page = field
                                    .widgets
                                    .iter()
                                    .find_map(|w| w.page)
                                    .map(|p| format!("p. {}", crate::doc::page_label(&pages, p)));
                                div().pb_0p5().child(field_row(doc, i, field, selected == Some(i), page))
                            };
                            range.map(row).collect::<Vec<_>>()
                        })
                        .h_full(),
                    )
                    .into_any_element()
            };
            panel_frame(FIELDS, Some(header.into_any_element()), body)
        }
    })
    .key(("fields", doc.id.0 as usize))
}

fn field_row(
    doc: Doc,
    index: usize,
    field: &FormFieldInfo,
    selected: bool,
    page: Option<String>,
) -> impl IntoElement {
    let t = use_theme();
    let value = if field.display_value.is_empty() { "—".to_string() } else { field.display_value.clone() };
    let type_label = if field.read_only {
        format!("{} · read-only", field.kind.label())
    } else {
        field.kind.label().to_string()
    };
    div()
        .id(("field-row", index))
        .debug_selector(move || format!("field-row-{index}"))
        .flex()
        .flex_col()
        .gap_0p5()
        .w_full()
        .px_2()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .when(selected, |d| d.bg(t.accent.opacity(0.16)))
        .when(!selected, |d| d.hover(move |s| s.bg(t.border.opacity(0.35))))
        .on_click(move |_, window, cx| {
            if let Err(err) = click_field(doc, index, window, cx) {
                toast::error(err);
            }
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(t.scaled(13.))
                        .text_color(t.text)
                        .child(field.name.clone()),
                )
                .child(div().flex_none().text_size(t.scaled(10.)).text_color(t.muted).child(type_label)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(value),
                )
                .when_some(page, |d, p| {
                    d.child(div().flex_none().text_size(t.scaled(10.)).text_color(t.muted).child(p))
                }),
        )
}

/// Focuses a field clicked in the Fields panel.
fn click_field(
    doc: Doc,
    field_index: usize,
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
) -> Result<(), String> {
    if crate::forms_author::select_from_panel(doc, field_index, window, cx) {
        return Ok(());
    }
    let fields = doc.forms.get_untracked();
    let field = fields.get(field_index).ok_or_else(|| "The form field no longer exists".to_string())?;
    let current = doc.current.get_untracked();
    let choose = |wanted: bool| {
        field.widgets.iter().position(|w| {
            let placed = w.page.is_some_and(|p| p < doc.pages.with_untracked(|pages| pages.len()));
            placed && !w.hidden && (!wanted || w.page == Some(current))
        })
    };
    let widget_index = choose(true)
        .or_else(|| choose(false))
        .ok_or_else(|| format!("{} is not placed on a page", field.name))?;
    focus_widget(doc, field_index, widget_index, false, window, cx)
}

// ===========================================================================
// On-page overlay: text editor and choice dropdown
// ===========================================================================

/// The on-page form overlay: a text input over the focused text field, or the
/// option list of a focused combo/list box.
pub fn overlay(doc: Doc, layout: &Layout, scroll: (f32, f32)) -> AnyElement {
    let ui = ui();
    let focus = ui.focus.get();
    let serial = ui.serial.get();
    let Some(focus) = focus else { return div().into_any_element() };
    if focus.doc != doc.id {
        return div().into_any_element();
    }
    let fields = doc.forms.get();
    let Some(field) = field_at(&fields, &focus) else { return div().into_any_element() };
    let Some(widget) = field.widgets.get(focus.widget) else { return div().into_any_element() };
    let Some(page) = widget.page else { return div().into_any_element() };
    let Some(info) = doc.pages.get().get(page).cloned() else { return div().into_any_element() };
    let Some(rect) = widget_screen_rect(layout, page, &info, widget, scroll) else {
        return div().into_any_element();
    };
    if is_text_editor(field) {
        return text_editor_overlay(doc, &focus, field, rect, serial);
    }
    if matches!(field.kind, FormKind::Combo | FormKind::List) && ui.dropdown_open.get() {
        return dropdown_overlay(doc, layout, &focus, field, rect);
    }
    div().into_any_element()
}

/// The overlay text input placed over a text widget's rectangle.
fn text_editor_overlay(
    doc: Doc,
    focus: &Focus,
    field: &FormFieldInfo,
    rect: [f32; 4],
    serial: u64,
) -> AnyElement {
    let t = use_theme();
    let state = ui();
    let w = (rect[2] - rect[0]).max(12.0);
    let h = (rect[3] - rect[1]).max(14.0);
    // Of several lines, the height says nothing about the size of the text.
    let size = if field.multiline { t.scaled(13.) } else { px((h * 0.62).clamp(8.0, 24.0)) };
    let key =
        SharedString::from(format!("form-input-{}-{}-{}-{serial}", doc.id.0, focus.field, focus.widget));
    let focus_for_blur = focus.clone();
    let doc_for_tab = doc;
    let doc_for_shift = doc;
    let doc_for_enter = doc;
    let doc_for_blur = doc;
    let selector = format!("form-editor-{}", focus.field);
    let wrapper_id = ("form-editor-wrap", focus.field * 1009 + focus.widget * 37 + serial as usize);
    div()
        .id(wrapper_id)
        .debug_selector(move || selector.clone())
        .key_context("FormField")
        .occlude()
        .absolute()
        .left(px(rect[0]))
        .top(px(rect[1]))
        .w(px(w))
        .h(px(h))
        .flex()
        .when(!field.multiline, |d| d.items_center())
        .overflow_hidden()
        .rounded(px(2.))
        .border_1()
        .border_color(t.accent)
        .bg(t.surface)
        .shadow_sm()
        .on_mouse_down_out(move |_, _, _| {
            let ui = ui();
            if ui.focus.get_untracked().as_ref() != Some(&focus_for_blur) {
                return;
            }
            if let Err(err) = commit_draft(doc_for_blur) {
                // What was typed stays, to be put right.
                toast::error(err);
                return;
            }
            if ui.focus.get_untracked().as_ref() == Some(&focus_for_blur) {
                clear_focus(doc_for_blur);
            }
        })
        .on_action(move |_: &FormTab, window, cx| {
            tab_move(doc_for_tab, true, window, cx);
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_action(move |_: &FormBackTab, window, cx| {
            tab_move(doc_for_shift, false, window, cx);
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(if field.multiline && !field.password {
            // Enter starts a new line; Tab or a click elsewhere applies it.
            text_area(state.draft)
                .key(key)
                .autofocus()
                .bare()
                .text_size(size)
                .aria_label(field.name.clone())
                .into_any_element()
        } else {
            // A password field shows dots, as on the page.
            (if field.password { text_input(state.draft).password() } else { text_input(state.draft) })
                .key(key)
                .autofocus()
                .bare()
                .text_size(size)
                .placeholder(field.tooltip.clone().unwrap_or_else(|| field.name.clone()))
                .on_submit(move |text| {
                    state.draft.set(text);
                    if let Err(err) = commit_draft(doc_for_enter) {
                        toast::error(err);
                    }
                })
                .into_any_element()
        })
        .into_any_element()
}

/// The option list popup of a focused combo or list box.
fn dropdown_overlay(
    doc: Doc,
    layout: &Layout,
    focus: &Focus,
    field: &FormFieldInfo,
    rect: [f32; 4],
) -> AnyElement {
    let t = use_theme();
    let row_h = 26.0_f32;
    let visible = field.options.len().clamp(1, 10);
    let width = (rect[2] - rect[0]).clamp(140.0, 360.0);
    // A dropdown that takes other text has a place to type it on top.
    let typing = if field.editable_combo { row_h + 6. } else { 0. };
    let height = visible as f32 * row_h + 8.0 + typing;
    let x = rect[0].clamp(4.0, (layout.viewport.0 - width - 4.0).max(4.0));
    let below = rect[3] + 2.0;
    let y = if below + height > layout.viewport.1 { (rect[1] - height - 2.0).max(4.0) } else { below };
    let focus_out = focus.clone();
    let rows: AnyElement = if field.options.is_empty() {
        div()
            .px_2()
            .py_1()
            .text_size(t.scaled(12.))
            .text_color(t.muted)
            .child("No options")
            .into_any_element()
    } else {
        // Only the rows in view: a document can hold any number of options.
        let labels: Vec<String> = field.options.iter().map(|(_, label)| label.clone()).collect();
        let picked: HashSet<usize> = field.picked.iter().chain(&field.selected).copied().collect();
        let focus = focus.clone();
        let on = ui().option.get();
        uniform_list("form-options", labels.len(), move |range, _, _| {
            let row = |i: usize| {
                let label = &labels[i];
                let selected = picked.contains(&i);
                let focus_pick = focus.clone();
                let selector = format!("form-option-{i}");
                div()
                    .id(("form-option", i))
                    .debug_selector(move || selector.clone())
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(row_h))
                    .w_full()
                    .flex_none()
                    .cursor_pointer()
                    .rounded_sm()
                    .when(selected, |d| d.bg(t.accent.opacity(0.18)).text_color(t.accent))
                    .border_1()
                    .border_color(if on == Some(i) { t.accent } else { t.accent.opacity(0.) })
                    .when(!selected, |d| d.text_color(t.text).hover(move |s| s.bg(t.border.opacity(0.5))))
                    .on_click(move |_, _, _| {
                        if let Err(err) = pick_option(doc, &focus_pick, i) {
                            toast::error(err);
                        }
                    })
                    .child(div().w(px(14.)).flex_none().text_size(t.scaled(11.)).child(if selected {
                        "✓"
                    } else {
                        ""
                    }))
                    .child(div().flex_1().min_w_0().truncate().text_size(t.scaled(12.)).child(label.clone()))
                    .into_any_element()
            };
            range.map(row).collect::<Vec<_>>()
        })
        .track_scroll(&OPTIONS.with(|list| list.clone()))
        .h(px(height - 8. - typing))
        .into_any_element()
    };
    div()
        .id("form-dropdown")
        .debug_selector(|| "form-dropdown".into())
        .occlude()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(width))
        .max_h(px(height))
        .p_1()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(t.border)
        .bg(t.surface)
        .shadow_lg()
        .on_mouse_down_out(move |_, _, _| {
            let ui = ui();
            if ui.focus.get_untracked().as_ref() != Some(&focus_out) {
                return;
            }
            if let Err(err) = commit_draft(doc) {
                toast::error(err);
                return;
            }
            clear_focus(doc);
        })
        .when(field.editable_combo, |d| {
            let key = format!("form-other-{}-{}-{}", doc.id.0, focus.field, ui().serial.get());
            d.key_context("FormField")
                .on_action(move |_: &FormTab, window, cx| {
                    tab_move(doc, true, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_action(move |_: &FormBackTab, window, cx| {
                    tab_move(doc, false, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .debug_selector(|| "form-other".into())
                        .h(px(row_h))
                        .mb(px(6.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .border_1()
                        .border_color(t.border)
                        .child(
                            text_input(ui().draft)
                                .key(SharedString::from(key))
                                .autofocus()
                                .bare()
                                .text_size(t.scaled(12.))
                                .placeholder("Type here, or choose below")
                                .on_submit(move |_| {
                                    let marked = ui().option.get_untracked().is_some();
                                    if marked && list_key(doc, "enter") {
                                        return;
                                    }
                                    match commit_draft(doc) {
                                        Ok(_) => ui().dropdown_open.set(false),
                                        Err(err) => _ = toast::error(err),
                                    }
                                }),
                        ),
                )
        })
        .child(rows)
        .into_any_element()
}

/// Picks option `option` of the focused combo or list box.
fn pick_option(doc: Doc, focus: &Focus, option: usize) -> Result<(), String> {
    let ui = ui();
    let fields = doc.forms.get_untracked();
    let Some(field) = fields.get(focus.field).filter(|f| f.name == focus.name) else {
        return Err("The form field no longer exists".to_string());
    };
    let multi = field.kind == FormKind::List && field.multi_select;
    let value = if multi {
        let mut picked = field.picked.clone();
        if let Some(pos) = picked.iter().position(|&p| p == option) {
            picked.remove(pos);
        } else {
            picked.push(option);
        }
        FieldValue::ChoiceIndices(picked)
    } else {
        FieldValue::ChoiceIndices(vec![option])
    };
    doc.apply(Edit::SetFieldValue { name: field.name.clone(), value })?;
    if ui.focus.get_untracked().as_ref() == Some(focus) && !multi {
        let fields = doc.forms.get_untracked();
        if let Some(field) = field_at(&fields, focus).filter(|f| takes_text(f)) {
            ui.draft.set(draft_text(field));
        }
        ui.dropdown_open.set(false);
    }
    Ok(())
}

// ===========================================================================
// Painting the field highlights
// ===========================================================================

/// Paints translucent highlights over page `page`'s form widgets, and an
/// outline around the focused widget.
#[allow(clippy::too_many_arguments)]
pub fn paint_fields(
    window: &mut Window,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    fields: &[FormFieldInfo],
    highlight: bool,
    focused: Option<(usize, usize)>,
    accent: Hsla,
) {
    let missing: Hsla = ripplet::gpui::rgb(0xe5484d).into();
    let origin = page_bounds.origin;
    for (fi, field) in fields.iter().enumerate() {
        for (wi, widget) in field.widgets.iter().enumerate() {
            if widget.hidden || widget.page != Some(page) {
                continue;
            }
            let page_rect = widget_page_rect(info, widget.rect);
            let rect = viewer::rotate_rect(page_rect, info.width, info.height, rotation);
            let w = (rect[2] - rect[0]) * zoom;
            let h = (rect[3] - rect[1]) * zoom;
            if w <= 0.5 || h <= 0.5 {
                continue;
            }
            let x = f32::from(origin.x) + rect[0] * zoom;
            let y = f32::from(origin.y) + rect[1] * zoom;
            let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
            let is_focused = focused == Some((fi, wi));
            if is_focused {
                window.paint_quad(
                    fill(bounds, accent.opacity(0.16)).border_widths(px(2.)).border_color(accent),
                );
            } else if highlight {
                let alpha = if matches!(field.kind, FormKind::Signature | FormKind::PushButton) {
                    0.09
                } else {
                    0.16
                };
                window.paint_quad(
                    fill(bounds, accent.opacity(alpha))
                        .border_widths(px(1.))
                        .border_color(accent.opacity(0.6)),
                );
            }
            // Still to be filled in.
            if field.required && !is_focused && field.value.concat().is_empty() {
                window.paint_quad(
                    fill(bounds, accent.opacity(0.)).border_widths(px(1.5)).border_color(missing),
                );
            }
        }
    }
}

// ===========================================================================
// Commands
// ===========================================================================

/// Maps an automation JSON value to the engine's field value for `field`.
fn parse_field_value(field: &FormFieldInfo, value: &Value) -> Result<FieldValue, String> {
    match field.kind {
        FormKind::Text => match value {
            Value::Null => Ok(FieldValue::Text(String::new())),
            Value::String(s) => Ok(FieldValue::Text(s.clone())),
            Value::Number(n) => Ok(FieldValue::Text(n.to_string())),
            _ => Err("a text field takes a string value".to_string()),
        },
        FormKind::CheckBox => match value {
            Value::Bool(b) => Ok(FieldValue::Check(*b)),
            Value::String(s) => Ok(FieldValue::Text(s.clone())),
            Value::Number(n) if n.as_i64() == Some(0) => Ok(FieldValue::Check(false)),
            Value::Number(n) if n.as_i64() == Some(1) => Ok(FieldValue::Check(true)),
            _ => Err("a check box takes true, false, or a state name".to_string()),
        },
        FormKind::Radio => match value {
            Value::Null => Ok(FieldValue::Radio(None)),
            Value::Bool(false) => Ok(FieldValue::Radio(None)),
            Value::String(s) if s.is_empty() => Ok(FieldValue::Radio(None)),
            Value::String(s) => Ok(FieldValue::Text(s.clone())),
            Value::Array(items) if items.is_empty() => Ok(FieldValue::Radio(None)),
            _ => {
                let options: Vec<String> = field.widgets.iter().filter_map(|w| w.export.clone()).collect();
                Err(format!(
                    "a radio group takes one of its options ({}) or an empty value",
                    options.join(", ")
                ))
            }
        },
        FormKind::Combo | FormKind::List => {
            let clear = matches!(value, Value::Null)
                || matches!(value, Value::String(s) if s.is_empty())
                || matches!(value, Value::Array(items) if items.is_empty());
            if clear {
                return Ok(FieldValue::Choice(Vec::new()));
            }
            let values: Vec<String> = match value {
                Value::String(s) => vec![s.clone()],
                Value::Number(n) => vec![n.to_string()],
                Value::Array(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            Value::String(s) => out.push(s.clone()),
                            Value::Number(n) => out.push(n.to_string()),
                            Value::Bool(b) => out.push(b.to_string()),
                            _ => return Err("choice values must be strings".to_string()),
                        }
                    }
                    out
                }
                _ => return Err("a choice field takes a string or an array of strings".to_string()),
            };
            Ok(FieldValue::Choice(values))
        }
        FormKind::PushButton => Err(format!("\"{}\" is a push button and has no value", field.name)),
        FormKind::Signature => {
            Err(format!("\"{}\" is a signature field: sign it with sign.sign", field.name))
        }
    }
}

fn list_json(doc: Doc) -> Value {
    let fields = doc.forms.get_untracked();
    json!({
        "count": fields.len(),
        "fields": fields.iter().map(FormFieldInfo::json).collect::<Vec<_>>(),
    })
}

/// The `form.set` command body.
fn command_set(doc: Doc, name: &str, value: &Value) -> CommandResult {
    let fields = doc.forms.get_untracked();
    let field = fields
        .iter()
        .find(|f| f.name == name)
        .cloned()
        .ok_or_else(|| format!("The document has no form field named \"{name}\""))?;
    let parsed = parse_field_value(&field, value)?;
    doc.apply(Edit::SetFieldValue { name: field.name.clone(), value: parsed })?;
    let fields = doc.forms.get_untracked();
    if let Some(ui) = UI.with(|slot| *slot.borrow())
        && let Some(focus) = ui.focus.get_untracked()
        && focus.doc == doc.id
        && focus.name == name
        && let Some(updated) = fields.get(focus.field).filter(|f| f.name == name)
    {
        ui.draft.set(draft_text(updated));
    }
    let updated = fields.iter().find(|f| f.name == name).cloned();
    let mut result = updated.as_ref().map_or_else(|| json!({ "name": name }), FormFieldInfo::json);
    if let Some(map) = result.as_object_mut() {
        map.insert("applied".into(), json!(true));
    }
    Ok(result)
}

/// The `form.reset` command body.
pub(crate) fn command_reset(doc: Doc, names: Option<Vec<String>>) -> CommandResult {
    doc.apply(Edit::ResetForm { names: names.clone() })?;
    blur(doc);
    let fields = doc.forms.get_untracked();
    Ok(json!({
        "reset": true,
        "names": names,
        "count": fields.len(),
        "fields": fields.iter().map(FormFieldInfo::json).collect::<Vec<_>>(),
    }))
}

/// Registers the `form.*` automation commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("form.list", "List Form Fields")
            .category("Forms")
            .description("List every form field with its name, type, value and pages as JSON")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                Ok(list_json(doc))
            }),
    );
    command::register(
        Command::new("form.set", "Set Form Field")
            .category("Forms")
            .description("Set a form field's value by name, as an undoable edit")
            .param(Param::string("name", "The field's fully qualified name"))
            .param(
                Param::json(
                    "value",
                    "The new value: text, true/false, an option display text or export value; an array for multi-select lists",
                ),
            )
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let name: String = args.get("name")?;
                let value: Value = args.get("value")?;
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                command_set(doc, &name, &value)
            }),
    );
    command::register(
        Command::new("form.reset", "Reset Form")
            .category("Forms")
            .description("Clear form fields back to their defaults: all, or the named fields")
            .param(Param::string("name", "A single field to reset").optional())
            .param(Param::json("names", "Field names to reset, as a JSON array").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let name = args.opt::<String>("name")?;
                let names = args.opt::<Vec<String>>("names")?;
                let names = match (name, names) {
                    (Some(name), _) => Some(vec![name]),
                    (None, names) => names,
                };
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                command_reset(doc, names)
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_in_a_field_is_applied_before_saving() {
        init();
        crate::edit_text::init();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/form.pdf");
        let doc = Doc::open_with_password(&path, None).unwrap_or_else(|_| panic!("open form.pdf"));
        let fields = doc.forms.get_untracked();
        let index = fields.iter().position(|f| f.kind == FormKind::Text && f.fillable()).unwrap();
        let ui = ui();
        ui.focus.set(Some(Focus { doc: doc.id, field: index, widget: 0, name: fields[index].name.clone() }));
        ui.draft.set(draft_text(&fields[index]));
        assert!(!crate::doc::has_open_edits(doc), "nothing typed yet");
        ui.draft.set("Typed".to_string());
        assert!(!doc.dirty.get_untracked());
        assert!(crate::doc::has_open_edits(doc));
        crate::doc::commit_open_edits(doc).unwrap();
        assert!(doc.dirty.get_untracked());
        assert!(!crate::doc::has_open_edits(doc));
        assert_eq!(doc.forms.get_untracked()[index].value, ["Typed"]);
        doc.close();
    }
}
