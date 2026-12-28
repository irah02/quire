//! Continue where you left off: each file opens at the page, the place on it
//! and the zoom it was last read at.
//!
//! Kept in the app's state file with the recent files, and cleared with
//! them. The layout (single page, two-up) isn't part of it: all open
//! documents share that.

use std::path::Path;
use std::time::Duration;

use ripplet::prelude::*;
use serde::{Deserialize, Serialize};

use crate::doc::{Doc, Fit, Workspace};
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
}

thread_local! {
    static PLACES: std::cell::Cell<Option<Signal<Vec<Place>>>> = const { std::cell::Cell::new(None) };
}

/// Call once in the app's root component setup.
pub fn init(ws: Workspace) {
    PLACES.set(Some(persisted("reading_places", Vec::new())));
    let task = spawn_local(async move {
        loop {
            ripplet::sleep(EVERY).await;
            note_all(ws);
        }
    });
    on_cleanup(move || {
        drop(task);
        PLACES.set(None);
    });
}

fn key(path: &Path) -> String {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).display().to_string()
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
    let place = Place { path: key(&path), page, down, zoom };
    let known = places.with_untracked(|all| all.iter().find(|p| p.path == place.path).cloned());
    // An unread file has nothing to remember.
    let start = place.page == 0 && place.down <= 0. && place.zoom.is_none();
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
    // The file may have become shorter.
    if place.page < doc.page_count() {
        viewer::open_at(doc, place.page, if place.down.is_finite() { place.down } else { 0. });
    }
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
