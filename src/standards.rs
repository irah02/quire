//! Standards: the PDF/A dialog that shows what the document declares,
//! verifies it against PDF/A-2b or PDF/A-3b, fixes what the engine can fix
//! and removes a PDF/A identification. Verification runs off the UI thread
//! with progress and cancel; conversion goes through [`Doc::apply`].

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use pdfcraft_engine::pdfa::{Issue, Level};
use pdfcraft_engine::{Edit, Standard};
use ripplet::command::{self, Args, Command, CommandResult, Param};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace, with_document};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// What the document declares, as the dialog and results show it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Declared {
    text: String,
    pdfa: bool,
    pdfua: Option<u8>,
    output_intents: Vec<String>,
    editable: bool,
    readable: bool,
}

/// The result of one PDF/A verification.
type VerifyOutcome = Result<Vec<Issue>, String>;

/// One verification run.
struct IssueView {
    level: usize,
    issues: Vec<Issue>,
}

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    level: Signal<usize>,
    declared: Signal<Declared>,
    issues: Signal<Option<Arc<IssueView>>>,
    error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

/// Creates the PDF/A dialog signals. Call once in the app's root setup.
pub fn init(ws: Workspace) {
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    let ui = Ui {
        open: signal(false),
        doc: signal(None),
        level: signal(0usize),
        declared: signal(Declared::default()),
        issues: signal(None),
        error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("standards::init was not called"))
}

/// Closes the dialog when the shown document changes or closes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(ui) = try_ui() else { return };
        if ui.open.get_untracked()
            && (ui.doc.get_untracked().is_some_and(|d| Some(d.id) != active) || active.is_none())
        {
            ui.open.set(false);
        }
    });
}

fn level_from_index(index: usize) -> Level {
    if index == 1 { Level::A3b } else { Level::A2b }
}

fn level_index(level: Level) -> usize {
    match level {
        Level::A2b => 0,
        Level::A3b => 1,
    }
}

fn level_from_name(name: &str) -> Result<Level, String> {
    Level::from_id(name).ok_or_else(|| format!("Unknown PDF/A level `{name}` (use 2b or 3b)"))
}

/// Reads what the shown document declares.
fn declared_of(doc: Doc) -> Declared {
    let readable = with_document(doc.id, |d| d.editable()).unwrap_or(false);
    if !readable {
        return Declared {
            text: "could not be read".to_string(),
            editable: false,
            readable: false,
            ..Declared::default()
        };
    }
    let declared = with_document(doc.id, |d| d.standards()).unwrap_or_default();
    let mut standards: Vec<String> =
        declared.pdfa.iter().map(|(p, c)| format!("PDF/A-{p}{}", c.to_lowercase())).collect();
    if let Some(part) = declared.pdfua {
        standards.push(format!("PDF/UA-{part}"));
    }
    let text = if standards.is_empty() { "none".to_string() } else { standards.join(", ") };
    Declared {
        text,
        pdfa: declared.pdfa.is_some(),
        pdfua: declared.pdfua,
        output_intents: declared.output_intents,
        editable: doc.read_only.get_untracked().is_none(),
        readable: true,
    }
}

fn declared_json(d: &Declared) -> Value {
    json!({
        "text": d.text,
        "pdfa": d.pdfa,
        "pdfua": d.pdfua,
        "output_intents": d.output_intents,
        "editable": d.editable,
        "readable": d.readable,
    })
}

fn issue_json(issue: &Issue) -> Value {
    json!({
        "clause": issue.clause,
        "message": issue.message,
        "fixable": issue.fixable,
        "page": issue.page.map(|p| p + 1),
        "object": issue.object.map(|o| json!({"num": o.num, "generation": o.generation})),
        "pattern": issue.pattern,
    })
}

fn issues_json(issues: &[Issue]) -> Vec<Value> {
    issues.iter().map(issue_json).collect()
}

fn refresh_state(doc: Doc) {
    let ui = ui();
    let declared = declared_of(doc);
    let doc_signal = Some(doc);
    untrack(|| {
        ui.declared.set(declared);
        ui.doc.set(doc_signal);
    });
}

/// Runs the PDF/A verification off the UI thread and reports its issues.
fn start_verify(ws: Workspace, doc: Doc, level: Level, converted: bool) -> CommandResult {
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let doc_id = doc.id;
    let source = bytes.clone();
    let level_idx = level_index(level);
    let level_label = level.label();
    let slot: Arc<Mutex<Option<VerifyOutcome>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Verifying PDF/A…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name, None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.3);
            let outcome = session
                .get(id)
                .ok_or_else(|| "The document is no longer open".to_string())
                .and_then(|d| d.pdfa_verify(level).map_err(|e| e.to_string()));
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.95);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
            ctx.progress(1.0);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            doc::ensure_unchanged(doc_id, &source)?;
            let outcome = slot_finish
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_else(|| Err("The verification returned no result".to_string()));
            let doc = ws.docs.with_untracked(|docs| docs.iter().find(|d| d.id == doc_id).copied());
            let ui = ui();
            let issues = match outcome {
                Ok(issues) => issues,
                Err(why) => {
                    if let Some(doc) = doc {
                        untrack(|| {
                            ui.declared.set(declared_of(doc));
                            ui.doc.set(Some(doc));
                        });
                    }
                    if ui.open.get_untracked() {
                        untrack(|| ui.error.set(why.clone()));
                    }
                    return Err(why);
                }
            };
            let declared = doc.map(declared_of).unwrap_or_default();
            let remaining = issues.len();
            let fixed = converted;
            untrack(|| {
                ui.issues.set_always(Some(Arc::new(IssueView { level: level_idx, issues: issues.clone() })));
                ui.error.set(String::new());
                if doc.is_some() {
                    ui.declared.set(declared.clone());
                    ui.doc.set(doc);
                }
            });
            if !command::from_automation() {
                let message = if fixed && remaining == 0 {
                    format!(
                        "The engine's checks now find no problems for {level_label}. This is not a validator result. Save to keep the changes."
                    )
                } else if fixed && remaining == 1 {
                    "Fixed what could be fixed; 1 problem remains".to_string()
                } else if fixed {
                    format!("Fixed what could be fixed; {remaining} problems remain")
                } else if remaining == 0 {
                    format!("No problems found for {level_label}. This is not a validator result.")
                } else {
                    format!("{remaining} problems found for {level_label}.")
                };
                if fixed && remaining > 0 {
                    toast::info(message);
                } else if remaining > 0 {
                    toast::error(message);
                } else {
                    toast::success(message);
                }
            }
            Ok(json!({
                "level": level_label,
                "converted": fixed,
                "remaining": issues.len(),
                "issues": issues_json(&issues),
                "declared": declared_json(&declared),
            }))
        },
    )
}

fn open_dialog(doc: Doc) {
    let declared = declared_of(doc);
    let ui = ui();
    untrack(|| {
        ui.doc.set(Some(doc));
        ui.declared.set(declared);
        ui.issues.set_always(None);
        ui.error.set(String::new());
        ui.open.set(true);
    });
}

/// Opens the PDF/A dialog and returns its state.
fn open_command(doc: Doc) -> CommandResult {
    let declared = declared_of(doc);
    if !command::from_automation() {
        open_dialog(doc);
    }
    Ok(json!({
        "level": level_from_index(ui().level.get_untracked()).label(),
        "declared": declared_json(&declared),
        "verified": false,
    }))
}

/// Applies PDF/A conversion and then verifies what remains.
fn convert(ws: Workspace, doc: Doc, level: Level) -> CommandResult {
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    doc.apply(Edit::ConvertPdfA { level })?;
    if let Some(doc_now) = ws.doc() {
        refresh_state(doc_now);
    }
    start_verify(ws, doc, level, true)
}

/// Removes the PDF/A identification.
fn remove(ws: Workspace, doc: Doc) -> CommandResult {
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    doc.apply(Edit::RemoveStandardId { standard: Standard::PdfA })?;
    let declared = declared_of(doc);
    if let Some(ui) = try_ui() {
        untrack(|| {
            ui.declared.set(declared.clone());
            ui.issues.set_always(None);
            ui.error.set(String::new());
        });
    }
    if let Some(now) = ws.doc() {
        refresh_state(now);
    }
    toast::success("PDF/A identification removed");
    Ok(json!({ "removed": true, "declared": declared_json(&declared) }))
}

/// The `standards.pdfa` command.
fn pdfa_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let level_arg = args.opt::<String>("level")?;
    let level = match &level_arg {
        Some(name) => level_from_name(name)?,
        None => level_from_index(ui().level.get_untracked()),
    };
    let verify = args.opt::<bool>("verify")?.unwrap_or(false);
    let convert_flag = args.opt::<bool>("convert")?.unwrap_or(false);
    let remove_flag = args.opt::<bool>("remove")?.unwrap_or(false);
    if remove_flag {
        return remove(ws, doc);
    }
    if convert_flag {
        let ui_s = ui();
        if let Some(doc) = ws.doc() {
            untrack(|| ui_s.doc.set(Some(doc)));
            refresh_state(doc);
        }
        return convert(ws, doc, level);
    }
    if verify {
        if let Some(doc) = ws.doc() {
            refresh_state(doc);
        }
        return start_verify(ws, doc, level, false);
    }
    if level_arg.is_some() {
        let ui_s = ui();
        untrack(|| ui_s.level.set(level_index(level)));
    }
    open_command(doc)
}

/// The PDF/A dialog.
pub fn dialog() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    crate::view::dialog(ui.open, "PDF/A", move || dialog_body(ui)).into_any_element()
}

fn dialog_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let declared = ui.declared.get();
    let issues = ui.issues.get();
    let error = ui.error.get();
    let current_level = ui.level.get();
    let level = level_from_index(current_level);
    let mut body = div()
        .w(px(560.))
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
                        .child(format!("Declared conformance: {}", declared.text)),
                )
                .when(declared.pdfa && declared.readable, |d| {
                    d.child(
                        button("pdfa-remove", "Remove PDF/A identification", Variant::Ghost)
                            .text_size(t.scaled(11.))
                            .when(!declared.editable, |b| b.opacity(0.5))
                            .on_click(move |_, _, _| {
                                let Some(ws) = WORKSPACE.with(|slot| *slot.borrow()) else { return };
                                let Some(doc) = ws.doc() else { return };
                                if declared.editable
                                    && let Err(e) = remove(ws, doc)
                                {
                                    ui.error.set(e);
                                }
                            }),
                    )
                }),
        )
        .when(!declared.output_intents.is_empty(), |d| {
            d.child(
                div()
                    .text_size(t.scaled(11.))
                    .text_color(t.muted)
                    .child(format!("Output intent: {}", declared.output_intents.join(", "))),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(150.))
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child("Conformance level:"),
                )
                .child(select(
                    "pdfa-level",
                    ui.level,
                    vec![
                        (0usize, SharedString::from(Level::A2b.label())),
                        (1usize, SharedString::from(Level::A3b.label())),
                    ],
                )),
        );
    let matching = issues.as_ref().filter(|v| v.level == current_level);
    body = body.child(match matching {
        None => div()
            .text_size(t.scaled(12.))
            .text_color(t.muted)
            .child("Verify to see what the document needs.")
            .into_any_element(),
        Some(view) if view.issues.is_empty() => div()
            .text_size(t.scaled(12.))
            .text_color(t.text)
            .child(format!(
                "The engine's checks found no problems for {}. This is not a validator result.",
                level.label()
            ))
            .into_any_element(),
        Some(view) => {
            let summary = if view.issues.len() == 1 {
                "1 problem".to_string()
            } else {
                format!("{} problems", view.issues.len())
            };
            let rows: Vec<AnyElement> = view
                .issues
                .iter()
                .enumerate()
                .map(|(i, issue)| {
                    let page = issue.page.map(|p| format!(" · page {}", p + 1)).unwrap_or_default();
                    let fix = if issue.fixable { "" } else { " · not fixable here" };
                    div()
                        .id(("pdfa-issue", i))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .py_1()
                        .child(div().text_size(t.scaled(12.)).text_color(t.text).child(issue.message.clone()))
                        .child(
                            div()
                                .text_size(t.scaled(10.))
                                .text_color(t.muted)
                                .child(format!("ISO 19005 {}{page}{fix}", issue.clause)),
                        )
                        .into_any_element()
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(t.scaled(12.))
                        .text_color(if view.issues.is_empty() { t.text } else { t.danger })
                        .child(summary),
                )
                .child(
                    div()
                        .id("pdfa-issues")
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(t.border)
                        .children(rows),
                )
                .into_any_element()
        }
    });
    if !error.is_empty() {
        body = body.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error));
    }
    let editable = declared.editable && declared.readable;
    body.child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(button("pdfa-close", "Close", Variant::Ghost).on_click(move |_, _, _| ui.open.set(false)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        button("pdfa-verify", "Verify", Variant::Ghost)
                            .when(!declared.readable, |b| b.opacity(0.5))
                            .on_click(move |_, _, _| {
                                let Some(ws) = WORKSPACE.with(|slot| *slot.borrow()) else { return };
                                let Some(doc) = ws.doc() else { return };
                                if declared.readable {
                                    match start_verify(ws, doc, level, false) {
                                        Ok(_) => ui.error.set(String::new()),
                                        Err(e) => ui.error.set(e),
                                    }
                                }
                            }),
                    )
                    .child(
                        button("pdfa-convert", "Save as PDF/A", Variant::Primary)
                            .when(!editable, |b| b.opacity(0.5))
                            .on_click(move |_, _, _| {
                                let Some(ws) = WORKSPACE.with(|slot| *slot.borrow()) else { return };
                                let Some(doc) = ws.doc() else { return };
                                if editable {
                                    match convert(ws, doc, level) {
                                        Ok(_) => ui.error.set(String::new()),
                                        Err(e) => ui.error.set(e),
                                    }
                                }
                            }),
                    ),
            ),
    )
}

/// Registers the PDF/A command on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("standards.pdfa", "PDF/A…")
            .category("Standards")
            .description(
                "Show what the document declares, verify it against PDF/A-2b or PDF/A-3b, save as PDF/A fixing what the engine can fix, or remove a PDF/A identification",
            )
            .param(Param::string("level", "Conformance level: 2b (default) or 3b").optional())
            .param(Param::boolean("verify", "Verify and return the remaining problems").optional())
            .param(Param::boolean("convert", "Convert to PDF/A and then verify what remains").optional())
            .param(Param::boolean("remove", "Remove the PDF/A identification").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| pdfa_command(ws, args)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_parse_and_round_trip() {
        assert_eq!(level_from_name("2b").ok(), Some(Level::A2b));
        assert_eq!(level_from_name("PDF/A-3b").ok(), Some(Level::A3b));
        assert!(level_from_name("1b").is_err());
        for i in 0..2 {
            assert_eq!(level_index(level_from_index(i)), i);
        }
    }
}
