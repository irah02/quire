//! Crash recovery: autosave snapshots of dirty documents and the startup
//! prompt to restore them.
//!
//! Every 60 seconds (and on demand through `recovery.snapshot`) each dirty
//! document's working bytes are written to the app's data folder:
//! `$XDG_DATA_HOME/quire/recovery/<id>.pdf` (or the platform equivalent),
//! with a small `index.json` naming each snapshot. On startup, any snapshots
//! left behind are offered in a modal. Saving, closing or discarding a
//! document removes its snapshot.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::view::use_theme;
use pdfcraft_engine::DocId;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace, with_session};

/// Folder under the per-user data directory holding recovery files.
const APP_DIR: &str = "quire";
const RECOVERY_DIR: &str = "recovery";
const INDEX_FILE: &str = "index.json";
/// How often dirty documents are snapshotted.
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(60);

/// One recovered document recorded in the recovery index.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    /// The engine document id the snapshot was taken from.
    pub id: u64,
    /// The document's file name.
    pub name: String,
    /// Where Save writes, when the document came from a file.
    #[serde(default)]
    pub path: Option<String>,
    /// The PDF file in the recovery folder.
    pub file: String,
    /// Whether the snapshot itself is encrypted.
    #[serde(default)]
    pub encrypted: bool,
}

/// Recovery index keyed by snapshot file name, so ids from different
/// sessions cannot overwrite each other's snapshots.
type Index = BTreeMap<String, Entry>;

#[derive(Clone, Copy)]
struct State {
    open: Signal<bool>,
    entries: Signal<Vec<Entry>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// Snapshot files this session owns, by engine document id.
    static OWNED: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
}

fn recovery_dir() -> Option<PathBuf> {
    Some(ripplet::data_dir_for(APP_DIR)?.join(RECOVERY_DIR))
}

fn state() -> Option<State> {
    STATE.with(|s| *s.borrow())
}

fn read_index(dir: &Path) -> Index {
    let Ok(bytes) = std::fs::read(dir.join(INDEX_FILE)) else { return Index::new() };
    let Ok(entries) = serde_json::from_slice::<Vec<Entry>>(&bytes) else { return Index::new() };
    entries.into_iter().map(|e| (e.file.clone(), e)).collect()
}

fn write_index(dir: &Path, index: &Index) -> Result<(), String> {
    if index.is_empty() {
        let _ = std::fs::remove_file(dir.join(INDEX_FILE));
        let _ = std::fs::remove_dir(dir);
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let entries: Vec<&Entry> = index.values().collect();
    let bytes =
        serde_json::to_vec_pretty(&entries).map_err(|e| format!("Couldn't write recovery index: {e}"))?;
    write_atomic(&dir.join(INDEX_FILE), &bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("quire-tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("Couldn't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Couldn't replace {}: {e}", path.display()))
}

/// Loads recovery snapshots left by an earlier session and opens the
/// restore prompt when there are any. Call once in the app's root component.
pub fn init() {
    let mut entries = Vec::new();
    if let Some(dir) = recovery_dir() {
        let mut index = read_index(&dir);
        let before = index.len();
        index.retain(|file, _| dir.join(file).is_file());
        if index.len() != before {
            let _ = write_index(&dir, &index);
        }
        entries = index.into_values().collect();
    }
    let open = signal(!entries.is_empty());
    let entries_signal = signal(entries);
    STATE.with(|s| *s.borrow_mut() = Some(State { open, entries: entries_signal }));
}

/// Starts the 60-second autosave timer.
pub fn start_autosave(ws: Workspace) {
    spawn_local(async move {
        loop {
            sleep(AUTOSAVE_INTERVAL).await;
            let _ = snapshot(ws);
        }
    })
    .detach();
}

/// Writes current snapshots of every dirty open document and updates the
/// index. Returns a JSON report for automation.
pub fn snapshot(ws: Workspace) -> Result<Value, String> {
    let Some(dir) = recovery_dir() else {
        return Err("No data folder is available for recovery snapshots".to_string());
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let mut index = read_index(&dir);
    let docs = ws.docs.get_untracked();
    let mut written = Vec::new();
    for doc in &docs {
        if doc.dirty.get_untracked() {
            let Some(snap) = with_session(|s| s.recovery_snapshot(doc.id)) else { continue };
            let file = OWNED
                .with(|o| o.borrow().get(&doc.id.0).cloned())
                .unwrap_or_else(|| choose_file(&dir, &index, doc.id.0));
            write_atomic(&dir.join(&file), &snap.bytes)?;
            let entry = Entry {
                id: doc.id.0,
                name: snap.name,
                path: snap.path,
                file: file.clone(),
                encrypted: snap.encrypted,
            };
            index.insert(file.clone(), entry.clone());
            OWNED.with(|o| o.borrow_mut().insert(doc.id.0, file));
            written.push(json!({
                "id": entry.id,
                "name": entry.name,
                "path": entry.path,
                "file": entry.file,
                "encrypted": entry.encrypted,
            }));
        } else {
            drop_owned(&dir, &mut index, doc.id.0);
        }
    }
    // Drop snapshots of documents that are no longer open.
    let open_ids: HashSet<u64> = docs.iter().map(|d| d.id.0).collect();
    let stale: Vec<u64> =
        OWNED.with(|o| o.borrow().keys().copied().filter(|id| !open_ids.contains(id)).collect());
    for id in stale {
        drop_owned(&dir, &mut index, id);
    }
    write_index(&dir, &index)?;
    Ok(json!({
        "dir": dir.display().to_string(),
        "count": written.len(),
        "snapshots": written,
    }))
}

/// A fresh snapshot file name for `id`: `<id>.pdf`, with a suffix only when
/// that name belongs to an older recovery snapshot.
fn choose_file(dir: &Path, index: &Index, id: u64) -> String {
    let base = format!("{id}.pdf");
    if !index.contains_key(&base) && !dir.join(&base).exists() {
        return base;
    }
    let mut n = 2;
    loop {
        let file = format!("{id}-{n}.pdf");
        if !index.contains_key(&file) && !dir.join(&file).exists() {
            return file;
        }
        n += 1;
    }
}

/// Removes the snapshot this session owns for `id`, if any.
fn drop_owned(dir: &Path, index: &mut Index, id: u64) {
    let Some(file) = OWNED.with(|o| o.borrow_mut().remove(&id)) else { return };
    if let Some(entry) = index.remove(&file) {
        let _ = std::fs::remove_file(dir.join(entry.file));
    } else {
        let _ = std::fs::remove_file(dir.join(file));
    }
}

/// Forgets a document's recovery snapshot (on save or close).
pub fn forget(id: DocId) {
    let Some(dir) = recovery_dir() else { return };
    let Some(file) = OWNED.with(|o| o.borrow_mut().remove(&id.0)) else { return };
    let mut index = read_index(&dir);
    if let Some(entry) = index.remove(&file) {
        let _ = std::fs::remove_file(dir.join(entry.file));
    } else {
        let _ = std::fs::remove_file(dir.join(file));
    }
    let _ = write_index(&dir, &index);
}

/// Snapshots currently offered by the recovery prompt.
pub fn pending() -> Vec<Entry> {
    state().map(|s| s.entries.get_untracked()).unwrap_or_default()
}

/// The recovery prompt's state, for automation.
pub fn list() -> Value {
    let entries = pending();
    let open = state().map(|s| s.open.get_untracked()).unwrap_or(false);
    json!({
        "open": open,
        "count": entries.len(),
        "entries": entries.iter().map(entry_json).collect::<Vec<_>>(),
        "dir": recovery_dir().map(|d| d.display().to_string()),
    })
}

fn entry_json(entry: &Entry) -> Value {
    json!({
        "id": entry.id,
        "name": entry.name,
        "path": entry.path,
        "file": entry.file,
        "encrypted": entry.encrypted,
    })
}

/// Restores the offered recovery snapshots as unsaved documents. Snapshots
/// that open are removed from the old index and immediately snapshotted
/// again under their new document ids.
pub fn restore(ws: Workspace) -> Result<Value, String> {
    let Some(dir) = recovery_dir() else {
        return Err("No data folder is available for recovery snapshots".to_string());
    };
    let Some(state) = state() else {
        return Err("Recovery is not initialised".to_string());
    };
    let entries = state.entries.get_untracked();
    let mut recovered = Vec::new();
    let mut remaining = Vec::new();
    let mut errors = Vec::new();
    for entry in entries {
        let path = dir.join(&entry.file);
        match std::fs::read(&path) {
            Ok(bytes) => match Doc::open_recovered(entry.name.clone(), bytes, entry.path.as_deref()) {
                Ok(doc) => {
                    ws.add(doc);
                    recovered.push((entry, doc));
                }
                Err(e) => {
                    errors.push(format!("{}: {e}", entry.name));
                    remaining.push(entry);
                }
            },
            Err(e) => {
                errors.push(format!("{}: {e}", entry.name));
                remaining.push(entry);
            }
        }
    }
    let mut index = read_index(&dir);
    for (entry, _) in &recovered {
        index.remove(&entry.file);
        let _ = std::fs::remove_file(dir.join(&entry.file));
    }
    write_index(&dir, &index)?;
    state.entries.set(remaining.clone());
    state.open.set(!remaining.is_empty());
    let restored: Vec<Value> = recovered
        .iter()
        .map(|(_, doc)| {
            json!({
                "name": doc.name.get_untracked(),
                "path": doc.path.get_untracked().map(|p| p.display().to_string()),
                "pages": doc.page_count(),
                "dirty": doc.dirty.get_untracked(),
            })
        })
        .collect();
    // Persist the recovered documents under their new ids right away, so a
    // second crash before the next autosave does not lose them.
    if !recovered.is_empty() {
        let _ = snapshot(ws);
    }
    if !errors.is_empty() {
        toast::error(format!("Couldn't restore {}", errors.join("; ")));
    }
    Ok(json!({
        "restored": restored,
        "count": restored.len(),
        "failed": errors,
        "remaining": remaining.len(),
    }))
}

/// Discards all offered recovery snapshots.
pub fn discard() -> Result<Value, String> {
    let count = pending().len();
    if let Some(dir) = recovery_dir() {
        let index = read_index(&dir);
        let total = index.len().max(count);
        for entry in index.values() {
            let _ = std::fs::remove_file(dir.join(&entry.file));
        }
        let _ = std::fs::remove_file(dir.join(INDEX_FILE));
        let _ = std::fs::remove_dir(&dir);
        if let Some(state) = state() {
            state.entries.set(Vec::new());
            state.open.set(false);
        }
        return Ok(json!({ "discarded": total }));
    }
    if let Some(state) = state() {
        state.entries.set(Vec::new());
        state.open.set(false);
    }
    Ok(json!({ "discarded": count }))
}

/// The app-wide Restore Recovered Documents modal.
pub fn dialog() -> AnyElement {
    let Some(state) = state() else { return div().into_any_element() };
    modal(state.open, "Restore Unsaved Documents", move || restore_body(state)).into_any_element()
}

fn restore_body(state: State) -> impl IntoElement {
    let t = use_theme();
    let entries = state.entries.get();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div().text_size(t.scaled(13.)).text_color(t.muted).child(
                "Quire found unsaved documents from a previous session. Restore them to keep reading and editing them.",
            ),
        )
        .child(
            div()
                .id("recovery-list")
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(220.))
                .overflow_y_scroll()
                .children(entries.iter().map(|entry| {
                    let detail = entry
                        .path
                        .clone()
                        .map(|p| format!(" — {p}"))
                        .unwrap_or_else(|| " — unsaved document".to_string());
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(t.background)
                        .child(div().size(px(6.)).rounded_full().bg(t.accent))
                        .child(div().font_weight(ripplet::gpui::FontWeight::MEDIUM).child(entry.name.clone()))
                        .child(div().flex_1().text_color(t.muted).truncate().child(detail))
                })),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("recovery-discard", "Discard", Variant::Ghost)
                        .on_click(|_, _, _| command::trigger("recovery.discard", Args::new())),
                )
                .child(
                    button("recovery-restore", "Restore", Variant::Primary)
                        .on_click(|_, _, _| command::trigger("recovery.restore", Args::new())),
                ),
        )
}
