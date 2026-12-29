//! How the side panel, the page and the board share the window's width.
//! Dragging one makes the others give way: the page first, down to a width it
//! can still be read at, then the other pane.

use std::cell::RefCell;

use ripplet::prelude::*;
use ripplet::{SharedSpace, share_space};

use crate::board;
use crate::doc::Workspace;
use crate::sidebar::Sidebar;

/// The page keeps at least this much.
const PAGE: f32 = 360.;
/// The strip of buttons at the left, and the two dividers.
const FIXED: f32 = 56. + 8.;
/// The least and greatest widths of the side panel and the board.
pub const SIDE: (f32, f32) = (160., 480.);
pub const BOARD: (f32, f32) = (300., 1200.);

thread_local! {
    static SPACE: RefCell<Option<SharedSpace>> = const { RefCell::new(None) };
}

/// Keeps the widths in step. Call once in the app's setup, after the board's.
pub fn init(ws: Workspace, side: Sidebar) {
    let room = || match window_size().0 {
        // Not known before the first frame.
        0. => f32::MAX,
        width => width - FIXED - PAGE,
    };
    let mut panes = vec![
        SharedPane::new(side.width, SIDE.0, SIDE.1)
            .open_when(move || ws.doc().is_some() && side.panel.get().is_some()),
    ];
    if let Some(width) = board::width() {
        panes.push(SharedPane::new(width, BOARD.0, BOARD.1).open_when(board::is_beside));
    }
    SPACE.set(Some(share_space(room, panes)));
}

fn most(pane: usize) -> Option<f32> {
    let space = SPACE.with_borrow(Clone::clone)?;
    Some(space.most(pane))
}

/// The widest the side panel can be dragged now.
pub fn side_most() -> f32 {
    most(0).unwrap_or(SIDE.1)
}

/// The widest the board can be dragged now.
pub fn board_most() -> f32 {
    most(1).unwrap_or(BOARD.1)
}
