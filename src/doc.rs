//! Open documents: the engine's session, mirrored into signals.
//!
//! The PdfCraft engine owns every document (its bytes, edit history and
//! renderer). The UI never reads it during a render: after each change it
//! copies what views show (page sizes, outline, dirty state, undo labels)
//! into a [`Doc`]'s signals with [`Doc::sync`], so views update reactively
//! and only where something changed.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfcraft_engine::{DocId, Document, Edit, Session};
use ripplet::Root;
use ripplet::prelude::*;

thread_local! {
    static SESSION: RefCell<Session> = RefCell::new(Session::new());
    /// The reactive scope each document's signals live in, disposed on close.
    static ROOTS: RefCell<HashMap<DocId, Root>> = RefCell::new(HashMap::new());
}

/// Runs `f` with the engine's session.
pub fn with_session<R>(f: impl FnOnce(&mut Session) -> R) -> R {
    SESSION.with(|s| f(&mut s.borrow_mut()))
}

/// Runs `f` with an open document, if it is still open.
pub fn with_document<R>(id: DocId, f: impl FnOnce(&Document) -> R) -> Option<R> {
    SESSION.with(|s| s.borrow().get(id).map(f))
}

/// One page as views see it.
#[derive(Clone, Debug, PartialEq)]
pub struct PageInfo {
    /// Displayed size in points, after rotation.
    pub width: f32,
    pub height: f32,
    /// The page label ("iv", "12"), or its number.
    pub label: String,
}

/// One bookmark of the outline.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub page: Option<usize>,
    pub children: Vec<Bookmark>,
}

/// How the page view sizes pages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    /// The widest page fills the view's width.
    Width,
    /// A whole page fits in the view.
    Page,
    /// A fixed zoom (1.0 = 100%, one point per logical pixel).
    Zoom(f32),
}

/// An open document. Copy it freely: it is a handle to signals.
#[derive(Clone, Copy, PartialEq)]
pub struct Doc {
    pub id: DocId,
    pub name: Signal<String>,
    pub path: Signal<Option<PathBuf>>,
    pub pages: Signal<Arc<Vec<PageInfo>>>,
    pub outline: Signal<Arc<Vec<Bookmark>>>,
    pub info: Signal<Arc<Vec<(String, String)>>>,
    pub dirty: Signal<bool>,
    /// Labels of the edit Undo and Redo would reverse, if any.
    pub undo: Signal<Option<String>>,
    pub redo: Signal<Option<String>>,
    /// Identifies what the pages currently look like: changes whenever the
    /// engine's displayed bytes do, so cached page images know they're stale.
    pub look: Signal<usize>,
    /// Why edits are refused (encrypted, say), if they are.
    pub read_only: Signal<Option<String>>,
    // View state, per document.
    pub fit: Signal<Fit>,
    /// The zoom the view last laid pages out at (what `fit` came to).
    pub zoom: Signal<f32>,
    /// Scroll offset of the page view, in logical pixels.
    pub scroll: Signal<(f32, f32)>,
    /// The page at the middle of the view.
    pub current: Signal<usize>,
    /// Pages selected in thumbnails or the organizer.
    pub selected: Signal<BTreeSet<usize>>,
    /// Anchor for shift-click page ranges in the thumbnails and organizer.
    pub select_anchor: Signal<Option<usize>>,
    /// Whether the page organizer grid is shown instead of the page view.
    pub organize: Signal<bool>,
    /// A page the view should bring into view, consumed when it lays out.
    pub go_to: Signal<Option<usize>>,
    /// The selected text, as reading-order anchor and head glyph positions.
    pub selection: Signal<Option<crate::selection::Selection>>,
}

impl Doc {
    /// Opens a file.
    pub fn open(path: &Path) -> Result<Doc, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let file = Some(path.display().to_string());
        let id = with_session(|s| s.open(name.clone(), file, Arc::new(bytes), None))
            .map_err(|e| format!("Couldn't open {name}: {e}"))?;
        let doc = Doc::track(id, name);
        doc.path.set(Some(path.to_path_buf()));
        Ok(doc)
    }

    /// Opens PDF bytes made in the app (combined, extracted) as a new,
    /// unsaved document.
    pub fn open_new(name: String, bytes: Vec<u8>) -> Result<Doc, String> {
        let id = with_session(|s| s.open_new(name.clone(), Arc::new(bytes)))
            .map_err(|e| format!("Couldn't open {name}: {e}"))?;
        Ok(Doc::track(id, name))
    }

    /// Reopens a document written to crash recovery. It starts unsaved, and
    /// saves back to `path` when the document had one.
    pub fn open_recovered(name: String, bytes: Vec<u8>, path: Option<&str>) -> Result<Doc, String> {
        let id = with_session(|s| s.open(name.clone(), None, Arc::new(bytes), None))
            .map_err(|e| format!("Couldn't recover {name}: {e}"))?;
        with_session(|s| s.mark_recovered(id, path.map(str::to_string)));
        let doc = Doc::track(id, name);
        if let Some(path) = path {
            doc.path.set(Some(PathBuf::from(path)));
        }
        doc.sync();
        Ok(doc)
    }

    /// Creates the signals mirroring an engine document.
    fn track(id: DocId, name: String) -> Doc {
        let (root, doc) = Root::new(|| Doc {
            id,
            name: signal(name),
            path: signal(None),
            pages: signal(Arc::new(Vec::new())),
            outline: signal(Arc::new(Vec::new())),
            info: signal(Arc::new(Vec::new())),
            dirty: signal(false),
            undo: signal(None),
            redo: signal(None),
            look: signal(0),
            read_only: signal(None),
            fit: signal(Fit::Width),
            zoom: signal(1.0),
            scroll: signal((0., 0.)),
            current: signal(0),
            selected: signal(BTreeSet::new()),
            select_anchor: signal(None),
            organize: signal(false),
            go_to: signal(None),
            selection: signal(None),
        });
        ROOTS.with(|r| r.borrow_mut().insert(id, root));
        doc.sync();
        doc
    }

    /// Copies what views show from the engine into the signals. Each signal
    /// is only written when its value changed, so unchanged views don't
    /// re-render.
    pub fn sync(&self) {
        let Some(state) = with_document(self.id, |d| {
            let pages: Vec<PageInfo> = d
                .info
                .pages
                .iter()
                .map(|p| PageInfo { width: p.width, height: p.height, label: p.label.clone() })
                .collect();
            let info = [
                ("Title", d.info.title.clone()),
                ("Author", d.info.author.clone()),
                ("Subject", d.info.subject.clone()),
                ("Keywords", d.info.keywords.clone()),
                ("Creator", d.info.creator.clone()),
                ("Producer", d.info.producer.clone()),
            ]
            .into_iter()
            .filter_map(|(k, v)| v.filter(|v| !v.is_empty()).map(|v| (k.to_string(), v)))
            .chain([
                ("PDF version".to_string(), d.info.pdf_version.clone()),
                ("File size".to_string(), file_size(d.bytes.len())),
                ("Tagged".to_string(), yes_no(d.info.tagged)),
                ("Encrypted".to_string(), yes_no(d.info.encrypted)),
            ])
            .collect::<Vec<_>>();
            (
                pages,
                bookmarks(&d.info.outline),
                info,
                d.dirty,
                d.can_undo().map(str::to_string),
                d.can_redo().map(str::to_string),
                Arc::as_ptr(&d.display) as usize,
                d.read_only_reason.clone(),
            )
        }) else {
            return;
        };
        let (pages, outline, info, dirty, undo, redo, look, read_only) = state;
        let old_look = self.look.get_untracked();
        set_if_changed(self.pages, Arc::new(pages));
        set_if_changed(self.outline, Arc::new(outline));
        set_if_changed(self.info, Arc::new(info));
        set_if_changed(self.dirty, dirty);
        set_if_changed(self.undo, undo);
        set_if_changed(self.redo, redo);
        set_if_changed(self.look, look);
        set_if_changed(self.read_only, read_only);
        if old_look != look {
            crate::selection::clear(*self);
        }
        // Keep page references inside the (possibly shorter) document.
        let count = self.pages.with_untracked(|p| p.len());
        if self.current.get_untracked() >= count {
            self.current.set(count.saturating_sub(1));
        }
        let selected = self.selected.get_untracked();
        if selected.iter().any(|&p| p >= count) {
            self.selected.set(selected.into_iter().filter(|&p| p < count).collect());
        }
        if let Some(selection) = self.selection.get_untracked()
            && (selection.anchor.page >= count || selection.head.page >= count)
        {
            crate::selection::clear(*self);
        }
        let anchor = self.select_anchor.get_untracked();
        if let Some(a) = anchor {
            let next = count.checked_sub(1).map(|last| a.min(last));
            if next != Some(a) {
                self.select_anchor.set(next);
            }
        }
    }

    /// Applies an edit through the engine, then syncs.
    pub fn apply(&self, edit: Edit) -> Result<(), String> {
        let result = with_session(|s| s.apply(self.id, edit)).map_err(|e| e.to_string());
        self.sync();
        result
    }

    /// Reverses the last edit.
    pub fn undo(&self) -> Result<(), String> {
        let result = with_session(|s| s.undo(self.id)).map(|_| ()).map_err(|e| e.to_string());
        self.sync();
        result
    }

    /// Re-applies the last undone edit.
    pub fn redo(&self) -> Result<(), String> {
        let result = with_session(|s| s.redo(self.id)).map(|_| ()).map_err(|e| e.to_string());
        self.sync();
        result
    }

    /// Saves to `path` (its current file when `None`). An ordinary save
    /// appends the edits to the original bytes, which stay untouched.
    pub fn save(&self, path: Option<&Path>) -> Result<PathBuf, String> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => self.path.get_untracked().ok_or("The document has no file yet; use Save As")?,
        };
        let same_file = self.path.get_untracked().as_deref() == Some(path.as_path());
        let bytes =
            with_session(|s| if same_file { s.save_bytes(self.id) } else { s.save_full_bytes(self.id) })
                .map_err(|e| e.to_string())?;
        write_atomically(&path, &bytes)?;
        with_session(|s| s.mark_saved(self.id, bytes, Some(path.display().to_string())))
            .map_err(|e| e.to_string())?;
        self.path.set(Some(path.clone()));
        if let Some(name) = path.file_name() {
            self.name.set(name.to_string_lossy().into_owned());
        }
        self.sync();
        crate::recovery::forget(self.id);
        Ok(path)
    }

    /// Closes the document and frees its signals.
    pub fn close(&self) {
        crate::recovery::forget(self.id);
        with_session(|s| s.close(self.id));
        crate::pages::forget(self.id);
        crate::find::forget(self.id);
        crate::text::forget(self.id);
        // Disposal runs after the current update, so views still reading
        // this handle finish first.
        let root = ROOTS.with(|r| r.borrow_mut().remove(&self.id));
        drop(root);
    }

    /// Number of pages.
    pub fn page_count(&self) -> usize {
        self.pages.with(|p| p.len())
    }
}

fn set_if_changed<T: Clone + PartialEq + 'static>(s: Signal<T>, value: T) {
    if s.with_untracked(|v| *v != value) {
        s.set(value);
    }
}

fn bookmarks(items: &[pdfcraft_render::OutlineItem]) -> Vec<Bookmark> {
    items
        .iter()
        .map(|i| Bookmark { title: i.title.clone(), page: i.page, children: bookmarks(&i.children) })
        .collect()
}

fn yes_no(b: bool) -> String {
    if b { "Yes" } else { "No" }.to_string()
}

/// "1.4 MB" for a byte count.
pub fn file_size(bytes: usize) -> String {
    let b = bytes as f64;
    if b < 1024. {
        format!("{bytes} bytes")
    } else if b < 1024. * 1024. {
        format!("{:.1} KB", b / 1024.)
    } else {
        format!("{:.1} MB", b / (1024. * 1024.))
    }
}

/// The label shown for a page: its `/PageLabels` label, falling back to its
/// 1-based page number.
pub fn page_label(pages: &[PageInfo], index: usize) -> String {
    pages
        .get(index)
        .map(|p| if p.label.is_empty() { (index + 1).to_string() } else { p.label.clone() })
        .unwrap_or_default()
}

/// Resolves a page specification, a number from 1 or a page label (with a
/// physical page number as fallback), to a 0-based page index.
pub fn resolve_page(pages: &[PageInfo], current: usize, spec: &serde_json::Value) -> Result<usize, String> {
    let n = pages.len();
    if n == 0 {
        return Err("The document has no pages".to_string());
    }
    match spec {
        serde_json::Value::Number(number) => {
            let Some(value) = number.as_f64() else {
                return Err("page must be a number or a label".to_string());
            };
            if !value.is_finite() || value.fract() != 0.0 {
                return Err(format!("Page must be a whole number from 1 to {n}"));
            }
            if value < 1.0 || value > n as f64 {
                return Err(format!("The document has pages 1 to {n}"));
            }
            Ok(value as usize - 1)
        }
        serde_json::Value::String(text) => {
            let raw = text.as_str();
            if current < n && page_label(pages, current) == raw {
                return Ok(current);
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("Enter a page number or label".to_string());
            }
            if let Some(page) = (0..n).find(|&i| page_label(pages, i).eq_ignore_ascii_case(trimmed)) {
                return Ok(page);
            }
            let numeric =
                trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')')).unwrap_or(trimmed).trim();
            if let Ok(page) = numeric.parse::<usize>()
                && page >= 1
                && page <= n
            {
                return Ok(page - 1);
            }
            Err(format!("No page is labelled \"{raw}\""))
        }
        _ => Err("page must be a number or a label string".to_string()),
    }
}

/// Writes through a temporary file and a rename, so a crash mid-write never
/// leaves a half-written PDF where the old one was.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("pdf.quire-tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("Couldn't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Couldn't replace {}: {e}", path.display()))
}

/// All open documents and which one is shown.
#[derive(Clone, Copy)]
pub struct Workspace {
    pub docs: Signal<Vec<Doc>>,
    pub active: Signal<Option<DocId>>,
}

impl Workspace {
    pub fn new() -> Self {
        Workspace { docs: signal(Vec::new()), active: signal(None) }
    }

    /// The shown document.
    pub fn doc(&self) -> Option<Doc> {
        let active = self.active.get()?;
        self.docs.with(|d| d.iter().find(|d| d.id == active).copied())
    }

    /// Adds an opened document and shows it.
    pub fn add(&self, doc: Doc) {
        self.docs.update(|d| d.push(doc));
        self.active.set(Some(doc.id));
    }

    /// Opens a file, or shows it if it's already open.
    pub fn open_path(&self, path: &Path) -> Result<Doc, String> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(doc) = self.docs.with_untracked(|d| {
            d.iter()
                .find(|d| d.path.get_untracked().is_some_and(|p| p.canonicalize().unwrap_or(p) == canonical))
                .copied()
        }) {
            self.active.set(Some(doc.id));
            return Ok(doc);
        }
        let doc = Doc::open(path)?;
        self.add(doc);
        Ok(doc)
    }

    /// Closes a document and shows its neighbour.
    pub fn close(&self, id: DocId) {
        let docs = self.docs.get_untracked();
        let Some(i) = docs.iter().position(|d| d.id == id) else { return };
        let doc = docs[i];
        if let Some(path) = doc.path.get_untracked() {
            crate::files::remember_closed(path);
        }
        self.docs.update(|d| {
            d.remove(i);
        });
        if self.active.get_untracked() == Some(id) {
            let next = self.docs.with_untracked(|d| d.get(i).or_else(|| d.last()).map(|d| d.id));
            self.active.set(next);
        }
        doc.close();
    }
}
