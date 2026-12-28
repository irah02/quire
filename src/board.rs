//! The research board: passages of any PDF, collected on a canvas that zooms
//! and pans beside the document, to arrange as one likes. A click on one goes
//! back to where it was read.
//!
//! Drag selected text onto the open board, or use "Add Selection to Board".
//! There is one board. It is kept in the app's own state file and holds the
//! passages' text, so it can be read without the files.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use ripplet::command::{Args, CommandResult, Param};
use ripplet::gpui::{self, Bounds, Pixels, Point, canvas, point};
use ripplet::prelude::*;
use ripplet::ui::icon_button;
use ripplet::viewport::ViewportMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::selection::{self, GlyphPos, Selection};
use crate::{text, view, viewer};

/// A new passage's width, in board units (pixels at 100%).
const WIDTH: f32 = 260.;
/// The board is at least this large, so that one passage doesn't fill it.
const LEAST: (f32, f32) = (640., 480.);
/// How much of a long passage its card shows.
const SHOWN: usize = 600;
/// How far the pointer moves before a press is a drag.
const SLOP: f32 = 4.;

/// A passage on the board.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Card {
    id: u64,
    x: f32,
    y: f32,
    text: String,
    /// Where it was read.
    path: PathBuf,
    /// Page and glyph of its first and last character.
    from: (usize, usize),
    to: (usize, usize),
}

impl Card {
    fn file(&self) -> String {
        self.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    }

    /// Roughly how tall it is drawn.
    fn height(&self) -> f32 {
        let lines: usize = self
            .text
            .chars()
            .take(SHOWN)
            .collect::<String>()
            .lines()
            .map(|l| l.chars().count() / 38 + 1)
            .sum();
        lines as f32 * 18. + 46.
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "text": self.text,
            "path": self.path.display().to_string(),
            "page": self.from.0 + 1,
            "x": self.x,
            "y": self.y,
        })
    }
}

#[derive(Clone, Copy)]
struct Board {
    cards: Signal<Vec<Card>>,
    open: Signal<bool>,
    width: Signal<f32>,
    view: Viewport,
    history: UndoHistory,
    /// The card being dragged, and how far.
    moving: Signal<Option<(u64, f32, f32)>>,
    /// The passage being dragged out of a document: its beginning, and where
    /// the pointer is in the window.
    carrying: Signal<Option<(String, Point<Pixels>)>>,
}

thread_local! {
    static BOARD: RefCell<Option<Board>> = const { RefCell::new(None) };
    /// Where the board is in the window.
    static PLACE: Cell<Bounds<Pixels>> = Cell::new(Bounds::default());
    /// Where a card was pressed, in the window.
    static PRESS: Cell<Point<Pixels>> = Cell::new(Point::default());
}

fn board() -> Option<Board> {
    BOARD.with(|b| *b.borrow())
}

/// Call once in the app's root component setup.
pub fn init() {
    let history = UndoHistory::new();
    let b = Board {
        cards: history.track(persisted("board", Vec::new())),
        open: persisted("board_open", false),
        width: persisted("board_width", 420f32),
        view: Viewport::new(LEAST.0, LEAST.1).zoom_limits(0.1, 4.),
        history,
        moving: signal(None),
        carrying: signal(None),
    };
    // The canvas is as large as what is on it.
    effect(move || {
        let (w, h) = b.cards.with(|cards| {
            cards.iter().fold(LEAST, |(w, h), c| (w.max(c.x + WIDTH), h.max(c.y + c.height())))
        });
        b.view.set_content_size(w, h);
    });
    BOARD.with(|slot| *slot.borrow_mut() = Some(b));
}

// ---- Adding ---------------------------------------------------------------

/// The selected text as a card, without a place yet.
fn passage(doc: Doc) -> Result<Card, String> {
    let selected = doc.selection.get_untracked().ok_or("Select some text first")?;
    let words = selection::selected_text(doc).ok_or("Select some text first")?;
    let path = doc.path.get_untracked().ok_or("Save the document first: a passage remembers its file")?;
    let (from, to) = selected.ordered();
    Ok(Card {
        id: 0,
        x: 0.,
        y: 0.,
        text: words.trim().to_string(),
        path: path.canonicalize().unwrap_or(path),
        from: (from.page, from.glyph),
        to: (to.page, to.glyph),
    })
}

fn add(b: Board, mut card: Card, at: Option<(f32, f32)>) -> Card {
    let cards = b.cards.get_untracked();
    card.id = cards.iter().map(|c| c.id).max().unwrap_or(0) + 1;
    (card.x, card.y) = match at {
        Some((x, y)) => (x.max(0.), y.max(0.)),
        // Under the one added last.
        None => cards.last().map_or((20., 20.), |c| (c.x, c.y + c.height() + 16.)),
    };
    let added = card.clone();
    b.history.transact("Add passage", || b.cards.update(|c| c.push(card)));
    added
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
    if place.contains(&at) {
        match passage(doc) {
            Ok(card) => {
                add(b, card, Some(b.view.map().to_content(at - place.origin)));
            }
            Err(error) => {
                toast::error(error);
            }
        }
    }
    true
}

fn short(text: &str, most: usize) -> String {
    let mut out: String = text.chars().take(most).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
}

// ---- Going back to the source ---------------------------------------------

fn go(ws: Workspace, card: &Card) -> Result<Value, String> {
    let doc = ws.open_path(Path::new(&card.path))?;
    let pages = doc.page_count();
    if card.from.0 >= pages {
        return Err(format!("{} no longer has page {}", card.file(), card.from.0 + 1));
    }
    let at = |(page, glyph)| GlyphPos { page, glyph };
    doc.selection.set(Some(Selection::new(at(card.from), at(card.to))));
    // The file may have changed since: never point at other words.
    let same = selection::selected_text(doc).is_some_and(|t| t.trim() == card.text);
    let top = if same {
        text::ensure_pages_sync(doc, &[card.from.0])?
            .first()
            .and_then(|t| t.glyphs.get(card.from.1).map(|g| g.rect[1]))
    } else {
        selection::clear(doc);
        toast::info("This file changed since: the passage may be elsewhere now");
        None
    };
    doc.organize.set(false);
    viewer::show_place(doc, card.from.0, top.map(|y| (y - 60.).max(0.)));
    Ok(json!({ "page": card.from.0 + 1, "found": same }))
}

// ---- Drawing --------------------------------------------------------------

fn remove(b: Board, id: u64) {
    b.history.transact("Remove passage", || b.cards.update(|c| c.retain(|c| c.id != id)));
}

/// Every passage with its source, to paste elsewhere.
fn as_text(cards: &[Card]) -> String {
    let mut cards: Vec<&Card> = cards.iter().collect();
    cards.sort_by(|a, b| (a.y, a.x).partial_cmp(&(b.y, b.x)).unwrap_or(std::cmp::Ordering::Equal));
    let quote = |c: &&Card| {
        let lines: Vec<String> = c.text.lines().map(|l| format!("> {l}")).collect();
        format!("{}\n>\n> ({}, page {})", lines.join("\n"), c.file(), c.from.0 + 1)
    };
    cards.iter().map(quote).collect::<Vec<_>>().join("\n\n")
}

fn card(ws: Workspace, b: Board, c: Card, map: ViewportMap) -> impl IntoElement {
    let t = use_theme();
    let id = c.id;
    let (dx, dy) = b.moving.get().filter(|m| m.0 == id).map_or((0., 0.), |m| (m.1, m.2));
    let at = map.point(c.x + dx, c.y + dy);
    let z = map.zoom;
    let source = format!("{}, page {}", c.file(), c.from.0 + 1);
    let words = short(&c.text, SHOWN);
    let selector = format!("board-card-{id}");
    div()
        .absolute()
        .left(at.x)
        .top(at.y)
        .w(px(WIDTH * z))
        .child(
            drag_area(SharedString::from(selector), move |e, _, _| {
                if e.button != gpui::MouseButton::Left {
                    return;
                }
                if e.phase == DragPhase::Start {
                    PRESS.set(e.position);
                }
                // In the window: the card itself moves along.
                let by = e.position - PRESS.get();
                let (x, y) = (f32::from(by.x) / z, f32::from(by.y) / z);
                let moving = b.moving.get_untracked().is_some();
                match e.phase {
                    DragPhase::Move if moving || f32::from(by.x).hypot(by.y.into()) > SLOP => {
                        b.moving.set(Some((id, x, y)));
                    }
                    DragPhase::End if moving => {
                        b.moving.set(None);
                        b.history.transact("Move passage", || {
                            b.cards.update(|cards| {
                                if let Some(c) = cards.iter_mut().find(|c| c.id == id) {
                                    (c.x, c.y) = ((c.x + x).max(0.), (c.y + y).max(0.));
                                }
                            })
                        });
                    }
                    DragPhase::End => {
                        if let Err(error) = go(ws, &c) {
                            toast::error(error);
                        }
                    }
                    _ => {}
                }
            })
            .w_full()
            .p(px(10. * z))
            .rounded(px(6. * z))
            .bg(t.surface)
            .border_1()
            .border_color(t.border)
            .shadow_sm()
            .cursor_pointer()
            .child(div().text_size(px(12.5 * z)).line_height(px(18. * z)).child(words))
            .child(
                div()
                    .pt(px(6. * z))
                    .pr(px(20. * z))
                    .text_size(px(10.5 * z))
                    .text_color(t.muted)
                    .truncate()
                    .child(source),
            ),
        )
        .child(
            div().absolute().right(px(2.)).bottom(px(2.)).child(
                icon_button(
                    SharedString::from(format!("board-remove-{id}")),
                    Icon::X,
                    "Remove from board",
                    false,
                )
                .on_click(move |_, _, _| remove(b, id)),
            ),
        )
}

fn pane(ws: Workspace, b: Board) -> impl IntoElement {
    let t = use_theme();
    let cards = b.cards.get();
    let empty = cards.is_empty();
    let content = {
        let cards = cards.clone();
        viewport("board-view", b.view, move |map| {
            div().absolute().size_full().children(cards.into_iter().map(|c| card(ws, b, c, *map)))
        })
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(t.background)
        .border_l_1()
        .border_color(t.border)
        .child(
            div()
                .flex_none()
                .h(px(36.))
                .px_2()
                .flex()
                .items_center()
                .gap_1()
                .border_b_1()
                .border_color(t.border)
                .child(div().flex_1().px_1().font_weight(gpui::FontWeight::MEDIUM).child("Board"))
                .when(b.history.can_undo(), |d| {
                    d.child(icon_button("board-undo", Icon::Undo2, "Undo on the board", false).on_click(
                        move |_, _, _| {
                            b.history.undo();
                        },
                    ))
                })
                .when(!empty, |d| {
                    d.child(
                        icon_button("board-copy", Icon::Copy, "Copy all passages", false)
                            .on_click(|_, _, _| command::trigger("board.copy", Args::new())),
                    )
                    .child(
                        icon_button("board-fit", Icon::Maximize, "Show everything", false)
                            .on_click(move |_, _, _| b.view.fit()),
                    )
                })
                .child(
                    icon_button("board-close", Icon::X, "Close the board", false)
                        .on_click(move |_, _, _| b.open.set(false)),
                ),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(canvas(|bounds, _, _| PLACE.set(bounds), |_, _, _, _| {}).absolute().size_full())
                .child(content)
                .when(empty, |d| {
                    d.child(
                        div()
                            .absolute()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p_6()
                            .text_size(t.scaled(13.))
                            .text_color(t.muted)
                            .child("Select text in a document, then drag it here."),
                    )
                }),
        )
}

/// `main` with the board beside it, if that is open.
pub fn beside(ws: Workspace, main: AnyElement) -> AnyElement {
    let Some(b) = board().filter(|b| b.open.get()) else { return main };
    split("board-split", b.width, div().size_full().child(main), pane(ws, b))
        .size_second()
        .min(240.)
        .max(900.)
        .reset_to(420.)
        .into_any_element()
}

/// The passage under the pointer while it is dragged.
pub fn overlay() -> AnyElement {
    let Some((words, at)) = board().and_then(|b| b.carrying.get()) else {
        return div().into_any_element();
    };
    let t = use_theme();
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
        .into_any_element()
}

// ---- Commands -------------------------------------------------------------

fn find(b: Board, args: &Args) -> Result<Card, String> {
    let id = args.get::<u64>("id")?;
    b.cards
        .with_untracked(|c| c.iter().find(|c| c.id == id).cloned())
        .ok_or_else(|| format!("The board has no passage {id}"))
}

pub fn register_commands(ws: Workspace) {
    let ready = || board().ok_or_else(|| "The board isn't ready".to_string());
    let has_cards = || board().is_some_and(|b| b.cards.with(|c| !c.is_empty()));
    command::register(
        Command::new("view.board", "Research Board")
            .category("View")
            .description("Show or hide the board that collects passages from documents")
            .run_with(move |_| {
                let b = ready()?;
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
                let added = add(b, passage(doc)?, None);
                b.open.set(true);
                Ok(added.json())
            }),
    );
    command::register(
        Command::new("board.list", "List Board Passages")
            .category("View")
            .description("The passages on the research board as JSON")
            .hide_from_palette()
            .run_with(move |_| Ok(ready()?.cards.with_untracked(|c| c.iter().map(Card::json).collect()))),
    );
    command::register(
        Command::new("board.go", "Go to Passage")
            .category("View")
            .description("Open the document a board passage was read in, at that place")
            .param(Param::new("id", ripplet::command::ParamKind::Integer, "The passage's id from board.list"))
            .hide_from_palette()
            .run_with(move |args| go(ws, &find(ready()?, args)?)),
    );
    command::register(
        Command::new("board.remove", "Remove Passage")
            .category("View")
            .description("Take a passage off the research board")
            .param(Param::new("id", ripplet::command::ParamKind::Integer, "The passage's id from board.list"))
            .hide_from_palette()
            .run_with(move |args| {
                let b = ready()?;
                let card = find(b, args)?;
                remove(b, card.id);
                Ok(card.json())
            }),
    );
    command::register(
        Command::new("board.copy", "Copy Board as Text")
            .category("Edit")
            .description("Copy every passage on the research board, with its file and page")
            .enabled_when(has_cards)
            .run_with(move |_| {
                let text = ready()?.cards.with_untracked(|c| as_text(c));
                view::write_to_clipboard(text.clone());
                toast::success("Copied the board");
                Ok(json!({ "text": text }))
            }),
    );
}
