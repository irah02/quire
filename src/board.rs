//! The research board: passages and figures of any PDF, and notes of one's
//! own, on a canvas beside the document, to arrange as one likes. Each card
//! leads back to where it was read.
//!
//! Drag selected text onto the open board, or use "Add Selection to Board"
//! and "Add Area to Board". There can be several boards. They are kept in the
//! app's own state file and hold the passages' text, so they can be read
//! without the files; the figures are pictures in the app's own folder.
//!
//! The canvas has no edges: dragging empty space or scrolling moves about.
//! With the board focused, the arrow keys go from card to card and the usual
//! keys undo, copy and remove ([`keys`]).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ripplet::command::{Args, CommandResult, Param, ParamKind};
use ripplet::gpui::{
    self, Bounds, CursorStyle, FocusHandle, FontWeight, MouseButton, Pixels, Point, canvas, point,
};
use ripplet::prelude::*;
use ripplet::ui::icon_button;
use ripplet::viewport::ViewportMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::selection::{self, GlyphPos};
use crate::{text, view, viewer};

/// A new card's width, in board units (pixels at 100%).
const WIDTH: f32 = 260.;
/// The narrowest and widest a card can be made.
const WIDTHS: (f32, f32) = (140., 900.);
/// Space between cards that are placed for the user.
const GAP: f32 = 16.;
/// The canvas is this large each way, with 0, 0 in its middle: as good as
/// endless.
const SPACE: f32 = 40_000.;
const MIDDLE: f32 = SPACE / 2.;
/// How much of a long passage its card shows.
const SHOWN: usize = 1200;
/// How far the pointer moves before a press is a drag.
const SLOP: f32 = 4.;
/// Cards smaller than this can't be read, so the board doesn't open so far
/// out.
const READABLE: f32 = 0.75;
/// Pixels per point of a figure's picture.
const FIGURE_SCALE: f32 = 200. / 72.;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Content {
    Passage {
        text: String,
        path: PathBuf,
        /// Page and glyph of its first and last character.
        from: (usize, usize),
        to: (usize, usize),
    },
    Figure {
        /// Its picture's name in [`pictures`].
        picture: String,
        path: PathBuf,
        page: usize,
        /// Where on the page as displayed, in points.
        rect: [f32; 4],
    },
    Note {
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Card {
    id: u64,
    x: f32,
    y: f32,
    width: f32,
    /// Which of [`COLOURS`].
    #[serde(default)]
    colour: usize,
    content: Content,
}

/// Names and hues; the first is the plain card.
const COLOURS: [(&str, Option<f32>); 6] = [
    ("Plain", None),
    ("Yellow", Some(48.)),
    ("Green", Some(140.)),
    ("Blue", Some(210.)),
    ("Purple", Some(275.)),
    ("Red", Some(2.)),
];

impl Card {
    /// The file and page (from 0) it was read on.
    fn source(&self) -> Option<(&Path, usize)> {
        match &self.content {
            Content::Passage { path, from, .. } => Some((path, from.0)),
            Content::Figure { path, page, .. } => Some((path, *page)),
            Content::Note { .. } => None,
        }
    }

    fn source_label(&self) -> Option<String> {
        self.source().map(|(path, page)| format!("{}, page {}", file_name(path), page + 1))
    }

    fn text(&self) -> &str {
        match &self.content {
            Content::Passage { text, .. } | Content::Note { text } => text,
            Content::Figure { .. } => "",
        }
    }

    /// How tall it was drawn, or roughly will be.
    fn height(&self) -> f32 {
        if let Some((width, height)) = HEIGHTS.with(|h| h.borrow().get(&self.id).copied())
            && (width - self.width).abs() < 0.5
        {
            return height;
        }
        if let Content::Figure { rect, .. } = &self.content {
            return self.picture_height(rect) + 30.;
        }
        let per_line = (self.width / 6.8).max(8.) as usize;
        let lines: usize = short(self.text(), SHOWN).lines().map(|l| l.chars().count() / per_line + 1).sum();
        lines.max(1) as f32 * 19. + 46.
    }

    fn picture_height(&self, rect: &[f32; 4]) -> f32 {
        self.width * (rect[3] - rect[1]) / (rect[2] - rect[0]).max(1.)
    }

    fn json(&self) -> Value {
        let mut value = json!({
            "id": self.id,
            "x": self.x,
            "y": self.y,
            "width": self.width,
            "colour": COLOURS[self.colour.min(COLOURS.len() - 1)].0,
        });
        let more = match &self.content {
            Content::Passage { text, .. } => json!({ "kind": "passage", "text": text }),
            Content::Figure { picture, rect, .. } => {
                json!({ "kind": "figure", "rect": rect, "picture": pictures().map(|d| d.join(picture)) })
            }
            Content::Note { text } => json!({ "kind": "note", "text": text }),
        };
        let source = self.source().map(|(path, page)| json!({ "path": path, "page": page + 1 }));
        for part in [Some(more), source].into_iter().flatten() {
            if let (Some(all), Value::Object(part)) = (value.as_object_mut(), part) {
                all.extend(part);
            }
        }
        value
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Sheet {
    id: u64,
    name: String,
    cards: Vec<Card>,
}

fn first_sheet() -> Sheet {
    Sheet { id: 1, name: "Board".into(), cards: Vec::new() }
}

/// A drag on the board.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Moving {
    /// The selected cards, so far.
    Cards(f32, f32),
    /// A card's new width.
    Width(u64, f32),
    /// A frame around cards to select, in the pane.
    Frame(Point<Pixels>, Point<Pixels>),
}

#[derive(Clone, Copy)]
struct Board {
    /// Never empty.
    sheets: Signal<Vec<Sheet>>,
    current: Signal<u64>,
    open: Signal<bool>,
    width: Signal<f32>,
    /// Its height where it is below the page.
    height: Signal<f32>,
    view: Viewport,
    history: UndoHistory,
    selected: Signal<Vec<u64>>,
    moving: Signal<Option<Moving>>,
    /// The note being written, and its text.
    editing: Signal<Option<u64>>,
    draft: Signal<String>,
    /// Whether the note was just made: left empty, it never was.
    fresh: Signal<bool>,
    /// The passage being dragged out of a document: its beginning, and where
    /// the pointer is in the window.
    carrying: Signal<Option<(String, Point<Pixels>)>>,
    menu: Signal<bool>,
    /// The board being named: its id, or 0 for a new one.
    naming: Signal<bool>,
    named: Signal<u64>,
    name: Signal<String>,
    /// The next area dragged on a page is for the board.
    area: Signal<bool>,
}

thread_local! {
    static BOARD: Cell<Option<Board>> = const { Cell::new(None) };
    /// Where the board is in the window.
    static PLACE: Cell<Bounds<Pixels>> = Cell::new(Bounds::default());
    /// Where a card was pressed, in the window.
    static PRESS: Cell<Point<Pixels>> = Cell::new(Point::default());
    /// Card id to the width and height it was last drawn at, in board units.
    static HEIGHTS: RefCell<HashMap<u64, (f32, f32)>> = RefCell::new(HashMap::new());
    static FOCUS: RefCell<Option<FocusHandle>> = const { RefCell::new(None) };
    /// Whether the board itself, not a note in it, has the keyboard.
    static FOCUSED: Cell<bool> = const { Cell::new(false) };
    /// A note was finished from the keyboard: the board has it again.
    static HAND_BACK: Cell<bool> = const { Cell::new(false) };
}

fn board() -> Option<Board> {
    BOARD.get()
}

fn ready() -> Result<Board, String> {
    board().ok_or_else(|| "The board isn't ready".to_string())
}

/// Where figures are kept.
fn pictures() -> Option<PathBuf> {
    Some(crate::data_dir()?.join("board"))
}

/// Call once in the app's root component setup, after the commands: with the
/// board focused, its keys come first.
pub fn init(cx: &mut gpui::App) {
    let history = UndoHistory::new();
    let sheets = persisted_with(
        "boards",
        vec![first_sheet()],
        |s: &Vec<Sheet>| s.clone(),
        |s: Vec<Sheet>| (!s.is_empty()).then_some(s),
    );
    let b = Board {
        sheets: history.track(sheets),
        current: persisted("board_current", 1u64),
        open: persisted("board_open", false),
        width: persisted("board_width", 420f32),
        height: persisted("board_height", 340f32),
        view: Viewport::new(SPACE, SPACE).zoom_limits(0.1, 4.),
        history,
        selected: signal(Vec::new()),
        moving: signal(None),
        editing: signal(None),
        draft: signal(String::new()),
        fresh: signal(false),
        carrying: signal(None),
        menu: signal(false),
        naming: signal(false),
        named: signal(0),
        name: signal(String::new()),
        area: signal(false),
    };
    BOARD.set(Some(b));
    crate::shared::follow("boards", sheets, move |saved| take_over(b, saved));
    FOCUS.with(|f| *f.borrow_mut() = Some(cx.focus_handle().tab_stop(true)));
    // Opened or changed to another board: its cards, readably.
    effect(move || {
        b.current.get();
        untrack(|| {
            finish_note(b);
            b.selected.set(Vec::new());
            b.view.fit();
        });
    });
    effect(move || {
        let measured = b.view.map().view.0 > 0.;
        if measured && b.view.is_fitted() {
            untrack(|| show_start(b));
        }
    });
    keys(b);
    if let Some(folder) = pictures()
        && !cfg!(test)
    {
        let used = b.sheets.with_untracked(|s| used_pictures(s));
        std::thread::spawn(move || clean(&folder, &used, Duration::from_secs(24 * 60 * 60)));
    }
}

/// The boards as another Quire changed them.
fn take_over(b: Board, mut sheets: Vec<Sheet>) {
    if sheets.is_empty() {
        return;
    }
    let here = b.sheets.get_untracked();
    // The note being written here stays, even if it was removed there.
    if let Some(id) = b.editing.get_untracked()
        && !sheets.iter().flat_map(|s| &s.cards).any(|c| c.id == id)
        && let Some((sheet, card)) =
            here.iter().find_map(|s| Some((s.id, s.cards.iter().find(|c| c.id == id)?.clone())))
    {
        let at = sheets.iter().position(|s| s.id == sheet).unwrap_or(0);
        sheets[at].cards.push(card);
    }
    let current = b.current.get_untracked();
    if !sheets.iter().any(|s| s.id == current) {
        b.current.set(sheets[0].id);
    }
    b.sheets.set(sheets);
    // Its steps would bring back what the boards were before.
    b.history.clear();
    let cards = b.cards();
    b.selected.update(|ids| ids.retain(|id| cards.iter().any(|c| c.id == *id)));
}

fn used_pictures(sheets: &[Sheet]) -> HashSet<String> {
    let cards = sheets.iter().flat_map(|s| &s.cards);
    cards
        .filter_map(|c| match &c.content {
            Content::Figure { picture, .. } => Some(picture.clone()),
            _ => None,
        })
        .collect()
}

/// Whether boards that couldn't be read were set aside in the folder above:
/// in the saved state, or with all of it.
fn set_aside(folder: &Path) -> bool {
    let Some(state) = folder.parent() else { return false };
    let moved = |f: std::fs::DirEntry| f.file_name().to_string_lossy().contains(".unreadable-");
    std::fs::read_dir(state).into_iter().flatten().flatten().any(moved)
        || match std::fs::read_to_string(state.join("state.json")) {
            Ok(state) => state.contains("\"boards~unreadable\""),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
}

/// Removes pictures no board shows. Not new ones: another Quire may be
/// adding them. And none at all if they may be of boards that were set aside.
fn clean(folder: &Path, used: &HashSet<String>, age: Duration) {
    if set_aside(folder) {
        return;
    }
    for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let old =
            file.metadata().and_then(|m| m.modified()).is_ok_and(|m| m.elapsed().is_ok_and(|e| e >= age));
        if old && name.ends_with(".png") && !used.contains(&name) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

// ---- Reading and changing -------------------------------------------------

impl Board {
    /// Which board is shown (tracked).
    fn index(&self) -> usize {
        let id = self.current.get();
        self.sheets.with(|s| s.iter().position(|s| s.id == id).unwrap_or(0))
    }

    /// Reads the shown board's cards (tracked).
    fn with_cards<R>(&self, f: impl FnOnce(&[Card]) -> R) -> R {
        let i = self.index();
        self.sheets.with(|s| f(s.get(i).map_or(&[], |s| &s.cards)))
    }

    fn cards(&self) -> Vec<Card> {
        untrack(|| self.with_cards(<[Card]>::to_vec))
    }

    fn card(&self, id: u64) -> Option<Card> {
        untrack(|| self.with_cards(|c| c.iter().find(|c| c.id == id).cloned()))
    }

    /// Changes the shown board's cards, as one step to undo.
    fn change(&self, what: &'static str, f: impl FnOnce(&mut Vec<Card>)) {
        let i = untrack(|| self.index());
        self.history.transact(what, || {
            self.sheets.update(|s| {
                if let Some(s) = s.get_mut(i) {
                    f(&mut s.cards);
                }
            })
        });
    }

    fn chosen(&self) -> Vec<Card> {
        let ids = self.selected.get_untracked();
        self.cards().into_iter().filter(|c| ids.contains(&c.id)).collect()
    }
}

fn step(b: Board, back: bool) {
    // Undoing an empty new note is what finishing it does.
    let blank = b.fresh.get_untracked() && b.draft.with_untracked(|d| d.trim().is_empty());
    if finish_note(b) && blank && back {
        return;
    }
    let before = b.sheets.get_untracked();
    if !(if back { b.history.undo() } else { b.history.redo() }) {
        return;
    }
    // Show where it happened.
    let after = b.sheets.get_untracked();
    let shown = b.current.get_untracked();
    let changed = after.iter().find(|s| !before.contains(s)).map(|s| s.id);
    let gone = !after.iter().any(|s| s.id == shown);
    if let Some(id) = changed.or_else(|| gone.then(|| after[0].id))
        && id != shown
    {
        b.current.set(id);
    }
    let cards = b.cards();
    b.selected.update(|ids| ids.retain(|id| cards.iter().any(|c| c.id == *id)));
}

fn next_id(b: Board) -> u64 {
    b.sheets.with_untracked(|s| s.iter().flat_map(|s| &s.cards).map(|c| c.id).max().unwrap_or(0) + 1)
}

fn added_key(id: u64) -> String {
    format!("board-add-{id}")
}

/// Adds a card there, or below the last one, and brings it into sight.
fn add(b: Board, content: Content, at: Option<(f32, f32)>) -> Card {
    let cards = b.cards();
    let id = next_id(b);
    HEIGHTS.with(|h| h.borrow_mut().remove(&id));
    let mut card = Card { id, x: 0., y: 0., width: WIDTH, colour: 0, content };
    (card.x, card.y) = at.unwrap_or_else(|| free_place(&cards, card.width, card.height()));
    let added = card.clone();
    let what = match added.content {
        Content::Passage { .. } => "Add passage",
        Content::Figure { .. } => "Add figure",
        Content::Note { .. } => "Add note",
    };
    // Writing a new note is one step with adding it: see `finish_note`.
    let i = untrack(|| b.index());
    b.history.transact_merging(added_key(id), what, || b.sheets.update(|s| s[i].cards.push(card)));
    b.selected.set(vec![id]);
    reveal(b, &added);
    added
}

/// Below the card added last, or lower if something is there.
fn free_place(cards: &[Card], width: f32, height: f32) -> (f32, f32) {
    let Some(last) = cards.last() else { return (0., 0.) };
    let (x, mut y) = (last.x, last.y + last.height() + GAP);
    let in_way = |y: f32| {
        cards
            .iter()
            .filter(|c| c.x < x + width && c.x + c.width > x && c.y < y + height && c.y + c.height() > y)
            .map(|c| c.y + c.height() + GAP)
            .reduce(f32::max)
    };
    while let Some(lower) = in_way(y) {
        y = lower;
    }
    (x, y)
}

fn remove(b: Board, ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    if b.editing.get_untracked().is_some_and(|e| ids.contains(&e)) {
        b.editing.set(None);
    }
    b.change("Remove", |c| c.retain(|c| !ids.contains(&c.id)));
    b.selected.update(|s| s.retain(|id| !ids.contains(id)));
}

fn recolour(b: Board, ids: &[u64], colour: usize) {
    b.change("Colour", |cards| {
        cards.iter_mut().filter(|c| ids.contains(&c.id)).for_each(|c| c.colour = colour)
    });
}

/// Lines the cards up in columns, in the order they are read in now.
fn tidy(b: Board) {
    finish_note(b);
    let mut order = b.cards();
    order.sort_by(|a, b| (a.x + a.y).total_cmp(&(b.x + b.y)));
    let widest = order.iter().map(|c| c.width).fold(WIDTH, f32::max);
    let columns = (order.len() as f32).sqrt().ceil().clamp(1., 6.) as usize;
    let mut depths = vec![0f32; columns];
    let mut places = HashMap::new();
    for card in &order {
        let shortest = (0..columns).min_by(|a, b| depths[*a].total_cmp(&depths[*b])).unwrap_or(0);
        places.insert(card.id, (shortest as f32 * (widest + GAP), depths[shortest]));
        depths[shortest] += card.height() + GAP;
    }
    b.change("Tidy up", |cards| {
        for card in cards {
            if let Some(&(x, y)) = places.get(&card.id) {
                (card.x, card.y) = (x, y);
            }
        }
    });
    show_all(b);
}

// ---- Several boards -------------------------------------------------------

fn new_sheet(b: Board, name: &str) -> Sheet {
    let id = b.sheets.with_untracked(|s| s.iter().map(|s| s.id).max().unwrap_or(0) + 1);
    let sheet = Sheet { id, name: name.to_string(), cards: Vec::new() };
    b.history.transact("New board", || b.sheets.update(|s| s.push(sheet.clone())));
    b.current.set(id);
    sheet
}

fn delete_sheet(b: Board, id: u64) {
    finish_note(b);
    let Some(at) = b.sheets.with_untracked(|s| s.iter().position(|s| s.id == id)) else { return };
    b.history.transact("Delete board", || {
        b.sheets.update(|s| {
            s.remove(at);
            if s.is_empty() {
                s.push(first_sheet());
            }
        })
    });
    if b.current.get_untracked() == id {
        let next = b.sheets.with_untracked(|s| s[at.min(s.len() - 1)].id);
        b.current.set(next);
    }
}

fn ask_name(b: Board, id: u64) {
    let now = b.sheets.with_untracked(|s| s.iter().find(|s| s.id == id).map(|s| s.name.clone()));
    b.name.set(now.unwrap_or_default());
    b.named.set(id);
    b.naming.set(true);
}

fn accept_name(b: Board) {
    let name = b.name.get_untracked().trim().to_string();
    if name.is_empty() {
        return;
    }
    b.naming.set(false);
    match b.named.get_untracked() {
        0 => {
            new_sheet(b, &name);
        }
        id => b.history.transact("Rename board", || {
            b.sheets.update(|s| s.iter_mut().filter(|s| s.id == id).for_each(|s| s.name = name.clone()))
        }),
    }
}

// ---- Looking around -------------------------------------------------------

/// The rectangle around all of them.
fn around(cards: &[Card]) -> Option<(f32, f32, f32, f32)> {
    let edges = cards.iter().map(|c| (c.x, c.y, c.x + c.width, c.y + c.height()));
    edges.reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

/// The zoom at which all of it fits, at most 100%.
fn fitting(b: Board, area: (f32, f32, f32, f32)) -> f32 {
    let (w, h) = untrack(|| b.view.map().view);
    let fit =
        ((w - 40.).max(1.) / (area.2 - area.0).max(1.)).min((h - 40.).max(1.) / (area.3 - area.1).max(1.));
    fit.clamp(0.1, 1.)
}

fn show_area(b: Board, area: (f32, f32, f32, f32), zoom: f32) {
    b.view.set_zoom(zoom);
    let (w, h) = untrack(|| b.view.map().view);
    // In the middle where it fits; else its beginning.
    let middle = |from: f32, to: f32, view: f32| {
        let (length, view) = (to - from, view / zoom);
        if length + 40. / zoom <= view { (from + to) / 2. } else { from - 20. / zoom + view / 2. }
    };
    b.view.center_on(MIDDLE + middle(area.0, area.2, w), MIDDLE + middle(area.1, area.3, h));
}

/// All of it if that can be read; else the beginning.
fn show_start(b: Board) {
    let cards = b.cards();
    let area = around(&cards).unwrap_or((0., 0., WIDTH, 200.));
    show_area(b, area, fitting(b, area).max(READABLE));
}

fn show_all(b: Board) {
    if let Some(area) = around(&b.cards()) {
        show_area(b, area, fitting(b, area));
    }
}

fn reveal(b: Board, card: &Card) {
    if untrack(|| b.view.map().view.0) > 0. {
        let edge = 12.;
        b.view.reveal(
            MIDDLE + card.x - edge,
            MIDDLE + card.y - edge,
            card.width + 2. * edge,
            card.height() + 2. * edge,
        );
    }
}

/// The card next to `from` in a direction: near, and not far off to the side.
fn neighbour(cards: &[Card], from: u64, (dx, dy): (f32, f32)) -> Option<u64> {
    let middle = |c: &Card| (c.x + c.width / 2., c.y + c.height() / 2.);
    let (x, y) = middle(cards.iter().find(|c| c.id == from)?);
    let distance = |c: &Card| {
        let (cx, cy) = middle(c);
        let along = (cx - x) * dx + (cy - y) * dy;
        let aside = ((cx - x) * dy).abs() + ((cy - y) * dx).abs();
        (along > 1. && aside < along * 3.).then_some(along + 2. * aside)
    };
    let near = cards.iter().filter(|c| c.id != from).filter_map(|c| Some((distance(c)?, c.id)));
    near.min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, id)| id)
}

// ---- The keyboard ---------------------------------------------------------

/// The board's keys. They count only while it is focused, and then come
/// before the document's.
fn keys(b: Board) {
    let on = move || {
        FOCUSED.get()
            && b.open.get_untracked()
            && !view::is_read_mode()
            && b.editing.with_untracked(Option::is_none)
            && !b.menu.get_untracked()
            && !b.naming.get_untracked()
    };
    let key = |keys: &str, run: &'static dyn Fn(Board)| shortcut_when(keys, on, move |_, _| run(b));
    key("mod-z", &|b| step(b, true));
    key("mod-shift-z", &|b| step(b, false));
    key("mod-y", &|b| step(b, false));
    key("mod-a", &|b| b.selected.set(b.cards().iter().map(|c| c.id).collect()));
    key("mod-c", &|b| copy(b));
    key("delete", &|b| remove(b, &b.selected.get_untracked()));
    key("backspace", &|b| remove(b, &b.selected.get_untracked()));
    key("escape", &|b| b.selected.set(Vec::new()));
    key("n", &|b| write_note(b, None));
    key("mod-0", &|b| show_all(b));
    key("mod-1", &|b| b.view.set_zoom(1.));
    for k in ["mod-=", "mod-add"] {
        key(k, &|b| b.view.set_zoom(untrack(|| b.view.zoom()) * 1.25));
    }
    for k in ["mod--", "mod-subtract"] {
        key(k, &|b| b.view.set_zoom(untrack(|| b.view.zoom()) / 1.25));
    }
    for (name, dx, dy) in [("left", -1., 0.), ("right", 1., 0.), ("up", 0., -1.), ("down", 0., 1.)] {
        shortcut_when(name, on, move |_, _| {
            let cards = b.cards();
            let from = b.selected.with_untracked(|s| s.last().copied());
            let next = match from {
                Some(from) => neighbour(&cards, from, (dx, dy)),
                None => cards.first().map(|c| c.id),
            };
            if let Some(card) = next.and_then(|id| cards.iter().find(|c| c.id == id)) {
                b.selected.set(vec![card.id]);
                reveal(b, card);
            }
        });
        for (with, by) in [("shift", 10.), ("alt", 1.)] {
            shortcut_when(&format!("{with}-{name}"), on, move |_, _| {
                let ids = b.selected.get_untracked();
                if !ids.is_empty() {
                    b.history.transact_merging(format!("board-nudge-{ids:?}"), "Move", || {
                        shift_cards(b, &ids, dx * by, dy * by)
                    });
                }
            });
        }
    }
}

fn shift_cards(b: Board, ids: &[u64], dx: f32, dy: f32) {
    let i = untrack(|| b.index());
    b.sheets.update(|s| {
        for c in s[i].cards.iter_mut().filter(|c| ids.contains(&c.id)) {
            // Always within the canvas.
            let most = MIDDLE - 2000.;
            (c.x, c.y) = ((c.x + dx).clamp(-most, most), (c.y + dy).clamp(-most, most));
        }
    });
}

fn take_focus(window: &mut Window, cx: &mut gpui::App) {
    if let Some(handle) = FOCUS.with(|f| f.borrow().clone()) {
        window.focus(&handle, cx);
    }
}

// ---- Notes ----------------------------------------------------------------

/// Starts a new note there, or in the middle of what is in sight.
fn write_note(b: Board, at: Option<(f32, f32)>) {
    finish_note(b);
    let at = at.or_else(|| {
        let cards = b.cards();
        let selected = b.selected.with_untracked(|s| s.last().copied());
        let beside = cards.iter().find(|c| Some(c.id) == selected);
        beside.map(|c| (c.x, c.y + c.height() + GAP)).or_else(|| {
            let (x, y, w, h) = untrack(|| b.view.map().visible());
            cards.is_empty().then_some((x + w / 2. - MIDDLE - WIDTH / 2., y + h / 3. - MIDDLE))
        })
    });
    let card = add(b, Content::Note { text: String::new() }, at);
    edit_note(b, &card);
    b.fresh.set(true);
}

fn edit_note(b: Board, card: &Card) {
    if let Content::Note { text } = &card.content {
        b.selected.set(vec![card.id]);
        b.fresh.set(false);
        b.draft.set(text.clone());
        b.editing.set(Some(card.id));
    }
}

/// Keeps a note that is still being written, before Quire quits.
pub fn keep_note() {
    if let Some(b) = board() {
        finish_note(b);
    }
}

/// Keeps what was written. A new note that stayed empty is gone. Returns
/// whether a note was open.
fn finish_note(b: Board) -> bool {
    let Some(id) = b.editing.get_untracked() else { return false };
    b.editing.set(None);
    let words = b.draft.get_untracked().trim().to_string();
    let fresh = b.fresh.get_untracked();
    if words.is_empty() {
        // As if never added, unless something else was done since: undoing
        // would take that back instead.
        if fresh && b.history.undo_label().is_some_and(|l| l == "Add note") {
            b.history.undo();
            b.selected.set(Vec::new());
        } else {
            remove(b, &[id]);
        }
        return true;
    }
    let sheets = b.sheets.get_untracked();
    // Perhaps on the board shown before.
    let Some(at) = sheets.iter().position(|s| s.cards.iter().any(|c| c.id == id)) else { return true };
    let write = || {
        b.sheets.update(|s| {
            if let Some(card) = s[at].cards.iter_mut().find(|c| c.id == id) {
                card.content = Content::Note { text: words };
            }
        })
    };
    if fresh {
        b.history.transact_merging(added_key(id), "Add note", write);
    } else {
        b.history.transact("Edit note", write);
    }
    true
}

// ---- Adding from a document -----------------------------------------------

/// The document's file: a card remembers it.
fn file_of(doc: Doc) -> Result<PathBuf, String> {
    let path = doc.path.get_untracked().ok_or("Save the document first: a card remembers its file")?;
    Ok(path.canonicalize().unwrap_or(path))
}

/// The selected text.
fn passage(doc: Doc) -> Result<Content, String> {
    crate::export::ensure_copying(doc)?;
    let selected = doc.selection.get_untracked().ok_or("Select some text first")?;
    let words = selection::selected_text(doc).ok_or("Select some text first")?;
    let (from, to) = selected.ordered();
    Ok(Content::Passage {
        text: words.trim().to_string(),
        path: file_of(doc)?,
        from: (from.page, from.glyph),
        to: (to.page, to.glyph),
    })
}

/// Whether a press here takes the selected passage along instead of starting
/// a new selection: only while the board is there to put it on.
pub fn takes(doc: Doc, pos: GlyphPos) -> bool {
    board().is_some_and(|b| b.open.get_untracked())
        && !view::state().read_mode.get_untracked()
        && doc.selection.with_untracked(|s| {
            s.as_ref().is_some_and(|s| {
                let (from, to) = s.ordered();
                from != to && pos >= from && pos <= to
            })
        })
}

/// The passage follows the pointer.
pub fn carry(doc: Doc, at: Point<Pixels>, moved: Point<Pixels>) {
    let Some(b) = board() else { return };
    if b.carrying.with_untracked(Option::is_some) {
        b.carrying.update(|c| {
            if let Some(c) = c {
                c.1 = at;
            }
        });
    } else if f32::from(moved.x).hypot(moved.y.into()) > SLOP
        && let Some(words) = selection::selected_text(doc)
    {
        b.carrying.set(Some((short(words.trim(), 80), at)));
    }
}

/// The button was let go: on the board, the passage is added there. `false`
/// if it never moved, so that was a click.
pub fn drop_at(doc: Doc, at: Point<Pixels>) -> bool {
    let Some(b) = board() else { return false };
    if b.carrying.with_untracked(Option::is_none) {
        return false;
    }
    b.carrying.set(None);
    let place = PLACE.get();
    let shown = b.open.get_untracked() && !crate::view::is_read_mode();
    if shown && place.contains(&at) {
        match passage(doc) {
            Ok(content) => {
                let (x, y) = untrack(|| b.view.map()).to_content(at - place.origin);
                add(b, content, Some((x - MIDDLE, y - MIDDLE)));
            }
            Err(error) => {
                toast::error(error);
            }
        }
    }
    true
}

/// Whether the area being dragged on a page is for the board (tracked).
pub fn wants_area() -> bool {
    board().is_some_and(|b| b.area.get())
}

/// Another tool was chosen.
pub fn forget_area() {
    if let Some(b) = board() {
        b.area.set(false);
    }
}

/// Puts a picture of `rect` (as displayed, in points) of a page on the board.
pub fn add_area(doc: Doc, page: usize, rect: [f32; 4]) -> Result<Value, String> {
    let b = ready()?;
    crate::export::ensure_copying(doc)?;
    let path = file_of(doc)?;
    let folder = pictures().ok_or("There is no folder to keep pictures in")?;
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't create {}: {e}", folder.display()))?;
    let (png, ..) = crate::snapshot::render_area_png(doc, page, rect, Some(FIGURE_SCALE), 0)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let picture = format!("{}-{}.png", now.as_nanos(), std::process::id());
    crate::doc::write_atomically(&folder.join(&picture), &png)?;
    b.open.set(true);
    Ok(add(b, Content::Figure { picture, path, page, rect }, None).json())
}

fn short(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

// ---- Going back to the source ---------------------------------------------

fn go(ws: Workspace, card: &Card) -> Result<Value, String> {
    let (path, page) = card.source().ok_or("A note doesn't come from a document")?;
    let doc = ws.open_path(path)?;
    if page >= doc.page_count() {
        return Err(format!("{} no longer has page {}", file_name(path), page + 1));
    }
    let (top, same) = match &card.content {
        Content::Passage { text, from, to, .. } => {
            let at = |(page, glyph)| GlyphPos { page, glyph };
            selection::set(doc, at(*from), at(*to));
            // The file may have changed since: never point at other words.
            if selection::selected_text(doc).is_some_and(|t| t.trim() == text) {
                let glyphs = text::ensure_pages_sync(doc, &[page])?;
                (glyphs.first().and_then(|t| t.glyphs.get(from.1).map(|g| g.rect[1])), true)
            } else {
                selection::clear(doc);
                toast::info("This file changed since: the passage may be elsewhere now");
                (None, false)
            }
        }
        Content::Figure { rect, .. } => (Some(rect[1]), true),
        Content::Note { .. } => (None, true),
    };
    doc.organize.set(false);
    viewer::show_place(doc, page, top.map(|y| (y - 60.).max(0.)));
    Ok(json!({ "page": page + 1, "found": same }))
}

/// What opening a card does: a note is edited, others lead to their source.
fn open_card(ws: Workspace, b: Board, card: &Card) {
    if card.source().is_none() {
        edit_note(b, card);
    } else if let Err(error) = go(ws, card) {
        toast::error(error);
    }
}

// ---- Copying --------------------------------------------------------------

/// The cards as text with their sources, to paste elsewhere, from top to
/// bottom.
fn as_text(cards: &[Card]) -> String {
    let mut cards: Vec<&Card> = cards.iter().collect();
    cards.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
    let one = |c: &&Card| match (&c.content, c.source_label()) {
        (Content::Passage { text, .. }, Some(source)) => {
            let lines: Vec<String> = text.lines().map(|l| format!("> {l}")).collect();
            format!("{}\n>\n> ({source})", lines.join("\n"))
        }
        (_, Some(source)) => format!("[Figure: {source}]"),
        _ => c.text().to_string(),
    };
    cards.iter().map(one).collect::<Vec<_>>().join("\n\n")
}

/// The selected cards, or all of them.
fn copy(b: Board) {
    let chosen = b.chosen();
    // One figure is copied as the picture it is.
    if let [Card { content: Content::Figure { picture, .. }, .. }] = chosen.as_slice()
        && let Some(png) = pictures().and_then(|d| std::fs::read(d.join(picture)).ok())
    {
        view::write_image_to_clipboard(png);
        toast::success("Copied the figure");
        return;
    }
    let cards = if chosen.is_empty() { b.cards() } else { chosen };
    if !cards.is_empty() {
        view::write_to_clipboard(as_text(&cards));
        toast::success(if cards.len() == 1 {
            "Copied the card".into()
        } else {
            format!("Copied {} cards", cards.len())
        });
    }
}

// ---- Drawing --------------------------------------------------------------

/// A card's background and edge.
fn paper(t: &Theme, colour: usize) -> (Hsla, Hsla) {
    match COLOURS.get(colour).and_then(|c| c.1) {
        None => (t.surface, t.border),
        Some(hue) if t.background.l < 0.5 => {
            (hsla(hue / 360., 0.35, 0.2, 1.), hsla(hue / 360., 0.4, 0.38, 1.))
        }
        Some(hue) => (hsla(hue / 360., 0.8, 0.92, 1.), hsla(hue / 360., 0.5, 0.72, 1.)),
    }
}

fn card_menu(ws: Workspace, b: Board, card: &Card) -> Vec<MenuItem> {
    let mut items = Vec::new();
    // On one of several selected, the menu is about them all.
    let ids = b.selected.get_untracked();
    let ids = if ids.contains(&card.id) { ids } else { vec![card.id] };
    let opened = card.clone();
    let label = if card.source().is_some() { "Go to Source" } else { "Edit" };
    items.push(MenuItem::new(label, move || open_card(ws, b, &opened)).hint("Enter"));
    let copied = ids.clone();
    items.push(
        MenuItem::new("Copy", move || {
            b.selected.set(copied.clone());
            copy(b);
        })
        .hint(command::format_keys("mod-c")),
    );
    items.push(MenuItem::separator());
    for (i, (name, _)) in COLOURS.iter().enumerate() {
        let ids = ids.clone();
        let label = if card.colour == i { format!("{name} ✓") } else { name.to_string() };
        items.push(MenuItem::new(label, move || recolour(b, &ids, i)));
    }
    items.push(MenuItem::separator());
    items.push(MenuItem::new("Remove", move || remove(b, &ids)).hint("Del").danger());
    items
}

/// A press on a card and what follows: it is selected, dragged or opened.
fn pressed(ws: Workspace, b: Board, id: u64, zoom: f32, e: &DragEvent) {
    if e.button != MouseButton::Left {
        if e.phase == DragPhase::Start && !b.selected.with_untracked(|s| s.contains(&id)) {
            b.selected.set(vec![id]);
        }
        return;
    }
    let more = e.modifiers.shift || e.modifiers.control || e.modifiers.platform;
    // In the window: the card itself moves along.
    let by = e.position - PRESS.get();
    let (x, y) = (f32::from(by.x) / zoom, f32::from(by.y) / zoom);
    let dragging = matches!(b.moving.get_untracked(), Some(Moving::Cards(..)));
    match e.phase {
        DragPhase::Start => {
            PRESS.set(e.position);
            finish_note(b);
            let chosen = b.selected.with_untracked(|s| s.contains(&id));
            if more {
                b.selected.update(|s| if chosen { s.retain(|i| *i != id) } else { s.push(id) });
            } else if !chosen {
                b.selected.set(vec![id]);
            }
            if e.click_count == 2
                && let Some(card) = b.card(id)
            {
                open_card(ws, b, &card);
            }
        }
        DragPhase::Move if dragging || f32::from(by.x).hypot(by.y.into()) > SLOP => {
            if b.selected.with_untracked(|s| s.contains(&id)) {
                b.moving.set(Some(Moving::Cards(x, y)));
            }
        }
        DragPhase::End if dragging => {
            b.moving.set(None);
            let ids = b.selected.get_untracked();
            b.history.transact("Move", || shift_cards(b, &ids, x, y));
        }
        // A click on one of several selected leaves only that.
        DragPhase::End if !more => b.selected.set(vec![id]),
        _ => {}
    }
}

fn resized(b: Board, id: u64, width: f32, zoom: f32, e: &DragEvent) {
    match e.phase {
        DragPhase::Start => PRESS.set(e.position),
        DragPhase::Move | DragPhase::End => {
            let by = f32::from(e.position.x - PRESS.get().x) / zoom;
            let to = (width + by).clamp(WIDTHS.0, WIDTHS.1);
            if e.phase == DragPhase::Move {
                b.moving.set(Some(Moving::Width(id, to)));
            } else {
                b.moving.set(None);
                b.change("Resize", |c| c.iter_mut().filter(|c| c.id == id).for_each(|c| c.width = to));
            }
        }
        _ => {}
    }
}

fn card(ws: Workspace, b: Board, mut c: Card, map: ViewportMap) -> AnyElement {
    let t = use_theme();
    let (id, z) = (c.id, map.zoom);
    let chosen = b.selected.with(|s| s.contains(&id));
    // The width it has in the data: what a drag of its edge starts from.
    let width = c.width;
    match b.moving.get() {
        Some(Moving::Cards(x, y)) if chosen => (c.x, c.y) = (c.x + x, c.y + y),
        Some(Moving::Width(of, to)) if of == id => c.width = to,
        _ => {}
    }
    let editing = b.editing.get() == Some(id);
    let at = map.point(MIDDLE + c.x, MIDDLE + c.y);
    let (fill, edge) = paper(&t, c.colour);
    let (drawn_width, source) = (c.width, c.source_label());
    let measure = canvas(
        move |bounds, _, _| {
            let height = f32::from(bounds.size.height) / z;
            HEIGHTS.with(|h| h.borrow_mut().insert(id, (drawn_width, height)));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();
    let words = |text: String| div().text_size(px(13. * z)).line_height(px(19. * z)).child(text);
    let inside = match &c.content {
        Content::Note { .. } if editing => div()
            .p(px(6. * z))
            .on_key_down(move |e, window, cx| {
                if e.keystroke.key == "escape" {
                    finish_note(b);
                    take_focus(window, cx);
                    cx.stop_propagation();
                }
            })
            .child(
                text_area(b.draft)
                    .key(("board-note", id))
                    .autofocus()
                    .bare()
                    .rows(2, 30)
                    .text_size(px(13. * z))
                    .placeholder("Write a note")
                    .on_submit(move |_| {
                        finish_note(b);
                        HAND_BACK.set(true);
                    }),
            )
            .into_any_element(),
        Content::Note { text } | Content::Passage { text, .. } => {
            div().p(px(10. * z)).child(words(short(text, SHOWN))).into_any_element()
        }
        Content::Figure { picture, rect, .. } => {
            let file = pictures().map(|d| d.join(picture)).unwrap_or_default();
            let missing = move || {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12. * z))
                    .text_color(t.muted)
                    .child("The picture is missing")
                    .into_any_element()
            };
            div()
                .w_full()
                .h(px(c.picture_height(rect) * z))
                .rounded_t(px(5. * z))
                .overflow_hidden()
                .bg(gpui::white())
                .child(gpui::img(file).size_full().with_fallback(missing))
                .into_any_element()
        }
    };
    let whole = c.clone();
    let footer = source.map(|source| {
        div()
            .id(("board-source", id))
            .debug_selector(move || format!("board-source-{id}"))
            .px(px(10. * z))
            .pb(px(8. * z))
            .when(matches!(c.content, Content::Figure { .. }), |d| d.pt(px(6. * z)))
            .text_size(px(11. * z))
            .line_height(px(15. * z))
            .text_color(t.muted)
            .truncate()
            .cursor_pointer()
            .hover(move |s| s.text_color(t.accent).underline())
            .on_click(move |e, _, _| {
                // The second click of a double-click already opened it.
                if e.click_count() == 1
                    && let Err(error) = go(ws, &whole)
                {
                    toast::error(error);
                }
            })
            .child(source)
    });
    let paper = div()
        .relative()
        .w_full()
        .rounded(px(6. * z))
        .bg(fill)
        .border_1()
        .border_color(if chosen { t.accent } else { edge })
        .shadow_sm()
        .when(chosen, |d| d.shadow_md())
        .child(measure)
        .child(inside)
        .children(footer);
    let face = if editing {
        // Presses belong to the text field.
        paper.occlude().into_any_element()
    } else {
        drag_area(SharedString::from(format!("board-card-{id}")), move |e, _, _| pressed(ws, b, id, z, e))
            .w_full()
            .cursor(CursorStyle::PointingHand)
            .child(paper)
            .child(
                drag_area(SharedString::from(format!("board-size-{id}")), move |e, _, _| {
                    resized(b, id, width, z, e)
                })
                .absolute()
                .right(px(-3.))
                .top_0()
                .h_full()
                .w(px(8.))
                .cursor(CursorStyle::ResizeLeftRight),
            )
            .into_any_element()
    };
    let of = c.clone();
    let face = context_menu(("board-menu", id), face, move || card_menu(ws, b, &of)).key(("board-menu", id));
    div().absolute().left(at.x).top(at.y).w(px(c.width * z)).child(face).into_any_element()
}

/// Dots that show the canvas move and grow.
fn dots(map: ViewportMap, colour: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let mut step = 24. * map.zoom;
            while step < 14. {
                step *= 4.;
            }
            let from = |o: f32| o.rem_euclid(step);
            let (mut y, right, bottom) = (from(map.origin.1), map.view.0, map.view.1);
            while y < bottom {
                let mut x = from(map.origin.0);
                while x < right {
                    let at = bounds.origin + point(px(x.round()), px(y.round()));
                    window.paint_quad(gpui::fill(Bounds::new(at, gpui::size(px(1.), px(1.))), colour));
                    x += step;
                }
                y += step;
            }
        },
    )
    .absolute()
    .size_full()
}

/// Presses beside the cards: a drag moves the canvas, or with Shift frames
/// cards to select; a double-click writes a note there.
fn ground(b: Board) -> impl IntoElement {
    drag_area("board-ground", move |e, window, cx| {
        if e.button != MouseButton::Left {
            return;
        }
        let framing = match b.moving.get_untracked() {
            Some(Moving::Frame(from, _)) => Some(from),
            _ => None,
        };
        match e.phase {
            DragPhase::Start => {
                finish_note(b);
                take_focus(window, cx);
                if e.modifiers.shift {
                    b.moving.set(Some(Moving::Frame(e.local, e.local)));
                } else {
                    b.selected.set(Vec::new());
                }
                if e.click_count == 2 {
                    let (x, y) = untrack(|| b.view.map()).to_content(e.local);
                    write_note(b, Some((x - MIDDLE - 12., y - MIDDLE - 16.)));
                }
            }
            DragPhase::Move => match framing {
                Some(from) => b.moving.set(Some(Moving::Frame(from, e.local))),
                None => b.view.pan(e.delta.x.into(), e.delta.y.into()),
            },
            DragPhase::End => {
                if let Some(from) = framing {
                    b.moving.set(None);
                    let map = untrack(|| b.view.map());
                    let ((ax, ay), (bx, by)) = (map.to_content(from), map.to_content(e.local));
                    let (left, right) = (ax.min(bx) - MIDDLE, ax.max(bx) - MIDDLE);
                    let (top, bottom) = (ay.min(by) - MIDDLE, ay.max(by) - MIDDLE);
                    let inside = |c: &&Card| {
                        c.x < right && c.x + c.width > left && c.y < bottom && c.y + c.height() > top
                    };
                    let ids = b.cards().iter().filter(inside).map(|c| c.id).collect::<Vec<_>>();
                    b.selected.update(|s| {
                        s.extend(ids.into_iter().filter(|id| !s.contains(id)).collect::<Vec<_>>());
                    });
                }
            }
            _ => {}
        }
    })
    .absolute()
    .size_full()
    .cursor(CursorStyle::OpenHand)
}

fn sheet_menu(b: Board) -> Vec<MenuItem> {
    let sheets = b.sheets.get();
    let current = sheets[b.index().min(sheets.len() - 1)].id;
    let mut items: Vec<MenuItem> = sheets
        .iter()
        .map(|s| {
            let id = s.id;
            let count = s.cards.len();
            let label = if id == current { format!("{} ✓", s.name) } else { s.name.clone() };
            MenuItem::new(label, move || b.current.set(id)).hint(count.to_string())
        })
        .collect();
    items.extend([
        MenuItem::separator(),
        MenuItem::new("New Board…", move || ask_name(b, 0)),
        MenuItem::new("Rename…", move || ask_name(b, current)),
        MenuItem::new("Delete Board", move || {
            delete_sheet(b, current);
            toast::info("Deleted the board. Undo on the board brings it back");
        })
        .danger(),
    ]);
    items
}

fn header(ws: Workspace, b: Board) -> impl IntoElement {
    let t = use_theme();
    let empty = b.with_cards(<[Card]>::is_empty);
    let name = b.sheets.with(|s| s[b.index().min(s.len() - 1)].name.clone());
    let trigger = div()
        .id("board-name")
        .debug_selector(|| "board-name".into())
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .h(px(24.))
        .rounded_md()
        .cursor_pointer()
        .role(ripplet::gpui::Role::Button)
        .aria_label(format!("Board: {name}"))
        .aria_expanded(b.menu.get())
        .focusable()
        .tab_stop(true)
        .on_click(|_, _, _| {})
        .hover(move |s| s.bg(t.border.opacity(0.5)))
        .font_weight(FontWeight::MEDIUM)
        .child(div().max_w(px(150.)).truncate().child(name))
        .child(icon(Icon::ChevronDown).size(px(12.)));
    // A press on a button takes the keyboard; the board's keys go on after it.
    let then_back = |run: &'static dyn Fn(Board)| {
        move |e: &gpui::ClickEvent, window: &mut Window, cx: &mut gpui::App| {
            run(b);
            if !e.is_keyboard() {
                take_focus(window, cx);
            }
        }
    };
    let run = |id: &'static str| {
        move |_: &gpui::ClickEvent, _: &mut Window, _: &mut gpui::App| {
            command::trigger(id, Args::new());
        }
    };
    div()
        .flex_none()
        .h(px(36.))
        .px_1()
        .flex()
        .items_center()
        .gap_1()
        .border_b_1()
        .border_color(t.border)
        .child(menu("board-sheets", b.menu, trigger, move || sheet_menu(b)))
        .child(div().flex_1())
        // Both or neither: a second press on Undo must not land on Redo.
        .when(b.history.can_undo() || b.history.can_redo(), |d| {
            let faded = |on: bool| if on { 1. } else { 0.35 };
            d.child(
                icon_button("board-undo", Icon::Undo2, "Undo on the board", false)
                    .opacity(faded(b.history.can_undo()))
                    .on_click(then_back(&|b| step(b, true))),
            )
            .child(
                icon_button("board-redo", Icon::Redo2, "Redo on the board", false)
                    .opacity(faded(b.history.can_redo()))
                    .on_click(then_back(&|b| step(b, false))),
            )
        })
        .child(icon_button("board-note", Icon::StickyNote, "Write a note (N)", false).on_click(
            move |_, _, _| {
                write_note(b, None);
            },
        ))
        .when(ws.doc().is_some(), |d| {
            d.child(
                icon_button("board-area", Icon::Crop, "Add an area of the page", b.area.get())
                    .on_click(run("board.add-area")),
            )
        })
        .when(!empty, |d| {
            d.child(icon_button("board-tidy", Icon::Grid2x2, "Tidy up", false).on_click(then_back(&tidy)))
                .child(
                    icon_button("board-fit", Icon::Maximize, "Show everything", false)
                        .on_click(then_back(&show_all)),
                )
                .child(
                    icon_button("board-copy", Icon::Copy, "Copy everything as text", false)
                        .on_click(then_back(&copy)),
                )
        })
        .child(icon_button("board-close", Icon::X, "Close the board", false).on_click(move |_, _, _| {
            finish_note(b);
            b.open.set(false);
        }))
}

fn pane(ws: Workspace, b: Board) -> impl IntoElement {
    let t = use_theme();
    let empty = b.with_cards(<[Card]>::is_empty);
    let content = viewport("board-view", b.view, move |map| {
        let (x, y, w, h) = map.visible();
        let (x, y) = (x - MIDDLE, y - MIDDLE);
        let chosen = b.selected.get();
        let moving = b.moving.with(Option::is_some);
        let (ahead, there): (Vec<Card>, Vec<Card>) = b.with_cards(|cards| {
            let seen = |c: &&Card| {
                // One being dragged comes from out of sight, too.
                let near = c.x < x + w && c.x + c.width > x && c.y < y + h && c.y + c.height() > y;
                near || (moving && chosen.contains(&c.id))
            };
            cards.iter().filter(seen).cloned().partition(|c| chosen.contains(&c.id))
        });
        let none_seen = !empty && ahead.is_empty() && there.is_empty();
        // Until it is placed there is nothing to see: no flash of the whole
        // canvas.
        let placed = !b.view.is_fitted();
        let frame = match b.moving.get() {
            Some(Moving::Frame(from, to)) => Some(Bounds::from_corners(
                point(from.x.min(to.x), from.y.min(to.y)),
                point(from.x.max(to.x), from.y.max(to.y)),
            )),
            _ => None,
        };
        div()
            .absolute()
            .size_full()
            .child(dots(*map, t.muted.opacity(0.25)))
            .child(ground(b))
            .when(placed, |d| d.children(there.into_iter().chain(ahead).map(|c| card(ws, b, c, *map))))
            .children(frame.map(|f| {
                div()
                    .absolute()
                    .left(f.left())
                    .top(f.top())
                    .w(f.size.width)
                    .h(f.size.height)
                    .border_1()
                    .border_color(t.accent)
                    .bg(t.accent.opacity(0.12))
            }))
            .when(none_seen && placed, |d| {
                d.child(
                    div().absolute().bottom(px(16.)).w_full().flex().justify_center().child(
                        ui::button("board-back", "Back to the Cards", Variant::Primary)
                            .on_click(move |_, _, _| show_start(b)),
                    ),
                )
            })
    });
    let focus = FOCUS.with(|f| f.borrow().clone());
    let watched = focus.clone();
    let enter = move |e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut gpui::App| {
        // Not a shortcut: buttons on the board take Enter first.
        if e.keystroke.key == "enter"
            && FOCUSED.get()
            && b.editing.with_untracked(Option::is_none)
            && let [card] = b.chosen().as_slice()
        {
            open_card(ws, b, card);
            window.prevent_default();
            cx.stop_propagation();
        }
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(18.))
        .bg(t.background)
        .border_1()
        .border_color(t.border)
        .child(header(ws, b))
        .child(
            div()
                .id("board")
                .debug_selector(|| "board".into())
                .relative()
                .flex_1()
                .min_h_0()
                .when_some(focus, |d, f| d.track_focus(&f))
                .on_key_down(enter)
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            PLACE.set(bounds);
                            if HAND_BACK.take() {
                                window.defer(cx, take_focus);
                            }
                            FOCUSED.set(watched.as_ref().is_some_and(|f| f.is_focused(window)));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(content)
                .when(empty, |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_col()
                            .debug_selector(|| "board-hint".into())
                            .gap_1()
                            .items_center()
                            .justify_center()
                            .p_6()
                            .text_center()
                            .text_size(t.scaled(13.))
                            .text_color(t.muted)
                            .child("Select text in a document, then drag it here.")
                            .child("Double-click to write a note."),
                    )
                }),
        )
}

/// In windows narrower than this the board is below the page: beside it,
/// neither would have room.
const BESIDE: f32 = 1000.;

fn is_below() -> bool {
    let (width, height) = ripplet::window_size();
    width < BESIDE && height > width * 0.75
}

/// Whether the board is open.
pub fn is_open() -> bool {
    board().is_some_and(|b| b.open.get())
}

/// Whether it is open beside the page, not below it.
pub fn is_beside() -> bool {
    is_open() && !is_below()
}

/// Its width there.
pub fn width() -> Option<Signal<f32>> {
    board().map(|b| b.width)
}

/// `main` with the board beside or below it, if that is open.
pub fn beside(ws: Workspace, main: AnyElement) -> AnyElement {
    let Some(b) = board().filter(|b| b.open.get()) else {
        FOCUSED.set(false);
        return main;
    };
    let card = div().size_full().pt(px(2.)).pb(px(12.)).pr(px(12.)).child(pane(ws, b));
    let height = ripplet::window_size().1;
    if is_below() {
        return split("board-below", b.height, div().size_full().child(main), card.pl(px(12.)))
            .vertical()
            .quiet()
            .size_second()
            .min(180.)
            .max((height - 360.).max(180.))
            .reset_to(340.)
            .into_any_element();
    }
    split("board-split", b.width, div().size_full().child(main), card)
        .quiet()
        .size_second()
        .min(crate::panes::BOARD.0)
        .max(crate::panes::board_most())
        .reset_to(420.)
        .into_any_element()
}

/// The passage under the pointer while it is dragged, and the naming dialog.
pub fn overlay() -> AnyElement {
    let Some(b) = board() else { return div().into_any_element() };
    let t = use_theme();
    let title = if b.named.get() == 0 { "New Board" } else { "Rename Board" };
    let naming = crate::view::dialog(b.naming, title, move || {
        div()
            .w(px(360.))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                text_input(b.name)
                    .key("board-name-field")
                    .autofocus()
                    .placeholder("Name")
                    .on_submit(move |_| accept_name(b)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button("board-name-cancel", "Cancel", Variant::Ghost)
                            .on_click(move |_, _, _| b.naming.set(false)),
                    )
                    .child(
                        ui::button("board-name-ok", "OK", Variant::Primary)
                            .on_click(move |_, _, _| accept_name(b)),
                    ),
            )
    });
    let carried = b.carrying.get().map(|(words, at)| {
        let at = at + point(px(12.), px(12.));
        div()
            .absolute()
            .left(at.x)
            .top(at.y)
            .w(px(220.))
            .p_2()
            .rounded_md()
            .bg(t.surface)
            .border_1()
            .border_color(t.accent)
            .text_size(t.scaled(12.))
            .opacity(0.9)
            .child(words)
    });
    div().child(naming).children(carried).into_any_element()
}

// ---- Commands -------------------------------------------------------------

fn find(b: Board, args: &Args) -> Result<Card, String> {
    let id = args.get::<u64>("id")?;
    b.card(id).ok_or_else(|| format!("The board has no card {id}"))
}

fn place(args: &Args) -> Result<Option<(f32, f32)>, String> {
    match (args.opt::<f32>("x")?, args.opt::<f32>("y")?) {
        (Some(x), Some(y)) => Ok(Some((x, y))),
        (None, None) => Ok(None),
        _ => Err("Give both x and y".to_string()),
    }
}

fn sheets_json(b: Board) -> Value {
    let current = untrack(|| b.index());
    let one = |(i, s): (usize, &Sheet)| json!({ "id": s.id, "name": s.name, "cards": s.cards.len(), "shown": i == current });
    b.sheets.with_untracked(|s| s.iter().enumerate().map(one).collect())
}

pub fn register_commands(ws: Workspace) {
    let has_cards = || board().is_some_and(|b| b.with_cards(|c| !c.is_empty()));
    let id = || Param::new("id", ParamKind::Integer, "The card's id from board.list");
    let x = || Param::number("x", "Where on the board, with y").optional();
    let y = || Param::number("y", "Where on the board, with x").optional();
    command::register(
        Command::new("view.board", "Research Board")
            .category("View")
            .description("Show or hide the board that collects passages, figures and notes")
            .keys("mod-shift-b")
            .run_with(move |_| {
                let b = ready()?;
                finish_note(b);
                b.open.update(|o| *o = !*o);
                Ok(json!({ "open": b.open.get_untracked() }))
            }),
    );
    command::register(
        Command::new("board.add", "Add Selection to Board")
            .category("Edit")
            .description("Put the selected text on the research board, with where it was read")
            .enabled_when(move || ws.doc().is_some_and(|d| d.selection.with(Option::is_some)))
            .run_with(move |_| -> CommandResult {
                let doc = ws.doc().ok_or("No document is open")?;
                let b = ready()?;
                let content = passage(doc)?;
                b.open.set(true);
                Ok(add(b, content, None).json())
            }),
    );
    command::register(
        Command::new("board.add-area", "Add Area to Board")
            .category("Edit")
            .description("Drag a rectangle on a page to put a picture of it on the research board")
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("rect", "Area [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or("No document is open")?;
                let b = ready()?;
                file_of(doc)?;
                if let Some(rect) = crate::snapshot::parse_rect_args(args)? {
                    return add_area(doc, crate::snapshot::page_from_args(doc, args)?, rect);
                }
                doc.organize.set(false);
                if view::set_tool(view::Tool::Snapshot) != view::Tool::Snapshot {
                    return Err("Finish what is open on the page first".to_string());
                }
                b.open.set(true);
                b.area.set(true);
                Ok(json!({ "tool": "snapshot" }))
            }),
    );
    command::register(
        Command::new("board.note", "New Note on Board")
            .category("Edit")
            .description("Write a note of your own on the research board")
            .param(Param::string("text", "The note's text").optional())
            .param(x())
            .param(y())
            .run_with(move |args| {
                let b = ready()?;
                b.open.set(true);
                match args.opt::<String>("text")?.filter(|t| !t.trim().is_empty()) {
                    Some(text) => {
                        let text = text.trim().to_string();
                        Ok(add(b, Content::Note { text }, place(args)?).json())
                    }
                    None if command::from_automation() => Err("Give the note's text".to_string()),
                    None => {
                        write_note(b, None);
                        Ok(json!({ "writing": true }))
                    }
                }
            }),
    );
    command::register(
        Command::new("board.list", "List Board Cards")
            .category("View")
            .description("The cards on the research board as JSON")
            .hide_from_palette()
            .run_with(move |_| Ok(ready()?.cards().iter().map(Card::json).collect())),
    );
    command::register(
        Command::new("board.go", "Go to Card's Source")
            .category("View")
            .description("Open the document a board card was read in, at that place")
            .param(id())
            .hide_from_palette()
            .run_with(move |args| go(ws, &find(ready()?, args)?)),
    );
    command::register(
        Command::new("board.edit", "Change Card")
            .category("View")
            .description("Move, resize or colour a card on the research board, or change a note's text")
            .param(id())
            .param(x())
            .param(y())
            .param(Param::number("width", "Its width").optional())
            .param(Param::string("colour", "Plain, Yellow, Green, Blue, Purple or Red").optional())
            .param(Param::string("text", "A note's new text").optional())
            .hide_from_palette()
            .run_with(move |args| {
                let b = ready()?;
                let mut card = find(b, args)?;
                if b.editing.get_untracked() == Some(card.id) {
                    // What is being written counts as its text now.
                    finish_note(b);
                    card = find(b, args)?;
                }
                if let Some((x, y)) = place(args)? {
                    (card.x, card.y) = (x, y);
                }
                if let Some(width) = args.opt::<f32>("width")? {
                    card.width = width.clamp(WIDTHS.0, WIDTHS.1);
                }
                if let Some(name) = args.opt::<String>("colour")? {
                    let at = COLOURS.iter().position(|c| c.0.eq_ignore_ascii_case(&name));
                    card.colour = at.ok_or_else(|| format!("There is no colour {name}"))?;
                }
                if let Some(new) = args.opt::<String>("text")? {
                    let Content::Note { text } = &mut card.content else {
                        return Err("Only a note's text can be changed".to_string());
                    };
                    *text = new;
                }
                let done = card.json();
                b.change("Change card", |c| {
                    c.iter_mut().filter(|c| c.id == card.id).for_each(|c| *c = card.clone())
                });
                Ok(done)
            }),
    );
    command::register(
        Command::new("board.remove", "Remove Card")
            .category("View")
            .description("Take a card off the research board")
            .param(id())
            .hide_from_palette()
            .run_with(move |args| {
                let b = ready()?;
                let card = find(b, args)?;
                remove(b, &[card.id]);
                Ok(card.json())
            }),
    );
    command::register(
        Command::new("board.tidy", "Tidy Up Board")
            .category("View")
            .description("Line up the cards on the research board in columns")
            .enabled_when(has_cards)
            .run_with(move |_| {
                tidy(ready()?);
                Ok(json!(null))
            }),
    );
    command::register(
        Command::new("board.copy", "Copy Board as Text")
            .category("Edit")
            .description("Copy every passage and note on the research board, with files and pages")
            .enabled_when(has_cards)
            .run_with(move |_| {
                let text = as_text(&ready()?.cards());
                view::write_to_clipboard(text.clone());
                toast::success("Copied the board");
                Ok(json!({ "text": text }))
            }),
    );
    command::register(
        Command::new("board.boards", "List Boards")
            .category("View")
            .description("Every research board, and which one is shown")
            .hide_from_palette()
            .run_with(move |_| Ok(sheets_json(ready()?))),
    );
    command::register(
        Command::new("board.new", "New Board…")
            .category("View")
            .description("Start another research board")
            .param(Param::string("name", "Its name").optional())
            .run_with(move |args| {
                let b = ready()?;
                b.open.set(true);
                match args.opt::<String>("name")?.filter(|n| !n.trim().is_empty()) {
                    Some(name) => {
                        new_sheet(b, name.trim());
                    }
                    None if command::from_automation() => return Err("Give the board's name".to_string()),
                    None => ask_name(b, 0),
                }
                Ok(sheets_json(b))
            }),
    );
    command::register(
        Command::new("board.show", "Show Board")
            .category("View")
            .description("Show another research board")
            .param(Param::new("id", ParamKind::Integer, "The board's id from board.boards"))
            .hide_from_palette()
            .run_with(move |args| {
                let (b, id) = (ready()?, args.get::<u64>("id")?);
                if !b.sheets.with_untracked(|s| s.iter().any(|s| s.id == id)) {
                    return Err(format!("There is no board {id}"));
                }
                b.open.set(true);
                b.current.set(id);
                Ok(sheets_json(b))
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: u64, x: f32, y: f32) -> Card {
        Card { id, x, y, width: 200., colour: 0, content: Content::Note { text: format!("Note {id}") } }
    }

    #[test]
    fn the_arrow_keys_go_to_the_nearest_card_that_way() {
        //  1  2
        //  3     4
        let cards = [note(1, 0., 0.), note(2, 220., 10.), note(3, 5., 200.), note(4, 500., 190.)];
        let go = |from, way| neighbour(&cards, from, way);
        assert_eq!(go(1, (1., 0.)), Some(2));
        assert_eq!(go(1, (0., 1.)), Some(3));
        assert_eq!(go(3, (0., -1.)), Some(1));
        assert_eq!(go(3, (1., 0.)), Some(4));
        assert_eq!(go(1, (-1., 0.)), None);
        assert_eq!(go(9, (1., 0.)), None);
    }

    #[test]
    fn a_new_card_covers_no_other() {
        let cards = [note(2, 0., 90.), note(3, 0., 200.), note(1, 0., 0.)];
        let (x, y) = free_place(&cards, 200., 60.);
        assert!(x == 0. && y >= 200. + cards[1].height(), "{y}");
        assert_eq!(free_place(&[], 200., 60.), (0., 0.));
    }

    #[test]
    fn unused_pictures_go_after_a_while() {
        let state = std::env::temp_dir().join(format!("quire-board-{}", std::process::id()));
        let folder = state.join("board");
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["used.png", "unused.png", "other.txt"] {
            std::fs::write(folder.join(name), "").unwrap();
        }
        let used = HashSet::from(["used.png".to_string()]);
        clean(&folder, &used, Duration::from_secs(3600));
        assert!(folder.join("unused.png").exists(), "it may be another Quire's");
        // Nor those of boards that couldn't be read.
        for (file, text) in [("state.json", r#"{"boards~unreadable": 1}"#), ("state.json.unreadable-7", "{")]
        {
            std::fs::write(state.join(file), text).unwrap();
            clean(&folder, &used, Duration::ZERO);
            assert!(folder.join("unused.png").exists(), "{file}");
            std::fs::remove_file(state.join(file)).unwrap();
        }
        std::fs::write(state.join("state.json"), "{}").unwrap();
        clean(&folder, &used, Duration::ZERO);
        let left = |n: &str| folder.join(n).exists();
        assert!(left("used.png") && !left("unused.png") && left("other.txt"));
        std::fs::remove_dir_all(state).unwrap();
    }
}
