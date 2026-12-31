//! JavaScript: the console that evaluates scripts against the shown document
//! in the engine's sandboxed runtime, and the Document JavaScripts editor
//! (list, add, edit and delete document-level scripts as undoable edits).
//!
//! Script execution stays in the engine: no file, network or timer access
//! exists in its sandbox, and the console shows console lines, alerts, errors
//! and the completion value.

use std::cell::RefCell;
use std::sync::Arc;

use pdfcraft_engine::js::{Outcome, Request};
use pdfcraft_engine::{DocId, Edit};
use ripplet::command::{self, Args, Command, CommandResult, Param};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace, with_document, with_session};
use crate::view::use_theme;
use crate::viewer;

/// The most console lines kept in memory.
const MAX_LOG_LINES: usize = 2000;
/// The most console bytes kept, before the oldest lines are dropped.
const MAX_LOG_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy)]
struct Ui {
    doc: Signal<Option<Doc>>,
    console_open: Signal<bool>,
    input: Signal<String>,
    log: Signal<Vec<String>>,
    docjs_open: Signal<bool>,
    scripts: Signal<Arc<Vec<(String, String)>>>,
    name: Signal<String>,
    script: Signal<String>,
    error: Signal<String>,
    status: Signal<String>,
}

thread_local! {
    /// The document the console log is about.
    static LOG_OF: std::cell::Cell<Option<DocId>> = const { std::cell::Cell::new(None) };
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

/// Creates the JavaScript dialog signals. Call once in the app's root setup.
pub fn init(ws: Workspace) {
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    let ui = Ui {
        doc: signal(None),
        console_open: signal(false),
        input: signal(String::from("1 + 1")),
        log: signal(Vec::new()),
        docjs_open: signal(false),
        scripts: signal(Arc::new(Vec::new())),
        name: signal(String::new()),
        script: signal(String::new()),
        error: signal(String::new()),
        status: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("scripts::init was not called"))
}

/// Closes the JavaScript dialogs when the shown document changes or closes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(ui) = try_ui() else { return };
        if ui.doc.get_untracked().is_some_and(|d| Some(d.id) != active) || active.is_none() {
            untrack(|| {
                ui.console_open.set(false);
                ui.docjs_open.set(false);
                ui.error.set(String::new());
                ui.status.set(String::new());
            });
        }
    });
}

/// Drops state belonging to a closed document.
pub fn forget(doc: DocId) {
    if let Some(ui) = try_ui()
        && ui.doc.get_untracked().is_some_and(|d| d.id == doc)
    {
        untrack(|| {
            ui.console_open.set(false);
            ui.docjs_open.set(false);
            ui.doc.set(None);
            ui.scripts.set(Arc::new(Vec::new()));
            ui.log.set(Vec::new());
        });
    }
}

/// The log is about one document at a time: another's starts empty.
fn show_log_of(ui: Ui, doc: Option<DocId>) {
    if LOG_OF.replace(doc) != doc {
        ui.log.set(Vec::new());
    }
}

/// Shows what the scripts of `doc` said by themselves, as it opened or was
/// edited: messages as notices, the rest in the console.
pub fn report(doc: Doc) {
    let Some(ui) = try_ui() else { return };
    let said = with_session(|s| s.take_js_output(doc.id));
    for alert in &said.alerts {
        toast::info(format!("{} says: {}", doc.name.get_untracked(), alert.text));
    }
    let errors = said.errors.iter().map(|e| format!("Error: {e}"));
    let lines: Vec<String> = said.console.iter().cloned().chain(errors).collect();
    if !lines.is_empty() {
        untrack(|| append_log(ui, Some(doc.id), lines));
    }
}

/// Adds lines to the console log, keeping it bounded.
fn append_log(ui: Ui, doc: Option<DocId>, lines: impl IntoIterator<Item = String>) {
    show_log_of(ui, doc);
    let mut log = ui.log.get_untracked();
    log.extend(lines);
    if log.len() > MAX_LOG_LINES {
        let drop = log.len() - MAX_LOG_LINES;
        log.drain(..drop);
    }
    let mut bytes: usize = log.iter().map(|l| l.len() + 1).sum();
    while bytes > MAX_LOG_BYTES && log.len() > 1 {
        let line = log.remove(0);
        bytes = bytes.saturating_sub(line.len() + 1);
    }
    ui.log.set(log);
}

fn request_label(request: &Request) -> String {
    match request {
        Request::Print => "print".to_string(),
        Request::GoToPage(p) => format!("go to page {}", p + 1),
        Request::LaunchUrl(u) => format!("launch {u}"),
        Request::Submit(u) => format!("submit {u}"),
        Request::Focus(name) | Request::FocusField { name, .. } => format!("focus {name}"),
        Request::Beep => "beep".to_string(),
        Request::Zoom(z) => format!("zoom {z}%"),
        Request::Highlight(on) => format!("highlight {}", if *on { "on" } else { "off" }),
        Request::SaveAs => "save as".to_string(),
        Request::OpenDoc(path) => format!("open {path}"),
        Request::OpenAttachment { name, .. } => format!("attachment {name}"),
        Request::ShowPanel(panel) => format!("panel {}", panel.id()),
        Request::Reset(names) => format!("reset {} fields", names.len()),
        Request::SpawnTemplate { name, .. } | Request::SetTemplateHidden { name, .. } => {
            format!("template {name}")
        }
    }
}

/// Acts on the requests a script made and returns their names, and those
/// Quire doesn't act on.
fn handle_requests(doc: Doc, outcome: &Outcome) -> (Vec<String>, Vec<String>) {
    let mut notes = Vec::new();
    let mut ignored = Vec::new();
    let person = !command::from_automation();
    for request in &outcome.requests {
        notes.push(request_label(request));
        match request {
            Request::GoToPage(page) if *page < doc.page_count() => viewer::show_page(doc, *page),
            Request::Print if person => command::trigger("file.print", Args::new()),
            Request::SaveAs if person => command::trigger("file.save-as", Args::new()),
            Request::Zoom(percent) if percent.is_finite() && *percent > 0. => {
                viewer::zoom_to(doc, (*percent / 100.) as f32, None);
            }
            Request::Highlight(on) => crate::view::state().highlight_fields.set(*on),
            Request::Focus(name) | Request::FocusField { name, .. } => crate::forms::focus_named(doc, name),
            // Asks first, as a link does.
            Request::LaunchUrl(address) if person => {
                if let Err(e) = crate::links::follow_address(doc, address) {
                    ignored.push(e);
                }
            }
            Request::Beep => {}
            _ => ignored.push(format!("Quire doesn't do this: {}", request_label(request))),
        }
    }
    (notes, ignored)
}

/// Runs `script` in the document's retained sandboxed runtime and returns its
/// result as JSON, appending the console output to the console log.
fn execute(doc: Doc, script: &str, target: Option<&str>) -> Result<Value, String> {
    let outcome =
        with_session(|session| session.run_javascript(doc.id, script, target)).map_err(|e| e.to_string())?;
    doc.sync();
    let mut lines = vec![format!("> {}", script.trim())];
    lines.extend(outcome.console.iter().cloned());
    if let Some(error) = &outcome.error {
        lines.push(format!("Error: {error}"));
    }
    for error in &outcome.doc_errors {
        if outcome.error.as_deref() != Some(error.as_str()) {
            lines.push(format!("Error: {error}"));
        }
    }
    if let Some(result) = &outcome.result {
        lines.extend(result.lines().map(str::to_string));
    }
    for alert in &outcome.alerts {
        let title =
            alert.title.as_ref().filter(|s| !s.is_empty()).map(|t| format!("{t}: ")).unwrap_or_default();
        lines.push(format!("{title}{}", alert.text));
    }
    let (requests, ignored) = handle_requests(doc, &outcome);
    lines.extend(ignored);
    if let Some(ui) = try_ui() {
        append_log(ui, Some(doc.id), lines);
    }
    let alerts: Vec<Value> =
        outcome.alerts.iter().map(|m| json!({"title": m.title, "text": m.text})).collect();
    Ok(json!({
        "result": outcome.result,
        "console": outcome.console,
        "errors": outcome.doc_errors.iter().chain(outcome.error.iter()).cloned().collect::<Vec<_>>(),
        "error": outcome.error,
        "alerts": alerts,
        "requests": requests,
        "changed_fields": outcome.changed.len(),
        "execution_refused": outcome.execution_refused,
    }))
}

/// Runs the script of a button in the document, showing what it says.
pub fn press_button(doc: Doc, script: &str, field: &str) -> Result<(), String> {
    if !with_session(|s| s.javascript()) {
        return Err("This button runs a script, and scripts are off".to_string());
    }
    let done = execute(doc, script, Some(field))?;
    for alert in done["alerts"].as_array().into_iter().flatten() {
        toast::info(alert["text"].as_str().unwrap_or_default().to_string());
    }
    match done["errors"].as_array().and_then(|e| e.first()).and_then(Value::as_str) {
        Some(error) => Err(format!("This button's script failed: {error}")),
        None => Ok(()),
    }
}

fn run_console_ui(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked().or_else(|| WORKSPACE.with(|w| w.borrow().and_then(|ws| ws.doc())))
    else {
        append_log(ui, None, ["Error: No document is open".to_string()]);
        return;
    };
    let script = ui.input.get_untracked();
    if script.trim().is_empty() {
        return;
    }
    ui.doc.set(Some(doc));
    if let Err(error) = execute(doc, &script, None) {
        append_log(ui, Some(doc.id), [format!("Error: {error}")]);
    }
}

fn open_console(doc: Doc) {
    let ui = ui();
    untrack(|| {
        ui.doc.set(Some(doc));
        ui.console_open.set(true);
    });
}

fn open_docjs(doc: Doc) {
    let scripts = with_document(doc.id, |d| d.document_scripts()).unwrap_or_default();
    let (name, script) = scripts.first().cloned().unwrap_or_else(|| (String::new(), String::new()));
    let ui = ui();
    batch(|| {
        ui.doc.set(Some(doc));
        ui.scripts.set(Arc::new(scripts));
        ui.name.set(name);
        ui.script.set(script);
        ui.error.set(String::new());
        ui.status.set(String::new());
        ui.docjs_open.set(true);
    });
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// Applies a document-script add/replace/delete as one undoable edit and
/// returns the scripts now in the document.
fn apply_document_script(
    doc: Doc,
    name: &str,
    script: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    ensure_editable(doc)?;
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a script name".to_string());
    }
    if script.is_none() {
        let exists = with_document(doc.id, |d| d.document_scripts())
            .unwrap_or_default()
            .iter()
            .any(|(n, _)| n == name);
        if !exists {
            return Err(format!("There is no document script named {name:?}"));
        }
    }
    doc.apply(Edit::SetDocumentScript { name: name.to_string(), script: script.map(str::to_string) })?;
    with_document(doc.id, |d| d.document_scripts())
        .ok_or_else(|| "The document is no longer open".to_string())
}

fn scripts_json(scripts: &[(String, String)]) -> Vec<Value> {
    scripts.iter().map(|(name, script)| json!({"name": name, "script": script})).collect()
}

fn save_docjs_ui(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.docjs_open.set(false);
        return;
    };
    let name = ui.name.get_untracked();
    let script = ui.script.get_untracked();
    match apply_document_script(doc, &name, Some(&script)) {
        Ok(scripts) => {
            untrack(|| {
                ui.scripts.set(Arc::new(scripts));
                ui.error.set(String::new());
                ui.status.set(format!("Saved {}", name.trim()));
            });
            toast::success("Document script saved");
        }
        Err(error) => ui.error.set(error),
    }
}

fn delete_docjs_ui(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.docjs_open.set(false);
        return;
    };
    let name = ui.name.get_untracked();
    match apply_document_script(doc, &name, None) {
        Ok(scripts) => {
            let (next_name, next_script) =
                scripts.first().cloned().unwrap_or_else(|| (String::new(), String::new()));
            untrack(|| {
                ui.scripts.set(Arc::new(scripts));
                ui.name.set(next_name);
                ui.script.set(next_script);
                ui.error.set(String::new());
                ui.status.set(format!("Deleted {}", name.trim()));
            });
            toast::success("Document script deleted");
        }
        Err(error) => ui.error.set(error),
    }
}

/// The app's JavaScript dialogs.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    div()
        .child(crate::view::dialog(ui.console_open, "JavaScript Console", move || console_body(ui)))
        .child(crate::view::dialog(ui.docjs_open, "Document JavaScripts", move || docjs_body(ui)))
        .into_any_element()
}

fn console_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let log = ui.log.get();
    let text = if log.is_empty() { "Output appears here.".to_string() } else { log.join("\n") };
    let muted = log.is_empty();
    div()
        .w(px(560.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Runs in the engine's sandboxed JavaScript runtime against the shown document; no file or network access."),
        )
        .child(
            div()
                .id("js-console-output")
                .h(px(280.))
                .w_full()
                .overflow_y_scroll()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.background)
                .text_size(t.scaled(12.))
                .when(muted, |d| d.text_color(t.muted))
                .child(selectable_text(text).key("js-console-text")),
        )
        .child(
            text_area(ui.input)
                .key("js-console-input")
                .rows(4, 8)
                .text_size(t.scaled(12.))
                .placeholder("JavaScript, e.g. getField(\"total\").value"),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("js-console-clear", "Clear", Variant::Ghost)
                        .on_click(move |_, _, _| ui.log.set(Vec::new())),
                )
                .child(
                    button("js-console-close", "Close", Variant::Ghost)
                        .on_click(move |_, _, _| ui.console_open.set(false)),
                )
                .child(
                    button("js-console-run", "Run", Variant::Primary)
                        .on_click(move |_, _, _| run_console_ui(ui)),
                ),
        )
}

fn docjs_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let scripts = ui.scripts.get();
    let name = ui.name.get();
    let status = ui.status.get();
    let error = ui.error.get();
    let mut rows: Vec<AnyElement> = Vec::new();
    for (i, (script_name, script)) in scripts.iter().enumerate() {
        let selected = *script_name == name.trim();
        let script_name_pick = script_name.clone();
        let script_pick = script.clone();
        rows.push(
            div()
                .id(("docjs-row", i))
                .debug_selector(move || format!("docjs-row-{i}"))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .when(selected, |d| d.bg(t.accent.opacity(0.18)))
                .when(!selected, |d| d.hover(move |s| s.bg(t.border.opacity(0.35))))
                .on_click(move |_, _, _| {
                    batch(|| {
                        ui.name.set(script_name_pick.clone());
                        ui.script.set(script_pick.clone());
                        ui.error.set(String::new());
                        ui.status.set(String::new());
                    });
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(t.scaled(12.))
                        .text_color(if selected { t.text } else { t.muted })
                        .child(script_name.clone()),
                )
                .child(
                    div()
                        .text_size(t.scaled(10.))
                        .text_color(t.muted)
                        .child(format!("{} chars", script.chars().count())),
                )
                .into_any_element(),
        );
    }
    let list: AnyElement = if scripts.is_empty() {
        div()
            .text_size(t.scaled(12.))
            .text_color(t.muted)
            .py_2()
            .child("This document has no document-level scripts.")
            .into_any_element()
    } else {
        div()
            .id("docjs-list")
            .max_h(px(150.))
            .overflow_y_scroll()
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(t.border)
            .children(rows)
            .into_any_element()
    };
    div()
        .w(px(560.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Document-level scripts run when the document's scripted actions are invoked. Select a script to edit it or enter a new name to add one."),
        )
        .child(list)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(92.))
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child("Script Name:"),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        text_input(ui.name)
                            .key("docjs-name")
                            .text_size(t.scaled(12.))
                            .placeholder("e.g. Init"),
                    ),
                ),
        )
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Script"),
        )
        .child(
            text_area(ui.script)
                .key("docjs-script")
                .rows(8, 14)
                .text_size(t.scaled(12.))
                .placeholder("JavaScript source"),
        )
        .when(!status.is_empty(), |d| {
            d.child(div().text_size(t.scaled(11.)).text_color(t.muted).child(status))
        })
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    button("docjs-new", "New", Variant::Ghost).on_click(move |_, _, _| {
                        batch(|| {
                            ui.name.set(String::new());
                            ui.script.set(String::new());
                            ui.error.set(String::new());
                            ui.status.set(String::new());
                        });
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            button("docjs-delete", "Delete", Variant::Ghost)
                                .when(name.trim().is_empty(), |b| b.opacity(0.5))
                                .on_click(move |_, _, _| delete_docjs_ui(ui)),
                        )
                        .child(
                            button("docjs-close", "Close", Variant::Ghost)
                                .on_click(move |_, _, _| ui.docjs_open.set(false)),
                        )
                        .child(
                            button("docjs-save", "Save", Variant::Primary)
                                .when(name.trim().is_empty(), |b| b.opacity(0.5))
                                .on_click(move |_, _, _| save_docjs_ui(ui)),
                        ),
                ),
        )
}

/// The `tools.js_console` command.
fn js_console_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if let Some(ui) = try_ui() {
        untrack(|| show_log_of(ui, Some(doc.id)));
    }
    let clear = args.opt::<bool>("clear")?.unwrap_or(false);
    if clear && let Some(ui) = try_ui() {
        untrack(|| ui.log.set(Vec::new()));
    }
    if let Some(script) = args.opt::<String>("script")? {
        let target = args.opt::<String>("target")?;
        return execute(doc, &script, target.as_deref());
    }
    if !command::from_automation() {
        open_console(doc);
    }
    let javascript = with_session(|s| s.javascript());
    Ok(json!({
        "prompted": !command::from_automation(),
        "javascript": javascript,
        "log_lines": try_ui().map_or(0, |ui| ui.log.get_untracked().len()),
    }))
}

/// The `tools.document_js` command.
fn document_js_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let name = args.opt::<String>("name")?;
    let script = args.opt::<String>("script")?;
    let delete = args.opt::<bool>("delete")?.unwrap_or(false);
    if delete || script.is_some() {
        let name = name.ok_or_else(|| "Pass name to identify the document script".to_string())?;
        let scripts = apply_document_script(doc, &name, if delete { None } else { script.as_deref() })?;
        if let Some(ui) = try_ui() {
            untrack(|| ui.scripts.set(Arc::new(scripts.clone())));
        }
        toast::success(if delete { "Document script deleted" } else { "Document script saved" });
        return Ok(json!({
            "applied": true,
            "deleted": delete,
            "name": name.trim(),
            "scripts": scripts_json(&scripts),
            "count": scripts.len(),
        }));
    }
    let scripts = with_document(doc.id, |d| d.document_scripts()).unwrap_or_default();
    if !command::from_automation() {
        open_docjs(doc);
    }
    if let Some(ui) = try_ui() {
        untrack(|| ui.scripts.set(Arc::new(scripts.clone())));
    }
    Ok(json!({
        "prompted": !command::from_automation(),
        "scripts": scripts_json(&scripts),
        "count": scripts.len(),
    }))
}

/// Registers the JavaScript commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("tools.js_console", "JavaScript console…")
            .category("JavaScript")
            .description(
                "Evaluate JavaScript against the shown document in the engine's sandboxed runtime, or open the JavaScript Console; with script returns its result and console output",
            )
            .keys("mod-j")
            .param(Param::string("script", "JavaScript source to run").optional())
            .param(Param::string("target", "Field name for a button-style script target").optional())
            .param(Param::boolean("clear", "Clear the console log").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| js_console_command(ws, args)),
    );
    command::register(
        Command::new("tools.document_js", "Document JavaScripts…")
            .category("JavaScript")
            .description(
                "List, add, edit or delete document-level scripts as an undoable edit; opens the Document JavaScripts editor when no change is given",
            )
            .param(Param::string("name", "Document script name").optional())
            .param(Param::string("script", "JavaScript source to save under name").optional())
            .param(Param::boolean("delete", "Delete the named document script").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| document_js_command(ws, args)),
    );
}
