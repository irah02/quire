//! What several running Quires share: the boards, the recent files and such
//! lists, saved in one file. Each Quire has its own copy, and saving a list
//! that was changed elsewhere since would undo that change. So a window that
//! is left saves its lists at once, and one that is turned to takes over what
//! was saved by others meanwhile.

use std::cell::RefCell;
use std::collections::HashMap;

use ripplet::prelude::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// What was saved, by its key.
type Saved = HashMap<String, Value>;

/// Told that the window was left (`None`), or turned to and what was saved.
type Listener = Box<dyn Fn(Option<&Saved>)>;

thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
}

/// A list kept across starts, and the same in all running Quires.
pub fn list<T>(key: &'static str) -> Signal<Vec<T>>
where
    T: Clone + PartialEq + Serialize + DeserializeOwned + 'static,
{
    let list = persisted(key, Vec::<T>::new());
    follow(key, list, move |saved| list.set(saved));
    list
}

/// Calls `take` with what another Quire saved of `list` under `key`, when this
/// window is turned to.
pub fn follow<T>(key: &'static str, list: Signal<Vec<T>>, take: impl Fn(Vec<T>) + 'static)
where
    T: Clone + PartialEq + DeserializeOwned + 'static,
{
    // As it was when the window was last left, or at first.
    let left = RefCell::new(list.get_untracked());
    let listener = move |saved: Option<&Saved>| {
        if !list.is_alive() {
            return;
        }
        if let Some(saved) = saved {
            let here = list.get_untracked();
            // Changed here since, by a command from outside: that is the newest.
            if *left.borrow() != here {
                return;
            }
            let saved = saved.get(key).and_then(|v| serde_json::from_value::<Vec<T>>(v.clone()).ok());
            if let Some(saved) = saved.filter(|s| *s != here) {
                untrack(|| take(saved));
            }
        }
        left.replace(list.get_untracked());
    };
    LISTENERS.with_borrow_mut(|l| l.push(Box::new(listener)));
}

/// Another window is turned to, perhaps another Quire's.
pub fn window_left() {
    ripplet::persist::flush();
    LISTENERS.with_borrow(|l| l.iter().for_each(|f| f(None)));
}

/// This window is turned to.
pub fn window_entered() {
    let file = crate::data_dir().map(|d| d.join("state.json"));
    let saved = file.and_then(|f| std::fs::read(f).ok());
    if let Some(saved) = saved.and_then(|s| serde_json::from_slice::<Saved>(&s).ok()) {
        LISTENERS.with_borrow(|l| l.iter().for_each(|f| f(Some(&saved))));
    }
}
