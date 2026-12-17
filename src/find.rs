//! Find in document: text extraction, the find bar, highlights and navigation.
//!
//! Text extraction runs on the engine's single-threaded page renderer, off the
//! UI thread. A document's page text is cached per `look` (the identity of its
//! displayed bytes), and delivered in batches so a long document starts
//! highlighting matches before every page is extracted. Queries are debounced
//! and use a generation counter so stale searches are dropped.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::view::use_theme;
use pdfcraft_engine::DocId;
use pdfcraft_render::PageText;
use ripplet::gpui::{KeyBinding, KeyDownEvent, Role, Stateful};
use ripplet::prelude::*;
use ripplet::ui::icon_button;

use crate::doc::{Doc, with_document};
use crate::viewer;

/// Debounce after the last query/option change.
const DEBOUNCE: Duration = Duration::from_millis(120);

/// One match in a page: its page, text, and merged line rects in page points.
#[derive(Clone, Debug, PartialEq)]
pub struct FindMatch {
    pub page: usize,
    pub text: String,
    pub rects: Vec<[f32; 4]>,
}

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    serial: Signal<u64>,
    query: Signal<String>,
    case_sensitive: Signal<bool>,
    whole_words: Signal<bool>,
    doc: Signal<Option<DocId>>,
    matches: Signal<Arc<Vec<FindMatch>>>,
    current: Signal<usize>,
    /// While the document's text is still being extracted: (pages extracted, total).
    searching: Signal<Option<(usize, usize)>>,
    /// Bumped whenever highlights change, so the page view repaints.
    tick: Signal<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MatchKey {
    doc: DocId,
    look: usize,
    query: String,
    case_sensitive: bool,
    whole_words: bool,
}

#[derive(Default)]
struct SearchState {
    /// Bumped for every scheduled/committed search or close; pending work
    /// checks it and drops itself if stale.
    generation: u64,
    /// The query/options/document the UI's matches belong to.
    matches_key: Option<MatchKey>,
}

#[derive(Clone, Default)]
struct Highlights {
    /// One entry per match: (page, merged line rects in page points).
    matches: Vec<(usize, Vec<[f32; 4]>)>,
    current: Option<usize>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static SEARCH: RefCell<SearchState> = RefCell::new(SearchState::default());
    static HIGHLIGHTS: RefCell<HashMap<DocId, Highlights>> = RefCell::new(HashMap::new());
}

/// Shift+Enter inside the find field: previous match. Bound in the find bar
/// context, out-ranking the text input's own Shift+Enter (newline) binding.
#[derive(Clone, Debug, Default, PartialEq)]
struct FindPreviousKey;

impl ripplet::gpui::Action for FindPreviousKey {
    fn boxed_clone(&self) -> Box<dyn ripplet::gpui::Action> {
        Box::new(self.clone())
    }

    fn partial_eq(&self, action: &dyn ripplet::gpui::Action) -> bool {
        action.as_any().is::<Self>()
    }

    fn name(&self) -> &'static str {
        "quire_find::FindPreviousKey"
    }

    fn name_for_type() -> &'static str
    where
        Self: Sized,
    {
        "quire_find::FindPreviousKey"
    }

    fn build(_value: serde_json::Value) -> ripplet::gpui::Result<Box<dyn ripplet::gpui::Action>> {
        Ok(Box::new(Self))
    }
}

/// Binds Shift+Enter inside the find field to previous-match.
pub fn bind_keys(cx: &mut ripplet::gpui::App) {
    cx.bind_keys([KeyBinding::new("shift-enter", FindPreviousKey, Some("FindBar > RippletInput"))]);
}

/// Creates the find state. Call once, in the app's root component.
pub fn init() {
    let ui = Ui {
        open: signal(false),
        serial: signal(0u64),
        query: signal(String::new()),
        case_sensitive: signal(false),
        whole_words: signal(false),
        doc: signal(None),
        matches: signal(Arc::new(Vec::new())),
        current: signal(0usize),
        searching: signal(None),
        tick: signal(0u64),
    };
    UI.with(|u| *u.borrow_mut() = Some(ui));
}

fn ui() -> Ui {
    UI.with(|u| u.borrow().expect("find::init was not called"))
}

/// Whether the find bar is open.
pub fn is_open() -> bool {
    ui().open.get()
}

/// The current find query text (for prefilling the Replace dialog).
pub fn query_text() -> String {
    ui().query.get_untracked()
}

/// A monotonic counter the viewer reads to repaint when highlights change.
pub fn tick() -> u64 {
    ui().tick.get()
}

// ===========================================================================
// Search state and cache
// ===========================================================================

fn next_generation() -> u64 {
    SEARCH.with(|s| {
        let mut s = s.borrow_mut();
        s.generation += 1;
        s.generation
    })
}

fn remove_highlights(doc: DocId) {
    HIGHLIGHTS.with(|h| {
        h.borrow_mut().remove(&doc);
    });
}

fn set_highlights(doc: DocId, matches: &[FindMatch], current: usize) {
    let state = Highlights {
        matches: matches.iter().map(|m| (m.page, m.rects.clone())).collect(),
        current: (!matches.is_empty()).then_some(current),
    };
    HIGHLIGHTS.with(|h| {
        h.borrow_mut().insert(doc, state);
    });
}

/// Highlight rects on `page`, in page points, with whether each belongs to
/// the current match.
pub fn highlights_on_page(doc: DocId, page: usize) -> Vec<([f32; 4], bool)> {
    HIGHLIGHTS.with(|h| {
        let map = h.borrow();
        let Some(hl) = map.get(&doc) else { return Vec::new() };
        let mut out = Vec::new();
        for (i, (p, rects)) in hl.matches.iter().enumerate() {
            if *p != page {
                continue;
            }
            let current = hl.current == Some(i);
            for rect in rects {
                out.push((*rect, current));
            }
        }
        out
    })
}

fn publish(doc: DocId, matches: Arc<Vec<FindMatch>>, current: usize, searching: Option<(usize, usize)>) {
    let ui = ui();
    let current = if matches.is_empty() { 0 } else { current.min(matches.len() - 1) };
    batch(|| {
        ui.doc.set(Some(doc));
        ui.matches.set(matches.clone());
        ui.current.set(current);
        ui.searching.set(searching);
        set_highlights(doc, &matches, current);
        ui.tick.update(|n| *n = n.wrapping_add(1));
    });
}

fn current_key(doc: Doc) -> MatchKey {
    let ui = ui();
    MatchKey {
        doc: doc.id,
        look: doc.look.get_untracked(),
        query: ui.query.get_untracked(),
        case_sensitive: ui.case_sensitive.get_untracked(),
        whole_words: ui.whole_words.get_untracked(),
    }
}

/// Schedules a debounced search for `doc` because its query/options/look changed.
fn schedule_search(doc: Doc) {
    let key = current_key(doc);
    let already = SEARCH.with(|s| s.borrow().matches_key.as_ref() == Some(&key));
    if already {
        return;
    }
    let generation = next_generation();
    let ui = ui();
    if ui.doc.get_untracked() != Some(doc.id) {
        batch(|| {
            ui.doc.set(Some(doc.id));
            ui.matches.set(Arc::new(Vec::new()));
            ui.current.set(0);
            ui.searching.set(None);
            remove_highlights(doc.id);
            ui.tick.update(|n| *n = n.wrapping_add(1));
        });
        SEARCH.with(|s| s.borrow_mut().matches_key = None);
    }
    spawn_local(async move {
        sleep(DEBOUNCE).await;
        if SEARCH.with(|s| s.borrow().generation) == generation {
            begin_search(doc, generation);
        }
    })
    .detach();
}

fn begin_search(doc: Doc, generation: u64) {
    if SEARCH.with(|s| s.borrow().generation) != generation {
        return;
    }
    if with_document(doc.id, |_| ()).is_none() {
        return;
    }
    let ui = ui();
    let query = ui.query.get_untracked();
    let case_sensitive = ui.case_sensitive.get_untracked();
    let whole_words = ui.whole_words.get_untracked();
    let look = doc.look.get_untracked();
    let key = MatchKey { doc: doc.id, look, query: query.clone(), case_sensitive, whole_words };

    if query.trim().is_empty() {
        batch(|| {
            ui.doc.set(Some(doc.id));
            ui.matches.set(Arc::new(Vec::new()));
            ui.current.set(0);
            ui.searching.set(None);
            remove_highlights(doc.id);
            ui.tick.update(|n| *n = n.wrapping_add(1));
        });
        SEARCH.with(|s| s.borrow_mut().matches_key = Some(key));
        return;
    }

    let cached = crate::text::pages(doc);
    let total = cached.len();
    let extracted = cached.iter().filter(|p| p.is_some()).count();
    let complete = cached.iter().all(|p| p.is_some());
    let matches = scan_pages(&cached, &query, case_sensitive, whole_words);
    let first = matches.first().cloned();
    let searching = (!complete).then_some((extracted, total));
    SEARCH.with(|s| s.borrow_mut().matches_key = Some(key));
    publish(doc.id, Arc::new(matches), 0, searching);
    if let Some(first) = first {
        reveal_match(doc, &first);
    }
    if !complete {
        crate::text::request(doc);
    }
}

/// Re-scans the cached pages when background text extraction delivers more,
/// keeping the current match where possible.
fn rescan(doc: Doc) {
    let ui = ui();
    if ui.doc.get_untracked() != Some(doc.id) || !ui.open.get_untracked() {
        return;
    }
    let key = current_key(doc);
    if SEARCH.with(|s| s.borrow().matches_key.as_ref() != Some(&key)) {
        return;
    }
    if key.query.trim().is_empty() {
        return;
    }
    let cached = crate::text::pages(doc);
    let total = cached.len();
    let extracted = cached.iter().filter(|p| p.is_some()).count();
    let complete = cached.iter().all(|p| p.is_some());
    let searching = (!complete).then_some((extracted, total));
    let matches = scan_pages(&cached, &key.query, key.case_sensitive, key.whole_words);
    let existing = ui.matches.get_untracked();
    if existing.as_slice() == matches.as_slice() {
        if ui.searching.get_untracked() != searching {
            ui.searching.set(searching);
        }
        return;
    }
    let had_matches = !existing.is_empty();
    let current = if had_matches { ui.current.get_untracked() } else { 0 };
    publish(doc.id, Arc::new(matches), current, searching);
    if !had_matches && let Some(first) = ui.matches.with_untracked(|m| m.first().cloned()) {
        reveal_match(doc, &first);
    }
}

/// Scans the cached pages for `query`.
fn scan_pages(
    cached: &[Option<Arc<PageText>>],
    query: &str,
    case_sensitive: bool,
    whole_words: bool,
) -> Vec<FindMatch> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (page, text) in cached.iter().enumerate() {
        if let Some(text) = text {
            out.extend(matches_in_page(page, text, query, case_sensitive, whole_words));
        }
    }
    out
}

fn scan_cached(doc: Doc, query: &str, case_sensitive: bool, whole_words: bool) -> Vec<FindMatch> {
    let cached = crate::text::pages(doc);
    scan_pages(&cached, query, case_sensitive, whole_words)
}

fn matches_in_page(
    page: usize,
    text: &PageText,
    query: &str,
    case_sensitive: bool,
    whole_words: bool,
) -> Vec<FindMatch> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    text.find_opts(query, case_sensitive, whole_words)
        .into_iter()
        .map(|range| FindMatch {
            page,
            text: text.text_of(range.clone()),
            rects: merge_line_rects(text, range),
        })
        .collect()
}

/// Merges a match's glyph boxes on each line into one box per line.
fn merge_line_rects(text: &PageText, range: std::ops::Range<usize>) -> Vec<[f32; 4]> {
    let mut lines: Vec<(u32, [f32; 4])> = Vec::new();
    for i in range {
        let Some(glyph) = text.glyphs.get(i) else { continue };
        let line = text.line_of.get(i).copied().unwrap_or(0);
        if let Some((_, rect)) = lines.iter_mut().find(|(l, _)| *l == line) {
            union_into(rect, glyph.rect);
        } else {
            lines.push((line, glyph.rect));
        }
    }
    lines.into_iter().map(|(_, rect)| rect).collect()
}

fn union_into(a: &mut [f32; 4], b: [f32; 4]) {
    a[0] = a[0].min(b[0]);
    a[1] = a[1].min(b[1]);
    a[2] = a[2].max(b[2]);
    a[3] = a[3].max(b[3]);
}

fn union_rect(rects: &[[f32; 4]]) -> Option<[f32; 4]> {
    let mut iter = rects.iter().copied();
    let mut rect = iter.next()?;
    for r in iter {
        union_into(&mut rect, r);
    }
    Some(rect)
}

fn reveal_match(doc: Doc, m: &FindMatch) {
    if let Some(rect) = union_rect(&m.rects) {
        viewer::reveal(doc, m.page, rect);
    }
}

/// The current find matches for `doc`, when the find state belongs to it and
/// still matches the current query and document state.
pub fn current_matches(doc: Doc) -> Vec<FindMatch> {
    let ui = ui();
    if ui.doc.get_untracked() != Some(doc.id) {
        return Vec::new();
    }
    let key = current_key(doc);
    if SEARCH.with(|s| s.borrow().matches_key.as_ref() != Some(&key)) {
        return Vec::new();
    }
    ui.matches.get_untracked().as_ref().clone()
}

/// Runs a search to completion on the UI thread (extracting synchronously when
/// needed), updating highlights and selecting the first match.
pub fn search_sync(
    doc: Doc,
    query: &str,
    case_sensitive: bool,
    whole_words: bool,
) -> Result<Vec<FindMatch>, String> {
    if with_document(doc.id, |_| ()).is_none() {
        return Err("No document is open".to_string());
    }
    next_generation();
    let look = doc.look.get_untracked();
    let total = doc.pages.with_untracked(|p| p.len());
    let ui = ui();
    let key = MatchKey { doc: doc.id, look, query: query.to_string(), case_sensitive, whole_words };

    let all: Vec<usize> = (0..total).collect();
    crate::text::ensure_pages_sync(doc, &all)?;

    let matches = scan_cached(doc, query, case_sensitive, whole_words);
    let first = matches.first().cloned();
    let matches = Arc::new(matches);
    batch(|| {
        if ui.query.get_untracked() != query {
            ui.query.set(query.to_string());
        }
        if ui.case_sensitive.get_untracked() != case_sensitive {
            ui.case_sensitive.set(case_sensitive);
        }
        if ui.whole_words.get_untracked() != whole_words {
            ui.whole_words.set(whole_words);
        }
        SEARCH.with(|s| s.borrow_mut().matches_key = Some(key));
        ui.doc.set(Some(doc.id));
        ui.matches.set(matches.clone());
        ui.current.set(0);
        ui.searching.set(None);
        set_highlights(doc.id, &matches, 0);
        ui.tick.update(|n| *n = n.wrapping_add(1));
    });
    if let Some(first) = first {
        reveal_match(doc, &first);
    }
    Ok((*matches).clone())
}

// ===========================================================================
// Commands' entry points
// ===========================================================================

/// Shows the find bar (and focuses its input).
pub fn show(doc: Doc) {
    let ui = ui();
    next_generation();
    let reset = ui.doc.get_untracked() != Some(doc.id);
    batch(|| {
        if reset {
            ui.doc.set(Some(doc.id));
            ui.matches.set(Arc::new(Vec::new()));
            ui.current.set(0);
            ui.searching.set(None);
            remove_highlights(doc.id);
            ui.tick.update(|n| *n = n.wrapping_add(1));
        }
        ui.open.set(true);
        ui.serial.update(|n| *n = n.wrapping_add(1));
    });
    if reset {
        SEARCH.with(|s| s.borrow_mut().matches_key = None);
    }
}

/// Opens the find bar with `query` entered and runs the search (Find
/// Selection).
pub fn show_with_query(doc: Doc, query: String) {
    let ui = ui();
    let reset = ui.doc.get_untracked() != Some(doc.id);
    next_generation();
    batch(|| {
        if reset {
            ui.doc.set(Some(doc.id));
            ui.matches.set(Arc::new(Vec::new()));
            ui.current.set(0);
            ui.searching.set(None);
            remove_highlights(doc.id);
            ui.tick.update(|n| *n = n.wrapping_add(1));
        }
        ui.query.set(query);
        ui.open.set(true);
        ui.serial.update(|n| *n = n.wrapping_add(1));
    });
    if reset {
        SEARCH.with(|s| s.borrow_mut().matches_key = None);
    }
}

/// Searches the selected page text in the find bar, returning the match
/// count.
pub fn search_selection(doc: Doc) -> Result<usize, String> {
    let selected =
        crate::selection::selected_text(doc).ok_or_else(|| "Select some text to find".to_string())?;
    let query = selected.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() {
        return Err("The selection has no text to find".to_string());
    }
    let ui = ui();
    let case_sensitive = ui.case_sensitive.get_untracked();
    let whole_words = ui.whole_words.get_untracked();
    show_with_query(doc, query.clone());
    let matches = search_sync(doc, &query, case_sensitive, whole_words)?;
    Ok(matches.len())
}

/// Closes the find bar and its highlights (the text cache stays).
pub fn close() {
    let ui = ui();
    if !ui.open.get_untracked() {
        return;
    }
    next_generation();
    let doc = ui.doc.get_untracked();
    batch(|| {
        ui.open.set(false);
        ui.doc.set(None);
        ui.matches.set(Arc::new(Vec::new()));
        ui.current.set(0);
        ui.searching.set(None);
        if let Some(doc) = doc {
            remove_highlights(doc);
        }
        ui.tick.update(|n| *n = n.wrapping_add(1));
    });
    SEARCH.with(|s| s.borrow_mut().matches_key = None);
}

/// Selects the next match, wrapping around, and reveals it.
pub fn next(doc: Doc) {
    step(doc, true);
}

/// Selects the previous match, wrapping around, and reveals it.
pub fn previous(doc: Doc) {
    step(doc, false);
}

fn step(doc: Doc, forward: bool) {
    let ui = ui();
    if ui.doc.get_untracked() != Some(doc.id) {
        return;
    }
    let key = current_key(doc);
    if SEARCH.with(|s| s.borrow().matches_key.as_ref() != Some(&key)) {
        return;
    }
    let matches = ui.matches.get_untracked();
    if matches.is_empty() {
        return;
    }
    let n = matches.len();
    let current = ui.current.get_untracked().min(n - 1);
    let target = if forward { (current + 1) % n } else { (current + n - 1) % n };
    let m = matches[target].clone();
    batch(|| {
        ui.current.set(target);
        set_highlights(doc.id, &matches, target);
        ui.tick.update(|n| *n = n.wrapping_add(1));
    });
    reveal_match(doc, &m);
}

/// Drops a closed document's highlights (its text cache is dropped by
/// [`crate::text::forget`]).
pub fn forget(doc: DocId) {
    remove_highlights(doc);
    let initialized = UI.with(|u| u.borrow().is_some());
    if !initialized {
        return;
    }
    let ui = ui();
    if ui.doc.get_untracked() == Some(doc) {
        batch(|| {
            ui.doc.set(None);
            ui.matches.set(Arc::new(Vec::new()));
            ui.current.set(0);
            ui.searching.set(None);
            ui.tick.update(|n| *n = n.wrapping_add(1));
        });
        SEARCH.with(|s| s.borrow_mut().matches_key = None);
    }
}

// ===========================================================================
// Find bar
// ===========================================================================

/// The compact find bar overlaid at the top-right of the page view.
pub fn bar(doc: Doc) -> AnyElement {
    let ui = ui();
    if !ui.open.get() {
        return div().into_any_element();
    }
    let serial = ui.serial.get();
    find_bar(doc).key(SharedString::from(format!("find-bar-{}-{serial}", doc.id.0))).into_any_element()
}

fn find_bar(doc: Doc) -> Component {
    component(move || {
        let ui = ui();
        effect(move || {
            let _ = ui.query.get();
            let _ = ui.case_sensitive.get();
            let _ = ui.whole_words.get();
            let _ = doc.look.get();
            schedule_search(doc);
        });
        effect(move || {
            let _ = crate::text::tick();
            rescan(doc);
        });
        move |_, _| render_bar(doc)
    })
}

fn render_bar(doc: Doc) -> impl IntoElement {
    let t = use_theme();
    let ui = ui();
    let query = ui.query.get();
    let matches = ui.matches.get();
    let current = ui.current.get();
    let searching = ui.searching.get();
    let active = ui.doc.get() == Some(doc.id);
    let has_query = !query.trim().is_empty();
    let status = if !active || !has_query {
        String::new()
    } else if let Some((done, total)) = searching {
        format!("Searching… ({done}/{total} pages)")
    } else if matches.is_empty() {
        "No results".to_string()
    } else {
        let current = current.min(matches.len().saturating_sub(1));
        format!("{} of {}", current + 1, matches.len())
    };

    let prev_doc = doc;
    let keys_doc = doc;

    div()
        .id("find-bar")
        .debug_selector(|| "find-bar".into())
        .key_context("FindBar")
        .absolute()
        .top(px(10.))
        .right(px(16.))
        .occlude()
        .flex()
        .items_center()
        .gap_1()
        .p_1()
        .rounded_md()
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .shadow_sm()
        .on_action(move |_: &FindPreviousKey, _, _| previous(prev_doc))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if event.keystroke.key.eq_ignore_ascii_case("f3") {
                if event.keystroke.modifiers.shift {
                    previous(keys_doc);
                } else {
                    next(keys_doc);
                }
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .child(
            div().w(px(188.)).debug_selector(|| "find-input".into()).child(
                text_input(ui.query)
                    .key("find-query")
                    .autofocus()
                    .text_size(t.scaled(13.))
                    .placeholder("Find in document")
                    .on_submit(move |_| next(doc)),
            ),
        )
        .child(
            div()
                .id("find-status")
                .debug_selector(|| "find-status".into())
                .min_w(px(64.))
                .px_1()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .whitespace_nowrap()
                .child(status),
        )
        .child(
            icon_button("find-prev", Icon::ChevronUp, "Previous match (Shift+F3)", false)
                .on_click(move |_, _, _| previous(doc)),
        )
        .child(
            icon_button("find-next", Icon::ChevronDown, "Next match (F3)", false)
                .on_click(move |_, _, _| next(doc)),
        )
        .child(text_toggle("find-case", "Aa", "Match case", ui.case_sensitive))
        .child(text_toggle("find-whole", "W", "Whole words", ui.whole_words))
        .child(icon_button("find-close", Icon::X, "Close find (Esc)", false).on_click(move |_, _, _| close()))
}

fn text_toggle(
    id: &'static str,
    label: &'static str,
    tip: &'static str,
    selected: Signal<bool>,
) -> Stateful<Div> {
    let t = use_theme();
    let on = selected.get();
    div()
        .id(id)
        .debug_selector(move || id.into())
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(tip)
        .aria_selected(on)
        .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
        .tooltip(tooltip(tip))
        .w(t.scaled(26.))
        .h(t.scaled(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .text_size(t.scaled(12.))
        .map(|d| {
            if on {
                d.bg(t.accent.opacity(0.22)).text_color(t.accent)
            } else {
                d.text_color(t.muted).hover(move |s| s.bg(t.border.opacity(0.7)).text_color(t.text))
            }
        })
        .on_click(move |_, _, _| selected.update(|v| *v = !*v))
        .child(label)
}
