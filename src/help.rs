//! Help: the searchable keyboard shortcuts window listing every registered
//! command with its shortcut, and the About Quire window with version,
//! credits and licenses.

use std::cell::RefCell;

use ripplet::command::{self, Args, Command, CommandInfo, CommandResult, Param};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::view::use_theme;

#[derive(Clone, Copy)]
struct Ui {
    shortcuts_open: Signal<bool>,
    query: Signal<String>,
    about_open: Signal<bool>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Creates the help dialogs' signals. Call once in the app's root setup.
pub fn init() {
    let ui = Ui { shortcuts_open: signal(false), query: signal(String::new()), about_open: signal(false) };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("help::init was not called"))
}

/// The application version shown in Help ▸ About.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The PDF engine version shown in Help ▸ About.
fn engine_version() -> String {
    pdfcraft_engine::build_info::version()
}

fn shortcuts_json(list: &[CommandInfo]) -> Vec<Value> {
    list.iter()
        .map(|info| {
            json!({
                "id": info.id,
                "label": info.label,
                "category": info.category,
                "description": info.description,
                "keys": info.keys,
                "enabled": info.enabled,
            })
        })
        .collect()
}

fn matches(info: &CommandInfo, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let haystack = [
        info.label.as_ref(),
        info.id.as_ref(),
        info.category.as_deref().unwrap_or(""),
        info.description.as_deref().unwrap_or(""),
        info.keys.as_deref().unwrap_or(""),
    ]
    .join(" ")
    .to_lowercase();
    haystack.contains(needle)
}

/// Every command matching `needle`, grouped by category in the catalogue's order.
fn filtered_commands(needle: &str) -> Vec<CommandInfo> {
    let needle = needle.trim().to_lowercase();
    let mut all: Vec<CommandInfo> = command::commands()
        .into_iter()
        // Those for programs that drive Quire have no place here.
        .filter(|c| (c.in_palette || c.keys.is_some()) && matches(c, &needle))
        .collect();
    let order = |category: Option<&str>| -> usize {
        crate::home::category_order(category.unwrap_or("Other")).unwrap_or(usize::MAX)
    };
    all.sort_by(|a, b| {
        order(a.category.as_deref())
            .cmp(&order(b.category.as_deref()))
            .then_with(|| a.category.as_deref().unwrap_or("").cmp(b.category.as_deref().unwrap_or("")))
            .then_with(|| a.label.cmp(&b.label))
    });
    all
}

/// The app's help dialogs.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    div()
        .child(wide_modal(ui.shortcuts_open, "Keyboard Shortcuts", 760., move || shortcuts_body(ui)))
        .child(crate::view::dialog(ui.about_open, "About Quire", about_body))
        .into_any_element()
}

fn shortcuts_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let query = ui.query.get();
    let all = filtered_commands(&query);
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut last_category: Option<String> = None;
    for (i, info) in all.iter().enumerate() {
        let category = info.category.as_deref().unwrap_or("Other").to_string();
        if last_category.as_deref() != Some(category.as_str()) {
            rows.push(
                div()
                    .pt_2()
                    .pb_1()
                    .text_size(t.scaled(11.))
                    .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                    .text_color(t.muted)
                    .child(category.to_uppercase())
                    .into_any_element(),
            );
            last_category = Some(category);
        }
        rows.push(
            div()
                .id(("shortcut-row", i))
                .debug_selector({
                    let id = info.id.clone();
                    move || format!("shortcut-row-{id}")
                })
                .flex()
                .items_center()
                .gap_3()
                .px_2()
                .py_1()
                .rounded_sm()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(div().text_size(t.scaled(13.)).text_color(t.text).child(info.label.clone()))
                        .when_some(info.description.clone(), |d, description| {
                            d.child(div().text_size(t.scaled(11.)).text_color(t.muted).child(description))
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(t.scaled(12.))
                        .text_color(if info.keys.is_some() { t.text } else { t.muted.opacity(0.6) })
                        .child(info.keys.clone().unwrap_or_else(|| "—".into())),
                )
                .into_any_element(),
        );
    }
    let count_text = if all.is_empty() {
        "No matching commands".to_string()
    } else if all.len() == 1 {
        "1 command".to_string()
    } else {
        format!("{} commands", all.len())
    };
    div()
        .w(px(700.))
        .max_w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            text_input(ui.query)
                .key("shortcuts-query")
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Search commands, categories or shortcuts"),
        )
        .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(count_text))
        .child(crate::view::scrolling("shortcuts-list", 520., 270., div().children(rows)))
        .child(
            div().flex().justify_end().child(
                button("shortcuts-close", "Close", Variant::Primary)
                    .on_click(move |_, _, _| ui.shortcuts_open.set(false)),
            ),
        )
}

/// The text of Help ▸ About.
fn about_text() -> String {
    format!(
        "Quire {}\n\nA native PDF reader and workbench built with Ripplet on the PDF engine crates pdfcraft-engine, pdfcraft-render and friends (engine {}).\n\nLicenses\nQuire: MIT OR Apache-2.0\nRipplet: MIT OR Apache-2.0\nPDF engine crates (pdfcraft-engine, pdfcraft-render and friends): MIT OR Apache-2.0\nInstrument Sans: SIL Open Font License 1.1\nNoto fonts, downloaded when needed: SIL Open Font License 1.1\nKokoro and Misaki, the voice of Read Aloud: Apache-2.0\nvoice-g2p: MIT\nocrs, which recognizes text: MIT OR Apache-2.0; its models: CC BY-SA 4.0\n\nThe PDF engine is used under the MIT OR Apache-2.0 licenses; its credits and license texts are in the README and LICENSE files.",
        version(),
        engine_version()
    )
}

fn about_json() -> Value {
    json!({
        "name": "Quire",
        "version": version(),
        "engine": "pdfcraft-engine",
        "engine_version": engine_version(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "licenses": [
            {"name": "Quire", "license": "MIT OR Apache-2.0"},
            {"name": "Ripplet", "license": "MIT OR Apache-2.0"},
            {"name": "pdfcraft-engine, pdfcraft-render and friends", "license": "MIT OR Apache-2.0"},
            {"name": "Instrument Sans", "license": "OFL-1.1"},
            {"name": "Noto fonts", "license": "OFL-1.1"},
            {"name": "Kokoro", "license": "Apache-2.0"},
            {"name": "Misaki", "license": "Apache-2.0"},
            {"name": "voice-g2p", "license": "MIT"},
            {"name": "ocrs", "license": "MIT OR Apache-2.0"},
            {"name": "ocrs models", "license": "CC-BY-SA-4.0"},
        ],
        "credits": "PDF engine crates pdfcraft-engine, pdfcraft-render and friends, used under MIT OR Apache-2.0; Ripplet (MIT OR Apache-2.0).",
    })
}

fn about_body() -> impl IntoElement {
    let t = use_theme();
    let ui = ui();
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(ripplet::gpui::img(crate::home::logo()).size(px(30.)))
                .child(
                    div()
                        .text_size(t.scaled(20.))
                        .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                        .child("Quire"),
                )
                .child(
                    div()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(format!("Version {}", version())),
                ),
        )
        .child(
            div()
                .id("about-text")
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.background)
                .text_size(t.scaled(12.))
                .child(selectable_text(about_text()).key("about-credits")),
        )
        .child(
            div().flex().justify_end().child(
                button("about-close", "Close", Variant::Primary)
                    .on_click(move |_, _, _| ui.about_open.set(false)),
            ),
        )
}

/// The `help.shortcuts` command.
fn shortcuts_command(args: &Args) -> CommandResult {
    let query = args.opt::<String>("query")?.unwrap_or_default();
    let list = filtered_commands(&query);
    if let Some(ui) = try_ui()
        && !command::from_automation()
    {
        untrack(|| {
            ui.query.set(query.clone());
            ui.shortcuts_open.set(true);
        });
    }
    Ok(json!({
        "query": query,
        "count": list.len(),
        "shortcuts": shortcuts_json(&list),
        "prompted": !command::from_automation(),
    }))
}

/// The `help.about` command.
fn about_command() -> CommandResult {
    if let Some(ui) = try_ui()
        && !command::from_automation()
    {
        untrack(|| ui.about_open.set(true));
    }
    let mut value = about_json();
    if let Some(map) = value.as_object_mut() {
        map.insert("text".into(), json!(about_text()));
        map.insert("prompted".into(), json!(!command::from_automation()));
    }
    Ok(value)
}

/// Registers the help commands.
pub fn register_commands() {
    command::register(
        Command::new("help.shortcuts", "Keyboard shortcuts")
            .category("Help")
            .description("List every command with its shortcut, searchable; opens the keyboard shortcuts window when run interactively")
            .param(Param::string("query", "Filter commands by label, id, category or shortcut").optional())
            .run_with(shortcuts_command),
    );
    command::register(
        Command::new("help.about", "About Quire")
            .category("Help")
            .description("Show Quire's version, credits and licenses")
            .run_with(|_| about_command()),
    );
}
