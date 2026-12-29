//! Shares the window's width between the side panel, the page and the board.
//!
//! Dragging one of the panes makes the others give way: the page first, down
//! to a width it can still be read at, then the other pane. When there is
//! room again, that one goes back to the width it had.

use std::cell::Cell;

use ripplet::prelude::*;

use crate::board;
use crate::doc::Workspace;
use crate::sidebar::Sidebar;

/// The page keeps at least this much.
const PAGE: f32 = 360.;
/// The strip of buttons at the left, and the two dividers.
const FIXED: f32 = 56. + 8.;
pub const SIDE: (f32, f32) = (160., 480.);
pub const BOARD: (f32, f32) = (300., 1200.);

#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Side,
    Board,
}

/// The widths of the open panes: `first` gets what it wants as long as the
/// other keeps its least.
fn share(window: f32, side: Option<f32>, board: Option<f32>, first: Pane) -> (Option<f32>, Option<f32>) {
    let room = window - FIXED - PAGE;
    let fit = |want: f32, (least, most): (f32, f32), room: f32| want.min(most).min(room).max(least);
    match (side, board) {
        (Some(side), Some(board)) if first == Pane::Side => {
            let side = fit(side, SIDE, room - BOARD.0);
            (Some(side), Some(fit(board, BOARD, room - side)))
        }
        (Some(side), Some(board)) => {
            let board = fit(board, BOARD, room - SIDE.0);
            (Some(fit(side, SIDE, room - board)), Some(board))
        }
        (side, board) => (side.map(|w| fit(w, SIDE, room)), board.map(|w| fit(w, BOARD, room))),
    }
}

/// The widest the side panel can be dragged now.
pub fn side_most() -> f32 {
    let taken = if board::width_beside().is_some() { BOARD.0 } else { 0. };
    (window_size().0 - FIXED - PAGE - taken).clamp(SIDE.0, SIDE.1)
}

/// The widest the board can be dragged now.
pub fn board_most(side_open: bool) -> f32 {
    let taken = if side_open { SIDE.0 } else { 0. };
    (window_size().0 - FIXED - PAGE - taken).clamp(BOARD.0, BOARD.1)
}

/// Keeps the widths in step. Call once in the app's setup, after the board's.
pub fn init(ws: Workspace, side: Sidebar) {
    // What was last asked for, by dragging or from the last start; the
    // signals hold what is shown.
    let want = Cell::new((side.width.get_untracked(), board::width().map_or(420., |w| w.get_untracked())));
    let shown = Cell::new(want.get());
    let first = Cell::new(Pane::Board);
    watch(
        move || {
            let side_open = ws.doc().is_some() && side.panel.get().is_some();
            (window_size().0, side_open, side.width.get(), board::width_beside())
        },
        move |&(window, side_open, side_width, board_width), _| {
            let (mut want_side, mut want_board) = want.get();
            let (mut shown_side, mut shown_board) = shown.get();
            if side_width != shown_side {
                (want_side, shown_side) = (side_width, side_width);
                first.set(Pane::Side);
            }
            if let Some(width) = board_width.filter(|w| *w != shown_board) {
                (want_board, shown_board) = (width, width);
                first.set(Pane::Board);
            }
            want.set((want_side, want_board));
            if window > 0. {
                let (a, b) = share(
                    window,
                    side_open.then_some(want_side),
                    board_width.map(|_| want_board),
                    first.get(),
                );
                shown_side = a.unwrap_or(shown_side);
                shown_board = b.unwrap_or(shown_board);
            }
            // Before the signals, whose change brings us back here.
            shown.set((shown_side, shown_board));
            if side_width != shown_side {
                side.width.set(shown_side);
            }
            if let Some(signal) = board::width().filter(|_| board_width.is_some_and(|w| w != shown_board)) {
                signal.set(shown_board);
            }
        },
        true,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dragged_pane_wins_and_the_page_keeps_its_room() {
        // Room for everything: nobody gives way.
        assert_eq!(share(1600., Some(240.), Some(420.), Pane::Side), (Some(240.), Some(420.)));
        // The board is dragged wide: the panel gives way, down to its least.
        assert_eq!(share(1200., Some(240.), Some(560.), Pane::Board), (Some(216.), Some(560.)));
        assert_eq!(share(1200., Some(240.), Some(900.), Pane::Board), (Some(160.), Some(616.)));
        // And the other way round.
        assert_eq!(share(1200., Some(400.), Some(420.), Pane::Side), (Some(400.), Some(376.)));
        // One alone leaves the page its room.
        assert_eq!(share(760., Some(480.), None, Pane::Side), (Some(336.), None));
    }
}
