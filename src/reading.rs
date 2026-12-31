//! Continue where you left off: each file opens at the page, the place on it
//! and the zoom it was last read at.
//!
//! Its layout too (single page, two-up, rotation): that changes as one goes
//! from one open document to another. A file never read before starts with
//! the layout used last.
//!
//! Kept in the app's state file with the recent files, and cleared with them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use pdfcraft_engine::DocId;
use ripplet::prelude::*;
use serde::{Deserialize, Serialize};

use crate::doc::{Doc, Fit, Workspace};
use crate::files::plain_path;
use crate::view::{self, ViewMode};
use crate::viewer;

/// How many files are remembered, the most recently read first.
const MAX: usize = 200;
/// How often the open documents' places are noted, in case the app is killed.
const EVERY: Duration = Duration::from_secs(3);

/// Where a file was being read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Place {
    path: String,
    /// The page at the top of the view, from 0.
    page: usize,
    /// How far down that page the view's top was, as a share of its height.
    #[serde(default)]
    down: f32,
    /// `width`, `page` or a zoom factor; missing for the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zoom: Option<String>,
    /// Missing for the plain layout, and in files of older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout: Option<Arranged>,
}

/// How a document's pages are laid out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Arranged {
    mode: String,
    continuous: bool,
    cover: bool,
    rotation: u16,
}

impl Arranged {
    fn now() -> Arranged {
        let l = view::state().layout_untracked();
        Arranged {
            mode: l.mode.as_str().into(),
            continuous: l.two_up_continuous,
            cover: l.cover,
            rotation: l.rotation,
        }
    }

    fn apply(&self) {
        let v = view::state();
        batch(|| {
            v.mode.set(ViewMode::parse(&self.mode).unwrap_or_default());
            v.two_up_continuous.set(self.continuous);
            v.two_up_cover.set(self.cover);
            v.rotation.set(view::normalize_rotation(self.rotation));
        });
    }

    fn plain(&self) -> bool {
        self.mode == ViewMode::Continuous.as_str() && self.rotation == 0
    }
}

thread_local! {
    static PLACES: std::cell::Cell<Option<Signal<Vec<Place>>>> = const { std::cell::Cell::new(None) };
    /// The document in front, whose layout is the view's.
    static SHOWN: std::cell::Cell<Option<DocId>> = const { std::cell::Cell::new(None) };
    static KEEP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The layouts of the documents behind it.
    static BEHIND: RefCell<HashMap<DocId, Arranged>> = RefCell::new(HashMap::new());
}

/// Call once in the app's root component setup.
pub fn init(ws: Workspace) {
    let places = persisted("reading_places", Vec::<Place>::new());
    // Quire 0.5 wrote paths on Windows in a longer form.
    if places.with_untracked(|all| all.iter().any(|p| plain_path(&p.path) != p.path)) {
        places.update(|all| all.iter_mut().for_each(|p| p.path = plain_path(&p.path)));
    }
    PLACES.set(Some(places));
    effect(move || {
        let now = ws.active.get();
        let before = SHOWN.replace(now);
        if before == now {
            return;
        }
        untrack(|| {
            let open: Vec<DocId> = ws.docs.with(|d| d.iter().map(|d| d.id).collect());
            let layout = BEHIND.with(|b| {
                let mut b = b.borrow_mut();
                if let Some(before) = before {
                    b.insert(before, Arranged::now());
                }
                b.retain(|id, _| open.contains(id));
                now.and_then(|now| b.remove(&now))
            });
            if let Some(layout) = layout {
                layout.apply();
            }
        });
    });
    let task = spawn_local(async move {
        loop {
            ripplet::sleep(EVERY).await;
            note_all(ws);
        }
    });
    on_cleanup(move || {
        drop(task);
        PLACES.set(None);
        SHOWN.set(None);
        BEHIND.with(|b| b.borrow_mut().clear());
    });
}

fn key(path: &Path) -> String {
    crate::files::real_path(path).display().to_string()
}

/// Notes where every open document is being read.
pub fn note_all(ws: Workspace) {
    for doc in ws.docs.get_untracked() {
        note(doc);
    }
}

/// Notes where `doc` is being read, if it is a file that has been shown.
pub fn note(doc: Doc) {
    let Some(places) = PLACES.get() else { return };
    let Some(path) = doc.path.get_untracked() else { return };
    let Some((page, down)) = viewer::place(doc) else { return };
    let zoom = match doc.fit.get_untracked() {
        Fit::Auto => None,
        Fit::Width => Some("width".to_string()),
        Fit::Page => Some("page".to_string()),
        Fit::Zoom(z) => Some(z.to_string()),
    };
    let layout = if SHOWN.get() == Some(doc.id) {
        Some(Arranged::now())
    } else {
        BEHIND.with(|b| b.borrow().get(&doc.id).cloned())
    };
    let place = Place { path: key(&path), page, down, zoom, layout: layout.filter(|l| !l.plain()) };
    let known = places.with_untracked(|all| all.iter().find(|p| p.path == place.path).cloned());
    // An unread file has nothing to remember.
    let start = place.page == 0 && place.down <= 0. && place.zoom.is_none() && place.layout.is_none();
    if known.as_ref() == Some(&place) || (known.is_none() && start) {
        return;
    }
    places.update(|all| {
        all.retain(|p| p.path != place.path);
        if !start {
            all.insert(0, place);
            all.truncate(MAX);
        }
    });
}

/// While on, files that open leave the layout as it is.
pub fn keep_layout(on: bool) {
    KEEP.set(on);
}

/// Brings a file that was just opened to where it was last read.
pub fn resume(doc: Doc, path: &Path) {
    let Some(places) = PLACES.get() else { return };
    let path = key(path);
    let Some(place) = places.with_untracked(|all| all.iter().find(|p| p.path == path).cloned()) else {
        return;
    };
    let fit = match place.zoom.as_deref() {
        None => Fit::Auto,
        Some("width") => Fit::Width,
        Some("page") => Fit::Page,
        Some(zoom) => match zoom.parse::<f32>() {
            Ok(z) if z.is_finite() => Fit::Zoom(z.clamp(viewer::MIN_ZOOM, viewer::MAX_ZOOM)),
            _ => Fit::Auto,
        },
    };
    doc.fit.set(fit);
    let plain = || Arranged { mode: "continuous".into(), continuous: true, cover: false, rotation: 0 };
    // Applied when the document comes to the front.
    if !KEEP.get() {
        BEHIND.with(|b| b.borrow_mut().insert(doc.id, place.layout.clone().unwrap_or_else(plain)));
    }
    // The file may have become shorter.
    if place.page < doc.page_count() {
        viewer::open_at(doc, place.page, if place.down.is_finite() { place.down } else { 0. });
    }
}

/// Writes the paths as Quire 0.5 did on Windows.
#[cfg(test)]
pub fn age_paths() {
    let places = PLACES.get().expect("reading::init has run");
    places.update(|all| all.iter_mut().for_each(|p| p.path = format!(r"\\?\{}", p.path)));
}

/// Forgets every file's place.
pub fn clear() {
    if let Some(places) = PLACES.get() {
        places.set(Vec::new());
    }
}

/// Forgets where the file at `path` was being read.
pub fn forget(path: &str) {
    if let Some(places) = PLACES.get() {
        places.update(|all| all.retain(|p| p.path != path));
    }
}
