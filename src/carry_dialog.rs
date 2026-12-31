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
use ripplet::gpui::{Bounds, Pixels, Window, canvas};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::annot::{self, AnnotInfo};
use crate::carry::{self, Found, Mark, Put, Spot};
use crate::doc::{Doc, NEEDS_PASSWORD, PageInfo, WorkerCopy, Workspace, ensure_unchanged, working_source};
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
    /// In the old version, like `rect`, in user space.
    page: usize,
    rect: [f64; 4],
    /// The words it was on, if it marked any.
    on: String,
    /// It alone, with its replies, still at its old position.
    xfdf: String,
    found: Found,
}

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    /// Those the reader still has to place, the first one shown.
    left: Signal<Vec<Carried>>,
    /// How many there were.
    of: Signal<usize>,
    ask: AskPassword,
    /// Choosing the older version among the open documents.
    choose: Signal<bool>,
    /// For which document that is, and whether unsure places are taken too.
    choosing: Signal<Option<(Doc, bool)>>,
}

/// Asks for a protected older version's password.
#[derive(Clone, Copy)]
struct AskPassword {
    open: Signal<bool>,
    password: Signal<String>,
    error: Signal<String>,
    /// What to go on with.
    job: Signal<Option<(Doc, PathBuf, bool)>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    let close = |open: Signal<bool>, of: fn(Ui) -> Option<Doc>| {
        crate::doc::close_with_document(
            ws,
            move || of(ui).filter(|_| open.get_untracked()).map(|d| d.id),
            move || open.set(false),
        );
    };
    close(ui.open, |ui| ui.doc.get_untracked());
    close(ui.choose, |ui| ui.choosing.get_untracked().map(|c| c.0));
    close(ui.ask.open, |ui| ui.ask.job.with_untracked(|j| j.as_ref().map(|j| j.0)));
}

pub fn init() {
    let ask = AskPassword {
        open: signal(false),
        password: signal(String::new()),
        error: signal(String::new()),
        job: signal(None),
    };
    let ui = Ui {
        open: signal(false),
        doc: signal(None),
        left: signal(Vec::new()),
        of: signal(0),
        ask,
        choose: signal(false),
        choosing: signal(None),
    };
    // However a dialog is dismissed: nothing is lost silently, and no
    // password stays around.
    effect(move || {
        if !ui.open.get() {
            let left = untrack(|| ui.left.with(Vec::len));
            if left > 0 {
                ui.left.set(Vec::new());
                toast::info(format!("{} not placed. Carry over again to see them.", comments(left)));
            }
        }
    });
    effect(move || {
        if !ask.open.get() {
            batch(|| {
                ask.password.set(String::new());
                ask.error.set(String::new());
                ask.job.set(None);
            });
        }
    });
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
    let again = old.clone();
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
    ctx.progress(0.92);
    let pairs = carry::align(&before, &after);
    // Copying a comment reads the document anew: several threads share that.
    let share = comments.len().div_ceil(8).max(16);
    let copied: Vec<Result<Vec<String>, String>> = std::thread::scope(|scope| {
        let threads: Vec<_> = comments
            .chunks(share)
            .map(|some| {
                let again = again.clone();
                scope.spawn(move || {
                    let (session, id) = again.open()?;
                    some.iter()
                        .map(|a| {
                            if ctx.cancelled() {
                                return Err(CANCELLED.to_string());
                            }
                            session.export_comments(id, &[a.key()]).map_err(|e| e.to_string())
                        })
                        .collect()
                })
            })
            .collect();
        let lost = || Err("Copying the comments failed".to_string());
        threads.into_iter().map(|t| t.join().unwrap_or_else(|_| lost())).collect()
    });
    let copied: Vec<String> = copied.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    comments
        .iter()
        .zip(copied)
        .map(|(a, xfdf)| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let rect = a.rect.map(f64::from);
            let mark = Mark { page: a.page, rect, quads: &a.quads };
            Ok(Carried {
                name: name_of(a),
                kind: a.kind.clone(),
                author: a.author.clone().unwrap_or_default(),
                contents: a.contents.clone().unwrap_or_default(),
                page: a.page,
                rect,
                on: carry::marked_words(&mark, &before),
                xfdf,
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

fn start(
    ws: Workspace,
    doc: Doc,
    path: &Path,
    password: Option<String>,
    place_unsure: bool,
) -> CommandResult {
    let tried = password.is_some();
    // Open in another tab: as it is there, with what isn't saved yet.
    let open = ws.opened(path);
    if open.is_some_and(|d| d.id == doc.id) {
        return Err("That is the open document itself: choose its older version".to_string());
    }
    let old = open.map(|d| WorkerCopy::of(d.id)).transpose()?;
    let new = WorkerCopy::of(doc.id)?;
    let (bytes, _) = working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let slot: Arc<Mutex<Vec<Carried>>> = Arc::default();
    let out = slot.clone();
    let path = path.to_path_buf();
    let file = path.clone();
    jobs::run(
        "Finding where the comments belong…",
        move |ctx| {
            // Read here: the file may be large, or far away.
            let old = match old {
                Some(old) => old,
                None => WorkerCopy::of_file(&file, password)?,
            };
            *out.lock().unwrap_or_else(|e| e.into_inner()) = find(ctx, old, new)?;
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            if result.as_ref().err().is_some_and(|e| e == NEEDS_PASSWORD) {
                let error = if tried { "Incorrect password. Try again." } else { "" };
                if command::from_automation() {
                    let why = if tried { "is wrong" } else { "is needed: give it as `password`" };
                    return Err(format!("The older version's password {why}"));
                }
                if let Some(ask) = UI.with(|slot| slot.borrow().map(|ui| ui.ask)) {
                    batch(|| {
                        ask.job.set(Some((doc, path, place_unsure)));
                        ask.error.set(error.to_string());
                        ask.open.set(true);
                    });
                }
                return Ok(json!({ "prompted": true }));
            }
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
                "was_on": c.on,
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
            ui.of.set(unsure.len());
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

/// Places these at their spots, in one step to undo, and shows the last.
fn place_these(ui: Ui, these: &[Carried]) {
    let Some(doc) = ui.doc.get_untracked().filter(|d| d.name.is_alive()) else {
        return ui.open.set(false);
    };
    let spots: Vec<Spot> = these.iter().map(|c| spot_for(doc, c)).collect();
    let placed: Vec<(&Carried, &Spot)> = these.iter().zip(&spots).collect();
    if let Err(error) = add(doc, &placed) {
        toast::error(error);
        return;
    }
    let there = names(doc);
    let failed = these.iter().filter(|c| !there.contains(&c.name)).count();
    if failed > 0 {
        toast::error(format!("{} couldn't be copied", comments(failed)));
    }
    if let (Some(c), Some(spot)) = (these.last(), spots.last()) {
        let key = doc.annotations.with_untracked(|l| {
            l.iter().find(|a| a.name.as_deref() == Some(c.name.as_str())).map(AnnotInfo::key)
        });
        let top = doc
            .pages
            .with_untracked(|p| p.get(spot.page).map(|p| view_box(p, carry::box_at(spot, c.rect))[1] - 60.));
        crate::viewer::show_place(doc, spot.page, top.map(|t| t.max(0.)));
        doc.selected_annot.set(key);
    }
    batch(|| {
        for c in these {
            take(ui, &c.name);
        }
    });
}

/// A user-space box as displayed: from the page's top left, in points.
fn view_box(page: &PageInfo, r: [f64; 4]) -> [f32; 4] {
    let (a, b) = (page.user_to_view_f64(r[0], r[1]), page.user_to_view_f64(r[2], r[3]));
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])].map(|v| v as f32)
}

/// The size of the picture of a place, at a page's own size.
const PICTURE: (f32, f32) = (560., 230.);

/// The page around `spot`, with the comment's box drawn in.
fn picture(doc: Doc, spot: &Spot, rect: [f64; 4]) -> AnyElement {
    let t = use_theme();
    let pages = doc.pages.get();
    let Some(info) = pages.get(spot.page) else { return div().into_any_element() };
    let (w, h) = PICTURE;
    let (pw, ph) = (info.width, info.height);
    let b = view_box(info, carry::box_at(spot, rect));
    // The place in the middle, without going beyond the page's edges.
    let from = |lo: f32, hi: f32, page: f32, view: f32| {
        if page <= view { (page - view) / 2. } else { ((lo + hi - view) / 2.).clamp(0., page - view) }
    };
    let (x, y) = (from(b[0], b[2], pw, w), from(b[1], b[3], ph, h));
    let (look, id, page, edge) = (doc.look.get(), doc.id, spot.page, t.border);
    // A finished page image shows up on the next tick.
    crate::pages::tick();
    let paint = canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            crate::pages::paint_page(window, id, look, page, (pw, ph), bounds, edge, false);
        },
    );
    div()
        .debug_selector(|| "carry-picture".into())
        .relative()
        .w(px(w))
        .h(px(h))
        .flex_none()
        .overflow_hidden()
        .rounded_md()
        .border_1()
        .border_color(t.border)
        .bg(t.background)
        .child(paint.absolute().left(px(-x)).top(px(-y)).w(px(pw)).h(px(ph)))
        .child(
            div()
                .absolute()
                .left(px(b[0] - x - 3.))
                .top(px(b[1] - y - 3.))
                .w(px((b[2] - b[0]).max(8.) + 6.))
                .h(px((b[3] - b[1]).max(8.) + 6.))
                .rounded_sm()
                .border_2()
                .border_color(t.accent)
                .bg(t.accent.opacity(0.15)),
        )
        .into_any_element()
}

fn body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let left = ui.left.get();
    let doc = ui.doc.get().filter(|d| d.name.is_alive());
    let (Some(c), Some(doc)) = (left.first().cloned(), doc) else {
        return div().into_any_element();
    };
    let of = ui.of.get();
    let spot = spot_for(doc, &c);
    let (guess, why) = match &c.found {
        Found::Unsure(spot, why) => (spot.is_some(), *why),
        Found::Sure(_) => (true, ""),
    };
    let label = crate::doc::page_label(&doc.pages.get(), spot.page);
    let said = match c.contents.trim() {
        "" => format!("A {} without text", c.kind),
        text => text.to_string(),
    };
    let note = if guess { "Best guess" } else { "No place found. Where it used to be" };
    let more = left.len() - 1;
    let (one, skipped) = (c.clone(), c.name.clone());
    let quote = |label: &'static str, text: String| {
        div()
            .flex()
            .gap_2()
            .child(div().w(px(64.)).flex_none().text_color(t.muted).child(label))
            .child(div().flex_1().min_w_0().max_h(px(72.)).overflow_hidden().child(text))
    };
    div()
        .w(px(PICTURE.0))
        .flex()
        .flex_col()
        .gap_3()
        .text_size(t.scaled(13.))
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child(format!("{} of {of}. Not placed for you because {why}.", of.saturating_sub(more))),
        )
        .child(quote("Comment", said))
        .when(!c.on.is_empty(), |d| d.child(quote("Was on", format!("“{}”", c.on))))
        .child(div().text_color(t.muted).child(format!("{note}: page {label}")))
        .child(picture(doc, &spot, c.rect))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().when(more > 0, |d| {
                    let all = left.clone();
                    d.child(
                        button("carry-rest", format!("Place all {}", left.len()), Variant::Ghost)
                            .on_click(move |_, _, _| place_these(ui, &all)),
                    )
                }))
                .child(
                    button("carry-skip", "Skip", Variant::Ghost).on_click(move |_, _, _| take(ui, &skipped)),
                )
                .child(
                    button("carry-place", "Place Here", Variant::Primary)
                        .on_click(move |_, _, _| place_these(ui, std::slice::from_ref(&one))),
                ),
        )
        .into_any_element()
}

fn go_on(ask: AskPassword) {
    let password = ask.password.get_untracked();
    let Some((doc, path, place_unsure)) = ask.job.get_untracked() else { return };
    let Some(ws) = WORKSPACE.with(|w| *w.borrow()) else { return };
    if password.is_empty() {
        return ask.error.set("Enter a password.".to_string());
    }
    ask.open.set(false);
    if let Err(error) = start(ws, doc, &path, Some(password), place_unsure) {
        toast::error(error);
    }
}

fn password_body(ask: AskPassword) -> impl IntoElement {
    let t = use_theme();
    let error = ask.error.get();
    div()
        .w(px(380.))
        .flex()
        .flex_col()
        .gap_3()
        .text_size(t.scaled(13.))
        .child(
            div()
                .text_color(t.muted)
                .child("The older version is protected. Enter its password to read its comments."),
        )
        .when(!error.is_empty(), |d| d.child(div().text_color(t.danger).child(error)))
        .child(
            text_input(ask.password)
                .key("carry-password")
                .password()
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Password")
                .on_submit(move |_| go_on(ask)),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("carry-password-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ask.open.set(false)),
                )
                .child(
                    button("carry-password-go", "Continue", Variant::Primary)
                        .on_click(move |_, _, _| go_on(ask)),
                ),
        )
}

pub fn dialog() -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return div().into_any_element() };
    div()
        .child(wide_modal(ui.open, "Where Does This Comment Belong?", PICTURE.0 + 40., move || body(ui)))
        .child(crate::view::dialog(ui.choose, "Carry Over Comments", move || choose_body(ui)))
        .child(crate::view::dialog(ui.ask.open, "Password Required", move || password_body(ui.ask)))
        .into_any_element()
}

// ---- Choosing the older version -------------------------------------------

/// The open files that may be the older version of `doc`.
fn others(ws: Workspace, doc: Doc) -> Vec<(Doc, PathBuf)> {
    let docs = ws.docs.get();
    docs.into_iter().filter(|d| d.id != doc.id).filter_map(|d| Some((d, d.path.get()?))).collect()
}

fn choose_file(ws: Workspace, doc: Doc, place_unsure: bool) {
    spawn_local(async move {
        let dialog = ripplet::dialogs::OpenDialog::files().prompt("Choose the Older Version");
        if let Some(paths) = crate::doc::ask_open(doc, dialog).await
            && let Some(path) = paths.first()
            && let Err(error) = start(ws, doc, path, None, place_unsure)
        {
            toast::error(error);
        }
    })
    .detach();
}

fn choose_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let ws = WORKSPACE.with(|w| *w.borrow());
    let Some((ws, doc)) = ws.and_then(|ws| Some((ws, ws.doc()?))) else {
        return div().into_any_element();
    };
    let place_unsure = ui.choosing.get().is_some_and(|c| c.1);
    let rows = others(ws, doc).into_iter().enumerate().map(|(i, (old, path))| {
        let n = old.annotations.with(|l| l.iter().filter(|a| a.is_comment()).count());
        button(("carry-from", i), format!("{} ({})", old.name.get(), comments(n)), Variant::Ghost)
            .w_full()
            .justify_start()
            .border_1()
            .border_color(t.border)
            .on_click(move |_, _, _| {
                ui.choose.set(false);
                if let Err(error) = start(ws, doc, &path, None, place_unsure) {
                    toast::error(error);
                }
            })
    });
    div()
        .w(px(420.))
        .flex()
        .flex_col()
        .gap_3()
        .text_size(t.scaled(13.))
        .child(
            div()
                .text_color(t.muted)
                .child(format!("Bring comments over to {}. Where is the older version?", doc.name.get())),
        )
        .child(
            div()
                .id("carry-open")
                .max_h(px(300.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .children(rows),
        )
        .child(div().flex().justify_end().child(
            button("carry-file", "Choose a File…", Variant::Primary).on_click(move |_, _, _| {
                ui.choose.set(false);
                choose_file(ws, doc, place_unsure);
            }),
        ))
        .into_any_element()
}

// ---- The command ----------------------------------------------------------

fn run(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let place_unsure = args.opt::<bool>("place_unsure")?.unwrap_or(false);
    if let Some(path) = args.opt::<String>("path")? {
        return start(ws, doc, &PathBuf::from(path), args.opt::<String>("password")?, place_unsure);
    }
    if command::from_automation() {
        return Err("Give the older version's path".to_string());
    }
    let ui = UI.with(|slot| *slot.borrow());
    match ui {
        Some(ui) if !others(ws, doc).is_empty() => {
            ui.choosing.set(Some((doc, place_unsure)));
            ui.choose.set(true);
        }
        _ => choose_file(ws, doc, place_unsure),
    }
    Ok(json!({ "prompted": true }))
}

pub fn register_commands(ws: Workspace) {
    WORKSPACE.with(|w| *w.borrow_mut() = Some(ws));
    command::register(
        Command::new("comment.carry_over", "Carry Over Comments…")
            .category("Comment")
            .description("Bring the comments of an older version of this document over to the same words here, as one undoable edit. Comments whose place is unsure are listed with the reason instead of being placed")
            .param(Param::string("path", "The older version, a PDF with comments").optional())
            .param(Param::string("password", "The older version's password, if it is protected").optional())
            .param(Param::boolean("place_unsure", "Also place unsure comments at the best guess (default false)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| run(ws, args)),
    );
}
