//! Crash recovery: autosave snapshots of dirty documents and the startup
//! prompt to restore them.
//!
//! Every 60 seconds (and on demand through `recovery.snapshot`) each dirty
//! document's working bytes are written to the app's data folder:
//! `$XDG_DATA_HOME/quire/recovery/<id>.pdf` (or the platform equivalent),
//! with a small `index.json` naming each snapshot. On startup, any snapshots
//! left behind are offered in a modal. Saving, closing or discarding a
//! document removes its snapshot.
//!
//! Several Quires can run at once and share the folder. Each holds a lock on
//! a `session-….lock` file, which the system releases however it ends, and
//! names it in its entries: a snapshot is only offered when its session is
//! gone. `index.lock` keeps them from changing the index at the same time.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::view::use_theme;
use pdfcraft_engine::{DocId, Edit};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::doc::{Doc, FileStamp, OpenFailure, WorkerCopy, Workspace, with_document, with_session};

/// Folder under Quire's data folder holding recovery files.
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
    /// The document's file when it was last read or written, to tell whether
    /// it changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<FileStamp>,
    /// The lock file of the Quire this belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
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
    /// What was last written of each document, to skip unchanged ones.
    static WRITTEN: RefCell<HashMap<u64, Version>> = RefCell::new(HashMap::new());
    /// This session's lock file: its folder, its name, and the held lock.
    static SESSION: RefCell<Option<(PathBuf, String, File)>> = const { RefCell::new(None) };
}

/// Keeps other Quires from changing the index while `f` does. Waits for one
/// that is, but not for one that hangs.
fn locked<R>(dir: &Path, f: impl FnOnce() -> R) -> R {
    // Not `append`: Windows refuses to lock such a file.
    let file = File::options().create(true).write(true).truncate(false).open(dir.join("index.lock")).ok();
    if let Some(file) = &file {
        for _ in 0..100 {
            match file.try_lock() {
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
                _ => break,
            }
        }
    }
    f()
}

/// The name of this session's lock file in `dir`, made on first use (inside
/// [`locked`]). `None` when the file system has no locks: then its snapshots
/// are offered to everyone.
fn session(dir: &Path) -> Option<String> {
    SESSION.with(|s| {
        let mut s = s.borrow_mut();
        if let Some((d, name, _)) = &*s
            && d == dir
            && dir.join(name).is_file()
        {
            return Some(name.clone());
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
        let name = format!("session-{}-{}.lock", std::process::id(), now.as_nanos());
        let path = dir.join(&name);
        let file = File::options().create_new(true).write(true).open(&path).ok()?;
        if file.try_lock().is_err() {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        *s = Some((dir.to_path_buf(), name.clone(), file));
        Some(name)
    })
}

/// Whether the Quire holding the lock file `name` is still running.
fn is_running(dir: &Path, name: &str) -> bool {
    if !name.starts_with("session-") || name.contains(['/', '\\']) {
        return false;
    }
    let Ok(file) = File::options().write(true).open(dir.join(name)) else { return false };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

/// The snapshots in `dir` that no running Quire has. They are this one's
/// from now on, so another started meanwhile doesn't offer them too.
fn claim(dir: &Path) -> Vec<Entry> {
    if !dir.is_dir() {
        return Vec::new();
    }
    locked(dir, || {
        let mut index = read_index(dir);
        let before = index.clone();
        index.retain(|file, _| dir.join(file).is_file());
        let mut mine = Vec::new();
        for entry in index.values_mut() {
            if !entry.session.as_ref().is_some_and(|s| is_running(dir, s)) {
                entry.session = session(dir);
                mine.push(entry.clone());
            }
        }
        if index != before {
            let _ = write_index(dir, &index);
        }
        for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with("session-") && name.ends_with(".lock") && !is_running(dir, &name) {
                let _ = std::fs::remove_file(file.path());
            }
        }
        mine
    })
}

fn recovery_dir() -> Option<PathBuf> {
    Some(crate::data_dir()?.join(RECOVERY_DIR))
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
    crate::doc::write_atomically(path, bytes)
}

/// Loads recovery snapshots left by an earlier session and opens the
/// restore prompt when there are any. Call once in the app's root component.
pub fn init() {
    let entries = recovery_dir().map(|dir| claim(&dir)).unwrap_or_default();
    let open = signal(!entries.is_empty());
    let entries_signal = signal(entries);
    STATE.with(|s| *s.borrow_mut() = Some(State { open, entries: entries_signal }));
}

/// Starts the 60-second autosave timer. The files are written in the
/// background: a large document must not stop the window every minute.
pub fn start_autosave(ws: Workspace) {
    spawn_local(async move {
        let mut failing = false;
        loop {
            sleep(AUTOSAVE_INTERVAL).await;
            let Some(dir) = recovery_dir() else { continue };
            let result = match plan(&dir, &ws.docs.get_untracked()) {
                Ok(plan) => {
                    let folder = dir.clone();
                    let done = spawn_background(async move { write(&folder, plan) }).await;
                    settle(&dir, done).map(|_| ())
                }
                Err(e) => Err(e),
            };
            match result {
                Ok(()) => failing = false,
                // Say so once, not every minute.
                Err(e) if !failing => {
                    failing = true;
                    toast::error(format!("Unsaved changes aren't being backed up: {e}"));
                }
                Err(_) => {}
            }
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
    snapshot_in(&dir, &ws.docs.get_untracked())
}

/// [`snapshot`] of `docs` into `dir`. One document that can't be written
/// doesn't stop the others; the error names it once the rest are safe.
fn snapshot_in(dir: &Path, docs: &[Doc]) -> Result<Value, String> {
    let done = write(dir, plan(dir, docs)?);
    settle(dir, done)?;
    let index = locked(dir, || read_index(dir));
    let kept: Vec<_> = docs
        .iter()
        .filter_map(|d| OWNED.with(|o| o.borrow().get(&d.id.0).cloned()))
        .filter_map(|file| index.get(&file))
        .map(|e| json!({ "id": e.id, "name": e.name, "path": e.path, "file": e.file, "encrypted": e.encrypted }))
        .collect();
    Ok(json!({ "dir": dir.display().to_string(), "count": kept.len(), "snapshots": kept }))
}

/// A document to back up.
struct Backup {
    entry: Entry,
    /// Its bytes, if it has unsaved changes.
    bytes: Option<Arc<Vec<u8>>>,
    /// What is still being typed into it, and the document to put it in.
    typing: Option<(WorkerCopy, Edit)>,
    /// Which version this is.
    version: Version,
}

/// Which version of a document was last written. Weak, so an old one isn't
/// kept in memory.
struct Version(Weak<Vec<u8>>, Option<Edit>);

/// What has to be written into `dir` for `docs`. Backups that are no longer
/// needed are removed.
fn plan(dir: &Path, docs: &[Doc]) -> Result<Vec<Backup>, String> {
    let mut backups = Vec::new();
    let mut stale: HashSet<u64> = OWNED.with(|o| o.borrow().keys().copied().collect());
    for doc in docs {
        let changed = with_session(|s| s.recovery_snapshot(doc.id));
        let typed = crate::doc::draft_edit(*doc);
        if changed.is_none() && (typed.is_none() || doc.dirty.get_untracked()) {
            // Without changes there is nothing to keep. One that has some and
            // can't be copied keeps the backup it has.
            if doc.dirty.get_untracked() {
                stale.remove(&doc.id.0);
            }
            continue;
        }
        stale.remove(&doc.id.0);
        let Some((now, _)) = crate::doc::working_source(doc.id) else { continue };
        let bytes = changed.as_ref().map(|c| c.bytes.clone());
        let version = Version(Arc::downgrade(bytes.as_ref().unwrap_or(&now)), typed.clone());
        let there = OWNED.with(|o| o.borrow().get(&doc.id.0).is_some_and(|f| dir.join(f).is_file()));
        let same = WRITTEN.with_borrow(|w| {
            w.get(&doc.id.0).is_some_and(|last| last.0.ptr_eq(&version.0) && last.1 == version.1)
        });
        if there && same {
            continue;
        }
        let (name, path) = match changed {
            Some(c) => (c.name, c.path),
            None => (doc.name.get_untracked(), doc.path.get_untracked().map(|p| p.display().to_string())),
        };
        let encrypted = with_document(doc.id, |d| d.info.encrypted).unwrap_or_default();
        let entry = Entry {
            id: doc.id.0,
            name,
            path,
            file: String::new(),
            encrypted,
            stamp: doc.stamp(),
            session: None,
        };
        let typing = typed.and_then(|edit| Some((WorkerCopy::of(doc.id).ok()?, edit)));
        backups.push(Backup { entry, bytes, typing, version });
    }
    if backups.is_empty() && stale.is_empty() {
        return Ok(backups);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    locked(dir, || {
        let mut index = read_index(dir);
        for id in stale {
            drop_owned(dir, &mut index, id);
        }
        let session = if backups.is_empty() { None } else { session(dir) };
        for backup in &mut backups {
            let id = backup.entry.id;
            let file =
                OWNED.with(|o| o.borrow().get(&id).cloned()).unwrap_or_else(|| choose_file(dir, &index, id));
            OWNED.with(|o| o.borrow_mut().insert(id, file.clone()));
            backup.entry.file = file;
            backup.entry.session = session.clone();
        }
        write_index(dir, &index)
    })?;
    Ok(backups)
}

/// Writes `backups` into `dir`, on any thread, and tells of each whether it
/// worked.
fn write(dir: &Path, backups: Vec<Backup>) -> Vec<(Entry, Version, Result<(), String>)> {
    let mut done = Vec::new();
    for Backup { mut entry, bytes, typing, version } in backups {
        // What is being typed may not fit the page yet: then the rest is kept.
        let typed = typing.and_then(|(copy, edit)| {
            let (mut session, id) = copy.open().ok()?;
            session.apply(id, edit).ok()?;
            session.recovery_snapshot(id)
        });
        let bytes = typed
            .map(|t| {
                entry.encrypted = t.encrypted;
                t.bytes
            })
            .or(bytes);
        let Some(bytes) = bytes else { continue };
        let result = std::fs::create_dir_all(dir)
            .map_err(|e| format!("Couldn't create {}: {e}", dir.display()))
            .and_then(|()| write_atomic(&dir.join(&entry.file), &bytes));
        done.push((entry, version, result));
    }
    if done.iter().any(|(_, _, r)| r.is_ok()) {
        let listed = locked(dir, || {
            let mut index = read_index(dir);
            for (entry, _, result) in &done {
                if result.is_ok() {
                    index.insert(entry.file.clone(), entry.clone());
                }
            }
            write_index(dir, &index)
        });
        if let Err(e) = listed {
            done.iter_mut().for_each(|(_, _, r)| *r = Err(e.clone()));
        }
    }
    done
}

/// Notes what [`write`] did. A document that was saved or closed meanwhile
/// needs no backup any more: it goes again.
fn settle(dir: &Path, done: Vec<(Entry, Version, Result<(), String>)>) -> Result<(), String> {
    let mut errors = Vec::new();
    let mut unwanted = Vec::new();
    for (entry, version, result) in done {
        let ours = OWNED.with(|o| o.borrow().get(&entry.id) == Some(&entry.file));
        match result {
            _ if !ours => unwanted.push(entry.file),
            Ok(()) => _ = WRITTEN.with(|w| w.borrow_mut().insert(entry.id, version)),
            Err(e) => errors.push(e),
        }
    }
    if !unwanted.is_empty() {
        locked(dir, || {
            let mut index = read_index(dir);
            for file in unwanted {
                index.remove(&file);
                let _ = std::fs::remove_file(dir.join(file));
            }
            write_index(dir, &index)
        })?;
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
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
    WRITTEN.with(|w| w.borrow_mut().remove(&id));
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
    if OWNED.with(|o| !o.borrow().contains_key(&id.0)) {
        return;
    }
    locked(&dir, || {
        let mut index = read_index(&dir);
        drop_owned(&dir, &mut index, id.0);
        let _ = write_index(&dir, &index);
    });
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

/// Restores the offered recovery snapshots as unsaved documents. Those that
/// open are snapshotted again under their new document ids, and only then are
/// the old snapshots removed. Protected ones need their `password`; those
/// it doesn't open stay on offer, counted as `locked`.
pub fn restore(ws: Workspace, password: Option<&str>) -> Result<Value, String> {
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
    let mut locked = 0;
    for entry in entries {
        let path = dir.join(&entry.file);
        match std::fs::read(&path) {
            Ok(bytes) => {
                match Doc::open_recovered(entry.name.clone(), bytes, entry.path.as_deref(), password) {
                    Ok(doc) => {
                        doc.set_stamp(entry.stamp);
                        ws.add(doc);
                        recovered.push((entry, doc));
                    }
                    Err(OpenFailure::NeedsPassword | OpenFailure::WrongPassword) => {
                        locked += 1;
                        remaining.push(entry);
                    }
                    Err(OpenFailure::Other(e)) => {
                        errors.push(format!("{}: {e}", entry.name));
                        remaining.push(entry);
                    }
                }
            }
            Err(e) => {
                errors.push(format!("{}: {e}", entry.name));
                remaining.push(entry);
            }
        }
    }
    // Write the new snapshots before removing the old: if that fails (a full
    // disk), the old ones stay and are offered again next time.
    if !recovered.is_empty()
        && let Err(e) = snapshot(ws)
    {
        toast::error(format!("The restored documents aren't backed up yet: {e}"));
    }
    let replaced: Vec<Entry> = recovered
        .iter()
        .filter(|(_, doc)| OWNED.with(|o| o.borrow().contains_key(&doc.id.0)))
        .map(|(entry, _)| entry.clone())
        .collect();
    remove_entries(&dir, &replaced)?;
    state.entries.set(remaining.clone());
    // While the password is asked for, this dialog steps aside.
    let asks = locked > 0 && !command::from_automation();
    state.open.set(!remaining.is_empty() && !asks);
    if asks && password.is_none() {
        crate::security::prompt_recovered(locked);
    }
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
    if !errors.is_empty() {
        toast::error(format!("Couldn't restore {}", errors.join("; ")));
    }
    Ok(json!({
        "restored": restored,
        "count": restored.len(),
        "failed": errors,
        "remaining": remaining.len(),
        "locked": locked,
    }))
}

/// Shows what is still on offer again.
pub fn offer() {
    if let Some(state) = state() {
        state.open.set(state.entries.with_untracked(|e| !e.is_empty()));
    }
}

/// Deletes `entries`' snapshots and takes them out of the index, leaving
/// every other snapshot alone.
fn remove_entries(dir: &Path, entries: &[Entry]) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }
    locked(dir, || {
        let mut index = read_index(dir);
        for entry in entries {
            index.remove(&entry.file);
            let _ = std::fs::remove_file(dir.join(&entry.file));
        }
        write_index(dir, &index)
    })
}

/// Discards the offered recovery snapshots. Snapshots of documents open now
/// (here or in another Quire) are kept.
pub fn discard() -> Result<Value, String> {
    let entries = pending();
    let count = entries.len();
    if let Some(dir) = recovery_dir() {
        remove_entries(&dir, &entries)?;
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
    crate::view::dialog(state.open, "Restore Unsaved Documents", move || restore_body(state))
        .into_any_element()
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
                // Drawn from the right: Tab, and Enter at once, start at the answer that
                // loses nothing.
                .flex_row_reverse()
                .gap_2()
                .child(
                    button("recovery-restore", "Restore", Variant::Primary)
                        .on_click(|_, _, _| command::trigger("recovery.restore", Args::new())),
                )
                .child(
                    button("recovery-discard", "Discard", Variant::Ghost)
                        .on_click(|_, _, _| command::trigger("recovery.discard", Args::new())),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirty_doc(name: &str) -> Doc {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/field-guide.pdf");
        let doc = Doc::open_new(name.to_string(), std::fs::read(path).unwrap()).unwrap();
        edit(doc);
        assert!(doc.dirty.get_untracked());
        doc
    }

    fn edit(doc: Doc) {
        doc.apply(Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
    }

    fn owned(doc: Doc) -> String {
        OWNED.with(|o| o.borrow()[&doc.id.0].clone())
    }

    fn modified(path: &Path) -> std::time::SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test]
    fn one_failed_snapshot_does_not_stop_the_others() {
        let dir = crate::files::private_temp_dir("test-recovery").unwrap();
        let (a, b) = (dirty_doc("a.pdf"), dirty_doc("b.pdf"));
        snapshot_in(&dir, &[a]).unwrap();
        // A folder in the way: the next write of `a` fails.
        let blocked = dir.join(owned(a));
        std::fs::remove_file(&blocked).unwrap();
        std::fs::create_dir_all(blocked.join("x")).unwrap();
        edit(a);
        assert!(snapshot_in(&dir, &[a, b]).is_err(), "the failure is reported");
        assert!(read_index(&dir).contains_key(&owned(b)), "b is backed up and listed");
        assert!(dir.join(owned(b)).is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unchanged_documents_are_not_written_again() {
        let dir = crate::files::private_temp_dir("test-recovery").unwrap();
        let doc = dirty_doc("a.pdf");
        snapshot_in(&dir, &[doc]).unwrap();
        let path = dir.join(owned(doc));
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
        snapshot_in(&dir, &[doc]).unwrap();
        assert_eq!(modified(&path), old, "same bytes, no write");
        edit(doc);
        snapshot_in(&dir, &[doc]).unwrap();
        assert_ne!(modified(&path), old, "changed, written");
        std::fs::remove_file(&path).unwrap();
        snapshot_in(&dir, &[doc]).unwrap();
        assert!(path.is_file(), "missing, written");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Another Quire's snapshots aren't offered while it runs; they are once
    /// it is gone, and then only to one.
    #[test]
    fn a_running_quires_snapshots_are_left_alone() {
        let dir = crate::files::private_temp_dir("test-recovery").unwrap();
        let folder = dir.clone();
        let (quit, wait) = std::sync::mpsc::channel::<()>();
        let (ready, started) = std::sync::mpsc::channel::<()>();
        // Sessions are per thread here, as they are per process outside tests.
        let other = std::thread::spawn(move || {
            snapshot_in(&folder, &[dirty_doc("other.pdf")]).unwrap();
            ready.send(()).unwrap();
            let _ = wait.recv();
        });
        started.recv().unwrap();
        assert!(claim(&dir).is_empty(), "still running");
        let mine = dirty_doc("mine.pdf");
        snapshot_in(&dir, &[mine]).unwrap();
        assert_eq!(read_index(&dir).len(), 2, "both are listed, under different names");
        quit.send(()).unwrap();
        other.join().unwrap();
        let folder = dir.clone();
        let names = |entries: Vec<Entry>| entries.into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names(claim(&dir)), ["other.pdf"], "gone without cleaning up");
        std::thread::spawn(move || assert!(claim(&folder).is_empty(), "already offered here"))
            .join()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn discarding_old_snapshots_keeps_the_current_ones() {
        let dir = crate::files::private_temp_dir("test-recovery").unwrap();
        let old = Entry {
            id: 0,
            name: "old.pdf".into(),
            path: None,
            file: "old.pdf".into(),
            stamp: None,
            encrypted: false,
            session: None,
        };
        std::fs::write(dir.join("old.pdf"), b"old").unwrap();
        write_index(&dir, &Index::from([(old.file.clone(), old.clone())])).unwrap();
        let doc = dirty_doc("now.pdf");
        snapshot_in(&dir, &[doc]).unwrap();
        remove_entries(&dir, &[old]).unwrap();
        assert!(!dir.join("old.pdf").exists());
        assert!(dir.join(owned(doc)).is_file());
        assert_eq!(read_index(&dir).into_keys().collect::<Vec<_>>(), [owned(doc)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
