//! Background work that ends with Quire. What waits for a timer, a file dialog or another
//! thread goes on for a moment after the last window has closed, when everything it would
//! read or show is gone.

use std::cell::Cell;
use std::future::Future;

use ripplet::prelude::*;

thread_local! {
    static OPEN: Cell<Option<Signal<()>>> = const { Cell::new(None) };
}

/// Call first in the app's setup.
pub fn init() {
    OPEN.set(Some(signal(())));
}

/// Like [`spawn_local`], but once Quire has closed, `future` is dropped at its next step.
/// Work on another thread that it waits for is still finished.
pub fn spawn_here(future: impl Future<Output = ()> + 'static) {
    let open = OPEN.get().expect("work::init was not called");
    spawn_for(open, future).detach();
}
