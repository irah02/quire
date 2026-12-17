//! Word count: file ▸ Word count, counting the document's text off the UI
//! thread with progress and cancel through the engine's read-only counter.

use pdfcraft_engine::word_count::{self, Options, Report};
use ripplet::prelude::*;
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace, with_session};
use crate::jobs::{self, CANCELLED, Outcome};

/// The JSON report of a word count.
fn report_json(report: &Report) -> Value {
    let pages: Vec<Value> = report
        .pages
        .iter()
        .map(|(page, counts)| {
            json!({
                "page": page + 1,
                "words": counts.words,
                "characters": counts.characters,
                "characters_without_spaces": counts.characters_without_spaces,
            })
        })
        .collect();
    json!({
        "words": report.total.words,
        "characters": report.total.characters,
        "characters_without_spaces": report.total.characters_without_spaces,
        "pages": pages,
        "pages_without_text": report.pages_without_text,
        "unclassified_structure": report.unclassified_structure,
    })
}

/// Parses the page set to count from `pages` or `range`, defaulting to every page.
fn selected_pages(doc: Doc, args: &Args) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if let Some(value) = args.opt::<Value>("pages")? {
        return doc::parse_page_selection(&pages, doc.current.get_untracked(), &value);
    }
    if let Some(range) = args.opt::<String>("range")?
        && !range.trim().is_empty()
    {
        return doc::parse_page_range_text(&pages, &range);
    }
    Ok((0..pages.len()).collect())
}

/// The `file.word_count` command: counts words and characters across pages.
fn command_word_count(ws: Workspace, args: &Args) -> Result<Value, String> {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let pages = selected_pages(doc, args)?;
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let options = Options {
        exclude_tables: args.opt::<bool>("exclude_tables")?.unwrap_or(false),
        exclude_code: args.opt::<bool>("exclude_code")?.unwrap_or(false),
        exclude_images: args.opt::<bool>("exclude_images")?.unwrap_or(false),
    };
    let (name, source) = with_session(|s| s.get(doc.id).map(|d| (d.name.clone(), d.export_source())))
        .ok_or_else(|| "The document is no longer open".to_string())?;
    let count = pages.len();
    jobs::run(
        "Counting words…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.05);
            let report = word_count::count(source, &pages, options, |done| {
                ctx.progress(0.05 + 0.9 * (done.min(count) as f32 / count.max(1) as f32));
                !ctx.cancelled()
            })
            .map_err(|error| if ctx.cancelled() { CANCELLED.to_string() } else { error })?;
            ctx.progress(1.0);
            let mut value = report_json(&report);
            if let Some(map) = value.as_object_mut() {
                map.insert("document".into(), json!(name));
                map.insert("page_count".into(), json!(count));
                map.insert(
                    "options".into(),
                    json!({
                        "exclude_tables": options.exclude_tables,
                        "exclude_code": options.exclude_code,
                        "exclude_images": options.exclude_images,
                    }),
                );
            }
            let summary = format!(
                "{} words, {} characters on {count} {}",
                report.total.words,
                report.total.characters,
                if count == 1 { "page" } else { "pages" }
            );
            Ok(Outcome::toast(summary, value))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Registers the word-count command on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("file.word_count", "Word count…")
            .category("File")
            .description("Count words and characters in the document, or on chosen pages, off the UI thread with progress and cancel")
            .param(
                Param::json("pages", "Page range string like \"1-3, 5\" or an array of 1-based page numbers")
                    .optional(),
            )
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .param(Param::boolean("exclude_tables", "Leave out text marked as tables").optional())
            .param(Param::boolean("exclude_code", "Leave out text marked as code").optional())
            .param(Param::boolean("exclude_images", "Leave out text in figures and invisible text").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_word_count(ws, args)),
    );
}
