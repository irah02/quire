//! Multi-document file operations: Combine, Extract, Split, Reopen Closed Tab
//! and Reveal in File Manager.
//!
//! Combine and Extract build new PDFs with the engine and open them as
//! unsaved tabs. Split writes one PDF per part into a folder chosen in a
//! modal (or passed to the command for automation), naming them
//! `NAME-part-01.pdf`, ....

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::view::use_theme;
use pdfcraft_engine::SplitBy;
use ripplet::dialogs::{self, OpenDialog};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, OpenFailure, WorkerCopy, Workspace, write_atomically};
use crate::jobs::{self, CANCELLED, Outcome};

/// How many closed file-backed tabs can be reopened, newest first.
const MAX_CLOSED: usize = 32;

thread_local! {
    /// Paths of closed file-backed tabs, oldest first.
    static CLOSED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    /// Bumped when the closed-tab stack changes, so menus and commands update.
    static CLOSED_TICK: Cell<Option<Signal<u64>>> = const { Cell::new(None) };
    /// The app-wide Split dialog's signals.
    static SPLIT_DIALOG: RefCell<Option<SplitDialog>> = const { RefCell::new(None) };
    /// The app-wide Revert confirmation dialog's signals.
    static REVERT_DIALOG: RefCell<Option<RevertDialog>> = const { RefCell::new(None) };
}

/// Creates the file operation signals. Call once in the app's root component.
pub fn init(ws: Workspace) {
    CLOSED_TICK.with(|t| t.set(Some(signal(0u64))));
    SPLIT_DIALOG.with(|d| {
        *d.borrow_mut() = Some(SplitDialog {
            open: signal(false),
            doc: signal(None),
            mode: signal(SplitMode::Every),
            every: signal("1".to_string()),
            dir: signal(String::new()),
        });
    });
    REVERT_DIALOG.with(|d| {
        *d.borrow_mut() =
            Some(RevertDialog { open: signal(false), doc: signal(None), error: signal(String::new()) });
    });
    if let (Some(split), Some(revert)) = (split_dialog(), revert_dialog()) {
        crate::doc::close_with_document(ws, split.open, move || split.doc.get().map(|d| d.id));
        crate::doc::close_with_document(ws, revert.open, move || revert.doc.get().map(|d| d.id));
    }
}

// ===========================================================================
// Closed tabs
// ===========================================================================

/// Remembers a closed file-backed tab so `file.reopen-closed` can restore it.
pub fn remember_closed(path: PathBuf) {
    CLOSED.with(|c| {
        let mut c = c.borrow_mut();
        c.push(path);
        if c.len() > MAX_CLOSED {
            c.remove(0);
        }
    });
    bump_closed();
}

fn bump_closed() {
    CLOSED_TICK.with(|t| {
        if let Some(tick) = t.get() {
            untrack(|| tick.update(|n| *n += 1));
        }
    });
}

fn forget_last_closed() {
    CLOSED.with(|c| c.borrow_mut().pop());
    bump_closed();
}

/// The user's home folder.
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| !home.as_os_str().is_empty())
}

/// `path` in full, without links, as people write it: Windows puts `\\?\`
/// before such paths.
pub fn real_path(path: &Path) -> PathBuf {
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if cfg!(windows) { real.to_str().map(|p| PathBuf::from(plain_path(p))).unwrap_or(real) } else { real }
}

/// A Windows path without the `\\?\` before it.
pub fn plain_path(path: &str) -> String {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_string(),
    }
}

/// The folder someone typed: `~` is the home folder, and it must be a whole
/// path, as nobody can tell where any other would end up.
pub fn typed_folder(text: &str) -> Result<PathBuf, String> {
    let text = text.trim();
    let path = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let home = home_dir().ok_or("Quire can't tell where your home folder is")?;
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(text),
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("Type the whole path of the folder, or choose it".to_string())
    }
}

/// Makes `dir` if it is missing, and readable only by this user: Quire keeps
/// signatures, recovered documents and pictures of pages there.
pub fn create_private_dir(dir: &Path) -> Result<(), String> {
    let failed = |e| format!("Couldn't create {}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(failed)?;
    }
    Ok(())
}

/// A new folder under the system's temporary one that only this user can
/// read, for document contents handed to another program.
pub fn private_temp_dir(tag: &str) -> Result<PathBuf, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("quire-{tag}-{}-{now}-{n}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    // Not recursive: a folder already there (someone else's) is an error.
    builder.create(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    Ok(dir)
}

// ---- Files lent to other programs ----------------------------------------

const LENT: &str = "attachment";

/// Folders with a file lent to another program, by this session.
static LENT_FILES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn lent_files() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    LENT_FILES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Writes `data` as a file for another program to show, in a folder of its
/// own. It is read-only, so an editor asks where to save changes instead of
/// losing them when Quire removes the file.
pub fn lend(name: &str, data: &[u8]) -> Result<PathBuf, String> {
    let dir = private_temp_dir(LENT)?;
    let path = dir.join(name);
    let write = || {
        std::fs::write(&path, data)?;
        let mut permissions = std::fs::metadata(&path)?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions)
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("Couldn't write {}: {e}", path.display()));
    }
    lent_files().push(path.clone());
    Ok(path)
}

/// Removes a lent file and its folder, unless someone made it writable:
/// then it may hold their changes.
pub fn take_back(path: &Path) {
    lent_files().retain(|p| p != path);
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if !meta.is_file() || !meta.permissions().readonly() {
        return;
    }
    // Windows doesn't delete read-only files.
    #[cfg(windows)]
    {
        let mut permissions = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
    if std::fs::remove_file(path).is_ok()
        && let Some(dir) = path.parent()
    {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Removes this session's lent files. Call when quitting.
pub fn take_back_all() {
    let paths = std::mem::take(&mut *lent_files());
    paths.iter().for_each(|path| take_back(path));
}

/// Removes files lent more than a day ago that are still in `temp`: Quire
/// crashed, or a program held on to them.
pub fn take_back_old(temp: &Path) {
    let prefix = format!("quire-{LENT}-");
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    for dir in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let ours = dir.file_name().to_string_lossy().starts_with(&prefix);
        // Not through a link: `file_type` doesn't follow it.
        if !ours || !dir.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for file in std::fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let age = file.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|age| age > day) {
                take_back(&file.path());
            }
        }
    }
}

/// Whether there is a closed file-backed tab to reopen.
pub fn can_reopen_closed() -> bool {
    CLOSED_TICK.with(|t| {
        if let Some(tick) = t.get() {
            let _ = tick.get();
        }
    });
    CLOSED.with(|c| !c.borrow().is_empty())
}

/// Reopens the most recently closed file-backed tab.
pub fn reopen_closed(ws: Workspace) -> Result<Value, String> {
    // A tab reopened another way (the password prompt, Open) has had its turn.
    let open: Vec<PathBuf> =
        ws.docs.with_untracked(|docs| docs.iter().filter_map(|d| d.path.get_untracked()).collect());
    CLOSED.with(|c| {
        let mut c = c.borrow_mut();
        while c.last().is_some_and(|path| open.contains(path)) {
            c.pop();
        }
    });
    bump_closed();
    let path = CLOSED
        .with(|c| c.borrow().last().cloned())
        .ok_or_else(|| "There is no closed tab to reopen".to_string())?;
    let doc = match ws.open_path_with_password(&path, None) {
        Ok(doc) => doc,
        Err(OpenFailure::NeedsPassword | OpenFailure::WrongPassword) if !command::from_automation() => {
            crate::security::prompt_open(ws, path);
            return Ok(json!({ "prompted": true }));
        }
        Err(error) => {
            // Keep it to try again, unless the file is gone: that would block
            // the tabs closed before it.
            if !path.exists() {
                forget_last_closed();
            }
            return Err(error.message(&path));
        }
    };
    forget_last_closed();
    Ok(json!({
        "path": doc.path.get_untracked().map(|p| p.display().to_string()),
        "name": doc.name.get_untracked(),
        "pages": doc.page_count(),
    }))
}

// ===========================================================================
// Reveal in file manager
// ===========================================================================

/// Opens a web or mail address with the system's default app for it. Check an
/// address from a document first (`pdfcraft_engine::links::document_url`).
pub fn open_address(address: &str) -> Result<(), String> {
    crate::outside_the_app()?;
    let (program, args): (_, &[&str]) = if cfg!(target_os = "windows") {
        // No shell, which would read `&` in an address as a command's end.
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    ripplet::program(program)
        .args(args)
        .arg(address)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't open {address}: {e}"))
}

/// Opens the folder containing `path` in the platform's file manager.
pub fn reveal(path: &Path) -> Result<Value, String> {
    let folder = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    if !folder.exists() {
        return Err(format!("The folder {} does not exist", folder.display()));
    }
    crate::outside_the_app()?;
    let program = match std::env::consts::OS {
        "macos" => "open",
        "windows" => "explorer",
        _ => "xdg-open",
    };
    let mut command = ripplet::program(program);
    command.arg(&folder);
    command.spawn().map_err(|e| format!("Couldn't open {}: {e}", folder.display()))?;
    Ok(json!({ "folder": folder.display().to_string() }))
}

// ===========================================================================
// Combine and Extract
// ===========================================================================

/// Combines PDF files in order into a new unsaved document. Each file becomes
/// a top-level bookmark with its own outline nested under it.
pub fn combine(ws: Workspace, paths: &[PathBuf]) -> Result<Value, String> {
    if paths.is_empty() {
        return Err("Choose at least one PDF to combine".to_string());
    }
    let paths = paths.to_vec();
    jobs::run(
        "Combining files…",
        move |ctx| {
            let count = paths.len();
            let mut sources = Vec::with_capacity(count);
            for (i, path) in paths.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let bytes =
                    std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
                let name = path
                    .file_name()
                    .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                sources.push((name, Arc::new(bytes)));
                ctx.progress(0.3 * (i + 1) as f32 / count as f32);
            }
            let bytes = crate::doc::worker_session().combine(&sources).map_err(|e| e.to_string())?;
            let files = if count == 1 { "file" } else { "files" };
            let message = format!("Combined {count} {files} into Combined.pdf");
            Ok(Outcome::open("Combined.pdf", bytes, false, message, json!({})))
        },
        move |result| {
            let mut value = jobs::finish(ws, result)?;
            if let (Some(map), Some(doc)) = (value.as_object_mut(), ws.doc()) {
                map.insert("outline".into(), json!(doc.outline.with_untracked(|o| o.len())));
            }
            Ok(value)
        },
    )
}

/// Copies pages of `doc` into a new unsaved document.
pub fn extract(ws: Workspace, doc: Doc, numbers: Option<Vec<usize>>) -> Result<Value, String> {
    let pages = match numbers {
        Some(numbers) => {
            let n = doc.page_count();
            let mut pages = Vec::with_capacity(numbers.len());
            for number in numbers {
                if number == 0 || number > n {
                    return Err(format!("The document has pages 1 to {n}"));
                }
                pages.push(number - 1);
            }
            if pages.is_empty() {
                return Err("Choose at least one page to extract".to_string());
            }
            pages
        }
        None => crate::organize::targets(doc),
    };
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let stem = file_stem(&doc.name.get_untracked());
    let source = WorkerCopy::of(doc.id)?;
    jobs::run(
        "Extracting pages…",
        move |ctx| {
            let (session, id) = source.open()?;
            ctx.progress(0.4);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let bytes = session.extract(id, &pages).map_err(|e| e.to_string())?;
            let count = pages.len();
            Ok(Outcome::open(
                format!("{stem} (extract).pdf"),
                bytes,
                false,
                format!("Extracted {count} {}", if count == 1 { "page" } else { "pages" }),
                json!({ "source_pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>() }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

// ===========================================================================
// Split
// ===========================================================================

/// How Split cuts the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitMode {
    /// Every N pages.
    Every,
    /// Before each selected page (other than the first).
    BeforeSelected,
}

#[derive(Clone, Copy)]
struct SplitDialog {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    mode: Signal<SplitMode>,
    every: Signal<String>,
    dir: Signal<String>,
}

fn split_dialog() -> Option<SplitDialog> {
    SPLIT_DIALOG.with(|d| *d.borrow())
}

/// The pages a "Before selected pages" split cuts before.
pub fn selected_cuts(doc: Doc) -> Result<Vec<usize>, String> {
    let n = doc.page_count();
    let cuts: Vec<usize> = doc.selected.get_untracked().into_iter().filter(|&p| p > 0 && p < n).collect();
    if cuts.is_empty() {
        Err("Select at least one page after the first to split before".to_string())
    } else {
        Ok(cuts)
    }
}

/// Default folder for output files: beside the document, or the home folder.
fn default_folder(doc: Doc) -> PathBuf {
    doc.path
        .get_untracked()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(crate::files::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Opens the Split dialog for `doc`, optionally preselecting a mode.
pub fn prompt_split(doc: Doc, every: Option<i64>, before_selected: bool) {
    let Some(dialog) = split_dialog() else { return };
    dialog.mode.set(if before_selected { SplitMode::BeforeSelected } else { SplitMode::Every });
    dialog.every.set(every.map(|n| n.max(1).to_string()).unwrap_or_else(|| "1".to_string()));
    dialog.dir.set(default_folder(doc).display().to_string());
    dialog.doc.set(Some(doc));
    dialog.open.set(true);
}

/// A free destination path for `name` in `dir`, never overwriting an existing
/// file (the search is bounded).
pub fn free_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let candidate = dir.join(name);
    if candidate.symlink_metadata().is_err() {
        return Ok(candidate);
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("pdf");
    for n in 2..=10_000u32 {
        let candidate = dir.join(format!("{stem} ({n}).{ext}"));
        if candidate.symlink_metadata().is_err() {
            return Ok(candidate);
        }
    }
    Err(format!("No free file name for {name} in {}", dir.display()))
}

/// Writes the parts of a split into `dir`. Asks `go_on` before each and at the
/// end, with how many are done; after a no, the ones written are removed again.
fn write_parts(
    dir: &Path,
    stem: &str,
    parts: Vec<(usize, usize, std::sync::Arc<Vec<u8>>)>,
    go_on: impl Fn(usize) -> bool,
) -> Result<Vec<Value>, String> {
    let mut written: Vec<PathBuf> = Vec::with_capacity(parts.len());
    let mut files = Vec::with_capacity(parts.len());
    let stop = |written: &[PathBuf]| {
        for file in written {
            let _ = std::fs::remove_file(file);
        }
        Err(CANCELLED.to_string())
    };
    for (i, (first, last, bytes)) in parts.into_iter().enumerate() {
        if !go_on(i) {
            return stop(&written);
        }
        let path = free_path(dir, &format!("{stem}-part-{:02}.pdf", i + 1))?;
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        write_atomically(&path, &bytes)?;
        files.push(json!({
            "file": file,
            "path": path.display().to_string(),
            "first_page": first,
            "last_page": last,
        }));
        written.push(path);
    }
    if go_on(written.len()) { Ok(files) } else { stop(&written) }
}

/// Splits `doc` by `by` and writes the parts into `dir`.
pub fn split_to_dir(ws: Workspace, doc: Doc, by: SplitBy, dir: &Path) -> Result<Value, String> {
    let stem = file_stem(&doc.name.get_untracked());
    let source = WorkerCopy::of(doc.id)?;
    let dir = dir.to_path_buf();
    jobs::run(
        "Splitting the document…",
        move |ctx| {
            let (session, id) = source.open()?;
            ctx.progress(0.2);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let parts = session.split(id, &by).map_err(|e| e.to_string())?;
            if parts.is_empty() {
                return Err("The document has no pages to split".to_string());
            }
            ctx.progress(0.8);
            std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
            let total = parts.len();
            let files = write_parts(&dir, &stem, parts, |done| {
                ctx.progress(0.8 + 0.2 * done as f32 / total as f32);
                if done == total { ctx.commit().is_ok() } else { !ctx.cancelled() }
            })?;
            let noun = if total == 1 { "file" } else { "files" };
            Ok(Outcome::toast(
                format!("Wrote {total} {noun} to {}", dir.display()),
                json!({ "dir": dir.display().to_string(), "count": total, "files": files }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Builds a split plan from an explicit page count or the selection.
pub fn plan_from_selection(doc: Doc) -> Result<SplitBy, String> {
    Ok(SplitBy::Before(selected_cuts(doc)?))
}

fn confirm_split(ws: Workspace, dialog: SplitDialog) {
    let Some(doc) = dialog.doc.get_untracked() else {
        dialog.open.set(false);
        return;
    };
    let dir = dialog.dir.get_untracked().trim().to_string();
    if dir.is_empty() {
        toast::error("Choose an output folder");
        return;
    }
    let by = match dialog.mode.get_untracked() {
        SplitMode::Every => {
            let text = dialog.every.get_untracked();
            match text.trim().parse::<usize>() {
                Ok(n) if n > 0 => SplitBy::PageCount(n),
                _ => {
                    toast::error("Enter how many pages go in each file");
                    return;
                }
            }
        }
        SplitMode::BeforeSelected => match selected_cuts(doc) {
            Ok(cuts) => SplitBy::Before(cuts),
            Err(e) => {
                toast::error(e);
                return;
            }
        },
    };
    match typed_folder(&dir).and_then(|dir| split_to_dir(ws, doc, by, &dir)) {
        Ok(_) => dialog.open.set(false),
        Err(e) => {
            toast::error(e);
        }
    }
}

/// The app-wide file modals: Split Document and Revert.
pub fn dialog(ws: Workspace) -> AnyElement {
    let mut root = div().into_any_element();
    if let Some(dialog) = split_dialog() {
        root = div()
            .child(root)
            .child(crate::view::dialog(dialog.open, "Split Document", move || split_dialog_body(ws, dialog)))
            .into_any_element();
    }
    if let Some(revert) = revert_dialog() {
        root = div()
            .child(root)
            .child(crate::view::dialog(revert.open, "Revert Document", move || revert_dialog_body(revert)))
            .into_any_element();
    }
    root
}

// ===========================================================================
// Revert
// ===========================================================================

#[derive(Clone, Copy)]
struct RevertDialog {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    error: Signal<String>,
}

fn revert_dialog() -> Option<RevertDialog> {
    REVERT_DIALOG.with(|d| *d.borrow())
}

/// Reverts `doc` to its last saved version (or the file as opened), returning
/// JSON with the document's new page count and dirty state.
pub fn revert_document(doc: Doc) -> Result<Value, String> {
    doc.revert()?;
    crate::edit_text::on_document_changed(doc);
    Ok(json!({
        "reverted": true,
        "name": doc.name.get_untracked(),
        "pages": doc.page_count(),
        "dirty": doc.dirty.get_untracked(),
    }))
}

/// The `file.revert` command: reverts directly under automation, or asks for
/// confirmation in a modal when the document has unsaved changes.
pub fn revert_command(ws: Workspace, _args: &Args) -> Result<Value, String> {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if !doc.dirty.get_untracked() && !crate::doc::has_open_edits(doc) {
        toast::info("The document is already as saved");
        return Ok(
            json!({ "reverted": false, "name": doc.name.get_untracked(), "pages": doc.page_count(), "dirty": false }),
        );
    }
    if command::from_automation() {
        let value = revert_document(doc)?;
        toast::success("Reverted to the saved version");
        return Ok(value);
    }
    let Some(dialog) = revert_dialog() else {
        return revert_document(doc);
    };
    untrack(|| {
        dialog.doc.set(Some(doc));
        dialog.error.set(String::new());
        dialog.open.set(true);
    });
    Ok(json!({ "prompted": true }))
}

fn confirm_revert(dialog: RevertDialog) {
    let Some(doc) = dialog.doc.get_untracked() else {
        dialog.open.set(false);
        return;
    };
    match revert_document(doc) {
        Ok(_) => {
            dialog.open.set(false);
            toast::success("Reverted to the saved version");
        }
        Err(error) => dialog.error.set(error),
    }
}

fn revert_dialog_body(dialog: RevertDialog) -> impl IntoElement {
    let t = use_theme();
    let name = dialog.doc.get().map(|d| d.name.get()).unwrap_or_default();
    let error = dialog.error.get();
    div()
        .w(px(420.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child(format!(
                    "Discard all unsaved changes to “{name}” and return to the last saved version? The undo history will be cleared."
                )),
        )
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("revert-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| dialog.open.set(false)),
                )
                .child(
                    button("revert-ok", "Revert", Variant::Danger)
                        .on_click(move |_, _, _| confirm_revert(dialog)),
                ),
        )
}

fn split_dialog_body(ws: Workspace, dialog: SplitDialog) -> impl IntoElement {
    let t = use_theme();
    let mode = dialog.mode.get();
    let selected_note = dialog.doc.get().map(|doc| match selected_cuts(doc) {
        Ok(cuts) => format!(
            "Cuts before page{} {}.",
            if cuts.len() == 1 { "" } else { "s" },
            cuts.iter().map(|p| (p + 1).to_string()).collect::<Vec<_>>().join(", ")
        ),
        Err(e) => e,
    });
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child("Split this document into separate PDF files, named NAME-part-01.pdf, …"),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Split by"))
                .child(segmented(
                    "split-mode",
                    dialog.mode,
                    [
                        (SplitMode::Every, "Every N pages"),
                        (SplitMode::BeforeSelected, "Before selected pages"),
                    ],
                )),
        )
        .when(mode == SplitMode::Every, |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Pages per file"))
                    .child(
                        text_input(dialog.every)
                            .key("split-every")
                            .autofocus()
                            .text_size(t.scaled(13.))
                            .placeholder("1")
                            .on_submit(move |_| confirm_split(ws, dialog)),
                    ),
            )
        })
        .when(mode == SplitMode::BeforeSelected, |d| {
            d.child(
                div().text_size(t.scaled(13.)).text_color(t.muted).child(selected_note.unwrap_or_default()),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Output folder"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().child(
                                text_input(dialog.dir)
                                    .key("split-dir")
                                    .text_size(t.scaled(13.))
                                    .placeholder("Folder")
                                    .on_submit(move |_| confirm_split(ws, dialog)),
                            ),
                        )
                        .child(button("split-browse", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                            spawn_local(async move {
                                if let Some(paths) =
                                    dialogs::open(OpenDialog::directories().prompt("Choose Folder")).await
                                    && let Some(path) = paths.first()
                                {
                                    dialog.dir.set(path.display().to_string());
                                }
                            })
                            .detach();
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("split-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| dialog.open.set(false)),
                )
                .child(
                    button("split-ok", "Split", Variant::Primary)
                        .on_click(move |_, _, _| confirm_split(ws, dialog)),
                ),
        )
}

/// The document's name without its `.pdf` extension, for naming parts.
fn file_stem(name: &str) -> String {
    let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name).trim();
    if stem.is_empty() { "document".to_string() } else { stem.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn private_folders_are_new_and_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (a, b) = (private_temp_dir("test").unwrap(), private_temp_dir("test").unwrap());
        assert_ne!(a, b);
        assert_eq!(std::fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::remove_dir(a).unwrap();
        std::fs::remove_dir(b).unwrap();
    }

    #[test]
    fn lent_files_are_removed_unless_someone_may_have_changed_them() {
        let temp = private_temp_dir("test").unwrap();
        let lent = lend("a.txt", b"hello").unwrap();
        assert!(std::fs::metadata(&lent).unwrap().permissions().readonly());
        take_back(&lent);
        assert!(!lent.parent().unwrap().exists());

        // What an earlier session left: old and untouched, new, and changed.
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        let leave = |tag: &str, days: u32, readonly: bool| {
            let dir = temp.join(format!("quire-attachment-{tag}"));
            std::fs::create_dir(&dir).unwrap();
            let path = dir.join("a.txt");
            std::fs::write(&path, b"x").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(std::time::SystemTime::now() - day * days).unwrap();
            let mut permissions = file.metadata().unwrap().permissions();
            permissions.set_readonly(readonly);
            file.set_permissions(permissions).unwrap();
            dir
        };
        let (old, new, changed) = (leave("old", 2, true), leave("new", 0, true), leave("changed", 2, false));
        let other = temp.join("someone-else");
        std::fs::create_dir(&other).unwrap();
        take_back_old(&temp);
        assert_eq!([&old, &new, &changed, &other].map(|d| d.exists()), [false, true, true, true]);
        #[cfg(unix)]
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn a_tab_that_fails_to_reopen_can_be_tried_again() {
        let dir = private_temp_dir("test").unwrap();
        let (good, bad) = (dir.join("good.pdf"), dir.join("bad.pdf"));
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/form.pdf"), &good).unwrap();
        std::fs::write(&bad, b"not a PDF").unwrap();
        CLOSED.with(|c| *c.borrow_mut() = vec![good, bad.clone()]);
        let ws = Workspace::new();
        assert!(reopen_closed(ws).is_err());
        assert_eq!(CLOSED.with(|c| c.borrow().last().cloned()), Some(bad.clone()), "kept");
        // Once the file is gone it no longer blocks the one before it.
        std::fs::remove_file(&bad).unwrap();
        assert!(reopen_closed(ws).is_err());
        assert!(!can_reopen_closed() || CLOSED.with(|c| c.borrow().last() != Some(&bad)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod place_tests {
    use super::*;

    #[test]
    fn typed_folders_are_whole_paths() {
        let home = home_dir().unwrap();
        assert_eq!(typed_folder(" ~/parts ").unwrap(), home.join("parts"));
        assert_eq!(typed_folder("~").unwrap(), home);
        assert_eq!(typed_folder(home.to_str().unwrap()).unwrap(), home);
        assert!(typed_folder("parts").is_err());
        assert!(typed_folder("~parts").is_err());
    }

    #[test]
    fn windows_paths_are_written_as_people_do() {
        assert_eq!(plain_path(r"\\?\C:\Users\a"), r"C:\Users\a");
        assert_eq!(plain_path(r"\\?\UNC\server\share"), r"\\server\share");
        assert_eq!(plain_path("/home/a"), "/home/a");
    }

    #[test]
    fn a_cancelled_split_leaves_no_files() {
        let dir = private_temp_dir("test-split").unwrap();
        let parts = || (0..4).map(|i| (i, i, std::sync::Arc::new(b"%PDF".to_vec()))).collect::<Vec<_>>();
        assert_eq!(write_parts(&dir, "a", parts(), |done| done < 2).unwrap_err(), CANCELLED);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(write_parts(&dir, "a", parts(), |_| true).unwrap().len(), 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
