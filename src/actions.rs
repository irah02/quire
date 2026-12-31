//! Action Wizard: the engine's built-in actions and the user's saved action
//! sequences, run in the background over a folder of PDF files (or chosen
//! files) with progress and cancel, writing results into a chosen folder.
//!
//! Custom actions are saved in the app's state file as ordered steps chosen
//! from the engine's action steps; running uses the engine's
//! [`pdfcraft_engine::actions::run_on`] on a fresh session per file, so the
//! open documents and originals are never changed.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfcraft_engine::actions::{self, Action, Step};
use pdfcraft_engine::ocr::{EngineChoice, OcrSettings};
use ripplet::command::{self, Args, Command, CommandResult, Param};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::doc::Workspace;
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// A step of a saved custom action as stored in the app's state file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedStep {
    id: String,
    #[serde(default)]
    arg: String,
}

/// A saved custom action.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedAction {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    steps: Vec<SavedStep>,
}

impl SavedAction {
    #[cfg(test)]
    fn from_action(action: &Action) -> Self {
        SavedAction {
            name: action.name.clone(),
            description: action.description.clone(),
            steps: action
                .steps
                .iter()
                .map(|s| SavedStep { id: s.id().to_string(), arg: s.arg().unwrap_or("").to_string() })
                .collect(),
        }
    }

    fn to_action(&self) -> Action {
        Action {
            name: self.name.clone(),
            description: self.description.clone(),
            steps: self.steps.iter().filter_map(|s| Step::from_id(&s.id, &s.arg)).collect(),
            builtin: false,
        }
    }
}

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    selected: Signal<Option<String>>,
    custom: Signal<Vec<SavedAction>>,
    editor_open: Signal<bool>,
    edit_original: Signal<Option<String>>,
    edit_name: Signal<String>,
    edit_description: Signal<String>,
    edit_steps: Signal<Vec<SavedStep>>,
    edit_selected_step: Signal<Option<usize>>,
    edit_arg: Signal<String>,
    edit_add: Signal<usize>,
    ename_error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

/// Creates the Action Wizard signals and persisted custom actions. Call once
/// in the app's root setup.
pub fn init(ws: Workspace) {
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    let ui = Ui {
        open: signal(false),
        selected: signal(None),
        custom: persisted("action_sequences", Vec::<SavedAction>::new()),
        editor_open: signal(false),
        edit_original: signal(None),
        edit_name: signal(String::new()),
        edit_description: signal(String::new()),
        edit_steps: signal(Vec::new()),
        edit_selected_step: signal(None),
        edit_arg: signal(String::new()),
        edit_add: signal(0usize),
        ename_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    effect(move || {
        // Keep the selected step's argument field in step as the user types.
        let arg = ui.edit_arg.get();
        let Some(index) = ui.edit_selected_step.get() else { return };
        let mut steps = ui.edit_steps.get_untracked();
        let takes_arg =
            steps.get(index).and_then(|s| Step::from_id(&s.id, "")).is_some_and(|s| s.arg().is_some());
        if takes_arg
            && let Some(step) = steps.get_mut(index)
            && step.arg != arg
        {
            step.arg = arg;
            untrack(|| ui.edit_steps.set(steps));
        }
    });
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("actions::init was not called"))
}

/// Every action with custom actions from the saved state.
fn all_actions(ui: Ui) -> Vec<Action> {
    let mut list = actions::builtin();
    list.extend(ui.custom.get().iter().map(SavedAction::to_action));
    list
}

/// Actions from the saved signal without subscribing.
fn all_actions_untracked(ui: Ui) -> Vec<Action> {
    let mut list = actions::builtin();
    list.extend(ui.custom.get_untracked().iter().map(SavedAction::to_action));
    list
}

fn steps_summary(action: &Action) -> String {
    action
        .steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let arg = step.arg().filter(|a| !a.is_empty()).map(|a| format!(" ({a})")).unwrap_or_default();
            format!("{}. {}{arg}", i + 1, step.label())
        })
        .collect::<Vec<_>>()
        .join("  ·  ")
}

fn action_json(action: &Action) -> Value {
    json!({
        "name": action.name,
        "description": action.description,
        "builtin": action.builtin,
        "steps": action.steps.iter().map(|s| json!({"id": s.id(), "label": s.label(), "arg": s.arg()})).collect::<Vec<_>>(),
    })
}

fn actions_json(actions: &[Action]) -> Vec<Value> {
    actions.iter().map(action_json).collect()
}

fn open_list(select: Option<String>) {
    let ui = ui();
    untrack(|| {
        if let Some(name) = select {
            ui.selected.set(Some(name));
        }
        ui.ename_error.set(String::new());
        ui.open.set(true);
    });
}

fn open_editor(original: Option<String>, draft: SavedAction) {
    let ui = ui();
    let first = draft.steps.first().cloned().unwrap_or_default();
    let arg = draft
        .steps
        .first()
        .and_then(|s| Step::from_id(&s.id, ""))
        .filter(|s| s.arg().is_some())
        .map(|_| first.arg.clone())
        .unwrap_or_default();
    batch(|| {
        apply_editor_draft(ui, original, draft, arg);
        ui.open.set(false);
        ui.editor_open.set(true);
    });
}

fn apply_editor_draft(ui: Ui, original: Option<String>, draft: SavedAction, arg: String) {
    ui.edit_original.set(original);
    ui.edit_name.set(draft.name);
    ui.edit_description.set(draft.description);
    ui.edit_selected_step.set((!draft.steps.is_empty()).then_some(0));
    ui.edit_steps.set(draft.steps);
    ui.edit_arg.set(arg);
    ui.edit_add.set(0);
    ui.ename_error.set(String::new());
}

fn edit_selected_action() {
    let ui = ui();
    let Some(name) = ui.selected.get_untracked() else { return };
    let custom = ui.custom.get_untracked();
    let Some(saved) = custom.iter().find(|a| a.name == name).cloned() else {
        // Built-in actions cannot be edited.
        return;
    };
    open_editor(Some(saved.name.clone()), saved);
}

fn new_action() {
    let draft = SavedAction::default();
    open_editor(None, draft);
}

fn delete_selected_action() {
    let ui = ui();
    let Some(name) = ui.selected.get_untracked() else { return };
    let mut custom = ui.custom.get_untracked();
    let before = custom.len();
    custom.retain(|a| a.name != name);
    if custom.len() != before {
        ui.selected.set(None);
        untrack(|| ui.custom.set(custom));
    }
}

fn save_editor() {
    let ui = ui();
    let name = ui.edit_name.get_untracked().trim().to_string();
    let description = ui.edit_description.get_untracked().trim().to_string();
    let steps = ui.edit_steps.get_untracked();
    let original = ui.edit_original.get_untracked();
    if name.is_empty() {
        ui.ename_error.set("Enter an action name".to_string());
        return;
    }
    if steps.is_empty() {
        ui.ename_error.set("Add at least one step".to_string());
        return;
    }
    let taken = actions::builtin().iter().any(|a| a.name == name)
        || ui
            .custom
            .get_untracked()
            .iter()
            .any(|a| a.name == name && original.as_deref() != Some(a.name.as_str()));
    if taken {
        ui.ename_error.set("An action with this name already exists".to_string());
        return;
    }
    let saved = SavedAction { name: name.clone(), description, steps };
    let mut custom = ui.custom.get_untracked();
    match original.and_then(|o| custom.iter().position(|a| a.name == o)) {
        Some(i) => custom[i] = saved,
        None => custom.push(saved),
    }
    untrack(|| {
        ui.custom.set(custom);
        ui.selected.set(Some(name));
        ui.editor_open.set(false);
        ui.open.set(true);
    });
}

/// The error of a script an action ran, from the engine's log of it.
fn script_error(log: &[String]) -> Option<&str> {
    log.iter().find_map(|line| line.strip_prefix("Run a JavaScript: "))
}

fn cancel_editor() {
    let ui = ui();
    untrack(|| {
        ui.editor_open.set(false);
        ui.open.set(true);
    });
}

fn select_step(ui: Ui, index: usize) {
    let steps = ui.edit_steps.get_untracked();
    let Some(step) = steps.get(index) else { return };
    let arg = Step::from_id(&step.id, "").is_some_and(|s| s.arg().is_some());
    let value = if arg { step.arg.clone() } else { String::new() };
    batch(|| {
        ui.edit_selected_step.set(Some(index));
        ui.edit_arg.set(value);
    });
}

fn add_step(ui: Ui) {
    let all = Step::all();
    let Some(template) = all.get(ui.edit_add.get_untracked().min(all.len().saturating_sub(1))) else {
        return;
    };
    let step = SavedStep { id: template.id().to_string(), arg: template.arg().unwrap_or("").to_string() };
    let mut steps = ui.edit_steps.get_untracked();
    steps.push(step);
    let index = steps.len() - 1;
    untrack(|| ui.edit_steps.set(steps));
    select_step(ui, index);
}

fn remove_step(ui: Ui, index: usize) {
    let mut steps = ui.edit_steps.get_untracked();
    if index >= steps.len() {
        return;
    }
    steps.remove(index);
    let remaining = steps.len();
    untrack(|| ui.edit_steps.set(steps));
    if remaining == 0 {
        batch(|| {
            ui.edit_selected_step.set(None);
            ui.edit_arg.set(String::new());
        });
    } else {
        select_step(ui, index.min(remaining - 1));
    }
}

/// Lists the PDF files directly inside a folder, sorted by name.
fn folder_pdfs(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("Couldn't read folder {}: {e}", dir.display()))?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        })
        .collect();
    files.sort();
    Ok(files)
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Engine messages sometimes name the engine; Quire shows its own name.
fn clean_engine_error(message: String) -> String {
    message.replace("PdfCraft", "Quire").replace("ArtCraft", "Quire")
}

/// Runs `action` over `files`, writing results into `output` off the UI thread.
fn start_action(ws: Workspace, action: Action, files: Vec<PathBuf>, output: PathBuf) -> CommandResult {
    if files.is_empty() {
        return Err("Choose at least one PDF file or a folder with PDF files".to_string());
    }
    let reads = action.steps.contains(&Step::RecognizeText);
    if reads {
        let (again, inputs, to) = (action.clone(), files.clone(), output.clone());
        let settings = OcrSettings { engine: EngineChoice::Ocrs, ..OcrSettings::default() };
        let go = move |_| start_action(ws, again, inputs, to);
        if crate::ocr_files::ready(settings, None, go)?.is_none() {
            return Ok(json!({ "asking": true }));
        }
    }
    let models = crate::ocr_files::folder().ok();
    let action_name = action.name.clone();
    let total = files.len();
    let javascript = crate::doc::with_session(|s| s.javascript());
    let output_display = output.display().to_string();
    jobs::run(
        format!("Running {action_name}…"),
        move |ctx| {
            if reads {
                crate::ocr_files::load(models.as_deref())?;
            }
            std::fs::create_dir_all(&output)
                .map_err(|e| format!("Couldn't create {}: {e}", output.display()))?;
            let mut done = 0usize;
            let mut failed = 0usize;
            let mut results = Vec::new();
            let mut errors = Vec::new();
            for (i, path) in files.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let name = display_name(path);
                let base = i as f32 / total as f32;
                let span = 1.0 / total as f32;
                ctx.progress(base);
                let bytes = match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        failed += 1;
                        errors.push(format!("{name}: couldn't read: {}", clean_engine_error(e.to_string())));
                        continue;
                    }
                };
                let progress_ctx = &ctx;
                let run = actions::run_on(&action, &name, Arc::new(bytes), javascript, |step, steps| {
                    let within = if steps == 0 { 0.0 } else { step as f32 / steps as f32 };
                    progress_ctx.progress(base + within * span * 0.95);
                });
                match run {
                    // The engine only notes it, and would hand on a file without what the script does.
                    Ok(result) if script_error(&result.log).is_some() => {
                        failed += 1;
                        let error = script_error(&result.log).unwrap_or_default();
                        errors.push(format!("{name}: the script failed: {error}"));
                    }
                    Ok(result) => {
                        if ctx.cancelled() {
                            return Err(CANCELLED.to_string());
                        }
                        match crate::files::free_path(&output, &name) {
                            Ok(dest) => match crate::doc::write_atomically(&dest, result.bytes.as_slice()) {
                                Ok(()) => {
                                    done += 1;
                                    results.push(json!({
                                        "name": name,
                                        "output": dest.display().to_string(),
                                        "bytes": result.bytes.len(),
                                        "log": result.log,
                                    }));
                                }
                                Err(e) => {
                                    failed += 1;
                                    errors.push(format!("{name}: couldn't write {}: {e}", dest.display()));
                                }
                            },
                            Err(e) => {
                                failed += 1;
                                errors.push(format!("{name}: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        failed += 1;
                        errors.push(format!("{name}: {}", clean_engine_error(e)));
                    }
                }
                ctx.progress(base + span);
            }
            ctx.progress(1.0);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let message = if failed == 0 {
                format!("{action_name}: {done} file{} done", if done == 1 { "" } else { "s" })
            } else {
                format!(
                    "{action_name}: {done} file{} done, {failed} failed",
                    if done == 1 { "" } else { "s" }
                )
            };
            // The first reason is said; all are in the result.
            let trouble = errors.first().map(|first| format!("{message}. {first}"));
            Ok(Outcome {
                value: json!({
                    "action": action_name,
                    "output_folder": output_display,
                    "done": done,
                    "failed": failed,
                    "files": results,
                    "errors": errors,
                    "trouble": trouble,
                }),
                open: None,
                toast: trouble.is_none().then_some(message),
            })
        },
        move |result| {
            let value = jobs::finish(ws, result)?;
            if let Some(trouble) = value["trouble"].as_str() {
                toast::error(trouble.to_string());
            }
            Ok(value)
        },
    )
}

/// Starts an action from the wizard's Run button with folder pickers.
fn run_from_ui(ui: Ui, action: Action) {
    let ws = match WORKSPACE.with(|slot| *slot.borrow()) {
        Some(ws) => ws,
        None => return,
    };
    untrack(|| ui.open.set(false));
    spawn_local(async move {
        let Some(input) = dialogs::open(OpenDialog::directories().prompt("Choose Folder of PDFs")).await
        else {
            return;
        };
        let Some(input_dir) = input.first().cloned() else { return };
        let Some(output) = dialogs::open(OpenDialog::directories().prompt("Choose Folder for Results")).await
        else {
            return;
        };
        let Some(output_dir) = output.first().cloned() else { return };
        let files = match folder_pdfs(&input_dir) {
            Ok(files) if !files.is_empty() => files,
            Ok(_) => {
                toast::info(format!("No PDF files in {}", input_dir.display()));
                return;
            }
            Err(e) => {
                toast::error(e);
                return;
            }
        };
        if let Err(e) = start_action(ws, action, files, output_dir) {
            toast::error(e);
        }
    })
    .detach();
}

/// The app's Action Wizard dialogs.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    div()
        .child(wide_modal(ui.open, "Action Wizard", 640., move || list_body(ui)))
        .child(wide_modal(ui.editor_open, "Action Steps", 620., move || editor_body(ui)))
        .into_any_element()
}

fn list_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let actions = all_actions(ui);
    let selected = ui.selected.get();
    let mut rows: Vec<AnyElement> = Vec::new();
    for (i, action) in actions.iter().enumerate() {
        let name = action.name.clone();
        let is_sel = selected.as_deref() == Some(name.as_str());
        let description = if action.description.is_empty() {
            steps_summary(action)
        } else {
            format!("{}\n{}", action.description, steps_summary(action))
        };
        rows.push(
            div()
                .id(("action-row", i))
                .debug_selector({
                    let name = action.name.clone();
                    move || format!("action-row-{name}")
                })
                .flex()
                .flex_col()
                .gap_1()
                .px_2()
                .py_2()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(if is_sel { t.accent } else { t.border })
                .when(is_sel, |d| d.bg(t.accent.opacity(0.14)))
                .when(!is_sel, |d| d.hover(move |s| s.bg(t.border.opacity(0.35))))
                .on_click(move |_, _, _| ui.selected.set(Some(name.clone())))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_size(t.scaled(13.))
                                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                                .child(action.name.clone()),
                        )
                        .when(action.builtin, |d| {
                            d.child(div().text_size(t.scaled(10.)).text_color(t.muted).child("Built-in"))
                        }),
                )
                .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(description))
                .into_any_element(),
        );
    }
    let chosen = selected.as_deref().and_then(|name| actions.iter().find(|a| a.name == name)).cloned();
    let can_edit = chosen.as_ref().is_some_and(|a| !a.builtin);
    let run_action = chosen.clone();
    div()
        .w(px(600.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Choose an action to run over a folder of PDF files. Built-in actions are read-only; custom actions are saved in this app's settings."),
        )
        .child(
            div()
                .id("actions-list")
                .max_h(px(400.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .children(rows),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(button("actions-new", "New…", Variant::Ghost).on_click(|_, _, _| new_action()))
                        .child(
                            button("actions-edit", "Edit…", Variant::Ghost)
                                .when(!can_edit, |b| b.opacity(0.5))
                                .on_click(|_, _, _| edit_selected_action()),
                        )
                        .child(
                            button("actions-delete", "Delete", Variant::Ghost)
                                .when(!can_edit, |b| b.opacity(0.5))
                                .on_click(|_, _, _| delete_selected_action()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            button("actions-close", "Close", Variant::Ghost)
                                .on_click(move |_, _, _| ui.open.set(false)),
                        )
                        .child(
                            button("actions-run", "Run…", Variant::Primary)
                                .when(run_action.is_none(), |b| b.opacity(0.5))
                                .on_click(move |_, _, _| {
                                    if let Some(action) = run_action.clone() {
                                        run_from_ui(ui, action);
                                    }
                                }),
                        ),
                ),
        )
}

fn editor_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let steps = ui.edit_steps.get();
    let selected_step = ui.edit_selected_step.get();
    let original = ui.edit_original.get();
    let error = ui.ename_error.get();
    let arg_visible = selected_step
        .and_then(|i| steps.get(i))
        .and_then(|s| Step::from_id(&s.id, ""))
        .is_some_and(|s| s.arg().is_some());
    let all_steps = Step::all();
    let step_choices: Vec<(usize, SharedString)> =
        all_steps.iter().enumerate().map(|(i, s)| (i, SharedString::from(s.label()))).collect();
    let step_rows: Vec<AnyElement> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let label =
                Step::from_id(&step.id, "").map(|s| s.label().to_string()).unwrap_or_else(|| step.id.clone());
            let arg = if step.arg.is_empty() { String::new() } else { format!(": {}", step.arg) };
            let is_sel = selected_step == Some(i);
            div()
                .id(("action-step", i))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .when(is_sel, |d| d.bg(t.accent.opacity(0.16)))
                .when(!is_sel, |d| d.hover(move |s| s.bg(t.border.opacity(0.35))))
                .on_click(move |_, _, _| select_step(ui, i))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.scaled(12.))
                        .child(format!("{}. {label}{arg}", i + 1)),
                )
                .child(
                    button("action-step-remove", "Remove", Variant::Ghost).text_size(t.scaled(11.)).on_click(
                        move |_, _, cx| {
                            cx.stop_propagation();
                            remove_step(ui, i);
                        },
                    ),
                )
                .into_any_element()
        })
        .collect();
    div()
        .w(px(580.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(110.)).text_size(t.scaled(12.)).text_color(t.muted).child("Action name:"))
                .child(
                    div().flex_1().min_w_0().child(
                        text_input(ui.edit_name)
                            .key("action-name")
                            .text_size(t.scaled(13.))
                            .placeholder("Action name"),
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(110.)).text_size(t.scaled(12.)).text_color(t.muted).child("Description:"))
                .child(
                    div().flex_1().min_w_0().child(
                        text_input(ui.edit_description)
                            .key("action-description")
                            .text_size(t.scaled(13.))
                            .placeholder("What this action does"),
                    ),
                ),
        )
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Steps"))
        .child(
            div()
                .id("action-steps")
                .min_h(px(80.))
                .max_h(px(240.))
                .overflow_y_scroll()
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .flex()
                .flex_col()
                .gap_1()
                .when(steps.is_empty(), |d| {
                    d.child(
                        div()
                            .p_2()
                            .text_size(t.scaled(12.))
                            .text_color(t.muted)
                            .child("Add the steps this action runs, in order."),
                    )
                })
                .children(step_rows),
        )
        .when(arg_visible, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(110.)).text_size(t.scaled(12.)).text_color(t.muted).child("Step text:"))
                    .child(
                        div().flex_1().min_w_0().child(
                            text_input(ui.edit_arg)
                                .key("action-step-arg")
                                .text_size(t.scaled(12.))
                                .placeholder("Text for the selected step"),
                        ),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(select("action-step-pick", ui.edit_add, step_choices)))
                .child(
                    button("action-add-step", "Add Step", Variant::Ghost)
                        .on_click(move |_, _, _| add_step(ui)),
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
                    button("action-editor-cancel", "Cancel", Variant::Ghost)
                        .on_click(|_, _, _| cancel_editor()),
                )
                .child(
                    button("action-editor-save", "Save", Variant::Primary).on_click(|_, _, _| save_editor()),
                ),
        )
        .child(div().text_size(t.scaled(10.)).text_color(t.muted).child(if original.is_some() {
            "Editing a custom action"
        } else {
            "New custom action"
        }))
}

/// Builds the files list from automation arguments and starts an action.
fn run_action_command(
    ws: Workspace,
    action: Action,
    input: Option<String>,
    output: Option<String>,
    paths: Option<Vec<String>>,
) -> CommandResult {
    let files: Vec<PathBuf> = if let Some(paths) = paths {
        let list: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        for path in &list {
            if !path.is_file() {
                return Err(format!("{} is not a file", path.display()));
            }
        }
        list
    } else if let Some(dir) = input {
        let dir = PathBuf::from(dir);
        if !dir.is_dir() {
            return Err(format!("{} is not a folder", dir.display()));
        }
        let files = folder_pdfs(&dir)?;
        if files.is_empty() {
            return Err(format!("No PDF files in {}", dir.display()));
        }
        files
    } else {
        return Err("Pass input (a folder) or paths (PDF files)".to_string());
    };
    if files.is_empty() {
        return Err("Choose at least one PDF file".to_string());
    }
    let output_dir = match output {
        Some(dir) => PathBuf::from(dir),
        None => files[0]
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "Couldn't choose where to write the results".to_string())?,
    };
    start_action(ws, action, files, output_dir)
}

/// Shared command implementation for the three action commands.
fn wizard_command(ws: Workspace, args: &Args, preselect: Option<&str>) -> CommandResult {
    let ui = ui();
    let action_name = args.opt::<String>("action")?.or_else(|| preselect.map(str::to_string));
    let input = args.opt::<String>("input")?.or(args.opt::<String>("dir")?).or(args.opt::<String>("folder")?);
    let output =
        args.opt::<String>("output")?.or(args.opt::<String>("out")?).or(args.opt::<String>("out_dir")?);
    let paths = args.opt::<Vec<String>>("paths")?;
    let Some(action_name) = action_name else {
        let actions = all_actions(ui);
        if !command::from_automation() {
            open_list(None);
        }
        return Ok(json!({
            "prompted": !command::from_automation(),
            "actions": actions_json(&actions),
        }));
    };
    let actions = all_actions_untracked(ui);
    let Some(action) = actions.into_iter().find(|a| a.name == action_name) else {
        return Err(format!("Unknown action `{action_name}`"));
    };
    if input.is_none() && paths.is_none() {
        let list = all_actions(ui);
        if !command::from_automation() {
            open_list(Some(action.name.clone()));
        }
        return Ok(json!({
            "prompted": !command::from_automation(),
            "action": action_json(&action),
            "actions": actions_json(&list),
        }));
    }
    run_action_command(ws, action, input, output, paths)
}

/// Registers the action commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("actions.wizard", "Action Wizard…")
            .category("Actions")
            .description(
                "Choose an action or edit saved action sequences and run one over a folder of PDF files off the UI thread with progress and cancel",
            )
            .param(Param::string("action", "The action to run (defaults to opening the wizard)").optional())
            .param(Param::string("input", "Folder of PDF files to process").optional())
            .param(Param::string("output", "Folder for the resulting PDFs (defaults to each input's folder)").optional())
            .param(Param::json("paths", "PDF files to process, as a JSON array (instead of input)").optional())
            .run_with(move |args| wizard_command(ws, args, None)),
    );
    command::register(
        Command::new("actions.distribution", "Prepare for distribution…")
            .category("Actions")
            .description(
                "Run the Prepare for Distribution action (remove hidden information, flatten comments and form fields) over a folder of PDF files",
            )
            .param(Param::string("action", "An action to run instead").optional())
            .param(Param::string("input", "Folder of PDF files to process").optional())
            .param(Param::string("output", "Folder for the resulting PDFs").optional())
            .param(Param::json("paths", "PDF files to process, as a JSON array").optional())
            .run_with(move |args| wizard_command(ws, args, Some("Prepare for Distribution"))),
    );
    command::register(
        Command::new("actions.optimize_scans", "Optimize scanned documents…")
            .category("Actions")
            .description(
                "Run the Optimize Scanned Documents action (make scans searchable, then make them smaller) over a folder of PDF files",
            )
            .param(Param::string("action", "An action to run instead").optional())
            .param(Param::string("input", "Folder of PDF files to process").optional())
            .param(Param::string("output", "Folder for the resulting PDFs").optional())
            .param(Param::json("paths", "PDF files to process, as a JSON array").optional())
            .run_with(move |args| wizard_command(ws, args, Some("Optimize Scanned Documents"))),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_actions_round_trip_steps() {
        let action = actions::builtin().into_iter().next().expect("a built-in action");
        let saved = SavedAction::from_action(&action);
        let back = saved.to_action();
        assert_eq!(back.name, action.name);
        assert_eq!(back.steps, action.steps);
        assert!(!back.builtin);
    }

    #[test]
    fn a_script_that_fails_is_noticed() {
        let guide = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/samples/field-guide.pdf")).unwrap();
        for (script, fails) in [("var a = 1;", false), ("nothing.here();", true)] {
            let steps = vec![Step::RunJavaScript(script.into())];
            let action = Action { name: "a".into(), description: String::new(), steps, builtin: false };
            let done = actions::run_on(&action, "a.pdf", Arc::new(guide.clone()), true, |_, _| {}).unwrap();
            assert_eq!(script_error(&done.log).is_some(), fails, "{:?}", done.log);
        }
    }

    #[test]
    fn unique_destination_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("quire-actions-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let first = crate::files::free_path(&dir, "file.pdf").expect("first path");
        std::fs::write(&first, b"x").expect("write");
        let second = crate::files::free_path(&dir, "file.pdf").expect("second path");
        assert_ne!(first, second);
        assert!(!second.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
