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

use pdfcraft_engine::{DocId, Edit, NewAnnotation, OverlayLook, Shape, Style};
use ripplet::command::{Command, CommandResult};
use ripplet::gpui::{Bounds, FontWeight, Hsla, Pixels, Window, fill, point, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::annot::AnnotInfo;
use crate::doc::{Doc, PageInfo, Workspace, with_document};
use crate::find;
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

#[derive(Clone, Copy)]
struct Ui {
    confirm_open: Signal<bool>,
    confirm_error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static PENDING_APPLY: RefCell<Option<PendingApply>> = const { RefCell::new(None) };
    static DRAFT: RefCell<Option<Draft>> = const { RefCell::new(None) };
}

/// Creates the redaction dialog signals. Call once in the app's root component.
pub fn init() {
    let ui = Ui { confirm_open: signal(false), confirm_error: signal(String::new()) };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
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

/// The engine edit adding one redaction mark over `quads` on `page`.
fn mark_edit(page: usize, quads: Vec<[f64; 8]>, overlay: String) -> Edit {
    let shape = Shape::Redact { quads, overlay, look: OverlayLook::default() };
    let style = Style::default_for(&shape);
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
    apply_mark_edits(doc, vec![mark_edit(draft.page, vec![quad], String::new())], "Mark for redaction")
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
    let overlay = args.opt::<String>("overlay")?.unwrap_or_default();
    let quad = info.view_rect_to_quad(r);
    apply_mark_edits(doc, vec![mark_edit(page, vec![quad], overlay)], "Mark for redaction")?;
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
            edits.push(mark_edit(*page, quads, String::new()));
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
        edits.push(mark_edit(m.page, quads, String::new()));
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
    let Some(pending) = PENDING_APPLY.with(|p| p.borrow_mut().take()) else {
        close_confirm();
        return;
    };
    match apply_redactions(pending.doc, pending.pages) {
        Ok(_) => close_confirm(),
        Err(error) => ui().confirm_error.set(error),
    }
}

/// The app-wide redaction confirmation modal, shown while it is open.
pub fn dialog() -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else {
        return div().into_any_element();
    };
    modal(ui.confirm_open, "Apply Redactions", move || confirm_body(ui)).into_any_element()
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
                .py_1()
                .bg(t.surface)
                .border_b_1()
                .border_color(t.border)
                .child(
                    icon_button(
                        "redact-toolbar-select",
                        Icon::MousePointer2,
                        "Select tool (V) — leave Redact",
                        false,
                    )
                    .on_click(|_, _, _| command::trigger("view.select-tool", Args::new())),
                )
                .child(div().w(px(1.)).h(px(18.)).bg(t.border))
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
