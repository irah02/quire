//! Accessibility: the engine's Accessibility Checker with a report panel, find
//! untagged content, automatic tagging, form-field tagging, the alternate text
//! editor, reading options and the Tags panel tree.
//!
//! Checks, report generation and untagged scans run off the UI thread through
//! [`crate::jobs`] with progress and cancel; edits go through [`Doc::apply`] as
//! one undoable edit each. Tag trees and marked content are cached per
//! document and edit generation, so painting the panel never walks the
//! structure tree every frame.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pdfcraft_cos::ObjRef;
use pdfcraft_engine::a11y::{
    Category, Figure, Finding, Options, Report, Rule, Status, TagContentItem, TagInfo, TagPlacement,
    TagProperty,
};
use pdfcraft_engine::{DocId, Edit};
use ripplet::command::{self, Args, Command, CommandResult, Param};
use ripplet::dialogs;
use ripplet::gpui::{Bounds, Hsla, Pixels, Window, fill, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, PageInfo, Workspace, with_document, with_session};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::sidebar::{self, Sidebar};
use crate::view::use_theme;
use crate::viewer;

/// One finding to flash on a page, in view-space page points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Flash {
    doc: DocId,
    page: usize,
    rect: [f32; 4],
}

/// The checker settings remembered for the session (Acrobat keeps them too).
#[derive(Clone, Debug, PartialEq)]
struct CheckSettings {
    rules: BTreeSet<Rule>,
    range: String,
    create_report: bool,
    show_dialog: bool,
}

impl Default for CheckSettings {
    fn default() -> Self {
        CheckSettings {
            rules: Options::default().rules,
            range: String::new(),
            create_report: false,
            show_dialog: true,
        }
    }
}

/// A completed check stored for the document it was run on.
struct ReportEntry {
    doc: DocId,
    look: usize,
    /// The rules and pages it looked at.
    options: (BTreeSet<Rule>, Option<Vec<usize>>),
    report: Report,
}

/// A tag's properties being edited.
#[derive(Clone, Debug, Default, PartialEq)]
struct TagDraft {
    kind: String,
    title: String,
    actual_text: String,
    alt: String,
    language: String,
    summary: String,
    scope: String,
}

impl TagDraft {
    fn from_tag(tag: &TagInfo) -> Self {
        TagDraft {
            kind: tag.kind.clone(),
            title: tag.title.clone().unwrap_or_default(),
            actual_text: tag.actual_text.clone().unwrap_or_default(),
            alt: tag.alt.clone().unwrap_or_default(),
            language: tag.language.clone().unwrap_or_default(),
            summary: tag.summary.clone().unwrap_or_default(),
            scope: tag.scope.clone().unwrap_or_default(),
        }
    }

    /// The undoable edit changing the tag from its current values to this draft.
    fn edit(&self, tag: &TagInfo) -> Option<Edit> {
        let mut edits = Vec::new();
        let mut add = |property, prior: Option<&str>, next: &str| {
            let value = (!next.is_empty()).then(|| next.to_owned());
            if prior != value.as_deref() {
                edits.push(Edit::SetTagProperty { object: tag.object, property, value });
            }
        };
        add(TagProperty::Type, Some(&tag.kind), &self.kind);
        add(TagProperty::Title, tag.title.as_deref(), &self.title);
        add(TagProperty::ActualText, tag.actual_text.as_deref(), &self.actual_text);
        add(TagProperty::AlternateText, tag.alt.as_deref(), &self.alt);
        add(TagProperty::Language, tag.language.as_deref(), &self.language);
        add(TagProperty::Summary, tag.summary.as_deref(), &self.summary);
        add(TagProperty::Scope, tag.scope.as_deref(), &self.scope);
        match edits.len() {
            0 => None,
            1 => edits.pop(),
            _ => Some(Edit::Batch { label: "Change tag properties".into(), edits }),
        }
    }
}

/// The selected tag's cached marked content.
struct ContentCache {
    doc: DocId,
    look: usize,
    object: ObjRef,
    content: Arc<Vec<TagContentItem>>,
}

/// Each tag's previous and next sibling among tags with the same parent.
type Neighbors = HashMap<ObjRef, (Option<ObjRef>, Option<ObjRef>)>;

/// Cached tag tree for one document state.
struct TagCache {
    doc: DocId,
    look: usize,
    tags: Arc<Vec<TagInfo>>,
    parents: Arc<HashSet<ObjRef>>,
    neighbors: Arc<Neighbors>,
    truncated: bool,
}

#[derive(Clone, Copy)]
struct Ui {
    doc: Signal<Option<Doc>>,
    /// The report panel's last check.
    report: Signal<Option<Arc<ReportEntry>>>,
    collapsed_cats: Signal<BTreeSet<Category>>,
    expanded_rules: Signal<BTreeSet<Rule>>,
    flash: Signal<Option<Flash>>,
    // Options dialog.
    opt_open: Signal<bool>,
    opt_range: Signal<String>,
    opt_create_report: Signal<bool>,
    opt_show_dialog: Signal<bool>,
    opt_rules: [Signal<bool>; 32],
    // Reading options dialog.
    read_open: Signal<bool>,
    read_lang: Signal<String>,
    read_display_title: Signal<bool>,
    read_nav: Signal<usize>,
    read_layout: Signal<usize>,
    read_mag: Signal<usize>,
    read_percent: Signal<String>,
    read_page: Signal<String>,
    read_fit_window: Signal<bool>,
    read_center_window: Signal<bool>,
    read_full_screen: Signal<bool>,
    read_rtl: Signal<bool>,
    read_hide_menubar: Signal<bool>,
    read_hide_toolbar: Signal<bool>,
    read_hide_ui: Signal<bool>,
    read_error: Signal<String>,
    // Alternate text dialog.
    alt_open: Signal<bool>,
    alt_figures: Signal<Arc<Vec<Figure>>>,
    alt_texts: Signal<Arc<Vec<String>>>,
    alt_decorative: Signal<Arc<Vec<bool>>>,
    alt_index: Signal<usize>,
    alt_text: Signal<String>,
    alt_decorative_box: Signal<bool>,
    alt_error: Signal<String>,
    // Tags panel.
    tag_selected: Signal<Option<ObjRef>>,
    tag_collapsed: Signal<HashSet<ObjRef>>,
    tag_query: Signal<String>,
    tag_kind: Signal<String>,
    tag_title: Signal<String>,
    tag_actual_text: Signal<String>,
    tag_alt: Signal<String>,
    tag_language: Signal<String>,
    tag_summary: Signal<String>,
    tag_scope: Signal<String>,
    tag_error: Signal<String>,
}

thread_local! {
    /// The document the remembered page range was chosen for.
    static RANGE_OF: std::cell::Cell<Option<DocId>> = const { std::cell::Cell::new(None) };
    /// The tag last scrolled to in the tree.
    static TAG_SHOWN: std::cell::Cell<Option<ObjRef>> = const { std::cell::Cell::new(None) };
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
    static SIDEBAR: RefCell<Option<Sidebar>> = const { RefCell::new(None) };
    static SETTINGS: RefCell<CheckSettings> = RefCell::new(CheckSettings::default());
    static TAG_CACHE: RefCell<Option<Arc<TagCache>>> = const { RefCell::new(None) };
    static CONTENT_CACHE: RefCell<Option<ContentCache>> = const { RefCell::new(None) };
}

/// Creates the accessibility signals and records the workspace and sidebar. Call
/// once in the app's root setup.
pub fn init(ws: Workspace, side: Sidebar) {
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    SIDEBAR.with(|slot| *slot.borrow_mut() = Some(side));
    let ui = Ui {
        doc: signal(None),
        report: signal(None),
        collapsed_cats: signal(BTreeSet::new()),
        expanded_rules: signal(BTreeSet::new()),
        flash: signal(None),
        opt_open: signal(false),
        opt_range: signal(String::new()),
        opt_create_report: signal(false),
        opt_show_dialog: signal(true),
        opt_rules: std::array::from_fn(|_| signal(false)),
        read_open: signal(false),
        read_lang: signal(String::new()),
        read_display_title: signal(false),
        read_nav: signal(0usize),
        read_layout: signal(0usize),
        read_mag: signal(0usize),
        read_percent: signal(String::new()),
        read_page: signal("1".to_string()),
        read_fit_window: signal(false),
        read_center_window: signal(false),
        read_full_screen: signal(false),
        read_rtl: signal(false),
        read_hide_menubar: signal(false),
        read_hide_toolbar: signal(false),
        read_hide_ui: signal(false),
        read_error: signal(String::new()),
        alt_open: signal(false),
        alt_figures: signal(Arc::new(Vec::new())),
        alt_texts: signal(Arc::new(Vec::new())),
        alt_decorative: signal(Arc::new(Vec::new())),
        alt_index: signal(0usize),
        alt_text: signal(String::new()),
        alt_decorative_box: signal(false),
        alt_error: signal(String::new()),
        tag_selected: signal(None),
        tag_collapsed: signal(HashSet::new()),
        tag_query: signal(String::new()),
        tag_kind: signal(String::new()),
        tag_title: signal(String::new()),
        tag_actual_text: signal(String::new()),
        tag_alt: signal(String::new()),
        tag_language: signal(String::new()),
        tag_summary: signal(String::new()),
        tag_scope: signal(String::new()),
        tag_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("a11y::init was not called"))
}

/// Drops cached data and dialogs belonging to a closed document.
pub fn forget(doc: DocId) {
    TAG_CACHE.with(|c| {
        if c.borrow().as_ref().is_some_and(|c| c.doc == doc) {
            *c.borrow_mut() = None;
        }
    });
    CONTENT_CACHE.with(|c| {
        if c.borrow().as_ref().is_some_and(|c| c.doc == doc) {
            *c.borrow_mut() = None;
        }
    });
    if let Some(ui) = try_ui() {
        if ui.doc.get_untracked().is_some_and(|d| d.id == doc) {
            untrack(|| {
                for open in [ui.opt_open, ui.read_open, ui.alt_open] {
                    open.set(false);
                }
                ui.doc.set(None);
            });
        }
        if ui.report.get_untracked().is_some_and(|r| r.doc == doc) {
            untrack(|| ui.report.set_always(None));
        }
    }
}

/// Closes document-specific dialogs when the active document changes or closes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(ui) = try_ui() else { return };
        let stale = |doc: Option<Doc>| doc.is_some_and(|d| Some(d.id) != active) || active.is_none();
        if stale(ui.doc.get_untracked()) {
            untrack(|| {
                ui.opt_open.set(false);
                ui.read_open.set(false);
                ui.alt_open.set(false);
                ui.doc.set(None);
            });
        }
        if let Some(flash) = ui.flash.get_untracked()
            && active != Some(flash.doc)
        {
            untrack(|| ui.flash.set(None));
        }
    });
}

/// Read by the page view so a finding's flash repaints.
pub fn flash_tick() {
    if let Some(ui) = try_ui() {
        let _ = ui.flash.get();
    }
}

/// Paints the current accessibility finding's outline on its page.
#[allow(clippy::too_many_arguments)]
pub fn paint_overlay(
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
    let Some(flash) = ui.flash.get_untracked() else { return };
    if flash.doc != doc.id || flash.page != page {
        return;
    }
    let rect = viewer::rotate_rect(flash.rect, info.width, info.height, rotation);
    let x = f32::from(page_bounds.origin.x) + rect[0] * zoom;
    let y = f32::from(page_bounds.origin.y) + rect[1] * zoom;
    let w = ((rect[2] - rect[0]) * zoom).max(4.0);
    let h = ((rect[3] - rect[1]) * zoom).max(4.0);
    let bounds = Bounds::new(ripplet::gpui::point(px(x), px(y)), size(px(w), px(h)));
    window.paint_quad(fill(bounds, Hsla { a: 0.14, ..accent }).border_widths(px(2.)).border_color(accent));
}

// ===========================================================================
// Report JSON and helpers
// ===========================================================================

/// One finding as automation JSON.
fn finding_json(f: &Finding) -> Value {
    json!({
        "message": f.message,
        "page": f.page.map(|p| p + 1),
        "bbox": f.bbox,
        "object": f.object.map(|o| json!({"num": o.num, "generation": o.generation})),
    })
}

/// The full check report as automation JSON.
fn report_json(report: &Report) -> Value {
    let results: Vec<Value> = report
        .results
        .iter()
        .map(|r| {
            json!({
                "id": r.rule.id(),
                "name": r.rule.name(),
                "category": r.rule.category().label(),
                "status": r.status.label(),
                "status_id": status_id(r.status),
                "manual": r.rule.manual(),
                "description": r.rule.description(),
                "findings": r.findings.iter().map(finding_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "passed": report.count(Status::Passed),
        "failed": report.count(Status::Failed),
        "manual": report.count(Status::Manual),
        "skipped": report.count(Status::Skipped),
        "rules": results,
    })
}

fn status_id(status: Status) -> &'static str {
    match status {
        Status::Passed => "passed",
        Status::Failed => "failed",
        Status::Manual => "manual",
        Status::Skipped => "skipped",
    }
}

/// The tags in document order as JSON.
fn tags_json(tags: &[TagInfo]) -> Vec<Value> {
    tags.iter()
        .map(|t| {
            json!({
                "object": {"num": t.object.num, "generation": t.object.generation},
                "parent": t.parent.map(|p| json!({"num": p.num, "generation": p.generation})),
                "depth": t.depth,
                "kind": t.kind,
                "title": t.title,
                "actual_text": t.actual_text,
                "alt": t.alt,
                "language": t.language,
                "summary": t.summary,
                "scope": t.scope,
                "page": t.page.map(|p| p + 1),
            })
        })
        .collect()
}

/// Human summary of a check, for a toast.
fn report_summary(report: &Report) -> String {
    let failed = report.count(Status::Failed);
    let manual = report.count(Status::Manual);
    let skipped = report.count(Status::Skipped);
    if failed == 0 && manual == 0 && skipped == 0 {
        "The checker found no problems in this document.".to_string()
    } else if failed == 1 {
        "The checker found 1 problem which may prevent the document from being fully accessible.".to_string()
    } else if failed > 1 {
        format!(
            "The checker found {failed} problems which may prevent the document from being fully accessible."
        )
    } else if manual > 0 {
        format!("Needs manual check: {manual}")
    } else {
        format!("Skipped: {skipped}")
    }
}

/// Whether the document can be read for accessibility checks.
fn check_document(doc: Doc) -> Result<(), String> {
    let editable = with_document(doc.id, |d| d.editable()).unwrap_or(false);
    if editable {
        Ok(())
    } else {
        Err("This document can't be checked: it couldn't be read for editing".to_string())
    }
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// Builds the engine options from UI settings and the shown document's pages.
/// The remembered settings. The pages are those of the document they were
/// chosen for, and mean nothing in another.
fn settings_for(doc: Doc) -> CheckSettings {
    let mut settings = SETTINGS.with(|s| s.borrow().clone());
    if RANGE_OF.get() != Some(doc.id) {
        settings.range = String::new();
    }
    settings
}

fn options_from_settings(doc: Doc, settings: &CheckSettings) -> Result<Options, String> {
    let pages = if settings.range.trim().is_empty() {
        None
    } else {
        let list = doc.pages.get_untracked();
        Some(doc::parse_page_range_text(&list, &settings.range)?)
    };
    Ok(Options { rules: settings.rules.clone(), pages })
}

/// What a finished check should do with its report.
#[derive(Clone)]
enum CheckMode {
    Panel,
    Report { path: Option<PathBuf> },
}

/// Runs the engine check off the UI thread and finishes on the UI thread.
fn start_check(ws: Workspace, doc: Doc, options: Options, mode: CheckMode) -> CommandResult {
    check_document(doc)?;
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let checked = (options.rules.clone(), options.pages.clone());
    let name_work = name.clone();
    let name_finish = name.clone();
    let look = doc.look.get_untracked();
    let (y, m, d) = with_session(|s| s.today());
    let date = format!("{y:04}-{m:02}-{d:02}");
    let date_finish = date.clone();
    let slot: Arc<Mutex<Option<Report>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let doc_id = doc.id;
    let report_path = match &mode {
        CheckMode::Panel => None,
        CheckMode::Report { path } => Some(path.clone()),
    };
    jobs::run(
        "Checking accessibility…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.05);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name_work, None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.2);
            let report = session.get(id).and_then(|d| d.accessibility_check(&options)).ok_or_else(|| {
                "This document can't be checked: it couldn't be read for editing".to_string()
            })?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.95);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
            ctx.progress(1.0);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(report) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Err("The accessibility check returned no report".to_string());
            };
            let doc = ws.docs.with_untracked(|docs| docs.iter().find(|d| d.id == doc_id).copied());
            if let Some(ui) = try_ui() {
                untrack(|| {
                    if doc.is_some() {
                        ui.doc.set(doc);
                        ui.report.set_always(Some(Arc::new(ReportEntry {
                            doc: doc_id,
                            look,
                            options: checked.clone(),
                            report: report.clone(),
                        })));
                    }
                });
                if doc.is_some()
                    && !command::from_automation()
                    && let Some(side) = SIDEBAR.with(|slot| *slot.borrow())
                {
                    side.panel.set(Some(sidebar::A11Y));
                }
            }
            if !command::from_automation() {
                let summary = report_summary(&report);
                if report.count(Status::Failed) > 0 {
                    toast::error(summary);
                } else {
                    toast::info(summary);
                }
            }
            let mut value = report_json(&report);
            let report_mode = report_path.is_some();
            if report_mode {
                let html = engine_report_html(&report, &name_finish, &date_finish);
                let path = report_path.flatten();
                if let Some(path) = path {
                    write_report(&path, &html)?;
                    value["report_path"] = json!(path.display().to_string());
                    value["report_bytes"] = json!(html.len());
                } else if command::from_automation() {
                    value["report_bytes"] = json!(html.len());
                    value["html"] = json!(html);
                } else {
                    spawn_local(async move {
                        let dir = doc
                            .and_then(|d| d.path.get_untracked())
                            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                            .unwrap_or_else(|| PathBuf::from("."));
                        let file = report_file_name(&name);
                        if let Some(path) = dialogs::save(dir, Some(&file)).await {
                            match write_report(&path, &html) {
                                Ok(()) => {
                                    toast::success(format!("Saved {}", path.display()));
                                }
                                Err(e) => {
                                    toast::error(e);
                                }
                            }
                        }
                    })
                    .detach();
                    value["prompted"] = json!(true);
                }
            }
            Ok(value)
        },
    )
}

fn engine_report_html(report: &Report, name: &str, date: &str) -> String {
    pdfcraft_engine::a11y::report_html(report, name, date, "en", &pdfcraft_engine::a11y::in_english)
}

fn report_file_name(doc_name: &str) -> String {
    let stem = doc_name.trim_end_matches(".pdf").trim_end_matches(".PDF").to_string();
    format!("{stem} Accessibility Report.html")
}

fn write_report(path: &std::path::Path, html: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
    }
    crate::doc::write_atomically(path, html.as_bytes())
}

// ===========================================================================
// Sidebar panels
// ===========================================================================

/// The Accessibility Checker panel.
pub fn panel(doc: Doc) -> Component {
    component(move || {
        let ui = ui();
        move |_, _| {
            let t = use_theme();
            let report = ui.report.get();
            let entry = report.filter(|r| r.doc == doc.id);
            let stale = entry.as_ref().is_some_and(|e| e.look != doc.look.get());
            let body: AnyElement = match entry {
                None => div()
                    .id("a11y-no-report")
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_4()
                    .child(
                        div()
                            .text_size(t.scaled(13.))
                            .text_color(t.muted)
                            .text_center()
                            .child("This document hasn't been checked yet."),
                    )
                    .child(
                        button("a11y-start-check", "Check for accessibility…", Variant::Primary)
                            .on_click(|_, _, _| command::trigger("a11y.check", Args::new())),
                    )
                    .into_any_element(),
                Some(entry) => report_body(doc, ui, &entry.report, stale).into_any_element(),
            };
            sidebar::panel_frame(sidebar::A11Y, None, body)
        }
    })
    .key(("a11y-panel", doc.id.0 as usize))
}

fn report_body(doc: Doc, ui: Ui, report: &Report, stale: bool) -> impl IntoElement {
    let t = use_theme();
    let failed = report.count(Status::Failed);
    let manual = report.count(Status::Manual);
    let skipped = report.count(Status::Skipped);
    let summary = if failed == 0 && manual == 0 && skipped == 0 {
        "No issues found".to_string()
    } else if failed == 1 {
        "1 issue".to_string()
    } else if failed > 1 {
        format!("{failed} issues")
    } else if manual > 0 {
        format!("Needs manual check: {manual}")
    } else {
        format!("Skipped: {skipped}")
    };
    let mut rows: Vec<AnyElement> = Vec::new();
    let collapsed = ui.collapsed_cats.get();
    let expanded = ui.expanded_rules.get();
    for (ci, category) in Category::ALL.into_iter().enumerate() {
        let rules: Vec<_> = report.in_category(category).collect();
        let issues = rules.iter().filter(|r| r.status == Status::Failed).count();
        let open = !collapsed.contains(&category);
        let label = if issues == 0 {
            category.label().to_string()
        } else {
            format!("{} ({issues})", category.label())
        };
        let collapse_now = collapsed.clone();
        rows.push(
            div()
                .id(("a11y-cat", ci))
                .debug_selector(move || format!("a11y-category-{ci}"))
                .role(ripplet::gpui::Role::ListItem)
                .aria_label(format!("{category:?}"))
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .cursor_pointer()
                .rounded_sm()
                .hover(move |s| s.bg(t.border.opacity(0.4)))
                .on_click(move |_, _, _| {
                    let mut set = collapse_now.clone();
                    if !set.remove(&category) {
                        set.insert(category);
                    }
                    ui.collapsed_cats.set(set);
                })
                .child(
                    icon(if open { Icon::ChevronDown } else { Icon::ChevronRight })
                        .size(px(12.))
                        .text_color(t.muted),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(t.scaled(11.))
                        .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                        .text_color(if issues > 0 { t.danger } else { t.muted })
                        .child(label),
                )
                .into_any_element(),
        );
        if !open {
            continue;
        }
        for result in rules {
            let rule = result.rule;
            let findings = result.findings.len();
            let expanded_now = expanded.contains(&rule);
            let rule_color = match result.status {
                Status::Passed => t.muted,
                Status::Failed => t.danger,
                Status::Manual => t.accent,
                Status::Skipped => t.muted.opacity(0.7),
            };
            let status_text = result.status.label();
            let mut row_children: Vec<AnyElement> = Vec::new();
            row_children.push(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(t.scaled(12.))
                    .text_color(rule_color)
                    .child(rule.name().to_string())
                    .into_any_element(),
            );
            row_children.push(
                div()
                    .text_size(t.scaled(10.))
                    .text_color(t.muted)
                    .child(format!(
                        "{status_text}{}",
                        if findings > 0 { format!(" ({findings})") } else { String::new() }
                    ))
                    .into_any_element(),
            );
            let mut rule_row = div()
                .id(("a11y-rule", rule as usize))
                .debug_selector(move || format!("a11y-rule-{}", rule.id()))
                .role(ripplet::gpui::Role::ListItem)
                .aria_label(rule.id())
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                .flex()
                .items_center()
                .gap_1()
                .pl(px(18.))
                .pr_2()
                .py_0p5()
                .rounded_sm()
                .when(findings > 0, |d| d.cursor_pointer().hover(move |s| s.bg(t.border.opacity(0.35))))
                .children(row_children);
            if findings > 0 {
                rule_row = rule_row.on_click(move |_, _, _| {
                    let mut set = ui.expanded_rules.get_untracked();
                    if !set.remove(&rule) {
                        set.insert(rule);
                    }
                    ui.expanded_rules.set(set);
                });
            }
            rows.push(rule_row.into_any_element());
            if expanded_now && let Some(result) = report.result(rule) {
                for (fi, finding) in result.findings.iter().enumerate() {
                    let page = finding.page;
                    let bbox = finding.bbox;
                    let object = finding.object;
                    let text = format!(
                        "{}{}",
                        if let Some(p) = page { format!("p.{} · ", p + 1) } else { String::new() },
                        finding.message
                    );
                    rows.push(
                        div()
                            .id(("a11y-finding", rule as usize * 10_000 + fi))
                            .debug_selector(move || format!("a11y-finding-{}-{fi}", rule.id()))
                            .role(ripplet::gpui::Role::ListItem)
                            .aria_label(text.clone())
                            .focusable()
                            .tab_stop(true)
                            .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                            .flex()
                            .items_start()
                            .gap_2()
                            .pl(px(28.))
                            .pr_2()
                            .py_1()
                            .cursor_pointer()
                            .rounded_sm()
                            .hover(move |s| s.bg(t.border.opacity(0.35)))
                            .on_click(move |_, _, _| jump_to_finding(doc, page, bbox, object))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(t.scaled(11.))
                                    .text_color(t.text)
                                    .child(text),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
    }
    let buttons = div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .border_b_1()
        .border_color(t.border)
        .child(
            button("a11y-recheck", "Check again", Variant::Ghost)
                .text_size(t.scaled(11.))
                .on_click(move |_, _, _| command::trigger("a11y.quick_check", Args::new())),
        )
        .child(
            button("a11y-report-button", "Report", Variant::Ghost)
                .text_size(t.scaled(11.))
                .on_click(move |_, _, _| command::trigger("a11y.report", Args::new())),
        )
        .child(
            button("a11y-options-button", "Options…", Variant::Ghost)
                .text_size(t.scaled(11.))
                .on_click(move |_, _, _| command::trigger("a11y.options", Args::new())),
        );
    div()
        .size_full()
        .flex()
        .flex_col()
        .min_h_0()
        .child(
            div()
                .flex_none()
                .px_2()
                .pt_2()
                .pb_1()
                .flex()
                .items_center()
                .gap_2()
                .text_size(t.scaled(12.))
                .text_color(t.text)
                .child(summary)
                .when(stale, |d| {
                    d.child(
                        div()
                            .text_size(t.scaled(10.))
                            .text_color(t.muted)
                            .child("Document changed since this check"),
                    )
                }),
        )
        .child(buttons)
        .child(div().id("a11y-report-scroll").flex_1().min_h_0().overflow_y_scroll().py_1().children(rows))
}

/// Turns to a finding's page and marks its box, or selects its tag in the Tags panel.
fn jump_to_finding(doc: Doc, page: Option<usize>, bbox: Option<[f64; 4]>, object: Option<ObjRef>) {
    let ui = ui();
    let mut rect = None;
    if let Some(page) = page
        && let Some(info) = doc.pages.with_untracked(|p| p.get(page).cloned())
    {
        if let Some(bbox) = bbox {
            let a = info.user_to_view(bbox[0] as f32, bbox[1] as f32);
            let b = info.user_to_view(bbox[2] as f32, bbox[3] as f32);
            let r = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
            viewer::reveal(doc, page, r);
            rect = Some(r);
        } else {
            viewer::show_page(doc, page);
        }
    }
    if let Some(object) = object {
        if let Some(side) = SIDEBAR.with(|slot| *slot.borrow()) {
            side.panel.set(Some(sidebar::TAGS));
        }
        // In sight: a tag above it may be folded, or the list elsewhere.
        let tags = tags_for(doc).tags.clone();
        let parent = |of: ObjRef| tags.iter().find(|t| t.object == of).and_then(|t| t.parent);
        let mut above = parent(object);
        let mut folded = ui.tag_collapsed.get_untracked();
        for _ in 0..=256 {
            let Some(tag) = above else { break };
            folded.remove(&tag);
            above = parent(tag);
        }
        ui.tag_query.set(String::new());
        ui.tag_collapsed.set(folded);
        ui.tag_selected.set(Some(object));
        TAG_SHOWN.set(None);
    }
    match page.zip(rect) {
        Some((page, rect)) => flash(doc, page, rect),
        None => ui.flash.set(None),
    }
}

/// Outlines a place on a page for a few seconds.
pub fn flash(doc: Doc, page: usize, rect: [f32; 4]) {
    let Some(ui) = try_ui() else { return };
    let flash = Some(Flash { doc: doc.id, page, rect });
    ui.flash.set(flash);
    spawn_local(async move {
        sleep(std::time::Duration::from_secs(5)).await;
        if ui.flash.is_alive() && ui.flash.get_untracked() == flash {
            ui.flash.set(None);
        }
    })
    .detach();
}

// ===========================================================================
// Tags panel
// ===========================================================================

/// The document's structure tags, cached per edit generation.
fn tags_for(doc: Doc) -> Arc<TagCache> {
    let look = doc.look.get();
    if let Some(cache) = TAG_CACHE.with(|c| c.borrow().clone())
        && cache.doc == doc.id
        && cache.look == look
    {
        return cache;
    }
    let listing = with_document(doc.id, |d| d.tag_listing())
        .unwrap_or(pdfcraft_engine::a11y::Listing { items: Vec::new(), truncated: false });
    let parents: HashSet<ObjRef> = listing.items.iter().filter_map(|t| t.parent).collect();
    let mut neighbors: Neighbors = HashMap::new();
    let mut last_by_parent: HashMap<ObjRef, ObjRef> = HashMap::new();
    for tag in &listing.items {
        if let Some(parent) = tag.parent {
            let previous = last_by_parent.get(&parent).copied();
            neighbors.entry(tag.object).or_insert((None, None)).0 = previous;
            if let Some(prev) = previous {
                neighbors.entry(prev).or_insert((None, None)).1 = Some(tag.object);
            }
            last_by_parent.insert(parent, tag.object);
        }
    }
    let cache = Arc::new(TagCache {
        doc: doc.id,
        look,
        tags: Arc::new(listing.items),
        parents: Arc::new(parents),
        neighbors: Arc::new(neighbors),
        truncated: listing.truncated,
    });
    TAG_CACHE.with(|c| *c.borrow_mut() = Some(cache.clone()));
    cache
}

/// The selected tag's marked content, cached per edit generation and tag.
fn content_for(doc: Doc, object: ObjRef) -> Arc<Vec<TagContentItem>> {
    let look = doc.look.get();
    let hit = CONTENT_CACHE.with(|c| {
        let borrowed = c.borrow();
        borrowed
            .as_ref()
            .filter(|cache| cache.doc == doc.id && cache.look == look && cache.object == object)
            .map(|cache| cache.content.clone())
    });
    if let Some(content) = hit {
        return content;
    }
    let content =
        Arc::new(with_document(doc.id, |d| d.tag_content(object).unwrap_or_default()).unwrap_or_default());
    CONTENT_CACHE.with(|c| {
        *c.borrow_mut() = Some(ContentCache { doc: doc.id, look, object, content: content.clone() });
    });
    content
}

/// The structure tags panel.
pub fn tags_panel(doc: Doc) -> Component {
    component(move || {
        let ui = ui();
        let list_state = ListHandle::new();
        // The tag the property fields were filled from.
        let filled = std::rc::Rc::new(RefCell::new(None::<(ObjRef, TagDraft)>));
        // Keep the property fields in step with the selection and the document state.
        effect(move || {
            // The selection is shared: while another document's panel is being
            // swapped in, both would go on putting their own tag there.
            let front = WORKSPACE.with(|w| *w.borrow()).and_then(|ws| ws.active.get());
            if front != Some(doc.id) {
                return;
            }
            let _look = doc.look.get();
            let selected = ui.tag_selected.get();
            let cache = tags_for(doc);
            let found = selected.and_then(|o| cache.tags.iter().find(|t| t.object == o));
            // What was typed for another tag, or before an undo, isn't lost.
            let typed = untrack(|| TagDraft {
                kind: ui.tag_kind.get(),
                title: ui.tag_title.get(),
                actual_text: ui.tag_actual_text.get(),
                alt: ui.tag_alt.get(),
                language: ui.tag_language.get(),
                summary: ui.tag_summary.get(),
                scope: ui.tag_scope.get(),
            });
            let before = filled.replace(found.map(|tag| (tag.object, TagDraft::from_tag(tag))));
            if let Some((object, old)) = before.filter(|(_, old)| *old != typed) {
                if selected == Some(object) && found.is_some() {
                    return;
                }
                let tag = cache.tags.iter().find(|t| t.object == object);
                let edit = tag.filter(|tag| TagDraft::from_tag(tag) == old).and_then(|tag| typed.edit(tag));
                if let Some(edit) = edit.filter(|_| !typed.kind.trim().is_empty()) {
                    match untrack(|| doc.apply(edit)) {
                        Ok(()) => _ = toast::success("The changed tag properties were saved"),
                        Err(e) => _ = toast::error(e),
                    }
                }
            }
            if let Some(tag) = found {
                let draft = TagDraft::from_tag(tag);
                untrack(|| {
                    ui.tag_kind.set(draft.kind);
                    ui.tag_title.set(draft.title);
                    ui.tag_actual_text.set(draft.actual_text);
                    ui.tag_alt.set(draft.alt);
                    ui.tag_language.set(draft.language);
                    ui.tag_summary.set(draft.summary);
                    ui.tag_scope.set(draft.scope);
                    ui.tag_error.set(String::new());
                });
            } else if let Some(first) = cache.tags.first() {
                untrack(|| ui.tag_selected.set(Some(first.object)));
            } else if selected.is_some() {
                // Only when it changes: this effect reads `tag_selected`, and
                // every `set` notifies, so clearing an empty selection would
                // re-run it forever (a document with no tags froze the app).
                untrack(|| ui.tag_selected.set(None));
            }
        });
        let rows = derived(move || {
            let cache = tags_for(doc);
            let query = ui.tag_query.get().trim().to_lowercase();
            let collapsed = ui.tag_collapsed.get();
            visible_tags(&cache.tags, &query, &collapsed).into_iter().cloned().collect::<Vec<TagInfo>>()
        });
        move |window, _| {
            let t = use_theme();
            let cache = tags_for(doc);
            let tags = cache.tags.clone();
            let selected = ui.tag_selected.get();
            if TAG_SHOWN.replace(selected) != selected
                && let Some(at) = rows.with(|r| r.iter().position(|t| Some(t.object) == selected))
            {
                list_state.scroll_to_reveal(at);
            }
            let editable = doc.read_only.get().is_none();
            let count = rows.with(|r| r.len());
            let collapsed_set = ui.tag_collapsed.get_untracked();
            let parents = cache.parents.clone();
            let neighbors = cache.neighbors.clone();
            let list = variable_list(rows, &list_state, move |i, tag: &TagInfo| {
                let obj = tag.object;
                let is_sel = selected == Some(obj);
                let has_children = parents.contains(&obj);
                let is_collapsed = collapsed_set.contains(&obj);
                let title = tag.title.as_deref().filter(|s| !s.is_empty()).unwrap_or(&tag.kind).to_string();
                let label = format!("{title} · {}", obj.num);
                div()
                    .id(("tag-row", i))
                    .debug_selector(move || format!("tag-row-{}", obj.num))
                    .role(ripplet::gpui::Role::ListItem)
                    .aria_label(label.clone())
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl(px(4. + tag.depth as f32 * 12.))
                    .pr_2()
                    .py_1()
                    .cursor_pointer()
                    .rounded_sm()
                    .when(is_sel, |d| d.bg(t.accent.opacity(0.18)))
                    .when(!is_sel, |d| d.hover(move |s| s.bg(t.border.opacity(0.35))))
                    .on_click(move |_, _, _| ui.tag_selected.set(Some(obj)))
                    .child(
                        div()
                            .id(("tag-toggle", i))
                            .size(px(14.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(t.muted)
                            .when(has_children, |d| {
                                d.cursor_pointer().on_click(
                                    move |event: &ripplet::gpui::ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        let _ = event;
                                        let mut set = ui.tag_collapsed.get_untracked();
                                        if !set.remove(&obj) {
                                            set.insert(obj);
                                        }
                                        ui.tag_collapsed.set(set);
                                    },
                                )
                            })
                            .child(
                                icon(if !has_children {
                                    Icon::Minus
                                } else if is_collapsed {
                                    Icon::ChevronRight
                                } else {
                                    Icon::ChevronDown
                                })
                                .size(px(10.))
                                .text_color(if has_children {
                                    t.muted
                                } else {
                                    t.muted.opacity(0.)
                                }),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.scaled(12.))
                            .text_color(if is_sel { t.text } else { t.muted })
                            .child(label),
                    )
            });
            let _ = count;
            let body =
                if tags.is_empty() {
                    div()
                        .id("tags-empty")
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .text_center()
                        .child("This document has no editable structure tags")
                        .into_any_element()
                } else {
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .min_h_0()
                        .child(
                            div().p_2().flex_none().border_b_1().border_color(t.border).child(
                                text_input(ui.tag_query)
                                    .key("tags-search")
                                    .text_size(t.scaled(12.))
                                    .placeholder("Find a tag"),
                            ),
                        )
                        .child(div().text_size(t.scaled(10.)).text_color(t.muted).px_2().py_1().child(
                            format!("{count} tags{}", if cache.truncated { " (truncated)" } else { "" }),
                        ))
                        .child(div().flex_1().min_h_0().overflow_hidden().child(list.size_full()))
                        .child(
                            div()
                                .id("tags-properties")
                                .flex_none()
                                .max_h(px(320.))
                                .overflow_y_scroll()
                                .border_t_1()
                                .border_color(t.border)
                                .p_2()
                                .child(tag_properties(doc, ui, &tags, &neighbors, selected, editable)),
                        )
                        .into_any_element()
                };
            let _ = window;
            sidebar::panel_frame(sidebar::TAGS, None, body)
        }
    })
    .key(("tags-panel", doc.id.0 as usize))
}

fn visible_tags<'a>(tags: &'a [TagInfo], query: &str, collapsed: &HashSet<ObjRef>) -> Vec<&'a TagInfo> {
    if query.is_empty() {
        let mut hidden_after: Option<usize> = None;
        return tags
            .iter()
            .filter(|tag| {
                if hidden_after.is_some_and(|level| tag.depth > level) {
                    return false;
                }
                hidden_after = collapsed.contains(&tag.object).then_some(tag.depth);
                true
            })
            .collect();
    }
    let by_object: HashMap<ObjRef, &TagInfo> = tags.iter().map(|tag| (tag.object, tag)).collect();
    let mut show = HashSet::new();
    for tag in tags.iter().filter(|tag| {
        tag.kind.to_lowercase().contains(query)
            || tag.title.as_ref().is_some_and(|v| v.to_lowercase().contains(query))
    }) {
        let mut next = Some(tag.object);
        for _ in 0..=256 {
            let Some(object) = next.filter(|o| show.insert(*o)) else { break };
            next = by_object.get(&object).and_then(|t| t.parent);
        }
    }
    tags.iter().filter(|tag| show.contains(&tag.object)).collect()
}

/// The selected tag's properties and actions.
fn tag_properties(
    doc: Doc,
    ui: Ui,
    tags: &[TagInfo],
    neighbors: &Neighbors,
    selected: Option<ObjRef>,
    editable: bool,
) -> AnyElement {
    let t = use_theme();
    let Some(tag) = selected.and_then(|o| tags.iter().find(|t| t.object == o)).cloned() else {
        return div()
            .text_size(t.scaled(12.))
            .text_color(t.muted)
            .child("Select a tag to edit its properties")
            .into_any_element();
    };
    let draft = TagDraft {
        kind: ui.tag_kind.get(),
        title: ui.tag_title.get(),
        actual_text: ui.tag_actual_text.get(),
        alt: ui.tag_alt.get(),
        language: ui.tag_language.get(),
        summary: ui.tag_summary.get(),
        scope: ui.tag_scope.get(),
    };
    let edit = draft.edit(&tag);
    let dirty = edit.is_some();
    let (before, after) = neighbors.get(&tag.object).copied().unwrap_or((None, None));
    let field = |label: &'static str, key: &'static str, signal: Signal<String>| {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(86.)).flex_none().text_size(t.scaled(11.)).text_color(t.muted).child(label))
            .child(
                div().flex_1().min_w_0().child(
                    text_input(signal)
                        .aria_label(label)
                        .key(SharedString::from(format!("tag-field-{key}")))
                        .text_size(t.scaled(12.)),
                ),
            )
    };
    let content = content_for(doc, tag.object);
    let content_rows: Vec<AnyElement> = content
        .iter()
        .take(60)
        .map(|item| {
            let page = item.page;
            let label = match (item.page, item.text.trim()) {
                (Some(p), text) if !text.is_empty() => {
                    format!("MCID {} · page {} · {text}", item.mcid, p + 1)
                }
                (Some(p), _) => format!("MCID {} · page {}", item.mcid, p + 1),
                (_, text) if !text.is_empty() => format!("MCID {} · {text}", item.mcid),
                _ => format!("MCID {}", item.mcid),
            };
            div()
                .id(("tag-content", item.mcid as usize))
                .text_size(t.scaled(11.))
                .text_color(if page.is_some() { t.text } else { t.muted })
                .when_some(page, |d, p| d.cursor_pointer().on_click(move |_, _, _| viewer::show_page(doc, p)))
                .child(label)
                .into_any_element()
        })
        .collect();
    let obj = tag.object;
    let revert_tag = tag.clone();
    let mut box_el = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child(format!("{} {} R", obj.num, obj.generation)),
                )
                .when_some(tag.page, |d, p| {
                    d.child(
                        button("tag-goto-page", format!("Go to page {}", p + 1), Variant::Ghost)
                            .text_size(t.scaled(11.))
                            .on_click(move |_, _, _| viewer::show_page(doc, p)),
                    )
                }),
        )
        .child(field("Tag type", "kind", ui.tag_kind))
        .child(field("Title", "title", ui.tag_title))
        .child(field("Actual text", "actual", ui.tag_actual_text))
        .child(field("Alternate text", "alt", ui.tag_alt))
        .child(field("Language", "language", ui.tag_language))
        .child(field("Table summary", "summary", ui.tag_summary))
        .child(field("Header scope", "scope", ui.tag_scope));
    let error = ui.tag_error.get();
    if !error.is_empty() {
        box_el = box_el.child(div().text_size(t.scaled(11.)).text_color(t.danger).child(error));
    }
    box_el = box_el.child(
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .child(
                button("tag-save", "Save tag properties", Variant::Primary)
                    .text_size(t.scaled(11.))
                    .when(!editable || draft.kind.trim().is_empty() || !dirty, |d| d.opacity(0.5))
                    .on_click(move |_, _, _| {
                        if editable
                            && !draft.kind.trim().is_empty()
                            && let Some(edit) = draft.edit(&tag)
                        {
                            match doc.apply(edit) {
                                Ok(()) => {
                                    toast::success("Tag properties saved");
                                }
                                Err(e) => ui.tag_error.set(e),
                            }
                        }
                    }),
            )
            .child(
                button("tag-revert", "Revert", Variant::Ghost)
                    .text_size(t.scaled(11.))
                    .when(!dirty, |d| d.opacity(0.5))
                    .on_click(move |_, _, _| {
                        let fresh = TagDraft::from_tag(&revert_tag);
                        ui.tag_kind.set(fresh.kind);
                        ui.tag_title.set(fresh.title);
                        ui.tag_actual_text.set(fresh.actual_text);
                        ui.tag_alt.set(fresh.alt);
                        ui.tag_language.set(fresh.language);
                        ui.tag_summary.set(fresh.summary);
                        ui.tag_scope.set(fresh.scope);
                        ui.tag_error.set(String::new());
                    }),
            )
            .child(
                button("tag-move-earlier", "Earlier", Variant::Ghost)
                    .text_size(t.scaled(11.))
                    .when(!editable || dirty || before.is_none(), |d| d.opacity(0.5))
                    .on_click(move |_, _, _| {
                        if editable
                            && !dirty
                            && let Some(anchor) = before
                        {
                            let edit = Edit::MoveTag { object: obj, anchor, placement: TagPlacement::Before };
                            if let Err(e) = doc.apply(edit) {
                                ui.tag_error.set(e);
                            }
                        }
                    }),
            )
            .child(
                button("tag-move-later", "Later", Variant::Ghost)
                    .text_size(t.scaled(11.))
                    .when(!editable || dirty || after.is_none(), |d| d.opacity(0.5))
                    .on_click(move |_, _, _| {
                        if editable
                            && !dirty
                            && let Some(anchor) = after
                        {
                            let edit = Edit::MoveTag { object: obj, anchor, placement: TagPlacement::After };
                            if let Err(e) = doc.apply(edit) {
                                ui.tag_error.set(e);
                            }
                        }
                    }),
            )
            .child(
                button("tag-artifact", "Mark as artifact", Variant::Ghost)
                    .text_size(t.scaled(11.))
                    .when(!editable || dirty, |d| d.opacity(0.5))
                    .on_click(move |_, _, _| {
                        if editable
                            && !dirty
                            && let Err(e) = doc.apply(Edit::MarkTagArtifact { object: obj })
                        {
                            ui.tag_error.set(e);
                        }
                    }),
            ),
    );
    box_el = box_el.child(
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(t.scaled(11.))
                    .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                    .text_color(t.muted)
                    .child(format!("Marked content ({})", content.len())),
            )
            .children(content_rows),
    );
    box_el.into_any_element()
}

// ===========================================================================
// Dialogs
// ===========================================================================

/// The app's accessibility dialogs.
pub fn dialogs() -> AnyElement {
    if try_ui().is_none() {
        return div().into_any_element();
    }
    let ui = ui();
    div()
        .child(crate::view::dialog(ui.opt_open, "Accessibility Checker Options", move || options_body(ui)))
        .child(crate::view::dialog(ui.read_open, "Reading Options", move || reading_body(ui)))
        .child(crate::view::dialog(ui.alt_open, "Set Alternate Text", move || alt_body(ui)))
        .into_any_element()
}

fn open_options(doc: Doc) {
    let ui = ui();
    let settings = settings_for(doc);
    let _ = doc;
    batch(|| {
        ui.opt_range.set(settings.range);
        ui.opt_create_report.set(settings.create_report);
        ui.opt_show_dialog.set(settings.show_dialog);
        for (i, signal) in ui.opt_rules.iter().enumerate() {
            let on = Rule::ALL.get(i).is_some_and(|r| settings.rules.contains(r));
            signal.set(on);
        }
        ui.opt_open.set(true);
    });
}

fn options_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let mut rows: Vec<AnyElement> = Vec::new();
    for category in Category::ALL {
        rows.push(
            div()
                .pt_2()
                .text_size(t.scaled(11.))
                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                .text_color(t.muted)
                .child(category.label())
                .into_any_element(),
        );
        for rule in Rule::ALL.into_iter().filter(|r| r.category() == category) {
            let Some(index) = Rule::ALL.iter().position(|r| *r == rule) else { continue };
            rows.push(
                div()
                    .id(("a11y-opt-rule", index))
                    .debug_selector(move || format!("a11y-opt-{}", rule.id()))
                    .py_0p5()
                    .child(
                        checkbox(
                            SharedString::from(format!("a11y-opt-check-{}", rule.id())),
                            ui.opt_rules[index],
                            rule.description().to_string(),
                        )
                        .text_size(t.scaled(12.)),
                    )
                    .into_any_element(),
            );
        }
    }
    div()
        .w(px(560.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Choose the rules to check and the pages to inspect."),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(110.)).text_size(t.scaled(12.)).text_color(t.muted).child("Page range"))
                .child(
                    div().flex_1().child(
                        text_input(ui.opt_range)
                            .key("a11y-opt-range")
                            .text_size(t.scaled(12.))
                            .placeholder("all, 1-3, 5, even, odd"),
                    ),
                ),
        )
        .child(checkbox("a11y-opt-report", ui.opt_create_report, "Create accessibility report"))
        .child(checkbox("a11y-opt-show", ui.opt_show_dialog, "Show this dialog when the checker starts"))
        .child(
            div()
                .id("a11y-opt-rules")
                .max_h(px(360.))
                .overflow_y_scroll()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .children(rows),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("a11y-opt-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.opt_open.set(false)),
                )
                .child(
                    button("a11y-opt-start", "Start Checking", Variant::Primary)
                        .on_click(move |_, _, _| start_from_options(ui)),
                ),
        )
}

fn settings_from_ui(ui: Ui) -> CheckSettings {
    let rules = Rule::ALL
        .into_iter()
        .enumerate()
        .filter(|(i, _)| ui.opt_rules[*i].get_untracked())
        .map(|(_, r)| r)
        .collect();
    CheckSettings {
        rules,
        range: ui.opt_range.get(),
        create_report: ui.opt_create_report.get(),
        show_dialog: ui.opt_show_dialog.get(),
    }
}

fn start_from_options(ui: Ui) {
    let settings = settings_from_ui(ui);
    SETTINGS.with(|s| *s.borrow_mut() = settings.clone());
    let Some(doc) = ui.doc.get_untracked().or_else(|| WORKSPACE.with(|w| w.borrow().and_then(|ws| ws.doc())))
    else {
        ui.opt_open.set(false);
        return;
    };
    RANGE_OF.set(Some(doc.id));
    let options = match options_from_settings(doc, &settings) {
        Ok(o) => o,
        Err(e) => {
            toast::error(e);
            return;
        }
    };
    ui.opt_open.set(false);
    let ws = match WORKSPACE.with(|slot| *slot.borrow()) {
        Some(ws) => ws,
        None => return,
    };
    let mode = if settings.create_report { CheckMode::Report { path: None } } else { CheckMode::Panel };
    if let Err(e) = start_check(ws, doc, options, mode) {
        toast::error(e);
    }
}

// ===========================================================================
// Reading options
// ===========================================================================

const NAVIGATIONS: [&str; 5] = ["Page only", "Bookmarks", "Pages", "Attachments", "Layers"];
const LAYOUTS: [&str; 7] = [
    "Default",
    "Single page",
    "Single page continuous",
    "Two-page",
    "Two-page continuous",
    "Two-page with cover",
    "Two-page continuous with cover",
];
const MAGNIFICATIONS: [&str; 7] =
    ["Default", "Actual size", "Fit page", "Fit width", "Fit height", "Fit visible", "Percent"];

fn nav_index(n: pdfcraft_engine::Navigation) -> usize {
    use pdfcraft_engine::Navigation as N;
    match n {
        N::PageOnly => 0,
        N::Bookmarks => 1,
        N::Pages => 2,
        N::Attachments => 3,
        N::Layers => 4,
    }
}

fn nav_from_index(i: usize) -> pdfcraft_engine::Navigation {
    use pdfcraft_engine::Navigation as N;
    match i {
        1 => N::Bookmarks,
        2 => N::Pages,
        3 => N::Attachments,
        4 => N::Layers,
        _ => N::PageOnly,
    }
}

fn layout_index(l: pdfcraft_engine::InitialLayout) -> usize {
    use pdfcraft_engine::InitialLayout as L;
    match l {
        L::Default => 0,
        L::SinglePage => 1,
        L::SinglePageContinuous => 2,
        L::TwoUp => 3,
        L::TwoUpContinuous => 4,
        L::TwoUpCoverPage => 5,
        L::TwoUpContinuousCoverPage => 6,
    }
}

fn layout_from_index(i: usize) -> pdfcraft_engine::InitialLayout {
    use pdfcraft_engine::InitialLayout as L;
    match i {
        1 => L::SinglePage,
        2 => L::SinglePageContinuous,
        3 => L::TwoUp,
        4 => L::TwoUpContinuous,
        5 => L::TwoUpCoverPage,
        6 => L::TwoUpContinuousCoverPage,
        _ => L::Default,
    }
}

fn mag_index(m: pdfcraft_engine::Magnification) -> usize {
    use pdfcraft_engine::Magnification as M;
    match m {
        M::Default => 0,
        M::ActualSize => 1,
        M::FitPage => 2,
        M::FitWidth => 3,
        M::FitHeight => 4,
        M::FitVisible => 5,
        M::Percent(_) => 6,
    }
}

fn mag_from_index(i: usize, percent: f64) -> pdfcraft_engine::Magnification {
    use pdfcraft_engine::Magnification as M;
    match i {
        1 => M::ActualSize,
        2 => M::FitPage,
        3 => M::FitWidth,
        4 => M::FitHeight,
        5 => M::FitVisible,
        6 => M::Percent(percent),
        _ => M::Default,
    }
}

/// The initial view as automation JSON.
fn initial_view_json(v: &pdfcraft_engine::InitialView) -> Value {
    use pdfcraft_engine::{InitialLayout as L, Magnification as M, Navigation as N};
    let layout = match v.layout {
        L::Default => "default",
        L::SinglePage => "single",
        L::SinglePageContinuous => "continuous",
        L::TwoUp => "two-up",
        L::TwoUpContinuous => "two-up-continuous",
        L::TwoUpCoverPage => "two-up-cover",
        L::TwoUpContinuousCoverPage => "two-up-continuous-cover",
    };
    let nav = match v.navigation {
        N::PageOnly => "none",
        N::Bookmarks => "bookmarks",
        N::Pages => "pages",
        N::Attachments => "attachments",
        N::Layers => "layers",
    };
    let mag = match v.magnification {
        M::Default => json!({"mode": "default"}),
        M::ActualSize => json!({"mode": "actual-size"}),
        M::FitPage => json!({"mode": "fit-page"}),
        M::FitWidth => json!({"mode": "fit-width"}),
        M::FitHeight => json!({"mode": "fit-height"}),
        M::FitVisible => json!({"mode": "fit-visible"}),
        M::Percent(p) => json!({"mode": "percent", "percent": p}),
    };
    json!({
        "navigation": nav,
        "layout": layout,
        "magnification": mag,
        "page": v.page + 1,
        "fit_window": v.fit_window,
        "center_window": v.center_window,
        "full_screen": v.full_screen,
        "display_title": v.display_title,
        "hide_menubar": v.hide_menubar,
        "hide_toolbar": v.hide_toolbar,
        "hide_window_ui": v.hide_window_ui,
        "language": v.language,
        "right_to_left": v.right_to_left,
    })
}

fn open_reading(doc: Doc) {
    let view = with_document(doc.id, |d| d.initial_view()).unwrap_or_default();
    let ui = ui();
    batch(|| {
        ui.read_open.set(true);
        ui.doc.set(Some(doc));
        ui.read_lang.set(view.language.clone().unwrap_or_default());
        ui.read_display_title.set(view.display_title);
        ui.read_nav.set(nav_index(view.navigation));
        ui.read_layout.set(layout_index(view.layout));
        ui.read_mag.set(mag_index(view.magnification));
        ui.read_percent.set(match view.magnification {
            pdfcraft_engine::Magnification::Percent(p) => format!("{}", (p * 100.).round() / 100.),
            _ => "100".to_string(),
        });
        ui.read_page.set((view.page + 1).to_string());
        ui.read_fit_window.set(view.fit_window);
        ui.read_center_window.set(view.center_window);
        ui.read_full_screen.set(view.full_screen);
        ui.read_rtl.set(view.right_to_left);
        ui.read_hide_menubar.set(view.hide_menubar);
        ui.read_hide_toolbar.set(view.hide_toolbar);
        ui.read_hide_ui.set(view.hide_window_ui);
        ui.read_error.set(String::new());
    });
}

fn reading_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.read_error.get();
    let row = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(130.)).flex_none().text_size(t.scaled(12.)).text_color(t.muted).child(label))
            .child(div().flex_1().min_w_0().child(ripplet::labelled(label, control)))
    };
    let navs: Vec<(usize, SharedString)> =
        NAVIGATIONS.iter().enumerate().map(|(i, s)| (i, SharedString::from(*s))).collect();
    let layouts: Vec<(usize, SharedString)> =
        LAYOUTS.iter().enumerate().map(|(i, s)| (i, SharedString::from(*s))).collect();
    let mags: Vec<(usize, SharedString)> =
        MAGNIFICATIONS.iter().enumerate().map(|(i, s)| (i, SharedString::from(*s))).collect();
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("How the document opens and reads in viewers."),
        )
        .child(row(
            "Language",
            text_input(ui.read_lang)
                .key("read-lang")
                .text_size(t.scaled(12.))
                .placeholder("e.g. en-US (document /Lang)")
                .into_any_element(),
        ))
        .child(row("Opening view", select("read-nav", ui.read_nav, navs).into_any_element()))
        .child(row("Page layout", select("read-layout", ui.read_layout, layouts).into_any_element()))
        .child(row(
            "Magnification",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(select("read-mag", ui.read_mag, mags))
                .when(ui.read_mag.get() == 6, |d| {
                    d.child(
                        div().w(px(80.)).child(
                            text_input(ui.read_percent)
                                .key("read-percent")
                                .text_size(t.scaled(12.))
                                .placeholder("100"),
                        ),
                    )
                })
                .into_any_element(),
        ))
        .child(row(
            "Open at page",
            div()
                .w(px(90.))
                .child(text_input(ui.read_page).key("read-page").text_size(t.scaled(12.)).placeholder("1"))
                .into_any_element(),
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(checkbox(
                    "read-display-title",
                    ui.read_display_title,
                    "Show the document title in the window title",
                ))
                .child(checkbox("read-fit-window", ui.read_fit_window, "Fit the window to the page"))
                .child(checkbox(
                    "read-center-window",
                    ui.read_center_window,
                    "Centre the window on the screen",
                ))
                .child(checkbox("read-full-screen", ui.read_full_screen, "Open in full screen"))
                .child(checkbox("read-rtl", ui.read_rtl, "Right-to-left binding"))
                .child(checkbox("read-hide-menubar", ui.read_hide_menubar, "Hide the menu bar"))
                .child(checkbox("read-hide-toolbar", ui.read_hide_toolbar, "Hide the toolbars"))
                .child(checkbox("read-hide-ui", ui.read_hide_ui, "Hide window controls")),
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
                    button("read-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.read_open.set(false)),
                )
                .child(
                    button("read-apply", "Apply", Variant::Primary)
                        .on_click(move |_, _, _| apply_reading(ui)),
                ),
        )
}

fn apply_reading(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.read_open.set(false);
        return;
    };
    let result = (|| -> Result<(), String> {
        ensure_editable(doc)?;
        let mut view = with_document(doc.id, |d| d.initial_view()).unwrap_or_default();
        let lang = ui.read_lang.get_untracked().trim().to_string();
        view.language = (!lang.is_empty()).then_some(lang);
        view.display_title = ui.read_display_title.get_untracked();
        view.navigation = nav_from_index(ui.read_nav.get_untracked());
        view.layout = layout_from_index(ui.read_layout.get_untracked());
        let percent = ui.read_percent.get_untracked().trim().replace(',', ".").parse::<f64>().ok();
        let percent = percent.filter(|p| (1.0..=6400.0).contains(p));
        // Only looked at when it is used.
        let chosen = mag_from_index(ui.read_mag.get_untracked(), percent.unwrap_or(100.));
        if percent.is_none() && matches!(chosen, pdfcraft_engine::Magnification::Percent(_)) {
            return Err("The zoom must be a number from 1 to 6400 percent".to_string());
        }
        view.magnification = chosen;
        let page = ui
            .read_page
            .get_untracked()
            .trim()
            .parse::<usize>()
            .map_err(|_| "Open at page must be a whole number".to_string())?;
        view.page = page.saturating_sub(1);
        view.fit_window = ui.read_fit_window.get_untracked();
        view.center_window = ui.read_center_window.get_untracked();
        view.full_screen = ui.read_full_screen.get_untracked();
        view.right_to_left = ui.read_rtl.get_untracked();
        view.hide_menubar = ui.read_hide_menubar.get_untracked();
        view.hide_toolbar = ui.read_hide_toolbar.get_untracked();
        view.hide_window_ui = ui.read_hide_ui.get_untracked();
        doc.apply(Edit::SetInitialView(Box::new(view)))?;
        toast::success("Reading options saved");
        Ok(())
    })();
    match result {
        Ok(()) => ui.read_open.set(false),
        Err(e) => ui.read_error.set(e),
    }
}

// ===========================================================================
// Alternate text
// ===========================================================================

fn open_alt_text(doc: Doc) {
    let figures = with_document(doc.id, |d| d.figure_listing())
        .unwrap_or(pdfcraft_engine::a11y::Listing { items: Vec::new(), truncated: false });
    if figures.items.is_empty() {
        toast::info("This document has no tagged figures");
        return;
    }
    let texts: Vec<String> = figures.items.iter().map(|f| f.alt.clone().unwrap_or_default()).collect();
    let decorative = vec![false; figures.items.len()];
    let ui = ui();
    batch(|| {
        ui.doc.set(Some(doc));
        ui.alt_figures.set(Arc::new(figures.items));
        ui.alt_texts.set(Arc::new(texts.clone()));
        ui.alt_decorative.set(Arc::new(decorative));
        ui.alt_index.set(0);
        ui.alt_text.set(texts.first().cloned().unwrap_or_default());
        ui.alt_decorative_box.set(false);
        ui.alt_error.set(String::new());
        ui.alt_open.set(true);
    });
}

fn commit_alt_draft(ui: Ui) {
    let index = ui.alt_index.get_untracked();
    let text = ui.alt_text.get_untracked();
    let dec = ui.alt_decorative_box.get_untracked();
    let mut texts = (*ui.alt_texts.get_untracked()).clone();
    let mut decs = (*ui.alt_decorative.get_untracked()).clone();
    if index < texts.len() {
        texts[index] = text;
    }
    if index < decs.len() {
        decs[index] = dec;
    }
    ui.alt_texts.set(Arc::new(texts));
    ui.alt_decorative.set(Arc::new(decs));
}

fn alt_step(ui: Ui, forward: bool) {
    commit_alt_draft(ui);
    let figures = ui.alt_figures.get_untracked();
    if figures.is_empty() {
        return;
    }
    let current = ui.alt_index.get_untracked().min(figures.len() - 1);
    let next = if forward { (current + 1).min(figures.len() - 1) } else { current.saturating_sub(1) };
    let texts = ui.alt_texts.get_untracked();
    let decs = ui.alt_decorative.get_untracked();
    batch(|| {
        ui.alt_index.set(next);
        ui.alt_text.set(texts.get(next).cloned().unwrap_or_default());
        ui.alt_decorative_box.set(decs.get(next).copied().unwrap_or(false));
    });
}

fn save_alt_text(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.alt_open.set(false);
        return;
    };
    let result = (|| -> Result<(), String> {
        ensure_editable(doc)?;
        commit_alt_draft(ui);
        let figures = ui.alt_figures.get_untracked();
        let texts = ui.alt_texts.get_untracked();
        let decs = ui.alt_decorative.get_untracked();
        let mut edits = Vec::new();
        for (k, f) in figures.iter().enumerate() {
            let text = texts.get(k).cloned().unwrap_or_default();
            let dec = decs.get(k).copied().unwrap_or(false);
            if dec {
                edits.push(Edit::MarkDecorative { figure: f.obj.num });
            } else if text.trim() != f.alt.as_deref().unwrap_or("").trim() {
                edits.push(Edit::SetAltText { figure: f.obj.num, alt: Some(text) });
            }
        }
        if !edits.is_empty() {
            doc.apply(Edit::Batch { label: "Set alternate text".into(), edits })?;
            toast::success("Alternate text saved");
        }
        Ok(())
    })();
    match result {
        Ok(()) => ui.alt_open.set(false),
        Err(e) => ui.alt_error.set(e),
    }
}

fn alt_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let figures = ui.alt_figures.get();
    let index = ui.alt_index.get();
    let error = ui.alt_error.get();
    let decorative = ui.alt_decorative_box.get();
    let figure = figures.get(index);
    let n = figures.len();
    let page_line = figure.and_then(|f| f.page).map(|p| format!(" on page {}", p + 1)).unwrap_or_default();
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(format!("Figure {} of {n}{page_line}", index + 1)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            icon_button("alt-prev", Icon::ChevronLeft, "Previous figure", false)
                                .on_click(move |_, _, _| alt_step(ui, false)),
                        )
                        .child(
                            icon_button("alt-next", Icon::ChevronRight, "Next figure", false)
                                .on_click(move |_, _, _| alt_step(ui, true)),
                        ),
                ),
        )
        .when_some(figure.and_then(|f| f.bbox), |d, bbox| {
            d.child(
                div().text_size(t.scaled(11.)).text_color(t.muted).child(format!(
                    "Bounds {:.0}, {:.0} – {:.0}, {:.0} pt",
                    bbox[0], bbox[1], bbox[2], bbox[3]
                )),
            )
        })
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child(format!("Figure object {} R", figure.map(|f| f.obj.num).unwrap_or(0))),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(t.scaled(11.)).text_color(t.muted).child("Alternate text"))
                .child(
                    text_input(ui.alt_text)
                        .key("alt-text")
                        .text_size(t.scaled(13.))
                        .placeholder("Describe what this figure shows"),
                ),
        )
        .child(checkbox(
            "alt-decorative",
            ui.alt_decorative_box,
            "Decorative figure (no alternate text needed)",
        ))
        .when(decorative, |d| {
            d.child(
                div()
                    .text_size(t.scaled(11.))
                    .text_color(t.muted)
                    .child("Decorative figures become artifacts and are skipped by screen readers."),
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
                .child(
                    button("alt-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.alt_open.set(false)),
                )
                .child(
                    button("alt-save", "Save & Close", Variant::Primary)
                        .on_click(move |_, _, _| save_alt_text(ui)),
                ),
        )
}

// ===========================================================================
// Commands
// ===========================================================================

/// Parses rule ids from automation arguments.
fn parse_rule_ids(ids: &[String]) -> Result<BTreeSet<Rule>, String> {
    let mut rules = BTreeSet::new();
    for id in ids {
        let rule = Rule::from_id(id.trim()).ok_or_else(|| format!("Unknown accessibility rule `{id}`"))?;
        rules.insert(rule);
    }
    Ok(rules)
}

/// Parses a page selection argument for the checker (None: all pages).
fn check_pages(doc: Doc, args: &Args) -> Result<Option<Vec<usize>>, String> {
    let list = doc.pages.get_untracked();
    if let Some(value) = args.opt::<Value>("pages")? {
        return Ok(Some(doc::parse_page_selection(&list, doc.current.get_untracked(), &value)?));
    }
    if let Some(value) = args.opt::<Value>("page")? {
        return Ok(Some(vec![doc::resolve_page(&list, doc.current.get_untracked(), &value)?]));
    }
    if let Some(range) = args.opt::<String>("range")? {
        return Ok(Some(doc::parse_page_range_text(&list, &range)?));
    }
    Ok(None)
}

/// Runs a check with the stored settings from the report panel's "Check again".
fn quick_check(ws: Workspace, doc: Doc) -> CommandResult {
    let settings = settings_for(doc);
    let options = options_from_settings(doc, &settings)?;
    let mode = if settings.create_report { CheckMode::Report { path: None } } else { CheckMode::Panel };
    start_check(ws, doc, options, mode)
}

/// The `a11y.check` command.
fn check_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    check_document(doc)?;
    let rules = args.opt::<Vec<String>>("rules")?;
    let has_pages = args.opt::<Value>("pages")?.is_some()
        || args.opt::<Value>("page")?.is_some()
        || args.opt::<String>("range")?.is_some();
    let create_report = args.opt::<bool>("create_report")?.unwrap_or(false);
    let report_path = args.opt::<String>("report_path")?;
    let quick = args.opt::<bool>("quick")?.unwrap_or(false);
    if quick {
        return quick_check(ws, doc);
    }
    let no_args = rules.is_none() && !has_pages && !create_report && report_path.is_none();
    if no_args && !command::from_automation() {
        let settings = SETTINGS.with(|s| s.borrow().clone());
        if settings.show_dialog {
            let ui = ui();
            ui.doc.set(Some(doc));
            open_options(doc);
            return Ok(json!({ "prompted": true }));
        }
        return quick_check(ws, doc);
    }
    let settings = if no_args {
        CheckSettings::default()
    } else {
        let mut settings = SETTINGS.with(|s| s.borrow().clone());
        if let Some(ids) = &rules {
            settings.rules = parse_rule_ids(ids)?;
        }
        if let Some(range) = args.opt::<String>("range")? {
            settings.range = range;
        }
        settings.create_report = create_report;
        settings
    };
    let pages = check_pages(doc, args)?;
    let engine_options = if rules.is_some() || has_pages {
        let engine_rules = if let Some(ids) = &rules { parse_rule_ids(ids)? } else { settings.rules.clone() };
        Options { rules: engine_rules, pages }
    } else {
        options_from_settings(doc, &settings)?
    };
    // What a program asked for is not what the person chose.
    if !command::from_automation() && (rules.is_some() || has_pages || create_report || report_path.is_some())
    {
        RANGE_OF.set(Some(doc.id));
        SETTINGS.with(|s| *s.borrow_mut() = settings.clone());
    }
    let mode = if create_report || report_path.is_some() {
        CheckMode::Report { path: report_path.map(PathBuf::from) }
    } else {
        CheckMode::Panel
    };
    start_check(ws, doc, engine_options, mode)
}

/// The `a11y.find_untagged` command.
fn find_untagged(ws: Workspace, doc: Doc) -> CommandResult {
    let options = Options {
        rules: [Rule::TaggedContent, Rule::TaggedAnnotations, Rule::TaggedFormFields].into_iter().collect(),
        pages: None,
    };
    start_check(ws, doc, options, CheckMode::Panel)
}

/// Writes a cached report as HTML and returns its JSON.
fn report_from_cached(doc: Doc, report: &Report, path: Option<PathBuf>) -> CommandResult {
    let name = doc.name.get_untracked();
    let (y, m, d) = with_session(|s| s.today());
    let date = format!("{y:04}-{m:02}-{d:02}");
    let html = engine_report_html(report, &name, &date);
    let mut value = report_json(report);
    value["report_bytes"] = json!(html.len());
    if let Some(path) = path {
        write_report(&path, &html)?;
        value["report_path"] = json!(path.display().to_string());
        return Ok(value);
    }
    if command::from_automation() {
        value["html"] = json!(html);
        return Ok(value);
    }
    spawn_local(async move {
        let dir = doc
            .path
            .get_untracked()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let file = report_file_name(&name);
        if let Some(path) = dialogs::save(dir, Some(&file)).await {
            match write_report(&path, &html) {
                Ok(()) => {
                    toast::success(format!("Saved {}", path.display()));
                }
                Err(e) => {
                    toast::error(e);
                }
            }
        }
    })
    .detach();
    value["prompted"] = json!(true);
    Ok(value)
}

/// The `a11y.report` command.
fn report_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    check_document(doc)?;
    let path = args.opt::<String>("path")?;
    let path_buf = path.map(PathBuf::from);
    let look = doc.look.get_untracked();
    let settings = settings_for(doc);
    let options = options_from_settings(doc, &settings)?;
    // One of a few rules only, as "Find untagged content" makes, is no report.
    let same = |r: &Arc<ReportEntry>| {
        r.doc == doc.id && r.look == look && r.options.0 == options.rules && r.options.1 == options.pages
    };
    if let Some(entry) = ui().report.get_untracked().filter(same) {
        return report_from_cached(doc, &entry.report, path_buf);
    }
    let mode = CheckMode::Report { path: path_buf };
    start_check(ws, doc, options, mode)
}

/// The `a11y.tags` command: opens the Tags panel and lists the tags.
fn tags_command(doc: Doc) -> CommandResult {
    let listing = with_document(doc.id, |d| d.tag_listing())
        .unwrap_or(pdfcraft_engine::a11y::Listing { items: Vec::new(), truncated: false });
    if !command::from_automation()
        && let Some(side) = SIDEBAR.with(|slot| *slot.borrow())
    {
        side.panel.set(Some(sidebar::TAGS));
    }
    Ok(json!({
        "panel": "tags",
        "count": listing.items.len(),
        "truncated": listing.truncated,
        "tags": tags_json(&listing.items),
    }))
}

/// Updates the reading options from automation arguments.
fn reading_command(doc: Doc, args: &Args) -> CommandResult {
    let mut view = with_document(doc.id, |d| d.initial_view()).unwrap_or_default();
    let map = args.as_map();
    let has_args = [
        "language",
        "lang",
        "layout",
        "magnification",
        "zoom",
        "percent",
        "page",
        "navigation",
        "display_title",
        "fit_window",
        "center_window",
        "full_screen",
        "right_to_left",
        "hide_menubar",
        "hide_toolbar",
        "hide_window_ui",
    ]
    .iter()
    .any(|k| map.get(*k).is_some_and(|v| !v.is_null()));
    if !has_args {
        if !command::from_automation() {
            let ui = ui();
            ui.doc.set(Some(doc));
            open_reading(doc);
            return Ok(json!({ "prompted": true, "initial_view": initial_view_json(&view) }));
        }
        return Ok(json!({ "initial_view": initial_view_json(&view) }));
    }
    ensure_editable(doc)?;
    if let Some(lang) = args.opt::<String>("language")?.or(args.opt::<String>("lang")?) {
        let lang = lang.trim().to_string();
        view.language = (!lang.is_empty()).then_some(lang);
    }
    if let Some(layout) = args.opt::<String>("layout")? {
        view.layout = match layout.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "default" => pdfcraft_engine::InitialLayout::Default,
            "single" | "single-page" => pdfcraft_engine::InitialLayout::SinglePage,
            "continuous" | "single-page-continuous" => pdfcraft_engine::InitialLayout::SinglePageContinuous,
            "two-up" | "two-page" => pdfcraft_engine::InitialLayout::TwoUp,
            "two-up-continuous" | "two-column" => pdfcraft_engine::InitialLayout::TwoUpContinuous,
            "two-up-cover" => pdfcraft_engine::InitialLayout::TwoUpCoverPage,
            "two-up-continuous-cover" => pdfcraft_engine::InitialLayout::TwoUpContinuousCoverPage,
            other => return Err(format!("Unknown page layout `{other}`")),
        };
    }
    if let Some(mag) = args.opt::<String>("magnification")?.or(args.opt::<String>("mode")?) {
        view.magnification = match mag.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "default" => pdfcraft_engine::Magnification::Default,
            "actual-size" | "actual" => pdfcraft_engine::Magnification::ActualSize,
            "fit-page" | "fit" => pdfcraft_engine::Magnification::FitPage,
            "fit-width" => pdfcraft_engine::Magnification::FitWidth,
            "fit-height" => pdfcraft_engine::Magnification::FitHeight,
            "fit-visible" => pdfcraft_engine::Magnification::FitVisible,
            "percent" => pdfcraft_engine::Magnification::Percent(
                args.opt::<f64>("percent")?.or(args.opt::<f64>("zoom")?).unwrap_or(100.0),
            ),
            other => return Err(format!("Unknown magnification `{other}`")),
        };
    } else if let Some(percent) = args.opt::<f64>("percent")?.or(args.opt::<f64>("zoom")?) {
        view.magnification = pdfcraft_engine::Magnification::Percent(percent);
    }
    if let Some(page) = args.opt::<Value>("page")? {
        let pages = doc.pages.get_untracked();
        view.page = doc::resolve_page(&pages, doc.current.get_untracked(), &page)?;
    }
    if let Some(nav) = args.opt::<String>("navigation")? {
        view.navigation = match nav.trim().to_ascii_lowercase().as_str() {
            "none" | "page-only" => pdfcraft_engine::Navigation::PageOnly,
            "bookmarks" | "outline" => pdfcraft_engine::Navigation::Bookmarks,
            "pages" | "thumbnails" => pdfcraft_engine::Navigation::Pages,
            "attachments" => pdfcraft_engine::Navigation::Attachments,
            "layers" => pdfcraft_engine::Navigation::Layers,
            other => return Err(format!("Unknown navigation panel `{other}`")),
        };
    }
    for (key, slot) in [
        ("display_title", &mut view.display_title),
        ("fit_window", &mut view.fit_window),
        ("center_window", &mut view.center_window),
        ("full_screen", &mut view.full_screen),
        ("right_to_left", &mut view.right_to_left),
        ("hide_menubar", &mut view.hide_menubar),
        ("hide_toolbar", &mut view.hide_toolbar),
        ("hide_window_ui", &mut view.hide_window_ui),
    ] {
        if let Some(value) = args.opt::<bool>(key)? {
            *slot = value;
        }
    }
    doc.apply(Edit::SetInitialView(Box::new(view.clone())))?;
    toast::success("Reading options saved");
    Ok(json!({ "applied": true, "initial_view": initial_view_json(&view) }))
}

const NO_ALT: &str = "Give `alt`, empty to remove the text there is, or `decorative`";

/// The `a11y.alt_text` command.
fn alt_text_command(doc: Doc, args: &Args) -> CommandResult {
    let figures = with_document(doc.id, |d| d.figure_listing())
        .unwrap_or(pdfcraft_engine::a11y::Listing { items: Vec::new(), truncated: false });
    let entries: Vec<(ObjRef, Option<String>, bool)> = {
        let mut out = Vec::new();
        if let Some(list) = args.opt::<Vec<Value>>("figures")? {
            for item in &list {
                let object = item.get("object").and_then(|v| v.as_u64());
                let index = item.get("index").and_then(|v| v.as_u64());
                let figure = if let Some(num) = object {
                    figures.items.iter().find(|f| u64::from(f.obj.num) == num)
                } else if let Some(index) = index {
                    figures.items.get(index as usize)
                } else {
                    None
                };
                let figure = figure.ok_or_else(|| "a listed figure does not exist".to_string())?;
                let decorative = item.get("decorative").and_then(|v| v.as_bool()).unwrap_or(false);
                let alt = item.get("alt").and_then(|v| v.as_str()).map(|s| s.to_string());
                let alt = if decorative { None } else { Some(alt.ok_or(NO_ALT)?) };
                out.push((figure.obj, alt, decorative));
            }
        } else if let Some(num) = args.opt::<u64>("figure")? {
            let figure = figures
                .items
                .iter()
                .find(|f| u64::from(f.obj.num) == num)
                .ok_or_else(|| format!("There is no figure object {num}"))?;
            let decorative = args.opt::<bool>("decorative")?.unwrap_or(false);
            let alt = args.opt::<String>("alt")?;
            let alt = if decorative { None } else { Some(alt.ok_or(NO_ALT)?) };
            out.push((figure.obj, alt, decorative));
        }
        out
    };
    if entries.is_empty() {
        if !command::from_automation() {
            open_alt_text(doc);
            return Ok(json!({
                "prompted": true,
                "count": figures.items.len(),
                "truncated": figures.truncated,
                "figures": figures_json(&figures.items),
            }));
        }
        return Ok(json!({
            "count": figures.items.len(),
            "truncated": figures.truncated,
            "figures": figures_json(&figures.items),
        }));
    }
    ensure_editable(doc)?;
    let mut edits = Vec::new();
    for (object, alt, decorative) in &entries {
        if *decorative {
            edits.push(Edit::MarkDecorative { figure: object.num });
        } else {
            edits.push(Edit::SetAltText { figure: object.num, alt: alt.clone().filter(|a| !a.is_empty()) });
        }
    }
    let edit = match edits.len() {
        1 => edits.into_iter().next().unwrap_or(Edit::AutoTagText),
        _ => Edit::Batch { label: "Set alternate text".into(), edits },
    };
    doc.apply(edit)?;
    let after = with_document(doc.id, |d| d.figure_listing())
        .unwrap_or(pdfcraft_engine::a11y::Listing { items: Vec::new(), truncated: false });
    Ok(json!({
        "applied": entries.len(),
        "count": after.items.len(),
        "figures": figures_json(&after.items),
    }))
}

fn figures_json(figures: &[Figure]) -> Vec<Value> {
    figures
        .iter()
        .map(|f| {
            json!({
                "object": f.obj.num,
                "generation": f.obj.generation,
                "page": f.page.map(|p| p + 1),
                "alt": f.alt,
                "bbox": f.bbox,
            })
        })
        .collect()
}

/// Registers the accessibility commands on the workspace.
pub fn register_commands(ws: Workspace, side: Sidebar) {
    command::register(
        Command::new("a11y.check", "Check for accessibility…")
            .category("Accessibility")
            .description(
                "Run the engine's accessibility checker over all or chosen pages and rules, showing results in the Accessibility panel; opens the options dialog when run interactively without arguments",
            )
            .param(Param::json("rules", "Rule ids to check, as a JSON array (default all rules)").optional())
            .param(Param::json("pages", "Pages to check: a page number, range string or JSON array").optional())
            .param(Param::json("page", "One page number or label to check").optional())
            .param(Param::string("range", "Alias for pages: e.g. all, 1-3, 5").optional())
            .param(Param::boolean("create_report", "Also save the accessibility report HTML").optional())
            .param(Param::string("report_path", "Write the accessibility report HTML to this path").optional())
            .param(Param::boolean("quick", "Check again with the current options without a dialog").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| check_command(ws, args)),
    );
    // Internal command for the report panel's Check again button.
    command::register(
        Command::new("a11y.quick_check", "Check Again")
            .category("Accessibility")
            .description("Run the accessibility checker again with the current options")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                quick_check(ws, doc)
            }),
    );
    command::register(
        Command::new("a11y.options", "Accessibility Checker Options…")
            .category("Accessibility")
            .description("Choose the accessibility rules and pages the checker runs")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let ui = ui();
                ui.doc.set(Some(doc));
                open_options(doc);
                Ok(json!({ "prompted": true }))
            }),
    );
    command::register(
        Command::new("a11y.find_untagged", "Find untagged content")
            .category("Accessibility")
            .description("Check for untagged page content, annotations and form fields and list the problems")
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                find_untagged(ws, doc)
            }),
    );
    command::register(
        Command::new("a11y.autotag", "Automatically tag PDF")
            .category("Accessibility")
            .description("Build a tagged structure tree for an untagged, text-only document")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                doc.apply(Edit::AutoTagText)?;
                if !command::from_automation() {
                    side.panel.set(Some(sidebar::TAGS));
                }
                let tags = with_document(doc.id, |d| d.tags().len()).unwrap_or(0);
                toast::success("Document tagged");
                Ok(json!({ "tagged": true, "tags": tags }))
            }),
    );
    command::register(
        Command::new("a11y.autotag_fields", "Tag form fields")
            .category("Accessibility")
            .description("Add Form tags and object references for all widgets in an untagged AcroForm")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                doc.apply(Edit::AutoTagFormFields)?;
                if !command::from_automation() {
                    side.panel.set(Some(sidebar::TAGS));
                }
                toast::success("Form fields tagged");
                Ok(json!({ "tagged": true, "tags": with_document(doc.id, |d| d.tags().len()).unwrap_or(0) }))
            }),
    );
    command::register(
        Command::new("a11y.report", "Open accessibility report")
            .category("Accessibility")
            .description("Save the accessibility report as an HTML file for the last check, checking first when needed")
            .param(Param::string("path", "Write the report HTML here instead of asking").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| report_command(ws, args)),
    );
    command::register(
        Command::new("a11y.reading_options", "Change reading options…")
            .category("Accessibility")
            .description(
                "Set initial view, language, layout, magnification, page and reading preferences; opens a dialog when no options are given",
            )
            .param(Param::string("language", "Document language, e.g. en-US").optional())
            .param(Param::string("layout", "Page layout: default, single, continuous, two-up, two-up-continuous, two-up-cover").optional())
            .param(Param::string("magnification", "Magnification: default, actual-size, fit-page, fit-width, fit-height, fit-visible or percent").optional())
            .param(Param::json("percent", "Zoom percentage when magnification is percent").optional())
            .param(Param::json("page", "Opening page number or label").optional())
            .param(Param::string("navigation", "Navigation panel: none, bookmarks, pages, attachments or layers").optional())
            .param(Param::boolean("display_title", "Show document title in the window title").optional())
            .param(Param::boolean("fit_window", "Fit the window to the page").optional())
            .param(Param::boolean("center_window", "Centre the window").optional())
            .param(Param::boolean("full_screen", "Open in full screen").optional())
            .param(Param::boolean("right_to_left", "Right-to-left binding").optional())
            .param(Param::boolean("hide_menubar", "Hide the menu bar").optional())
            .param(Param::boolean("hide_toolbar", "Hide toolbars").optional())
            .param(Param::boolean("hide_window_ui", "Hide window controls").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                reading_command(doc, args)
            }),
    );
    command::register(
        Command::new("a11y.alt_text", "Add alternate text…")
            .category("Accessibility")
            .description(
                "Edit alternate text (or mark decorative) for the document's tagged figures; lists the figures when no change is given",
            )
            .param(Param::json("figure", "The figure's object number").optional())
            .param(Param::string("alt", "Alternate text for the figure").optional())
            .param(Param::boolean("decorative", "Mark the figure decorative instead").optional())
            .param(Param::json("figures", "Changes: [{object or index, alt, decorative}], as a JSON array").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                alt_text_command(doc, args)
            }),
    );
    command::register(
        Command::new("a11y.tags", "Tags panel")
            .category("Accessibility")
            .description("Show the structure Tags panel and list the document's tags")
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                tags_command(doc)
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_options_helpers_round_trip() {
        for i in 0..NAVIGATIONS.len() {
            assert_eq!(nav_index(nav_from_index(i)), i);
        }
        for i in 0..LAYOUTS.len() {
            assert_eq!(layout_index(layout_from_index(i)), i);
        }
        for i in 0..MAGNIFICATIONS.len() {
            assert_eq!(mag_index(mag_from_index(i, 125.0)), i);
        }
    }

    #[test]
    fn unknown_rules_are_rejected() {
        assert!(parse_rule_ids(&["no-such-rule".into()]).is_err());
        assert!(parse_rule_ids(&["tagged-pdf".into()]).is_ok());
    }
}
