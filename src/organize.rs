//! Organize pages: a virtualized grid of page thumbnails with multi-select,
//! a toolbar, keyboard navigation, drag reordering, and the page commands.
//!
//! Only the cells in view are built and painted, through the same shared
//! [`pages::paint_page`] cache the page view and thumbnails use. Selection
//! lives in `Doc::selected`, so it is shared with the thumbnails panel and
//! survives switching tabs. Every page edit goes through [`Doc::apply`], so
//! the engine's undo history labels and reverses it.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::view::use_theme;
use pdfcraft_engine::{Edit, FieldConflicts};
use ripplet::gpui::{Bounds, FontWeight, MouseButton, Pixels, ScrollEvent, Window, canvas, fill, px};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{Doc, WorkerCopy};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::pages;

/// Cell and thumbnail geometry, in logical pixels.
const CELL_W: f32 = 172.;
const THUMB_W: f32 = 148.;
const THUMB_H: f32 = 196.;
const LABEL_H: f32 = 22.;
const CELL_H: f32 = THUMB_H + LABEL_H;
const GAP: f32 = 16.;
const PAD: f32 = 24.;

/// Pages of a document up to this size are copied at once, without a progress
/// dialog flashing by. Small in tests, so they cover both ways.
const INSTANT_COPY: usize = if cfg!(test) { 100_000 } else { 4_000_000 };

/// Pages copied in Organize mode, ready to paste.
#[derive(Clone)]
struct PageClip {
    /// The document the pages were copied from: pasting back into it merges
    /// form fields with the same names instead of renaming them.
    from: pdfcraft_engine::DocId,
    name: String,
    bytes: Arc<Vec<u8>>,
}

thread_local! {
    static PAGE_CLIP: RefCell<Option<PageClip>> = const { RefCell::new(None) };
}

/// Organize mode: whether the grid is shown, toggled by `view.organize`.
pub fn toggle(doc: Doc) -> bool {
    let on = !doc.organize.get_untracked();
    doc.organize.set(on);
    if on {
        // A selection left on other pages from the thumbnails does not
        // follow the page being read; start over from the current page.
        let current = doc.current.get_untracked();
        let selected = doc.selected.get_untracked();
        if !selected.is_empty() && !selected.contains(&current) {
            doc.selected.set(BTreeSet::new());
        }
        doc.select_anchor.set(Some(current));
    } else {
        // Return to the page the user was last looking at in the grid.
        doc.go_to.set(Some(doc.current.get_untracked()));
    }
    on
}

/// Opens a page in the normal page view and leaves the organizer.
fn open_in_viewer(doc: Doc, page: usize) {
    let page = page.min(doc.page_count().saturating_sub(1));
    doc.current.set(page);
    doc.selected.set(BTreeSet::from([page]));
    doc.select_anchor.set(Some(page));
    doc.organize.set(false);
    doc.go_to.set(Some(page));
}

/// The pages page commands act on: the selection, or the current page.
pub fn targets(doc: Doc) -> Vec<usize> {
    let n = doc.page_count();
    if n == 0 {
        return Vec::new();
    }
    let selected: Vec<usize> = doc.selected.get_untracked().into_iter().filter(|p| *p < n).collect();
    if !selected.is_empty() {
        return selected;
    }
    vec![doc.current.get_untracked().min(n - 1)]
}

/// State shared by automation results and the UI.
fn state_json(doc: Doc) -> Value {
    let pages = doc.pages.get_untracked();
    let selected: Vec<usize> = doc.selected.get_untracked().iter().map(|p| p + 1).collect();
    let current = doc.current.get_untracked().min(pages.len().saturating_sub(1));
    json!({
        "page_count": pages.len(),
        "selected": selected,
        "current_page": current + 1,
    })
}

/// Selects `count` pages starting at `start` and makes the first current.
fn select_range(doc: Doc, start: usize, count: usize) {
    let n = doc.page_count();
    if n == 0 {
        doc.selected.set(BTreeSet::new());
        doc.current.set(0);
        doc.select_anchor.set(None);
        return;
    }
    let start = start.min(n - 1);
    let end = (start + count).min(n);
    doc.selected.set((start..end).collect());
    doc.current.set(start);
    doc.select_anchor.set(Some(start));
}

/// Rotates the target pages by `degrees` (positive is clockwise).
pub fn rotate(doc: Doc, degrees: i64) -> Result<Value, String> {
    let pages = targets(doc);
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    doc.apply(Edit::RotatePages { pages, degrees })?;
    Ok(state_json(doc))
}

/// Deletes the target pages, keeping at least one page in the document.
pub fn delete(doc: Doc) -> Result<Value, String> {
    delete_pages(doc, targets(doc))
}

fn delete_pages(doc: Doc, pages: Vec<usize>) -> Result<Value, String> {
    let n = doc.page_count();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    if pages.len() >= n {
        return Err("A document must keep at least one page".to_string());
    }
    let current = doc.current.get_untracked();
    doc.apply(Edit::DeletePages { pages: pages.clone() })?;
    let new_n = doc.page_count();
    let current = if pages.contains(&current) {
        let first = pages[0];
        first.min(new_n.saturating_sub(1))
    } else {
        let before = pages.iter().filter(|p| **p < current).count();
        current.saturating_sub(before).min(new_n.saturating_sub(1))
    };
    doc.selected.set(BTreeSet::new());
    doc.current.set(current);
    doc.select_anchor.set(Some(current));
    Ok(state_json(doc))
}

/// Inserts a blank page after the selection, at the last selected page's size.
pub fn insert_blank(doc: Doc) -> Result<Value, String> {
    let pages = targets(doc);
    let n = doc.page_count();
    let (at, width, height) = if let Some(&last) = pages.last() {
        let info = doc
            .pages
            .get_untracked()
            .get(last)
            .cloned()
            .ok_or_else(|| "The selected page no longer exists".to_string())?;
        (last + 1, info.width.max(1.) as f64, info.height.max(1.) as f64)
    } else {
        (n, 612., 792.)
    };
    doc.apply(Edit::InsertBlankPage { at, width, height })?;
    select_range(doc, at, 1);
    Ok(state_json(doc))
}

/// Reads `path` and inserts all of its pages after the selection.
pub fn insert_from_file(doc: Doc, path: &Path) -> Result<Value, String> {
    let (name, bytes) = read_source(path)?;
    insert_bytes(doc, name, bytes)
}

/// [`insert_from_file`] that reads the file in the background: it may be
/// large, or far away.
pub async fn insert_read(doc: Doc, path: PathBuf) -> Result<(), String> {
    let (name, bytes) = spawn_background(async move { read_source(&path) }).await?;
    if crate::doc::still_open(doc) { insert_bytes(doc, name, bytes).map(|_| ()) } else { Ok(()) }
}

fn read_source(path: &Path) -> Result<(String, Vec<u8>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let name =
        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    Ok((name, bytes))
}

/// Inserts pages from in-memory PDF bytes after the selection.
fn insert_bytes(doc: Doc, name: String, bytes: Vec<u8>) -> Result<Value, String> {
    let pages = targets(doc);
    let old_n = doc.page_count();
    let at = pages.last().map_or(old_n, |p| p + 1).min(old_n);
    doc.apply(Edit::InsertPagesFrom {
        name,
        bytes: Arc::new(bytes),
        pages: None,
        at,
        field_conflicts: FieldConflicts::Rename,
    })?;
    let new_n = doc.page_count();
    let inserted = new_n.saturating_sub(old_n);
    if inserted > 0 {
        select_range(doc, at, inserted);
    }
    let mut value = state_json(doc);
    if let Value::Object(map) = &mut value {
        map.insert("inserted".to_string(), json!(inserted));
    }
    Ok(value)
}

/// Moves the target pages one position earlier.
pub fn move_earlier(doc: Doc) -> Result<Value, String> {
    let pages = targets(doc);
    let Some(&first) = pages.first() else {
        return Err("The document has no pages".to_string());
    };
    if first == 0 {
        return Ok(state_json(doc));
    }
    let to = first - 1;
    commit_move(doc, &pages, to)?;
    Ok(state_json(doc))
}

/// Moves the target pages one position later.
pub fn move_later(doc: Doc) -> Result<Value, String> {
    let pages = targets(doc);
    let n = doc.page_count();
    let Some(&last) = pages.last() else {
        return Err("The document has no pages".to_string());
    };
    if last + 1 >= n {
        return Ok(state_json(doc));
    }
    let to = pages[0] + 1;
    commit_move(doc, &pages, to)?;
    Ok(state_json(doc))
}

/// Moves the target pages to start at the 1-based page position `to`.
pub fn move_to(doc: Doc, to: i64) -> Result<Value, String> {
    let n = doc.page_count();
    let pages = targets(doc);
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    if to < 1 || to as usize > n {
        return Err(format!("The document has pages 1 to {n}"));
    }
    let count = pages.len();
    let engine_to = ((to - 1) as usize).min(n.saturating_sub(count));
    commit_move(doc, &pages, engine_to)?;
    Ok(state_json(doc))
}

/// Applies a move, unless it would leave the pages where they already are,
/// and selects the moved pages at their new position.
fn commit_move(doc: Doc, pages: &[usize], to: usize) -> Result<(), String> {
    let contiguous = pages.windows(2).all(|w| w[1] == w[0] + 1);
    if contiguous && to == pages[0] {
        select_range(doc, to, pages.len());
        return Ok(());
    }
    doc.apply(Edit::MovePages { pages: pages.to_vec(), to })?;
    select_range(doc, to, pages.len());
    Ok(())
}

/// Duplicates the target pages right after the last of them.
pub fn duplicate(doc: Doc) -> Result<Value, String> {
    let pages = targets(doc);
    let Some(&last) = pages.last() else {
        return Err("The document has no pages".to_string());
    };
    let count = pages.len();
    doc.apply(Edit::DuplicatePages { pages, at: None })?;
    select_range(doc, last + 1, count);
    Ok(state_json(doc))
}

/// Duplicates the target pages before the first of them.
pub fn duplicate_before(doc: Doc) -> Result<Value, String> {
    let pages = targets(doc);
    let Some(&first) = pages.first() else {
        return Err("The document has no pages".to_string());
    };
    let count = pages.len();
    doc.apply(Edit::DuplicatePages { pages, at: Some(first) })?;
    select_range(doc, first, count);
    Ok(state_json(doc))
}

/// Copies the target pages into the app's page clipboard, optionally deleting
/// them from the document (Cut) as one undoable edit.
pub fn copy_pages(doc: Doc, cut: bool) -> Result<Value, String> {
    let pages = targets(doc);
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    if cut {
        let n = doc.page_count();
        if pages.len() >= n {
            return Err("A document must keep at least one page".to_string());
        }
    }
    let source = crate::doc::working_source(doc.id).ok_or("The document is no longer open")?.0;
    if source.len() <= INSTANT_COPY {
        let bytes = crate::doc::with_session(|s| s.extract(doc.id, &pages)).map_err(|e| e.to_string())?;
        return copied(doc, &pages, bytes, cut);
    }
    // Copying from a large document takes long enough to notice.
    let copy = WorkerCopy::of(doc.id)?;
    let extracted = Arc::new(std::sync::Mutex::new(None));
    let result = extracted.clone();
    let wanted = pages.clone();
    jobs::run(
        if cut { "Cutting pages…" } else { "Copying pages…" },
        move |ctx| {
            let (session, id) = copy.open()?;
            ctx.progress(0.5);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let bytes = session.extract(id, &wanted).map_err(|e| e.to_string())?;
            *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(bytes);
            Ok(Outcome { value: Value::Null, open: None, toast: None })
        },
        move |outcome| {
            outcome?;
            crate::doc::ensure_unchanged(doc.id, &source)?;
            let bytes = extracted.lock().unwrap_or_else(|e| e.into_inner()).take();
            copied(doc, &pages, bytes.ok_or("Nothing was copied")?, cut)
        },
    )
}

/// Keeps copied pages for pasting, and deletes them when they were cut.
fn copied(doc: Doc, pages: &[usize], bytes: Arc<Vec<u8>>, cut: bool) -> Result<Value, String> {
    let count = pages.len();
    let name = doc.name.get_untracked();
    clip_store(PageClip { from: doc.id, name: name.clone(), bytes });
    if cut {
        delete_pages(doc, pages.to_vec())?;
    }
    let mut value = state_json(doc);
    if let Value::Object(map) = &mut value {
        map.insert("copied".to_string(), json!(count));
        map.insert("cut".to_string(), json!(cut));
        map.insert("clip_pages".to_string(), json!(count));
        map.insert("clip_from".to_string(), json!(name));
    }
    Ok(value)
}

fn clip_store(clip: PageClip) {
    PAGE_CLIP.with(|c| *c.borrow_mut() = Some(clip));
}

/// Pastes the page clipboard's pages after the last selected page, as one
/// undoable edit.
pub fn paste_pages(doc: Doc) -> Result<Value, String> {
    let Some(clip) = PAGE_CLIP.with(|c| c.borrow().clone()) else {
        return Err("There are no copied pages to paste".to_string());
    };
    let pages = targets(doc);
    let old_n = doc.page_count();
    let at = pages.last().map_or(old_n, |p| p + 1).min(old_n);
    let conflicts = if clip.from == doc.id { FieldConflicts::Merge } else { FieldConflicts::Rename };
    doc.apply(Edit::InsertPagesFrom {
        name: clip.name.clone(),
        bytes: clip.bytes,
        pages: None,
        at,
        field_conflicts: conflicts,
    })?;
    let new_n = doc.page_count();
    let inserted = new_n.saturating_sub(old_n);
    if inserted > 0 {
        select_range(doc, at, inserted);
    }
    let mut value = state_json(doc);
    if let Value::Object(map) = &mut value {
        map.insert("pasted".to_string(), json!(inserted));
        map.insert("from".to_string(), json!(clip.name));
    }
    Ok(value)
}

/// Reverses the selected pages among themselves; with fewer than two
/// selected pages (or no selection), reverses the whole document.
pub fn reverse(doc: Doc) -> Result<Value, String> {
    let n = doc.page_count();
    let targets = targets(doc);
    let whole = targets.len() < 2;
    let pages: Vec<usize> = if whole { (0..n).collect() } else { targets };
    if pages.len() < 2 {
        return Err("Reversing needs at least two pages".to_string());
    }
    doc.apply(Edit::ReversePages { pages })?;
    if whole {
        let n = doc.page_count();
        if n > 0 {
            let selected: BTreeSet<usize> = doc.selected.get_untracked().iter().map(|p| n - 1 - p).collect();
            doc.selected.set(selected);
            let current = doc.current.get_untracked().min(n - 1);
            doc.current.set(n - 1 - current);
            if let Some(anchor) = doc.select_anchor.get_untracked() {
                doc.select_anchor.set(Some(n - 1 - anchor.min(n - 1)));
            }
        }
    }
    Ok(state_json(doc))
}

/// Selects every page.
pub fn select_all(doc: Doc) -> Result<Value, String> {
    let n = doc.page_count();
    doc.selected.set((0..n).collect());
    if n > 0 {
        let current = doc.current.get_untracked().min(n - 1);
        doc.select_anchor.set(Some(current));
    }
    Ok(state_json(doc))
}

/// Replaces the selection with the 0-based `pages`, making the first current.
pub fn select_pages(doc: Doc, pages: &[usize]) -> Result<Value, String> {
    let n = doc.page_count();
    if pages.iter().any(|p| *p >= n) {
        return Err(format!("The document has pages 1 to {n}"));
    }
    let set: BTreeSet<usize> = pages.iter().copied().collect();
    let first = set.iter().next().copied();
    doc.selected.set(set);
    if let Some(first) = first {
        doc.current.set(first);
        doc.select_anchor.set(Some(first));
    } else {
        doc.select_anchor.set(None);
    }
    Ok(state_json(doc))
}

/// Drops the drag of `pages` at `gap` (a position in the current full page
/// order, 0..=page count).
pub fn reorder(doc: Doc, mut pages: Vec<usize>, gap: usize) -> Result<(), String> {
    let n = doc.page_count();
    pages.sort_unstable();
    pages.dedup();
    pages.retain(|p| *p < n);
    if pages.is_empty() {
        return Ok(());
    }
    let gap = gap.min(n);
    let to = gap - pages.iter().filter(|p| **p < gap).count();
    commit_move(doc, &pages, to)
}

// ===========================================================================
// Move-to-page dialog
// ===========================================================================

#[derive(Clone, Copy)]
struct MoveDialog {
    open: Signal<bool>,
    page: Signal<String>,
    doc: Signal<Option<Doc>>,
}

thread_local! {
    static MOVE_DIALOG: RefCell<Option<MoveDialog>> = const { RefCell::new(None) };
}

/// Creates the organizer's app-wide dialog signals. Call once in the app's
/// root component.
pub fn init() {
    MOVE_DIALOG.with(|d| {
        *d.borrow_mut() =
            Some(MoveDialog { open: signal(false), page: signal(String::new()), doc: signal(None) });
    });
}

fn move_dialog() -> Option<MoveDialog> {
    MOVE_DIALOG.with(|d| *d.borrow())
}

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: crate::doc::Workspace) {
    let Some(dialog) = move_dialog() else { return };
    crate::doc::close_with_document(ws, dialog.open, move || dialog.doc.get().map(|d| d.id));
}

/// Asks for a destination page for `pages.move-to` when it is run from a
/// menu or the palette without a `to` argument.
pub fn prompt_move_to(doc: Doc) {
    let Some(dialog) = move_dialog() else { return };
    let n = doc.page_count();
    let current = doc.current.get_untracked().min(n.saturating_sub(1));
    dialog.page.set((current + 1).to_string());
    dialog.doc.set(Some(doc));
    dialog.open.set(true);
}

fn confirm_move(dialog: MoveDialog) {
    let Some(doc) = dialog.doc.get_untracked() else {
        dialog.open.set(false);
        return;
    };
    let Ok(to) = dialog.page.get_untracked().trim().parse::<i64>() else {
        toast::error("Enter a page number");
        return;
    };
    match move_to(doc, to) {
        Ok(_) => dialog.open.set(false),
        Err(e) => {
            toast::error(e);
        }
    }
}

/// The app-wide "Move to page" modal, shown while it is open.
pub fn dialog() -> AnyElement {
    let Some(dialog) = move_dialog() else { return div().into_any_element() };
    crate::view::dialog(dialog.open, "Move Pages", move || move_dialog_body(dialog)).into_any_element()
}

/// Whether the grid of `doc` takes the keys. Its commands are still there, and
/// asked by the menus, for a moment after the document was closed.
fn organizing(doc: Doc) -> bool {
    doc.is_open() && doc.organize.get_untracked()
}

fn move_dialog_body(dialog: MoveDialog) -> impl IntoElement {
    let t = use_theme();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Move the selected pages to this page position (numbered from 1):"),
        )
        .child(
            text_input(dialog.page)
                .key("move-to-page")
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Page number")
                .on_submit(move |_| confirm_move(dialog)),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("move-to-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| dialog.open.set(false)),
                )
                .child(
                    button("move-to-ok", "Move", Variant::Primary)
                        .on_click(move |_, _, _| confirm_move(dialog)),
                ),
        )
}

// ===========================================================================
// Grid view
// ===========================================================================

#[derive(Clone, Copy, Debug)]
struct GridMetrics {
    viewport: (f32, f32),
    cols: usize,
    offset_x: f32,
    content_h: f32,
    count: usize,
}

impl GridMetrics {
    fn new(viewport: (f32, f32), count: usize) -> Self {
        let vw = viewport.0.max(0.);
        let cols = (((vw - 2. * PAD + GAP) / (CELL_W + GAP)).floor() as usize).max(1);
        let content_w = cols as f32 * CELL_W + cols.saturating_sub(1) as f32 * GAP;
        let offset_x = ((vw - content_w) / 2.).max(PAD);
        let rows = count.div_ceil(cols);
        let content_h = if rows == 0 {
            viewport.1
        } else {
            2. * PAD + rows as f32 * CELL_H + rows.saturating_sub(1) as f32 * GAP
        };
        GridMetrics { viewport, cols, offset_x, content_h, count }
    }

    fn max_scroll(&self) -> f32 {
        (self.content_h - self.viewport.1).max(0.)
    }

    fn cell_x(&self, col: usize) -> f32 {
        self.offset_x + col as f32 * (CELL_W + GAP)
    }

    fn cell_y(&self, row: usize) -> f32 {
        PAD + row as f32 * (CELL_H + GAP)
    }

    /// Scroll offset that brings `index`'s cell into view.
    fn ensure_visible(&self, scroll_y: f32, index: usize) -> f32 {
        if index >= self.count || self.viewport.1 <= 0. {
            return scroll_y;
        }
        let row = index / self.cols;
        let top = self.cell_y(row);
        let bottom = top + CELL_H;
        let vh = self.viewport.1;
        let margin = 12f32.min(vh / 4.);
        let mut sy = scroll_y;
        if top < sy + margin {
            sy = top - margin;
        } else if bottom > sy + vh - margin {
            sy = bottom - vh + margin;
        }
        sy.clamp(0., self.max_scroll())
    }
}

/// The cell under a point in the grid area, with `scroll_y` applied.
fn cell_at(local: (f32, f32), m: &GridMetrics, scroll_y: f32, count: usize) -> Option<usize> {
    if count == 0 || m.viewport.0 <= 0. || m.viewport.1 <= 0. {
        return None;
    }
    let x = local.0 - m.offset_x;
    let y = local.1 + scroll_y - PAD;
    if x < 0. || y < 0. {
        return None;
    }
    let col = (x / (CELL_W + GAP)).floor();
    let row = (y / (CELL_H + GAP)).floor();
    if col < 0. || row < 0. {
        return None;
    }
    let (col, row) = (col as usize, row as usize);
    if col >= m.cols {
        return None;
    }
    let within_x = x - col as f32 * (CELL_W + GAP);
    let within_y = y - row as f32 * (CELL_H + GAP);
    if within_x > CELL_W || within_y > CELL_H {
        return None;
    }
    let i = row * m.cols + col;
    (i < count).then_some(i)
}

/// The gap (0..=count) nearest a point in the grid area during a drag.
fn drop_gap_at(local: (f32, f32), m: &GridMetrics, scroll_y: f32, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let content_y = local.1 + scroll_y;
    if content_y < PAD {
        return 0;
    }
    let row = ((content_y - PAD) / (CELL_H + GAP)).floor().max(0.) as usize;
    let total_rows = count.div_ceil(m.cols);
    if row >= total_rows {
        return count;
    }
    let x = local.0 - m.offset_x;
    let base = row * m.cols;
    if x < 0. {
        return base.min(count);
    }
    let col_f = (x / (CELL_W + GAP)).floor();
    if col_f < 0. {
        return base.min(count);
    }
    let col = col_f as usize;
    if col >= m.cols {
        return ((row + 1) * m.cols).min(count);
    }
    let within = x - col_f * (CELL_W + GAP);
    let idx = row * m.cols + col;
    let gap = if within < CELL_W / 2. { idx } else { idx + 1 };
    gap.min(count)
}

/// The organizer view of a document: toolbar over the virtualized grid.
pub fn view(doc: Doc) -> Component {
    component(move || {
        let viewport = signal((0f32, 0f32));
        let scroll_y = signal(0f32);
        let cols = signal(1usize);
        let max_scroll = signal(0f32);
        let drag_pages = signal(Option::<Vec<usize>>::None);
        let drag_start = signal(Option::<(f32, f32)>::None);
        let drag_moved = signal(false);
        let pressed = signal(None);
        let drag_gap = signal(Option::<usize>::None);
        let revealed = signal(Option::<usize>::None);
        let state = GridState {
            viewport,
            scroll_y,
            cols,
            max_scroll,
            drag_pages,
            drag_start,
            drag_moved,
            pressed,
            drag_gap,
            revealed,
        };

        // Ctrl/Cmd+A selects all pages only while the organizer is open,
        // and leaves text fields their own select-all.
        command::register(
            Command::new("pages.select-all", "Select All Pages")
                .category("Pages")
                .description("Select every page")
                .keys("mod-a")
                .yield_to_text_input()
                .enabled_when(move || organizing(doc) && doc.page_count() > 0)
                .run_with(move |_| select_all(doc)),
        );

        // In the organizer, the clipboard chords act on pages instead of text.
        for (id, label, keys, run) in [
            ("page.copy", "Copy pages", "mod-c", 0u8),
            ("page.cut", "Cut pages", "mod-x", 1u8),
            ("page.paste", "Paste pages", "mod-v", 2u8),
        ] {
            command::register(
                Command::new(id, label)
                    .category("Pages")
                    .description(match run {
                        0 => "Copy the selected pages to the page clipboard",
                        1 => "Copy the selected pages to the page clipboard and delete them",
                        _ => "Paste copied pages after the selection",
                    })
                    .keys(keys)
                    .yield_to_text_input()
                    .enabled_when(move || organizing(doc) && doc.page_count() > 0)
                    .run_with(move |_| match run {
                        0 => copy_pages(doc, false),
                        1 => copy_pages(doc, true),
                        _ => paste_pages(doc),
                    }),
            );
        }

        // Arrow keys move the selection through the grid.
        let nav = move |dx: i32, dy: i32| {
            move |_: &mut Window, _: &mut ripplet::gpui::App| {
                if !doc.organize.get_untracked() {
                    return;
                }
                navigate(doc, dx, dy, state);
            }
        };
        let enabled = move || organizing(doc);
        shortcut_when("left", enabled, nav(-1, 0));
        shortcut_when("right", enabled, nav(1, 0));
        shortcut_when("up", enabled, nav(0, -1));
        shortcut_when("down", enabled, nav(0, 1));

        move |_, _| render(doc, state)
    })
    .key(("organize", doc.id.0 as usize))
}

#[derive(Clone, Copy)]
struct GridState {
    viewport: Signal<(f32, f32)>,
    scroll_y: Signal<f32>,
    cols: Signal<usize>,
    max_scroll: Signal<f32>,
    drag_pages: Signal<Option<Vec<usize>>>,
    drag_start: Signal<Option<(f32, f32)>>,
    drag_moved: Signal<bool>,
    /// The selected page under the pointer when it was pressed.
    pressed: Signal<Option<usize>>,
    drag_gap: Signal<Option<usize>>,
    revealed: Signal<Option<usize>>,
}

fn navigate(doc: Doc, dx: i32, dy: i32, state: GridState) {
    let n = doc.page_count();
    if n == 0 {
        return;
    }
    let current = doc.current.get_untracked().min(n - 1);
    let base = doc
        .select_anchor
        .get_untracked()
        .filter(|a| *a < n)
        .or_else(|| {
            let selected = doc.selected.get_untracked();
            if selected.contains(&current) { Some(current) } else { selected.iter().next().copied() }
        })
        .unwrap_or(current);
    let target = if dy < 0 {
        base.saturating_sub(state.cols.get_untracked().max(1))
    } else if dy > 0 {
        (base + state.cols.get_untracked().max(1)).min(n - 1)
    } else if dx < 0 {
        base.saturating_sub(1)
    } else if dx > 0 {
        (base + 1).min(n - 1)
    } else {
        base
    };
    doc.selected.set(BTreeSet::from([target]));
    doc.select_anchor.set(Some(target));
    doc.current.set(target);
    let metrics = GridMetrics::new(state.viewport.get_untracked(), n);
    let sy = metrics.ensure_visible(state.scroll_y.get_untracked(), target);
    let sy = sy.clamp(0., state.max_scroll.get_untracked());
    if (state.scroll_y.get_untracked() - sy).abs() > 0.5 {
        state.scroll_y.set(sy);
    }
}

fn render(doc: Doc, state: GridState) -> impl IntoElement {
    let t = use_theme();
    let _ = pages::tick();
    let pages_info = doc.pages.get();
    let look = doc.look.get();
    let current = doc.current.get();
    let selected = doc.selected.get();
    let (vw, vh) = state.viewport.get();
    let count = pages_info.len();
    let metrics = GridMetrics::new((vw, vh), count);
    let max_scroll = metrics.max_scroll();
    untrack(|| {
        if state.cols.get_untracked() != metrics.cols {
            state.cols.set(metrics.cols);
        }
        if (state.max_scroll.get_untracked() - max_scroll).abs() > 0.01 {
            state.max_scroll.set(max_scroll);
        }
    });
    let mut sy = state.scroll_y.get();
    if vw > 0. {
        sy = sy.clamp(0., max_scroll);
        if count > 0 && state.revealed.get_untracked() != Some(current) {
            sy = metrics.ensure_visible(sy, current.min(count - 1));
            untrack(|| {
                state.revealed.set(Some(current));
                if (state.scroll_y.get_untracked() - sy).abs() > 0.01 {
                    state.scroll_y.set(sy);
                }
            });
        } else if (state.scroll_y.get_untracked() - sy).abs() > 0.01 {
            untrack(|| state.scroll_y.set(sy));
        }
    }

    let doc_id = doc.id;
    let edge = t.border;
    let accent = t.accent;

    // Pointer events for the whole grid: selection, double-click to open,
    // and dragging selected pages to a new gap.
    let on_drag = move |e: &DragEvent, _: &mut Window, _: &mut ripplet::gpui::App| {
        if e.button != MouseButton::Left {
            return;
        }
        let n = doc.pages.with_untracked(|p| p.len());
        if n == 0 {
            return;
        }
        let metrics = GridMetrics::new(state.viewport.get_untracked(), n);
        let sy = state.scroll_y.get_untracked();
        let local = (f32::from(e.local.x), f32::from(e.local.y));
        match e.phase {
            DragPhase::Start => {
                let modifiers = e.modifiers;
                let Some(i) = cell_at(local, &metrics, sy, n) else {
                    if !modifiers.shift && !modifiers.control && !modifiers.platform {
                        doc.selected.set(BTreeSet::new());
                        doc.select_anchor.set(None);
                    }
                    state.drag_pages.set(None);
                    state.drag_start.set(None);
                    state.drag_moved.set(false);
                    state.drag_gap.set(None);
                    return;
                };
                if e.click_count >= 2 {
                    open_in_viewer(doc, i);
                    state.drag_pages.set(None);
                    state.drag_start.set(None);
                    state.drag_moved.set(false);
                    state.drag_gap.set(None);
                    return;
                }
                let current = doc.current.get_untracked().min(n - 1);
                if modifiers.shift {
                    let anchor = doc.select_anchor.get_untracked().filter(|a| *a < n).unwrap_or(current);
                    let (a, b) = if anchor <= i { (anchor, i) } else { (i, anchor) };
                    doc.selected.set((a..=b).collect());
                    doc.select_anchor.set(Some(anchor));
                    doc.current.set(i);
                } else if modifiers.control || modifiers.platform {
                    doc.selected.update(|s| {
                        if !s.remove(&i) {
                            s.insert(i);
                        }
                    });
                    doc.select_anchor.set(Some(i));
                    doc.current.set(i);
                } else {
                    // One of several selected: they may be about to be
                    // dragged. Released where it is, it is selected alone.
                    if !doc.selected.with_untracked(|s| s.contains(&i)) {
                        doc.selected.set(BTreeSet::from([i]));
                    }
                    state.pressed.set(Some(i));
                    doc.select_anchor.set(Some(i));
                    doc.current.set(i);
                }
                let pages: Vec<usize> = doc.selected.get_untracked().into_iter().filter(|p| *p < n).collect();
                state.drag_pages.set((!pages.is_empty()).then_some(pages));
                state.drag_start.set(Some(local));
                state.drag_moved.set(false);
                state.drag_gap.set(None);
            }
            DragPhase::Move => {
                let Some(start) = state.drag_start.get_untracked() else { return };
                if state.drag_pages.get_untracked().is_none() {
                    return;
                }
                let moved = state.drag_moved.get_untracked()
                    || ((local.0 - start.0).powi(2) + (local.1 - start.1).powi(2)).sqrt() > 4.;
                if !moved {
                    return;
                }
                if !state.drag_moved.get_untracked() {
                    state.drag_moved.set(true);
                }
                let gap = drop_gap_at(local, &metrics, sy, n);
                if state.drag_gap.get_untracked() != Some(gap) {
                    state.drag_gap.set(Some(gap));
                }
            }
            DragPhase::End => {
                let moved = state.drag_moved.get_untracked();
                let pages = state.drag_pages.get_untracked();
                let gap = state.drag_gap.get_untracked();
                if let Some(i) = state.pressed.get_untracked().filter(|_| !moved) {
                    doc.selected.set(BTreeSet::from([i]));
                }
                state.pressed.set(None);
                state.drag_pages.set(None);
                state.drag_start.set(None);
                state.drag_moved.set(false);
                state.drag_gap.set(None);
                if moved
                    && let (Some(pages), Some(gap)) = (pages, gap)
                    && let Err(err) = reorder(doc, pages, gap)
                {
                    toast::error(err);
                }
            }
            _ => {}
        }
    };

    let on_scroll = move |e: &ScrollEvent, window: &mut Window, _: &mut ripplet::gpui::App| {
        let delta = e.delta.pixel_delta(px(16.));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        let dy = if dy == 0. { dx } else { dy };
        let max = state.max_scroll.get_untracked();
        state.scroll_y.update(|s| *s = (*s - dy).clamp(0., max));
        window.refresh();
    };

    let grid = drag_area("organize-grid", on_drag)
        .debug_selector(|| "organize-grid".into())
        .size_full()
        .overflow_hidden()
        .cursor_pointer()
        .on_scroll(on_scroll)
        .on_drop(move |paths: &ripplet::gpui::ExternalPaths, _, _| {
            crate::home::open_dropped(paths.paths());
        })
        .child(
            canvas(
                move |bounds, _, _| {
                    let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    if state.viewport.get_untracked() != size {
                        state.viewport.set(size);
                    }
                    bounds
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );

    let mut grid = grid;
    if count == 0 {
        grid = grid.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.muted)
                .child("This document has no pages"),
        );
    } else if vw > 0. && vh > 0. {
        let rows = count.div_ceil(metrics.cols);
        let step = CELL_H + GAP;
        let first_row = (((sy - PAD + GAP).max(0.) / step).floor() as usize).min(rows.saturating_sub(1));
        let last_row = (((sy + vh - PAD).max(0.) / step).floor() as usize).min(rows.saturating_sub(1));
        let mut cells: Vec<AnyElement> = Vec::new();
        for row in first_row..=last_row {
            let y = metrics.cell_y(row) - sy;
            if y > vh || y + CELL_H < 0. {
                continue;
            }
            for col in 0..metrics.cols {
                let i = row * metrics.cols + col;
                if i >= count {
                    break;
                }
                let info = &pages_info[i];
                let (w_pt, h_pt) = (info.width.max(1.), info.height.max(1.));
                let label = if info.label.is_empty() { (i + 1).to_string() } else { info.label.clone() };
                let is_selected = selected.contains(&i);
                let is_current = i == current;
                let aspect = (h_pt / w_pt).max(0.05);
                let mut draw_w = THUMB_W;
                let mut draw_h = draw_w * aspect;
                if draw_h > THUMB_H {
                    draw_h = THUMB_H;
                    draw_w = draw_h / aspect;
                }
                let x = metrics.cell_x(col);
                let selector = format!("org-cell-{i}");
                let label_color = if is_current {
                    t.text
                } else if is_selected {
                    t.accent
                } else {
                    t.muted
                };
                let cell = div()
                    .id(("org-cell", i))
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(CELL_W))
                    .h(px(CELL_H))
                    .flex()
                    .flex_col()
                    .items_center()
                    .rounded_md()
                    .when(is_selected, |d| d.bg(accent.opacity(0.12)))
                    .when(!is_selected, |d| d.hover(move |s| s.bg(t.border.opacity(0.25))))
                    .child(
                        div().h(px(THUMB_H)).w_full().flex().items_center().justify_center().child(
                            canvas(
                                |_, _, _| (),
                                move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                                    let painted = pages::paint_page(
                                        window,
                                        doc_id,
                                        look,
                                        i,
                                        (w_pt, h_pt),
                                        bounds,
                                        edge,
                                        true,
                                    );
                                    if is_selected {
                                        window.paint_quad(fill(painted, accent.opacity(0.16)));
                                    }
                                    if is_current {
                                        window.paint_quad(
                                            fill(painted, ripplet::gpui::transparent_black())
                                                .border_widths(px(2.))
                                                .border_color(accent),
                                        );
                                    }
                                },
                            )
                            .w(px(draw_w))
                            .h(px(draw_h)),
                        ),
                    )
                    .child(
                        div()
                            .h(px(LABEL_H))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(t.scaled(12.))
                            .text_color(label_color)
                            .child(label),
                    );
                cells.push(cell.into_any_element());
            }
        }
        grid = grid.children(cells);
        if let Some(gap) = state.drag_gap.get() {
            let gap = gap.min(count);
            let (col, row) = if gap < count {
                (gap % metrics.cols, gap / metrics.cols)
            } else if count > 0 {
                let last = count - 1;
                (last % metrics.cols + 1, last / metrics.cols)
            } else {
                (0, 0)
            };
            let x = (metrics.cell_x(col) - GAP / 2. - 1.5).clamp(0., vw - 4.);
            let y = metrics.cell_y(row) - sy;
            grid = grid.child(
                div().absolute().left(px(x)).top(px(y)).w(px(3.)).h(px(CELL_H)).rounded_full().bg(accent),
            );
        }
    }
    grid = grid.child(scrollbar(state, metrics, sy));

    div()
        .id("organize-view")
        .debug_selector(|| "organize-view".into())
        .size_full()
        .flex()
        .flex_col()
        .min_h_0()
        .text_color(t.text)
        .child(toolbar(doc))
        .child(div().flex_1().min_h_0().relative().child(grid))
}

fn toolbar(doc: Doc) -> impl IntoElement {
    let t = use_theme();
    let count = doc.pages.with(|p| p.len());
    let current = doc.current.get().min(count.saturating_sub(1));
    let selected = doc.selected.get();
    let label = match selected.len() {
        0 if count == 0 => "No pages".to_string(),
        0 => format!("Page {} / {count}", current + 1),
        1 => "1 selected".to_string(),
        k => format!("{k} selected"),
    };
    let tool = |id: &'static str, ic: Icon, tip: &'static str, cmd: &'static str| {
        icon_button(id, ic, tip, false).on_click(move |_, _, _| command::trigger(cmd, Args::new()))
    };
    let sep = || div().w(px(1.)).h(px(16.)).bg(t.border).mx_1();
    div()
        .id("organize-toolbar")
        .debug_selector(|| "organize-toolbar".into())
        .flex_none()
        .flex()
        .flex_col()
        .bg(t.surface)
        .mx(px(12.))
        .mb_1()
        .rounded(px(16.))
        .border_1()
        .border_color(t.border)
        .child(
            div()
                .h(px(32.))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(t.scaled(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(icon(Icon::Grid2x2).size(px(14.)))
                        .child("Organize pages"),
                )
                .child(
                    div()
                        .debug_selector(|| "organize-selection-label".into())
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(label),
                )
                .child(div().flex_1())
                .child(
                    button("org-select-all", "Select all", Variant::Ghost)
                        .h(t.scaled(26.))
                        .px_2()
                        .text_size(t.scaled(11.))
                        .on_click(|_, _, _| command::trigger("pages.select-all", Args::new())),
                )
                .child(
                    button("org-done", "Done", Variant::Primary)
                        .h(t.scaled(26.))
                        .px_3()
                        .text_size(t.scaled(11.))
                        .on_click(|_, _, _| command::trigger("view.organize", Args::new())),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .px_2()
                .pb_1()
                .child(tool("org-move-earlier", Icon::ChevronLeft, "Move earlier", "pages.move-earlier"))
                .child(tool("org-move-later", Icon::ChevronRight, "Move later", "pages.move-later"))
                .child(sep())
                .child(tool("org-rotate-left", Icon::RotateCcw, "Rotate left", "pages.rotate-left"))
                .child(tool("org-rotate-right", Icon::RotateCw, "Rotate right", "pages.rotate-right"))
                .child(sep())
                .child(tool("org-insert-blank", Icon::FilePlus, "Insert blank page", "pages.insert-blank"))
                .child(tool(
                    "org-insert-file",
                    Icon::FolderOpen,
                    "Insert pages from a file",
                    "pages.insert-from-file",
                ))
                .child(tool("org-duplicate", Icon::Copy, "Duplicate pages", "pages.duplicate"))
                .child(tool("org-reverse", Icon::RefreshCw, "Reverse pages", "pages.reverse"))
                .child(sep())
                .child(tool("org-copy", Icon::Copy, "Copy pages", "page.copy"))
                .child(tool("org-cut", Icon::Scissors, "Cut pages", "page.cut"))
                .child(tool("org-paste", Icon::Clipboard, "Paste pages", "page.paste"))
                .child(sep())
                .child(tool("org-delete", Icon::Trash2, "Delete pages", "pages.delete"))
                .child(sep())
                .child(tool("org-move-to", Icon::Move, "Move to page…", "pages.move-to")),
        )
}

fn scrollbar(state: GridState, metrics: GridMetrics, scroll_y: f32) -> impl IntoElement {
    let t = use_theme();
    let vh = metrics.viewport.1;
    let content_h = metrics.content_h;
    let visible = vh > 0. && content_h > vh + 1.;
    let track = (vh - 8.).max(1.);
    let thumb = (track * vh / content_h.max(1.)).clamp(28f32.min(track), track);
    let max = (content_h - vh).max(1.);
    let top = 4. + (track - thumb) * (scroll_y / max);
    div().when(visible, |d| {
        d.child(
            drag_area("org-scrollbar", move |e, _, _| {
                if let DragPhase::Move = e.phase {
                    let per_px = max / (track - thumb).max(1.);
                    state.scroll_y.update(|s| {
                        *s = (*s + f32::from(e.delta.y) * per_px).clamp(0., max);
                    });
                }
            })
            .absolute()
            .top(px(top))
            .right(px(3.))
            .w(px(7.))
            .h(px(thumb))
            .rounded_full()
            .bg(t.muted.opacity(0.35))
            .hover(|s| s.bg(t.muted.opacity(0.6))),
        )
    })
}
