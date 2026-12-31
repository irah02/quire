//! Bookmark editing: New bookmark, New bookmarks from structure, and New
//! bookmarks from text styles, with an interactive style chooser and
//! automation-friendly commands. Every change is an undoable engine edit.

use std::cell::RefCell;
use std::sync::Arc;

use pdfcraft_engine::Edit;
use pdfcraft_engine::text_style_bookmarks::TextStyle;
use ripplet::command::CommandResult;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Bookmark, Doc, Workspace};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::sidebar::{self, Sidebar};
use crate::view::use_theme;

/// One text style read from the document, with a sample and usage counts.
#[derive(Clone, Debug, PartialEq)]
struct StyleInfo {
    font: String,
    size: f64,
    bold: bool,
    italic: bool,
    lines: usize,
    pages: usize,
    sample: String,
}

impl StyleInfo {
    fn label(&self) -> String {
        let mut s = format!("{}, {} pt", self.font, self.size);
        if self.bold {
            s.push_str(", bold");
        }
        if self.italic {
            s.push_str(", italic");
        }
        let sample: String = self.sample.chars().take(32).collect();
        format!("{s} · “{sample}”")
    }

    fn engine(&self) -> TextStyle {
        TextStyle { font: self.font.clone(), size: self.size, bold: self.bold, italic: self.italic }
    }

    fn json(&self) -> Value {
        json!({
            "font": self.font,
            "size": self.size,
            "bold": self.bold,
            "italic": self.italic,
            "lines": self.lines,
            "pages": self.pages,
            "sample": self.sample,
        })
    }
}

const LEVELS: usize = 4;

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    /// 0 = no style; i + 1 = `styles[i]`.
    levels: [Signal<usize>; LEVELS],
    styles: Signal<Arc<Vec<StyleInfo>>>,
    error: Signal<String>,
    title_open: Signal<bool>,
    title: Signal<String>,
    /// The bookmark being renamed; `None` for a new one.
    renamed: Signal<Option<Vec<usize>>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Creates the bookmark style chooser's signals.
pub fn init() {
    let ui = Ui {
        open: signal(false),
        doc: signal(None),
        levels: std::array::from_fn(|_| signal(0usize)),
        styles: signal(Arc::new(Vec::new())),
        error: signal(String::new()),
        title_open: signal(false),
        title: signal(String::new()),
        renamed: signal(None),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// Number of children of the bookmark at `path` in the mirrored outline.
fn child_count(items: &[Bookmark], path: &[usize]) -> usize {
    let Some((&first, rest)) = path.split_first() else { return items.len() };
    items
        .get(first)
        .map_or(0, |b| if rest.is_empty() { b.children.len() } else { child_count(&b.children, rest) })
}

/// Parses a bookmark path argument: `[0, 1]`, `"0.1"` or a JSON array of
/// numbers.
fn parse_path(value: Option<Value>) -> Result<Vec<usize>, String> {
    let Some(value) = value else { return Ok(Vec::new()) };
    match value {
        Value::Array(items) => items
            .iter()
            .map(|v| {
                v.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| "bookmark path entries must be non-negative whole numbers".to_string())
            })
            .collect(),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(Vec::new());
            }
            trimmed
                .split(['.', ',', '/'])
                .map(|part| {
                    part.trim().parse::<usize>().map_err(|_| format!("invalid bookmark path `{text}`"))
                })
                .collect()
        }
        _ => Err("path must be an array of child indices or a dotted string".to_string()),
    }
}

/// The `bookmark.add` command: adds a bookmark at `page` (default the shown
/// page), at the end of the parent's children unless `index` is given.
fn command_add(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?,
        None => doc.current.get_untracked().min(pages.len() - 1),
    };
    let title = args
        .opt::<String>("title")?
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Untitled".to_string());
    let parent = parse_path(args.opt::<Value>("parent")?)?;
    let siblings = doc.outline.with_untracked(|items| child_count(items, &parent));
    let index = match args.opt::<i64>("index")? {
        Some(i) if i >= 0 => (i as usize).min(siblings),
        Some(_) => return Err("index must be 0 or greater".to_string()),
        None => siblings,
    };
    let left = args.opt::<f64>("left")?;
    let top = args.opt::<f64>("top")?;
    doc.apply(Edit::AddBookmark { parent: parent.clone(), index, title: title.clone(), page, left, top })?;
    let count = doc.outline.with_untracked(|items| bookmark_count(items));
    Ok(json!({
        "added": true,
        "title": title,
        "page": page + 1,
        "parent": parent,
        "index": index,
        "bookmarks": count,
    }))
}

fn bookmark_count(items: &[Bookmark]) -> usize {
    items.iter().map(|b| 1 + bookmark_count(&b.children)).sum()
}

/// The `bookmark.from_structure` command: builds bookmarks from the tagged
/// headings.
fn command_from_structure(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let before = doc.outline.with_untracked(|items| bookmark_count(items));
    doc.apply(Edit::BookmarksFromStructure)?;
    let after = doc.outline.with_untracked(|items| bookmark_count(items));
    if after <= before {
        return Err("This document has no tagged headings to make bookmarks from".to_string());
    }
    toast::success(format!("Created {} bookmarks from the document structure", after - before));
    Ok(json!({
        "created": after - before,
        "bookmarks": after,
    }))
}

/// The styles read from the document, as plain data for the worker thread.
fn style_infos(doc: &pdfcraft_engine::Document) -> Vec<StyleInfo> {
    doc.text_styles()
        .into_iter()
        .map(|u| StyleInfo {
            font: u.style.font,
            size: u.style.size,
            bold: u.style.bold,
            italic: u.style.italic,
            lines: u.lines,
            pages: u.pages,
            sample: u.sample,
        })
        .collect()
}

/// Parses a style selector from automation: a 0-based index into the listed
/// styles or an object `{font, size, bold, italic}`.
fn style_from_value(styles: &[StyleInfo], value: &Value) -> Result<TextStyle, String> {
    match value {
        Value::Number(number) => {
            let index =
                number.as_u64().ok_or_else(|| "style index must be a whole number".to_string())? as usize;
            styles.get(index).map(StyleInfo::engine).ok_or_else(|| {
                format!("There is no style at index {index} (the document has {} styles)", styles.len())
            })
        }
        Value::Object(map) => {
            let font =
                map.get("font").and_then(Value::as_str).ok_or_else(|| "style needs a font".to_string())?;
            let size = map
                .get("size")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
                .ok_or_else(|| "style needs a positive size".to_string())?;
            Ok(TextStyle {
                font: font.to_string(),
                size,
                bold: map.get("bold").and_then(Value::as_bool).unwrap_or(false),
                italic: map.get("italic").and_then(Value::as_bool).unwrap_or(false),
            })
        }
        _ => Err("each style must be a style index or an object".to_string()),
    }
}

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = try_ui() else { return };
    for open in [ui.open, ui.title_open] {
        crate::doc::close_with_document(ws, open, move || ui.doc.get().map(|d| d.id));
    }
}

/// Reads the styles off the UI thread, then either applies the chosen levels
/// or opens the style chooser.
fn start_styles(_ws: Workspace, doc: Doc, levels_arg: Option<Vec<Value>>) -> CommandResult {
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let source = bytes.clone();
    jobs::run(
        "Reading text styles…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open("styles.pdf".to_string(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let styles = session.get(id).map(style_infos).unwrap_or_default();
            ctx.progress(1.0);
            Ok(Outcome::toast(
                "",
                json!({
                    "styles": styles.iter().map(StyleInfo::json).collect::<Vec<_>>(),
                    "count": styles.len(),
                }),
            ))
        },
        move |result| {
            let outcome = result?;
            doc::ensure_unchanged(doc.id, &source)?;
            let styles_json = outcome.value.clone();
            let list = styles_json.get("styles").cloned().unwrap_or_else(|| json!([]));
            let mut styles = Vec::new();
            if let Some(items) = list.as_array() {
                for item in items {
                    styles.push(StyleInfo {
                        font: item["font"].as_str().unwrap_or("").to_string(),
                        size: item["size"].as_f64().unwrap_or(0.0),
                        bold: item["bold"].as_bool().unwrap_or(false),
                        italic: item["italic"].as_bool().unwrap_or(false),
                        lines: item["lines"].as_u64().unwrap_or(0) as usize,
                        pages: item["pages"].as_u64().unwrap_or(0) as usize,
                        sample: item["sample"].as_str().unwrap_or("").to_string(),
                    });
                }
            }
            if let Some(values) = levels_arg {
                let mut chosen = Vec::new();
                for value in &values {
                    chosen.push(style_from_value(&styles, value)?);
                }
                if chosen.is_empty() || chosen.len() > LEVELS {
                    return Err(format!("Give 1 to {LEVELS} bookmark levels"));
                }
                let before = doc.outline.with_untracked(|items| bookmark_count(items));
                doc.apply(Edit::BookmarksFromTextStyles { levels: chosen.clone() })?;
                let after = doc.outline.with_untracked(|items| bookmark_count(items));
                if after <= before {
                    return Err("No lines matched the chosen text styles".to_string());
                }
                toast::success(format!("Created {} bookmarks from text styles", after - before));
                return Ok(json!({
                    "created": after - before,
                    "bookmarks": after,
                    "levels": chosen.len(),
                }));
            }
            if command::from_automation() {
                return Ok(json!({
                    "styles": styles.iter().map(StyleInfo::json).collect::<Vec<_>>(),
                    "count": styles.len(),
                    "prompted": false,
                }));
            }
            let Some(ui) = try_ui() else {
                return Ok(json!({ "styles": styles.len(), "count": styles.len() }));
            };
            if styles.is_empty() {
                return Err("This document has no text to make bookmarks from".to_string());
            }
            let first = if styles.len() > 1 { 1 } else { 0 };
            let count = styles.len();
            untrack(|| {
                batch(|| {
                    ui.doc.set(Some(doc));
                    ui.styles.set(Arc::new(styles.clone()));
                    for (i, level) in ui.levels.iter().enumerate() {
                        level.set(if i == 0 { first } else { 0 });
                    }
                    ui.error.set(String::new());
                    ui.open.set(true);
                });
            });
            Ok(json!({
                "prompted": true,
                "styles": count,
                "count": count,
            }))
        },
    )
}

/// The `bookmark.from_text_styles` command: builds bookmarks from lines set in
/// chosen text styles (levels 1..4), with an interactive chooser.
fn command_from_text_styles(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let levels = if let Some(value) = args.opt::<Value>("styles")? {
        Some(value.as_array().cloned().ok_or_else(|| "styles must be a JSON array".to_string())?)
    } else if let Some(value) = args.opt::<Value>("levels")? {
        Some(value.as_array().cloned().ok_or_else(|| "levels must be a JSON array".to_string())?)
    } else if args.opt::<bool>("list")?.unwrap_or(false) || command::from_automation() {
        Some(Vec::new())
    } else {
        None
    };
    let chosen = levels.and_then(|v| (!v.is_empty()).then_some(v));
    start_styles(ws, doc, chosen)
}

fn confirm_styles(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.open.set(false);
        return;
    };
    let styles = ui.styles.get_untracked();
    let mut levels = Vec::new();
    for level in ui.levels {
        let picked = level.get_untracked();
        // A level left empty, as where a style is only in some chapters.
        if picked == 0 {
            continue;
        }
        if let Some(style) = styles.get(picked - 1) {
            levels.push(style.engine());
        } else {
            break;
        }
    }
    if levels.is_empty() {
        ui.error.set("Choose at least a style for Level 1".to_string());
        return;
    }
    match doc.apply(Edit::BookmarksFromTextStyles { levels }) {
        Ok(()) => {
            ui.open.set(false);
            let count = doc.outline.with_untracked(|items| bookmark_count(items));
            toast::success(format!("Created bookmarks from text styles ({count} total)"));
        }
        Err(error) => ui.error.set(error),
    }
}

fn styles_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let styles = ui.styles.get();
    let error = ui.error.get();
    let options: Vec<(usize, SharedString)> = std::iter::once((0usize, SharedString::from("None")))
        .chain(styles.iter().enumerate().map(|(i, s)| (i + 1, SharedString::from(s.label()))))
        .collect();
    let rows = ui.levels.iter().enumerate().map(|(level, signal)| {
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(64.))
                    .text_size(t.scaled(12.))
                    .text_color(t.muted)
                    .child(format!("Level {}", level + 1)),
            )
            .child(
                div().flex_1().child(
                    select(
                        SharedString::from(format!("bookmark-style-level-{level}")),
                        *signal,
                        options.clone(),
                    )
                    .aria_label(format!("Level {}", level + 1)),
                ),
            )
    });
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Choose the text style for each bookmark level. Lines set in a level's style become bookmarks of that level."),
        )
        .children(rows)
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("bookmark-styles-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| ui.open.set(false)))
                .child(button("bookmark-styles-ok", "Create", Variant::Primary).on_click(move |_, _, _| confirm_styles(ui))),
        )
}

/// Asks what a new bookmark for the shown page, or the one at `path`, is to
/// be called.
pub fn ask_title(doc: Doc, path: Option<Vec<usize>>) {
    let Some(ui) = try_ui() else { return };
    let now = path.as_ref().and_then(|path| {
        doc.outline.with_untracked(|items| sidebar::bookmark_at(items, path).map(|b| b.title.clone()))
    });
    batch(|| {
        ui.doc.set(Some(doc));
        // The selected text is most often the heading the bookmark is for.
        ui.title.set(now.or_else(|| selected_line(doc)).unwrap_or_default());
        ui.renamed.set(path);
        ui.error.set(String::new());
        ui.title_open.set(true);
    });
}

/// The selected text, if it's short enough for a title.
fn selected_line(doc: Doc) -> Option<String> {
    let text = crate::selection::selected_text(doc)?;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty() && line.chars().count() <= 120).then_some(line)
}

fn confirm_title(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else { return ui.title_open.set(false) };
    let title = ui.title.get_untracked().trim().to_string();
    if title.is_empty() {
        return ui.error.set("Type a title".into());
    }
    let result = ensure_editable(doc).and_then(|()| match ui.renamed.get_untracked() {
        Some(path) => doc.apply(Edit::RenameBookmark { path, title }),
        None => {
            let index = doc.outline.with_untracked(|items| items.len());
            let page = doc.current.get_untracked();
            doc.apply(Edit::AddBookmark { parent: Vec::new(), index, title, page, left: None, top: None })
        }
    });
    match result {
        Ok(()) => ui.title_open.set(false),
        Err(why) => ui.error.set(why),
    }
}

fn title_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    div()
        .w(px(380.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            text_input(ui.title)
                .key("bookmark-title")
                .placeholder("Title")
                .autofocus()
                .on_submit(move |_| confirm_title(ui)),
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
                    button("bookmark-title-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.title_open.set(false)),
                )
                .child(
                    button("bookmark-title-ok", "OK", Variant::Primary)
                        .on_click(move |_, _, _| confirm_title(ui)),
                ),
        )
}

/// The app-wide bookmark modals.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    let name = if ui.renamed.get().is_some() { "Rename bookmark" } else { "New bookmark" };
    div()
        .child(crate::view::dialog(ui.open, "New bookmarks from text styles", move || styles_body(ui)))
        .child(crate::view::dialog(ui.title_open, name, move || title_body(ui)))
        .into_any_element()
}

/// The bookmark a command names.
fn path_arg(doc: Doc, args: &Args) -> Result<Vec<usize>, String> {
    let path = parse_path(args.opt::<Value>("path")?)?;
    let found = doc.outline.with_untracked(|items| sidebar::bookmark_at(items, &path).is_some());
    if found { Ok(path) } else { Err("There is no bookmark at that path".to_string()) }
}

/// Registers the bookmark commands.
pub fn register_commands(ws: Workspace, side: Sidebar) {
    let path = || Param::json("path", "The bookmark's path as child indices, such as [0, 1]");
    let editable = move || ws.doc().is_some_and(|d| d.read_only.get().is_none());
    command::register(
        Command::new("bookmark.rename", "Rename bookmark")
            .category("Pages")
            .description("Give the bookmark at a path another title")
            .param(path())
            .param(Param::string("title", "The new title"))
            .hide_from_palette()
            .enabled_when(editable)
            .run_with(move |args| {
                let doc = ws.doc().ok_or("No document is open")?;
                ensure_editable(doc)?;
                let title: String = args.get("title")?;
                if title.trim().is_empty() {
                    return Err("Type a title".to_string());
                }
                doc.apply(Edit::RenameBookmark { path: path_arg(doc, args)?, title })?;
                Ok(json!({ "renamed": true }))
            }),
    );
    command::register(
        Command::new("bookmark.delete", "Delete bookmark")
            .category("Pages")
            .description("Delete the bookmark at a path, and the bookmarks under it")
            .param(path())
            .hide_from_palette()
            .enabled_when(editable)
            .run_with(move |args| {
                let doc = ws.doc().ok_or("No document is open")?;
                ensure_editable(doc)?;
                doc.apply(Edit::DeleteBookmark { path: path_arg(doc, args)? })?;
                let left = doc.outline.with_untracked(|items| bookmark_count(items));
                Ok(json!({ "deleted": true, "bookmarks": left }))
            }),
    );
    command::register(
        Command::new("bookmark.add", "New bookmark…")
            .category("Pages")
            .description("Add a bookmark to the current page, or to a given page, title and outline position")
            .param(Param::string("title", "Bookmark title (default \"Untitled\")").optional())
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(
                Param::json("parent", "Parent bookmark path as child indices (default top level)").optional(),
            )
            .param(
                Param::integer("index", "Child position among siblings (default after the last)").optional(),
            )
            .param(Param::number("left", "Destination left in user space").optional())
            .param(Param::number("top", "Destination top in user space").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                if !command::from_automation() && args.as_map().is_empty() {
                    let doc = ws.doc().ok_or("No document is open")?;
                    side.panel.set(Some(sidebar::OUTLINE));
                    ask_title(doc, None);
                    return Ok(json!({ "prompted": true }));
                }
                let result = command_add(ws, args)?;
                side.panel.set(Some(sidebar::OUTLINE));
                Ok(result)
            }),
    );
    command::register(
        Command::new("bookmark.from_structure", "New bookmarks from structure")
            .category("Pages")
            .description("Create bookmarks for the tagged headings, nested under a new first bookmark")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| {
                let result = command_from_structure(ws)?;
                side.panel.set(Some(sidebar::OUTLINE));
                Ok(result)
            }),
    );
    command::register(
        Command::new("bookmark.from_text_styles", "New bookmarks from text styles…")
            .category("Pages")
            .description("Create bookmarks from lines set in chosen text styles (levels 1 to 4); lists the styles when called with no arguments under automation")
            .param(Param::json("styles", "Styles per bookmark level as 0-based style indices or {font, size, bold, italic} objects").optional())
            .param(Param::json("levels", "Alias for styles").optional())
            .param(Param::boolean("list", "List the document's text styles without changing bookmarks").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let result = command_from_text_styles(ws, args)?;
                let prompted = result.get("prompted").and_then(Value::as_bool).unwrap_or(false);
                if !prompted {
                    side.panel.set(Some(sidebar::OUTLINE));
                }
                Ok(result)
            }),
    );
}
