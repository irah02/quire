//! Carry Over Comments: brings the comments of an older version of the open
//! document over to it. Those that surely belong somewhere go there in one
//! undoable step; the rest are listed, with why, for the reader to place.

use std::cell::RefCell;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pdfcraft_engine::Edit;
use ripplet::command::{Args, CommandResult, Param};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::annot::{self, AnnotInfo};
use crate::carry::{self, Found, Mark, Put, Spot};
use crate::doc::{Doc, WorkerCopy, Workspace, ensure_unchanged, working_source};
use crate::jobs::{self, CANCELLED, Outcome};

/// A comment of the old version, and where it goes in the new one.
#[derive(Clone, PartialEq)]
struct Carried {
    /// Its `/NM`, or one made from what it is, so that carrying over again
    /// finds it.
    name: String,
    kind: String,
    author: String,
    contents: String,
    /// In the old version.
    page: usize,
    /// It alone, with its replies, still at its old position.
    xfdf: String,
    found: Found,
}

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    /// Those the reader still has to place.
    left: Signal<Vec<Carried>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

pub fn init() {
    let ui = Ui { open: signal(false), doc: signal(None), left: signal(Vec::new()) };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

// ---- The work -------------------------------------------------------------

fn name_of(a: &AnnotInfo) -> String {
    if let Some(name) = a.name.as_ref().filter(|n| !n.is_empty()) {
        return name.clone();
    }
    let mut hash = DefaultHasher::new();
    (a.page, &a.subtype, &a.contents, a.rect.map(|v| (v * 10.) as i64)).hash(&mut hash);
    format!("carried-{:016x}", hash.finish())
}

/// Finds a place in `new` for every comment of `old`.
fn find(ctx: &jobs::JobCtx, old: WorkerCopy, new: WorkerCopy) -> Result<Vec<Carried>, String> {
    let (old, old_id) = old.open()?;
    let (new, new_id) = new.open()?;
    let gone = || "The document closed".to_string();
    let (was, is) = (old.get(old_id).ok_or_else(gone)?, new.get(new_id).ok_or_else(gone)?);
    let comments: Vec<AnnotInfo> = annot::snapshot(was)
        .into_iter()
        .filter(|a| a.is_comment() && !matches!(a.subtype.as_str(), "Link" | "Widget"))
        .collect();
    if comments.is_empty() {
        return Err("That version has no comments".to_string());
    }
    let words = |doc: &pdfcraft_engine::Document, progress| {
        crate::compare::extract_words(
            ctx,
            &doc.bytes,
            doc.password.as_deref(),
            &doc.info.pages,
            &[],
            progress,
        )
    };
    let (before, after) = (words(was, (0.05, 0.45))?, words(is, (0.45, 0.9))?);
    let pairs = carry::align(&before, &after);
    comments
        .iter()
        .map(|a| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let mark = Mark { page: a.page, rect: a.rect.map(f64::from), quads: &a.quads };
            Ok(Carried {
                name: name_of(a),
                kind: a.kind.clone(),
                author: a.author.clone().unwrap_or_default(),
                contents: a.contents.clone().unwrap_or_default(),
                page: a.page,
                xfdf: old.export_comments(old_id, &[a.key()]).map_err(|e| e.to_string())?,
                found: carry::place(&mark, &before, &after, &pairs),
            })
        })
        .collect()
}

/// One XFDF file with these comments at their new positions.
fn together<'a>(placed: impl Iterator<Item = (&'a Carried, &'a Spot)>) -> Option<String> {
    let mut whole: Option<(String, String)> = None;
    let mut inside = String::new();
    for (c, spot) in placed {
        let xfdf = carry::moved(&carry::named(&c.xfdf, &c.name), spot);
        let start = xfdf.find("<annots>")? + "<annots>".len();
        let end = xfdf.rfind("</annots>")?;
        inside.push_str(&xfdf[start..end]);
        whole.get_or_insert_with(|| (xfdf[..start].to_owned(), xfdf[end..].to_owned()));
    }
    whole.map(|(head, tail)| head + &inside + &tail)
}

fn names(doc: Doc) -> HashSet<String> {
    doc.annotations.with_untracked(|list| list.iter().filter_map(|a| a.name.clone()).collect())
}

/// Adds these comments to `doc` as one edit; says how many arrived.
fn add(doc: Doc, placed: &[(&Carried, &Spot)]) -> Result<usize, String> {
    let Some(xfdf) = together(placed.iter().copied()) else { return Ok(0) };
    doc.apply(Edit::ImportData {
        name: "comments from the older version".into(),
        bytes: Arc::new(xfdf.into_bytes()),
    })?;
    let there = names(doc);
    Ok(placed.iter().filter(|(c, _)| there.contains(&c.name)).count())
}

fn comments(n: usize) -> String {
    format!("{n} comment{}", if n == 1 { "" } else { "s" })
}

fn start(ws: Workspace, doc: Doc, path: &Path, place_unsure: bool) -> CommandResult {
    // Open in another tab: as it is there, with what isn't saved yet.
    let open = ws.opened(path);
    if open.is_some_and(|d| d.id == doc.id) {
        return Err("That is the open document itself: choose its older version".to_string());
    }
    let old = match open {
        Some(d) => WorkerCopy::of(d.id)?,
        None => WorkerCopy::of_file(path)?,
    };
    let new = WorkerCopy::of(doc.id)?;
    let (bytes, _) = working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let slot: Arc<Mutex<Vec<Carried>>> = Arc::default();
    let out = slot.clone();
    jobs::run(
        "Finding where the comments belong…",
        move |ctx| {
            *out.lock().unwrap_or_else(|e| e.into_inner()) = find(ctx, old, new)?;
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            jobs::finish(ws, result)?;
            ensure_unchanged(doc.id, &bytes)?;
            let all = std::mem::take(&mut *slot.lock().unwrap_or_else(|e| e.into_inner()));
            finish(doc, all, place_unsure)
        },
    )
}

fn finish(doc: Doc, all: Vec<Carried>, place_unsure: bool) -> CommandResult {
    let there = names(doc);
    let total = all.len();
    let new: Vec<Carried> = all.into_iter().filter(|c| !there.contains(&c.name)).collect();
    let already = total - new.len();
    let (sure, mut unsure): (Vec<_>, Vec<_>) = new.into_iter().partition(|c| match &c.found {
        Found::Sure(_) => true,
        Found::Unsure(spot, _) => place_unsure && spot.is_some(),
    });
    let placed: Vec<(&Carried, &Spot)> = sure
        .iter()
        .filter_map(|c| match &c.found {
            Found::Sure(spot) | Found::Unsure(Some(spot), _) => Some((c, spot)),
            Found::Unsure(None, _) => None,
        })
        .collect();
    let added = add(doc, &placed)?;
    // What the file format couldn't carry is never dropped silently.
    let arrived = names(doc);
    let lost: Vec<Carried> = sure.iter().filter(|c| !arrived.contains(&c.name)).cloned().collect();
    let refused = lost.len();
    unsure.sort_by_key(|c| c.page);
    let listed: Vec<Value> = unsure
        .iter()
        .map(|c| {
            let (spot, why) = match &c.found {
                Found::Unsure(spot, why) => (spot.as_ref(), *why),
                Found::Sure(spot) => (Some(spot), ""),
            };
            json!({
                "kind": c.kind,
                "author": c.author,
                "contents": c.contents,
                "old_page": c.page + 1,
                "reason": why,
                "perhaps_on_page": spot.map(|s| s.page + 1),
            })
        })
        .collect();
    let mut said = if added == 0 && already > 0 && unsure.is_empty() {
        "The comments are already here".to_string()
    } else {
        format!("Carried over {}", comments(added))
    };
    if refused > 0 {
        said += &format!("; {} couldn't be copied", comments(refused));
    }
    if refused > 0 {
        toast::error(said);
    } else {
        toast::success(said);
    }
    if !unsure.is_empty()
        && !command::from_automation()
        && let Some(ui) = UI.with(|slot| *slot.borrow())
    {
        batch(|| {
            ui.doc.set(Some(doc));
            ui.left.set(unsure);
            ui.open.set(true);
        });
    }
    Ok(json!({
        "carried": added,
        "already_there": already,
        "not_copied": refused,
        "unsure": listed,
    }))
}

// ---- The list of unsure ones ----------------------------------------------

/// Where "Place" puts a comment: the best guess, else where it was.
fn spot_for(doc: Doc, c: &Carried) -> Spot {
    match &c.found {
        Found::Sure(spot) | Found::Unsure(Some(spot), _) => spot.clone(),
        Found::Unsure(None, _) => {
            Spot { page: c.page.min(doc.page_count().saturating_sub(1)), put: Put::Shift([0., 0.]) }
        }
    }
}

fn take(ui: Ui, name: &str) {
    ui.left.update(|l| l.retain(|c| c.name != name));
    if ui.left.with_untracked(|l| l.is_empty()) {
        ui.open.set(false);
    }
}

fn place_one(ui: Ui, c: &Carried) {
    let Some(doc) = ui.doc.get_untracked().filter(|d| d.name.is_alive()) else {
        return ui.open.set(false);
    };
    let spot = spot_for(doc, c);
    match add(doc, &[(c, &spot)]) {
        Ok(0) => {
            toast::error("This comment couldn't be copied");
        }
        Ok(_) => {
            crate::viewer::show_page(doc, spot.page);
            take(ui, &c.name);
        }
        Err(error) => {
            toast::error(error);
        }
    }
}

fn body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let left = ui.left.get();
    let doc = ui.doc.get().filter(|d| d.name.is_alive());
    div()
        .w(px(560.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(
            "These may belong elsewhere now. A placed comment can be moved, and Undo takes it away again.",
        ))
        .child(div().id("carry-list").max_h(px(400.)).overflow_y_scroll().flex().flex_col().children(
            left.into_iter().enumerate().map(|(i, c)| {
                let why = match &c.found {
                    Found::Unsure(_, why) => *why,
                    Found::Sure(_) => "",
                };
                let guess = matches!(&c.found, Found::Unsure(Some(_), _) | Found::Sure(_));
                let page = doc.map_or(c.page, |d| spot_for(d, &c).page) + 1;
                let place =
                    if guess { format!("Place on page {page}") } else { format!("Put on page {page}") };
                let text = match c.contents.trim() {
                    "" => format!("({})", c.kind),
                    text => text.to_string(),
                };
                let (placed, skipped) = (c.clone(), c.name.clone());
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .py_2()
                    .when(i > 0, |d| d.border_t_1().border_color(t.border))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(t.scaled(13.)).truncate().child(text))
                            .child(
                                div()
                                    .text_size(t.scaled(11.))
                                    .text_color(t.muted)
                                    .child(format!("Was on page {}: {why}", c.page + 1)),
                            ),
                    )
                    .child(
                        button(("carry-skip", i), "Skip", Variant::Ghost)
                            .on_click(move |_, _, _| take(ui, &skipped)),
                    )
                    .child(
                        button(("carry-place", i), place, Variant::Primary)
                            .on_click(move |_, _, _| place_one(ui, &placed)),
                    )
            }),
        ))
        .child(div().flex().justify_end().child(
            button("carry-close", "Close", Variant::Ghost).on_click(move |_, _, _| ui.open.set(false)),
        ))
}

pub fn dialog() -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return div().into_any_element() };
    modal(ui.open, "Comments to Place", move || body(ui)).into_any_element()
}

// ---- The command ----------------------------------------------------------

fn run(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let place_unsure = args.opt::<bool>("place_unsure")?.unwrap_or(false);
    if let Some(path) = args.opt::<String>("path")? {
        return start(ws, doc, &PathBuf::from(path), place_unsure);
    }
    if command::from_automation() {
        return Err("Give the older version's path".to_string());
    }
    spawn_local(async move {
        let dialog = ripplet::dialogs::OpenDialog::files().prompt("Choose the Older Version");
        if let Some(paths) = ripplet::dialogs::open(dialog).await
            && let Some(path) = paths.first()
            && let Err(error) = start(ws, doc, path, place_unsure)
        {
            toast::error(error);
        }
    })
    .detach();
    Ok(json!({ "prompted": true }))
}

pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("comment.carry_over", "Carry Over Comments…")
            .category("Comment")
            .description("Bring the comments of an older version of this document over to the same words here, as one undoable edit. Comments whose place is unsure are listed with the reason instead of being placed")
            .param(Param::string("path", "The older version, a PDF with comments").optional())
            .param(Param::boolean("place_unsure", "Also place unsure comments at the best guess (default false)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| run(ws, args)),
    );
}
