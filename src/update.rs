//! Updates from within Quire: Ripplet's updater with Quire's address and key.
//!
//! It looks once a day, unless turned off (Help ▸ Check for Updates
//! Automatically), and sends nothing about the user or their files.
//! Downloading waits for the user to agree. `packaging/release.py` signs
//! what it finds.

use std::cell::Cell;

use ripplet_update::{Updater, Updates};

use crate::doc::Workspace;
use crate::{help, safety};

/// Where releases are.
const RELEASES: &str = "https://github.com/irah02/quire/releases";
/// The public half of the key that signs releases.
const KEY: [u8; 32] = ripplet_update::key("cb8837cd6902cad1e51da596a8f987514cb21ae6c906282045b26cba34c94a20");

thread_local! {
    static UPDATER: Cell<Option<Updater>> = const { Cell::new(None) };
}

/// Call once in the app's root component setup.
pub fn init(ws: Workspace, cx: &mut ripplet::gpui::App) {
    let mut updates = Updates::new("Quire", help::version(), RELEASES, KEY)
        .changelog(include_str!("../CHANGELOG.md"))
        .automatic(!driven())
        .offline(cfg!(test))
        .on_restart(move |updater, _| safety::restart(ws, updater));
    if let Some(dir) = crate::data_dir() {
        updates = updates.data_dir(dir);
    }
    UPDATER.set(Some(updates.start(cx)));
}

/// Whether an agent or script runs this Quire: it isn't asked anything, and
/// doesn't go online by itself.
fn driven() -> bool {
    std::env::args_os().any(|a| matches!(a.to_str(), Some("--run" | "--mcp" | "--json")))
}

/// The updater. Only once [`init`] has run.
pub fn updater() -> Updater {
    UPDATER.get().expect("update::init has run")
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_version_has_release_notes() {
        let changelog = include_str!("../CHANGELOG.md");
        let heading = format!("\n## {}", crate::help::version());
        let notes = changelog.split_once(&heading).map_or("", |(_, rest)| rest);
        let notes = notes.split("\n## ").next().unwrap_or_default();
        assert!(notes.contains("- "), "CHANGELOG.md has no section for {}", crate::help::version());
    }
}
