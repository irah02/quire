//! Sanitize Document and hidden information: a checklist modal of the engine's
//! Remove Hidden Information categories, with which each category's count, and
//! the `document.sanitize` / `document.hidden-info` commands.

use std::cell::RefCell;

use pdfcraft_engine::{Edit, HIDDEN, Hidden};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace, with_document};
use crate::view::use_theme;

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    counts: Signal<Vec<usize>>,
    checks: [Signal<bool>; HIDDEN.len()],
    error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Creates the sanitize dialog signals. Call once in the app's root component.
pub fn init() {
    let ui = Ui {
        open: signal(false),
        doc: signal(None),
        counts: signal(vec![0; HIDDEN.len()]),
        checks: std::array::from_fn(|_| signal(false)),
        error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

/// Closes the dialog when another document is in front, or none.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    crate::doc::close_with_document(
        ws,
        move || ui.doc.get_untracked().map(|d| d.id),
        move || {
            ui.open.set(false);
            ui.doc.set(None);
        },
    );
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// Counts per category in [`HIDDEN`] order for `doc`.
fn scan_counts(doc: Doc) -> Vec<usize> {
    let found = with_document(doc.id, |d| d.hidden_info()).unwrap_or_default();
    let mut counts = vec![0; HIDDEN.len()];
    for (hidden, count) in found {
        if let Some(i) = HIDDEN.iter().position(|h| *h == hidden) {
            counts[i] = count;
        }
    }
    counts
}

fn counts_json(counts: &[usize]) -> Value {
    let total: usize = counts.iter().sum();
    let categories: Vec<Value> = HIDDEN
        .iter()
        .enumerate()
        .map(|(i, hidden)| {
            json!({
                "id": hidden.id(),
                "label": hidden.label(),
                "count": counts.get(i).copied().unwrap_or(0),
            })
        })
        .collect();
    json!({ "total": total, "categories": categories })
}

fn parse_categories(ids: &[String]) -> Result<Vec<Hidden>, String> {
    let mut which = Vec::with_capacity(ids.len());
    for id in ids {
        let hidden =
            Hidden::from_id(id).ok_or_else(|| format!("Unknown hidden-information category `{id}`"))?;
        if !which.contains(&hidden) {
            which.push(hidden);
        }
    }
    Ok(which)
}

/// Opens the checklist modal for `doc`.
pub fn open(doc: Doc) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    let counts = scan_counts(doc);
    let checked: Vec<bool> = counts.iter().map(|&n| n > 0).collect();
    batch(|| {
        ui.doc.set(Some(doc));
        ui.counts.set(counts);
        for (i, check) in ui.checks.iter().enumerate() {
            check.set(checked.get(i).copied().unwrap_or(false));
        }
        ui.error.set(String::new());
        ui.open.set(true);
    });
}

fn close() {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    untrack(|| {
        ui.open.set(false);
        ui.error.set(String::new());
    });
}

/// Removes the chosen categories through the engine and reports what changed.
fn remove_hidden(doc: Doc, which: &[Hidden]) -> Result<Value, String> {
    ensure_editable(doc)?;
    if which.is_empty() {
        return Err("Choose at least one category to remove".to_string());
    }
    let before = with_document(doc.id, |d| d.hidden_info_of(which)).unwrap_or_default();
    let before_total: usize = before.iter().map(|(_, n)| n).sum();
    if before_total == 0 {
        return Err("Nothing to remove: the chosen categories hold no hidden data".to_string());
    }
    doc.apply(Edit::RemoveHidden { which: which.to_vec() })?;
    let after = with_document(doc.id, |d| d.hidden_info_of(which)).unwrap_or_default();
    let after_total: usize = after.iter().map(|(_, n)| n).sum();
    let removed = before_total.saturating_sub(after_total);
    toast::success(format!(
        "Removed {removed} hidden {}. Save to finish: saving rewrites the whole file.",
        if removed == 1 { "item" } else { "items" }
    ));
    let before_json: Vec<Value> = which
        .iter()
        .map(|hidden| {
            let count = before.iter().find(|(h, _)| h == hidden).map_or(0, |(_, n)| *n);
            json!({ "id": hidden.id(), "label": hidden.label(), "count": count })
        })
        .collect();
    let after_json: Vec<Value> = which
        .iter()
        .map(|hidden| {
            let count = after.iter().find(|(h, _)| h == hidden).map_or(0, |(_, n)| *n);
            json!({ "id": hidden.id(), "label": hidden.label(), "count": count })
        })
        .collect();
    Ok(json!({
        "sanitized": true,
        "removed": removed,
        "before": before_json,
        "after": after_json,
    }))
}

/// Sanitizes `doc`: removes every hidden-information category and forces a
/// full rewrite on save.
fn sanitize_all(doc: Doc) -> Result<Value, String> {
    ensure_editable(doc)?;
    let before = with_document(doc.id, |d| d.hidden_info()).unwrap_or_default();
    let before_total: usize = before.iter().map(|(_, n)| n).sum();
    doc.apply(Edit::Sanitize)?;
    let after = with_document(doc.id, |d| d.hidden_info()).unwrap_or_default();
    let after_total: usize = after.iter().map(|(_, n)| n).sum();
    let removed = before_total.saturating_sub(after_total);
    toast::success(
        "Document sanitized. Save to finish: saving rewrites the whole file and removes old revisions.",
    );
    let categories: Vec<Value> = before
        .iter()
        .map(|(hidden, count)| json!({ "id": hidden.id(), "label": hidden.label(), "count": count }))
        .collect();
    Ok(json!({
        "sanitized": true,
        "removed": removed,
        "categories": categories,
        "remaining": after_total,
    }))
}

fn confirm() {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    let Some(doc) = ui.doc.get_untracked() else {
        close();
        return;
    };
    let mut which = Vec::new();
    for (i, hidden) in HIDDEN.iter().enumerate() {
        if ui.checks[i].get_untracked() {
            which.push(*hidden);
        }
    }
    match remove_hidden(doc, &which) {
        Ok(_) => close(),
        Err(error) => ui.error.set(error),
    }
}

/// The app-wide Sanitize Document modal, shown while it is open.
pub fn dialog() -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else {
        return div().into_any_element();
    };
    crate::view::dialog(ui.open, "Sanitize Document", move || dialog_body(ui)).into_any_element()
}

fn dialog_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let counts = ui.counts.get();
    let error = ui.error.get();
    let doc = ui.doc.get();
    let rows = HIDDEN.iter().enumerate().map(|(i, hidden)| {
        let count = counts.get(i).copied().unwrap_or(0);
        div()
            .id(("sanitize-row", i))
            .debug_selector(move || format!("sanitize-row-{}", hidden.id()))
            .flex()
            .items_center()
            .gap_2()
            .py_1()
            .child(checkbox(
                SharedString::from(format!("sanitize-{}", hidden.id())),
                ui.checks[i],
                format!("{} ({count})", hidden.label()),
            ))
            .into_any_element()
    });
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Choose what to remove. Sanitizing rewrites the whole file when you save, so removed hidden data cannot be recovered."),
        )
        .when_some(doc, |d, doc| {
            d.child(
                div()
                    .text_size(t.scaled(12.))
                    .text_color(t.muted)
                    .child(format!("Document: {}", doc.name.get())),
            )
        })
        .child(
            div()
                .id("sanitize-list")
                .debug_selector(|| "sanitize-list".into())
                .flex()
                .flex_col()
                .max_h(px(360.))
                .overflow_y_scroll()
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .children(rows),
        )
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("sanitize-cancel", "Cancel", Variant::Ghost).on_click(|_, _, _| close()))
                .child(
                    button("sanitize-apply", "Sanitize", Variant::Danger)
                        .on_click(|_, _, _| confirm()),
                ),
        )
}

/// Registers the sanitize commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("document.sanitize", "Sanitize Document…")
            .category("Document")
            .description(
                "Remove hidden data such as metadata, JavaScript, attachments and comments; opens a checklist unless categories are given",
            )
            .param(
                Param::json(
                    "categories",
                    "Hidden-information category ids to remove, as a JSON array (use all: true for everything)",
                )
                .optional(),
            )
            .param(Param::boolean("all", "Remove every hidden-information category").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let categories = args.opt::<Vec<String>>("categories")?;
                let all = args.opt::<bool>("all")?.unwrap_or(false);
                if all && categories.is_some() {
                    return Err("Pass categories or all, not both".to_string());
                }
                if all {
                    return sanitize_all(doc);
                }
                if let Some(ids) = categories {
                    if ids.is_empty() {
                        return Err("categories must not be empty".to_string());
                    }
                    let which = parse_categories(&ids)?;
                    return remove_hidden(doc, &which);
                }
                let counts = scan_counts(doc);
                open(doc);
                let mut value = counts_json(&counts);
                if let Some(map) = value.as_object_mut() {
                    map.insert("prompted".into(), json!(true));
                }
                Ok(value)
            }),
    );
    command::register(
        Command::new("document.hidden-info", "List Hidden Information")
            .category("Document")
            .description("List the hidden-information categories and how many items each holds")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                Ok(counts_json(&scan_counts(doc)))
            }),
    );
}
