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
use pdfcraft_render::OpenError;
use ripplet::Root;
use ripplet::prelude::*;

use crate::attachments::AttachmentInfo;
use crate::layers::{LayerInfo, LayerRowInfo};
use crate::properties::{AdvancedInfo, DescriptionInfo, FontEntry};
use crate::security::SecurityInfo;

thread_local! {
    static SESSION: RefCell<Session> = RefCell::new(Session::new());
    /// The reactive scope each document's signals live in, disposed on close.
    static ROOTS: RefCell<HashMap<DocId, Root>> = RefCell::new(HashMap::new());
    /// Each document's file, as it was when Quire last read or wrote it.
    static ON_DISK: RefCell<HashMap<DocId, FileStamp>> = RefCell::new(HashMap::new());
    /// The passwords given to lift documents' restrictions.
    static OWNERS: RefCell<HashMap<DocId, String>> = RefCell::new(HashMap::new());
}

/// Runs `f` with the engine's session.
pub fn with_session<R>(f: impl FnOnce(&mut Session) -> R) -> R {
    SESSION.with(|s| f(&mut s.borrow_mut()))
}

/// Runs `f` with an open document, if it is still open.
pub fn with_document<R>(id: DocId, f: impl FnOnce(&Document) -> R) -> Option<R> {
    SESSION.with(|s| s.borrow().get(id).map(f))
}

/// Why a file could not be opened, keeping password failures distinct so the
/// UI can ask for a password and retry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenFailure {
    /// The file is encrypted and needs a password to open.
    NeedsPassword,
    /// A password was supplied but it was not accepted.
    WrongPassword,
    /// Any other reason, already worded for the user.
    Other(String),
}

impl OpenFailure {
    /// The message shown when the failure is reported as a plain error.
    pub fn message(&self, path: &Path) -> String {
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        match self {
            OpenFailure::NeedsPassword => {
                format!("Couldn't open {name}: the document is protected by a password")
            }
            OpenFailure::WrongPassword => format!("Couldn't open {name}: the password is incorrect"),
            OpenFailure::Other(message) => message.clone(),
        }
    }
}

/// One page as views see it.
#[derive(Clone, Debug, PartialEq)]
pub struct PageInfo {
    /// Displayed size in points, after rotation.
    pub width: f32,
    pub height: f32,
    /// The page label ("iv", "12"), or its number.
    pub label: String,
    /// Effective crop box in user space [x0, y0, x1, y1].
    pub crop: [f32; 4],
    /// Clockwise page rotation in degrees (0, 90, 180 or 270).
    pub rotation: u16,
}

impl PageInfo {
    /// A point in view space (points, y down, after `/Rotate`; what the text
    /// layer uses) → PDF user space, in f64.
    pub fn view_to_user_f64(&self, x: f64, y: f64) -> [f64; 2] {
        let [cx0, cy0, cx1, cy1] = self.crop.map(f64::from);
        let (a, b) = (x / f64::from(self.width).max(1e-3), y / f64::from(self.height).max(1e-3));
        let (u, v) = match self.rotation {
            90 => (b, 1.0 - a),
            180 => (1.0 - a, 1.0 - b),
            270 => (1.0 - b, a),
            _ => (a, b),
        };
        [cx0 + u * (cx1 - cx0), cy1 - v * (cy1 - cy0)]
    }

    /// PDF user space → view space (points, top-left origin, y down, after
    /// `/Rotate`).
    pub fn user_to_view(&self, x: f32, y: f32) -> [f32; 2] {
        let [vx, vy] = self.user_to_view_f64(f64::from(x), f64::from(y));
        [vx as f32, vy as f32]
    }

    /// The inverse of [`Self::view_to_user_f64`], in f64.
    pub fn user_to_view_f64(&self, x: f64, y: f64) -> [f64; 2] {
        let [cx0, cy0, cx1, cy1] = self.crop.map(f64::from);
        let (u, v) = ((x - cx0) / (cx1 - cx0).max(1e-3), (cy1 - y) / (cy1 - cy0).max(1e-3));
        let (a, b) = match self.rotation {
            90 => (1.0 - v, u),
            180 => (1.0 - u, 1.0 - v),
            270 => (v, 1.0 - u),
            _ => (u, v),
        };
        [a * f64::from(self.width), b * f64::from(self.height)]
    }

    /// A view-space rectangle as a text-markup quad in user space: top-left,
    /// top-right, bottom-left, bottom-right as read on screen.
    pub fn view_rect_to_quad(&self, r: [f32; 4]) -> [f64; 8] {
        let mut q = [0.0; 8];
        for (i, (x, y)) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].into_iter().enumerate() {
            let [ux, uy] = self.view_to_user_f64(f64::from(x), f64::from(y));
            q[2 * i] = ux;
            q[2 * i + 1] = uy;
        }
        q
    }
}

/// One bookmark of the outline.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub page: Option<usize>,
    /// Where on the page it goes.
    pub view: pdfcraft_render::DestView,
    /// What it does instead of going to a page, such as opening an address.
    pub action: Option<pdfcraft_render::LinkTarget>,
    /// Whether it starts with the ones under it shown.
    pub open: bool,
    pub children: Vec<Bookmark>,
}

/// The largest zoom [`Fit::Auto`] comes to.
pub const AUTO_MAX_ZOOM: f32 = 1.25;

/// How the page view sizes pages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    /// The default: the widest page fills the view's width, up to
    /// [`AUTO_MAX_ZOOM`], so pages stay a comfortable size on wide windows.
    Auto,
    /// The widest page fills the view's width.
    Width,
    /// A whole page fits in the view.
    Page,
    /// A fixed zoom (1.0 = 100%, one point per logical pixel).
    Zoom(f32),
}

/// Tells whether a file was written to since.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileStamp {
    size: u64,
    /// Since 1970, in nanoseconds.
    modified: u64,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<FileStamp> {
        let meta = std::fs::metadata(path).ok()?;
        let since = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(FileStamp { size: meta.len(), modified: since.as_nanos() as u64 })
    }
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
    /// Editable document description and read-only dates.
    pub description: Signal<Arc<DescriptionInfo>>,
    /// Fonts the document references.
    pub fonts: Signal<Arc<Vec<FontEntry>>>,
    /// File-level facts for Document Properties ▸ Advanced.
    pub advanced: Signal<Arc<AdvancedInfo>>,
    /// Encryption and permissions for Document Properties ▸ Security.
    pub security: Signal<Arc<SecurityInfo>>,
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
    /// A rectangular (column) text selection on one page, if any.
    pub column: Signal<Option<crate::selection::ColumnSelection>>,
    /// Comments and annotations mirrored from the engine, by page and index.
    pub annotations: Signal<Arc<Vec<crate::annot::AnnotInfo>>>,
    /// AcroForm fields mirrored from the engine.
    pub forms: Signal<Arc<Vec<crate::forms::FormFieldInfo>>>,
    /// Optional content groups (layers) mirrored from the engine.
    pub layers: Signal<Arc<Vec<LayerInfo>>>,
    /// The Layers panel's rows: the document's `/Order` tree plus any unlisted layers.
    pub layer_order: Signal<Arc<Vec<LayerRowInfo>>>,
    /// Embedded files and file-attachment annotations mirrored from the engine.
    pub attachments: Signal<Arc<Vec<AttachmentInfo>>>,
    /// The selected annotation, as (0-based page, `/Annots` index).
    pub selected_annot: Signal<Option<(usize, usize)>>,
    /// Signature fields and their validation results mirrored from the engine.
    pub signatures: Signal<Arc<Vec<crate::sign::SignatureEntry>>>,
}

/// A file read and prepared, which can happen on any thread, but not shown yet.
pub struct ReadFile {
    path: PathBuf,
    name: String,
    stamp: Option<FileStamp>,
    prepared: pdfcraft_engine::PreparedDocument,
}

impl ReadFile {
    pub fn read(
        context: &pdfcraft_engine::OpenContext,
        path: &Path,
        password: Option<&str>,
    ) -> Result<Self, OpenFailure> {
        // Whatever folder Quire is in later, after an update or a crash.
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        // Before reading: a change in between then counts as one.
        let stamp = FileStamp::of(&path);
        let bytes = std::fs::read(&path)
            .map_err(|e| OpenFailure::Other(format!("Couldn't read {}: {e}", path.display())))?;
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let file = Some(path.display().to_string());
        let prepared =
            context.prepare_open(name.clone(), file, Arc::new(bytes), password).map_err(|e| match e {
                OpenError::NeedsPassword => OpenFailure::NeedsPassword,
                OpenError::WrongPassword => OpenFailure::WrongPassword,
                other => OpenFailure::Other(format!("Couldn't open {name}: {other}")),
            })?;
        Ok(ReadFile { path, name, stamp, prepared })
    }
}

impl Doc {
    /// Opens a file, optionally with a password (user or owner).
    pub fn open_with_password(path: &Path, password: Option<&str>) -> Result<Doc, OpenFailure> {
        let context = with_session(|s| s.open_context());
        ReadFile::read(&context, path, password).map(Doc::open_read)
    }

    /// Shows a file that has been read.
    fn open_read(file: ReadFile) -> Doc {
        let id = with_session(|s| s.commit_open(file.prepared));
        let doc = Doc::track(id, file.name);
        doc.path.set(Some(file.path));
        doc.set_stamp(file.stamp);
        crate::scripts::report(doc);
        doc
    }

    /// The document's file as Quire last read or wrote it.
    pub fn stamp(&self) -> Option<FileStamp> {
        ON_DISK.with(|s| s.borrow().get(&self.id).copied())
    }

    /// Records what the document's file is like now.
    pub fn set_stamp(&self, stamp: Option<FileStamp>) {
        ON_DISK.with(|s| match stamp {
            Some(stamp) => s.borrow_mut().insert(self.id, stamp),
            None => s.borrow_mut().remove(&self.id),
        });
    }

    /// Whether another program wrote to the document's file since Quire read
    /// or wrote it, so that saving would undo that. Not if the file is gone:
    /// saving brings it back.
    pub fn changed_on_disk(&self) -> bool {
        let (Some(path), Some(before)) = (self.path.get_untracked(), self.stamp()) else { return false };
        let Some(now) = FileStamp::of(&path) else { return false };
        if now == before {
            return false;
        }
        // A copy tool or a sync client may only have changed its date.
        let ours = with_document(self.id, |d| d.file_bytes());
        let same = now.size == before.size
            && ours.is_some_and(|ours| std::fs::read(&path).is_ok_and(|bytes| bytes == *ours));
        if same {
            self.set_stamp(Some(now));
        }
        !same
    }

    /// Opens PDF bytes made in the app (combined, extracted) as a new,
    /// unsaved document.
    pub fn open_new(name: String, bytes: impl Into<Arc<Vec<u8>>>) -> Result<Doc, String> {
        let id = with_session(|s| s.open_new(name.clone(), bytes.into()))
            .map_err(|e| format!("Couldn't open {name}: {e}"))?;
        Ok(Doc::track(id, name))
    }

    /// Shows a document made in the app that a background job has already
    /// read, as [`open_new`](Self::open_new) does with its bytes.
    pub fn open_prepared(name: String, prepared: pdfcraft_engine::PreparedDocument) -> Doc {
        let id = with_session(|s| {
            let id = s.commit_open(prepared);
            // Unsaved, and without a file.
            s.mark_recovered(id, None);
            id
        });
        Doc::track(id, name)
    }

    /// Reopens a document written to crash recovery. It starts unsaved, and
    /// saves back to `path` when the document had one.
    pub fn open_recovered(
        name: String,
        bytes: Vec<u8>,
        path: Option<&str>,
        password: Option<&str>,
    ) -> Result<Doc, OpenFailure> {
        let id =
            with_session(|s| s.open(name.clone(), None, Arc::new(bytes), password)).map_err(|error| {
                match error {
                    OpenError::NeedsPassword => OpenFailure::NeedsPassword,
                    OpenError::WrongPassword => OpenFailure::WrongPassword,
                    other => OpenFailure::Other(other.to_string()),
                }
            })?;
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
            description: signal(Arc::new(DescriptionInfo::default())),
            fonts: signal(Arc::new(Vec::new())),
            advanced: signal(Arc::new(AdvancedInfo::default())),
            security: signal(Arc::new(SecurityInfo::default())),
            dirty: signal(false),
            undo: signal(None),
            redo: signal(None),
            look: signal(0),
            read_only: signal(None),
            fit: signal(Fit::Auto),
            zoom: signal(1.0),
            scroll: signal((0., 0.)),
            current: signal(0),
            selected: signal(BTreeSet::new()),
            select_anchor: signal(None),
            organize: signal(false),
            go_to: signal(None),
            selection: signal(None),
            column: signal(None),
            annotations: signal(Arc::new(Vec::new())),
            forms: signal(Arc::new(Vec::new())),
            layers: signal(Arc::new(Vec::new())),
            layer_order: signal(Arc::new(Vec::new())),
            attachments: signal(Arc::new(Vec::new())),
            selected_annot: signal(None),
            signatures: signal(Arc::new(Vec::new())),
        });
        ROOTS.with(|r| r.borrow_mut().insert(id, root));
        doc.sync();
        doc
    }

    /// Copies what views show from the engine into the signals. Each signal
    /// is only written when its value changed, so unchanged views don't
    /// re-render.
    pub fn sync(&self) {
        with_session(|s| s.refresh_fonts(self.id));
        let Some(state) = with_document(self.id, |d| {
            let pages = page_infos(d);
            let description = DescriptionInfo::read(d);
            let fonts = FontEntry::read(d);
            let advanced = AdvancedInfo::read(d);
            let security = SecurityInfo::read(d);
            let info = [
                ("Title", description.title.clone()),
                ("Author", description.author.clone()),
                ("Subject", description.subject.clone()),
                ("Keywords", description.keywords.clone()),
                ("Creator", description.creator.clone()),
                ("Producer", description.producer.clone()),
            ]
            .into_iter()
            .filter_map(|(k, v)| (!v.is_empty()).then(|| (k.to_string(), v)))
            .chain([
                ("PDF version".to_string(), advanced.pdf_version.clone()),
                ("File size".to_string(), advanced.file_size_text.clone()),
                ("Tagged".to_string(), yes_no(advanced.tagged)),
                ("Linearized".to_string(), yes_no(advanced.linearized)),
                ("Form fields".to_string(), advanced.form_fields.to_string()),
                ("Layers".to_string(), advanced.layers.to_string()),
                ("Attachments".to_string(), advanced.attachments.to_string()),
                ("Encrypted".to_string(), yes_no(security.encrypted)),
            ])
            .chain(security.method.clone().map(|method| ("Security".to_string(), method)))
            .chain(
                (security.encrypted && security.opened_with != "unencrypted")
                    .then(|| ("Opened with".to_string(), security.opened_with_label().to_string())),
            )
            .chain(security.restricted.then(|| ("Restricted".to_string(), "Yes".to_string())))
            .collect::<Vec<_>>();
            let read_only = read_only_reason(d);
            let annotations = crate::annot::snapshot(d);
            let forms = crate::forms::snapshot(d);
            let (layers, layer_order) = crate::layers::snapshot(d);
            let attachments = crate::attachments::snapshot(d);
            let signatures = crate::sign::snapshot(d);
            Snapshot {
                pages,
                outline: bookmarks(&d.info.outline),
                info,
                description,
                fonts,
                advanced,
                security,
                dirty: d.dirty,
                undo: d.can_undo().map(str::to_string),
                redo: d.can_redo().map(str::to_string),
                look: look_value(d),
                read_only,
                annotations,
                forms,
                layers,
                layer_order,
                attachments,
                signatures,
            }
        }) else {
            return;
        };
        // As one change: nothing sees the new pages with the old page number.
        batch(|| {
            let old_look = self.look.get_untracked();
            set_if_changed(self.pages, Arc::new(state.pages));
            set_if_changed(self.outline, Arc::new(state.outline));
            set_if_changed(self.info, Arc::new(state.info));
            set_if_changed(self.description, Arc::new(state.description));
            set_if_changed(self.fonts, Arc::new(state.fonts));
            set_if_changed(self.advanced, Arc::new(state.advanced));
            set_if_changed(self.security, Arc::new(state.security));
            set_if_changed(self.dirty, state.dirty);
            set_if_changed(self.undo, state.undo);
            set_if_changed(self.redo, state.redo);
            set_if_changed(self.look, state.look);
            set_if_changed(self.read_only, state.read_only);
            set_if_changed(self.annotations, Arc::new(state.annotations));
            set_if_changed(self.forms, Arc::new(state.forms));
            set_if_changed(self.layers, Arc::new(state.layers));
            set_if_changed(self.layer_order, Arc::new(state.layer_order));
            set_if_changed(self.attachments, Arc::new(state.attachments));
            set_if_changed(self.signatures, Arc::new(state.signatures));
            let look = state.look;
            if old_look != look {
                crate::selection::clear(*self);
                crate::edit_text::on_document_changed(*self);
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
            if self.column.with_untracked(|c| c.as_ref().is_some_and(|c| c.page >= count)) {
                self.column.set(None);
            }
            if let Some((page, index)) = self.selected_annot.get_untracked() {
                let still = self
                    .annotations
                    .with_untracked(|list| list.iter().any(|a| a.page == page && a.index == index));
                if !still {
                    self.selected_annot.set(None);
                }
            }
            let anchor = self.select_anchor.get_untracked();
            if let Some(a) = anchor {
                let next = count.checked_sub(1).map(|last| a.min(last));
                if next != Some(a) {
                    self.select_anchor.set(next);
                }
            }
        });
    }

    /// Applies an edit through the engine, then syncs.
    pub fn apply(&self, edit: Edit) -> Result<(), String> {
        let moves = moves_pages(&edit);
        if moves && !matches!(edit, Edit::RotatePages { .. }) {
            // A paragraph being typed is found by its page's number.
            crate::edit_text::commit_open(*self)?;
        }
        crate::font_files::ready();
        let rewrites = crate::font_files::rewrites(&edit);
        let before = self.look.get_untracked();
        let edit = crate::layers::whole(self.id, edit);
        let result = crate::layers::keeping(self.id, |s| s.apply(self.id, edit)).map_err(|e| e.to_string());
        self.sync();
        if !moves {
            crate::pages::looked_like(self.id, before, self.look.get_untracked());
        }
        crate::scripts::report(*self);
        crate::font_files::after(*self, rewrites, result)
    }

    /// Enters the owner (permissions) password of a restricted document,
    /// lifting its restrictions for this session. Not an undoable edit.
    pub fn unlock(&self, password: &str) -> Result<(), String> {
        let result = with_session(|s| s.unlock(self.id, password)).map_err(|e| e.to_string());
        if result.is_ok() {
            self.keep_owner_password(password);
        }
        self.sync();
        result
    }

    /// Keeps the password that lifts the document's restrictions while it is
    /// open, for work done on a copy of it in another thread.
    pub fn keep_owner_password(&self, password: &str) {
        OWNERS.with(|o| o.borrow_mut().insert(self.id, password.to_string()));
    }

    /// The password [`keep_owner_password`](Self::keep_owner_password) kept.
    pub fn owner_password(&self) -> Option<String> {
        OWNERS.with(|o| o.borrow().get(&self.id).cloned())
    }

    /// Reverses the last edit.
    pub fn undo(&self) -> Result<(), String> {
        crate::edit_text::commit_open(*self)?;
        let result =
            crate::layers::keeping(self.id, |s| s.undo(self.id)).map(|_| ()).map_err(|e| e.to_string());
        self.selected_annot.set(None);
        self.sync();
        result
    }

    /// Re-applies the last undone edit.
    pub fn redo(&self) -> Result<(), String> {
        crate::edit_text::commit_open(*self)?;
        let result =
            crate::layers::keeping(self.id, |s| s.redo(self.id)).map(|_| ()).map_err(|e| e.to_string());
        self.selected_annot.set(None);
        self.sync();
        result
    }

    /// Reverts to the last saved version (or the file as opened), clearing
    /// the undo history. Not available for a document with no engine editor
    /// (such as a restricted one).
    pub fn revert(&self) -> Result<(), String> {
        // Brought back after a crash, its beginning is what was brought back.
        if self.path.with_untracked(Option::is_some) && self.stamp().is_none() {
            return Err(
                "This document was restored with its unsaved changes. To go back to the saved file, \
                        close it without saving and open the file again"
                    .to_string(),
            );
        }
        let result = with_session(|s| s.revert(self.id)).map_err(|e| e.to_string());
        self.selected_annot.set(None);
        self.sync();
        if result.is_ok() {
            // Not to be offered again after a crash.
            crate::recovery::forget(self.id);
        }
        result
    }

    /// Saves to `path` (its current file when `None`). An ordinary save
    /// appends the edits to the original bytes, which stay untouched.
    pub fn save(&self, path: Option<&Path>) -> Result<PathBuf, String> {
        let path = match path {
            Some(p) => std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()),
            None => self.path.get_untracked().ok_or("The document has no file yet; use Save As")?,
        };
        let same_file = self.path.get_untracked().as_deref() == Some(path.as_path());
        // A signed document is only ever added to, also in another file: that
        // keeps its signatures valid. One that can't be edited is copied.
        let read_only = self.read_only.with_untracked(Option::is_some);
        let bytes = with_session(|s| {
            let as_is = read_only || s.get(self.id).is_some_and(|d| d.is_signed());
            if same_file || as_is { s.save_bytes(self.id) } else { s.save_full_bytes(self.id) }
        })
        .map_err(|e| e.to_string())?;
        // Before the file there is replaced: what was written must open again.
        with_session(|s| s.check_save(self.id, &bytes)).map_err(|e| e.to_string())?;
        write_atomically(&path, &bytes)?;
        self.set_stamp(FileStamp::of(&path));
        with_session(|s| s.mark_saved(self.id, bytes, Some(path.display().to_string())))
            .map_err(|e| e.to_string())?;
        self.path.set(Some(path.clone()));
        if let Some(name) = path.file_name() {
            self.name.set(name.to_string_lossy().into_owned());
        }
        self.sync();
        crate::recovery::forget(self.id);
        if !same_file {
            let size = std::fs::metadata(&path).map_or(0, |m| m.len());
            crate::home::record_opened(&path, self.page_count(), size);
        }
        crate::covers::remember(*self, &path);
        Ok(path)
    }

    /// Saves engine-signed bytes to `path` and records the signed document:
    /// like a save, with the edit history cleared (signing can't be undone).
    pub fn mark_signed(&self, bytes: Arc<Vec<u8>>, path: &Path) -> Result<(), String> {
        self.set_stamp(FileStamp::of(path));
        with_session(|s| s.mark_signed(self.id, bytes, Some(path.display().to_string())))
            .map_err(|e| e.to_string())?;
        self.path.set(Some(path.to_path_buf()));
        if let Some(name) = path.file_name() {
            self.name.set(name.to_string_lossy().into_owned());
        }
        self.sync();
        crate::recovery::forget(self.id);
        Ok(())
    }

    /// Closes the document and frees its signals.
    pub fn close(&self) {
        crate::recovery::forget(self.id);
        OWNERS.with(|o| o.borrow_mut().remove(&self.id));
        with_session(|s| s.close(self.id));
        crate::layers::forget(self.id);
        crate::pages::forget(self.id);
        crate::find::forget(self.id);
        crate::text::forget(self.id);
        crate::annot::forget(self.id);
        crate::forms::forget(self.id);
        crate::edit_text::forget(self.id);
        crate::measure::forget(self.id);
        crate::ocr::forget(self.id);
        crate::a11y::forget(self.id);
        crate::scripts::forget(self.id);
        crate::sign::forget(self.id);
        crate::viewer::forget(self.id);
        crate::reader::forget(self.id);
        crate::aloud::forget(self.id);
        self.set_stamp(None);
        // Disposal runs after the current update, so views still reading
        // this handle finish first.
        let root = ROOTS.with(|r| r.borrow_mut().remove(&self.id));
        drop(root);
    }

    /// Whether it wasn't closed: only then may its signals be read.
    pub fn is_open(&self) -> bool {
        ROOTS.with(|r| r.borrow().contains_key(&self.id))
    }

    /// Number of pages.
    pub fn page_count(&self) -> usize {
        self.pages.with(|p| p.len())
    }
}

/// The engine state copied into a document's signals by [`Doc::sync`].
struct Snapshot {
    pages: Vec<PageInfo>,
    outline: Vec<Bookmark>,
    info: Vec<(String, String)>,
    description: DescriptionInfo,
    fonts: Vec<FontEntry>,
    advanced: AdvancedInfo,
    security: SecurityInfo,
    dirty: bool,
    undo: Option<String>,
    redo: Option<String>,
    look: usize,
    read_only: Option<String>,
    annotations: Vec<crate::annot::AnnotInfo>,
    forms: Vec<crate::forms::FormFieldInfo>,
    layers: Vec<LayerInfo>,
    layer_order: Vec<LayerRowInfo>,
    attachments: Vec<AttachmentInfo>,
    signatures: Vec<crate::sign::SignatureEntry>,
}

/// One state of a document's pages that has been given an identity.
struct Look {
    /// Held weakly: while this exists, no other state can get its address.
    bytes: std::sync::Weak<Vec<u8>>,
    comments_hidden: bool,
    layers: Vec<(u32, bool)>,
    id: usize,
}

thread_local! {
    /// The states that still exist: asked again, one has the same identity.
    static LOOKS: RefCell<(Vec<Look>, usize)> = const { RefCell::new((Vec::new(), 0)) };
}

/// The cache identity of what the pages currently look like: the displayed
/// bytes and each layer's visibility, so toggling a layer invalidates cached
/// rasters and text even though the file bytes are the same. An identity is
/// never used for a second state.
pub(crate) fn look_value(doc: &Document) -> usize {
    let comments_hidden = doc.comments_hidden();
    let layers: Vec<(u32, bool)> = doc.info.layers.iter().map(|l| (l.id.0, l.visible)).collect();
    LOOKS.with(|looks| {
        let (looks, last) = &mut *looks.borrow_mut();
        looks.retain(|l| l.bytes.strong_count() > 0);
        let known = looks.iter().find(|l| {
            l.bytes.as_ptr() == Arc::as_ptr(&doc.display)
                && l.comments_hidden == comments_hidden
                && l.layers == layers
        });
        if let Some(known) = known {
            return known.id;
        }
        *last += 1;
        looks.push(Look { bytes: Arc::downgrade(&doc.display), comments_hidden, layers, id: *last });
        *last
    })
}

/// Why editing the document is refused, if it is: either the structure could
/// not be read for editing, or its security settings do not allow changes.
fn read_only_reason(doc: &Document) -> Option<String> {
    if let Some(reason) = &doc.read_only_reason {
        return Some(reason.clone());
    }
    let permissions = doc.permissions()?;
    if permissions.owner || (permissions.modify() && permissions.assemble()) {
        None
    } else {
        Some("This document restricts editing".to_string())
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
        .map(|i| Bookmark {
            title: i.title.clone(),
            page: i.page,
            view: i.view,
            action: i.action.clone(),
            open: i.open,
            children: bookmarks(&i.children),
        })
        .collect()
}

/// Whether an edit puts other pages at the pages' numbers, or takes content
/// away that mustn't be seen again.
fn moves_pages(edit: &Edit) -> bool {
    match edit {
        Edit::Batch { edits, .. } => edits.iter().any(moves_pages),
        edit => {
            let name = format!("{edit:?}");
            let name = name.split([' ', '{', '(']).next().unwrap_or_default();
            name.contains("Page") && !name.contains("Bookmark") || name.contains("Redact")
        }
    }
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

/// The pages of `d` as the window knows them.
pub fn page_infos(d: &pdfcraft_engine::Document) -> Vec<PageInfo> {
    let pages = d.info.pages.iter().map(|p| PageInfo {
        width: p.width,
        height: p.height,
        label: p.label.clone(),
        crop: p.crop,
        rotation: p.rotation,
    });
    pages.collect()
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

/// A snapshot of the bytes and settings to render a document's pages outside the UI thread.
/// Uses the displayed bytes (what the page view shows).
pub fn render_source(id: DocId) -> Option<(Arc<Vec<u8>>, pdfcraft_render::RenderConfig)> {
    with_session(|s| {
        let doc = s.get(id)?;
        let bytes = doc.display.clone();
        let config = s.render_config(id)?;
        Some((bytes, config))
    })
}

/// The working bytes and password to plan or search edits for a document off the UI thread.
pub fn working_source(id: DocId) -> Option<(Arc<Vec<u8>>, Option<String>)> {
    with_session(|s| {
        let doc = s.get(id)?;
        Some((doc.bytes.clone(), doc.password.clone()))
    })
}

/// What [`WorkerCopy::open`] says when the password is missing or wrong.
pub const NEEDS_PASSWORD: &str = "This file needs its password";

/// A document as it is now, to open again in a worker thread's own session:
/// its working bytes and what the session adds to how it prints.
#[derive(Clone)]
pub struct WorkerCopy {
    bytes: Arc<Vec<u8>>,
    password: Option<String>,
    /// Which layers are shown, by index.
    layers: Vec<bool>,
    /// Signature marks print their verdict, which depends on these.
    trusted: Vec<pdfcraft_engine::sign::Certificate>,
}

/// A session to work on a copy or another file in the background. The scripts
/// in it stay off: nothing there is being filled in, and a file that is only
/// read must not run any.
pub fn worker_session() -> Session {
    let mut session = Session::new();
    session.set_javascript(false);
    session
}

impl WorkerCopy {
    pub fn of(id: DocId) -> Result<WorkerCopy, String> {
        with_session(|s| {
            let doc = s.get(id)?;
            Some(WorkerCopy {
                bytes: doc.bytes.clone(),
                password: doc.password.clone(),
                layers: doc.info.layers.iter().map(|l| l.visible).collect(),
                trusted: s.trusted_certificates().to_vec(),
            })
        })
        .ok_or_else(|| "The document is no longer open".to_string())
    }

    /// Whether both are the same state of a document.
    pub fn same_content(&self, other: &WorkerCopy) -> bool {
        Arc::ptr_eq(&self.bytes, &other.bytes) && self.layers == other.layers
    }

    /// A file that isn't open.
    pub fn of_file(path: &Path, password: Option<String>) -> Result<WorkerCopy, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
        Ok(WorkerCopy { bytes: Arc::new(bytes), password, layers: Vec::new(), trusted: Vec::new() })
    }

    /// Opens the copy. Slow for a large document: call it off the UI thread.
    pub fn open(self) -> Result<(Session, DocId), String> {
        let mut session = worker_session();
        if !self.trusted.is_empty() {
            session.set_trusted_certificates(self.trusted);
        }
        let id = session
            .open("document.pdf".to_string(), None, self.bytes, self.password.as_deref())
            .map_err(|e| match e {
                OpenError::NeedsPassword | OpenError::WrongPassword => NEEDS_PASSWORD.to_string(),
                e => format!("Couldn't read the document: {e}"),
            })?;
        for (layer, visible) in self.layers.into_iter().enumerate() {
            session.set_layer_visible(id, layer, visible);
        }
        Ok((session, id))
    }
}

/// Asks for files to use in `doc`: none if it was closed while the picker was
/// open, as its signals are gone then.
pub async fn ask_open(doc: Doc, options: ripplet::dialogs::OpenDialog) -> Option<Vec<PathBuf>> {
    let paths = ripplet::dialogs::open(options).await?;
    still_open(doc).then_some(paths)
}

/// Asks where to save something of `doc`: nowhere if it was closed while the
/// picker was open.
pub async fn ask_save(doc: Doc, folder: impl AsRef<Path>, name: &str) -> Option<PathBuf> {
    let path = ripplet::dialogs::save(folder, Some(name)).await?;
    still_open(doc).then_some(path)
}

pub fn still_open(doc: Doc) -> bool {
    let open = with_document(doc.id, |_| ()).is_some();
    if !open {
        ripplet::toast::error("The document was closed in the meantime");
    }
    open
}

/// Closes a dialog when the document it is about (`of`) is no longer the one
/// in front: left open, it would change another document, or one that is gone.
/// Set what it is about before opening it.
pub fn close_with_document(ws: Workspace, open: Signal<bool>, of: impl Fn() -> Option<DocId> + 'static) {
    ripplet::close_when(open, move || of().is_some_and(|id| Some(id) != ws.active.get()));
}

/// An error when `id` was edited or closed since `bytes` were its working
/// bytes: results worked out from them no longer fit it.
pub fn ensure_unchanged(id: DocId, bytes: &Arc<Vec<u8>>) -> Result<(), String> {
    match working_source(id) {
        Some((now, _)) if Arc::ptr_eq(&now, bytes) => Ok(()),
        Some(_) => Err("The document changed in the meantime; try again".to_string()),
        None => Err("The document is no longer open".to_string()),
    }
}

/// Parses a page range string: `all`, `even`, `odd`, comma-separated page
/// labels, numbers and inclusive ranges (`1-3, 5`), returning sorted, unique
/// 0-based pages. As in the page box, a label comes before a number, and
/// `(3)` is always the third page.
pub fn parse_page_range_text(pages: &[PageInfo], text: &str) -> Result<Vec<usize>, String> {
    let mut out = parse_page_list(pages, text)?;
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// [`parse_page_range_text`], but in the order written, and as often: `3, 1`
/// prints the third page first.
pub fn parse_page_list(pages: &[PageInfo], text: &str) -> Result<Vec<usize>, String> {
    let n = pages.len();
    if n == 0 {
        return Err("The document has no pages".to_string());
    }
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok((0..n).collect());
    }
    if trimmed.eq_ignore_ascii_case("even") {
        return Ok((0..n).filter(|&i| (i + 1) % 2 == 0).collect());
    }
    if trimmed.eq_ignore_ascii_case("odd") {
        return Ok((0..n).filter(|&i| (i + 1) % 2 == 1).collect());
    }
    let labels: Vec<String> = (0..n).map(|i| page_label(pages, i)).collect();
    let end = |raw: &str| match raw.trim() {
        t if t.eq_ignore_ascii_case("first") => "(1)".to_string(),
        t if t.eq_ignore_ascii_case("last") => format!("({n})"),
        t => t.to_string(),
    };
    let tokens = trimmed.split([',', ';']).map(|token| match token.split_once('-') {
        Some((from, to)) if !labels.iter().any(|l| l == token.trim()) => format!("{}-{}", end(from), end(to)),
        _ => end(token),
    });
    let range = tokens.collect::<Vec<_>>().join(",");
    let subset = pdfcraft_engine::print::Subset::All;
    let out = pdfcraft_engine::print::select_pages(n, Some(&range), &labels, subset, false)
        .map_err(|e| e.to_string())?;
    if out.is_empty() {
        return Err("Select at least one page".to_string());
    }
    Ok(out)
}

/// `chosen` as text for a page range field, which [`parse_page_range_text`]
/// reads as the same pages.
pub fn page_range_text(pages: &[PageInfo], chosen: &[usize]) -> String {
    let name = |i: usize| {
        let label = page_label(pages, i);
        let first = (0..pages.len()).find(|&p| page_label(pages, p) == label);
        let plain = !label.contains(['-', ',', ';', '(', ')']) && label.trim() == label;
        let word = ["all", "even", "odd", "first", "last"].iter().any(|w| label.eq_ignore_ascii_case(w));
        if first == Some(i) && plain && !word { label } else { format!("({})", i + 1) }
    };
    let mut sorted = chosen.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let runs = sorted.chunk_by(|a, b| a + 1 == *b).map(|run| match run {
        [one] => name(*one),
        _ => format!("{}-{}", name(run[0]), name(run[run.len() - 1])),
    });
    runs.collect::<Vec<_>>().join(", ")
}

/// Parses a page selection from automation JSON: a number, a page label string,
/// a range string, or an array of numbers/labels, returning sorted unique pages.
pub fn parse_page_selection(
    pages: &[PageInfo],
    current: usize,
    value: &serde_json::Value,
) -> Result<Vec<usize>, String> {
    match value {
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_page(pages, current, item)?);
            }
            out.sort_unstable();
            out.dedup();
            if out.is_empty() {
                return Err("Select at least one page".to_string());
            }
            Ok(out)
        }
        serde_json::Value::String(text) => parse_page_range_text(pages, text),
        serde_json::Value::Number(_) => Ok(vec![resolve_page(pages, current, value)?]),
        _ => Err("pages must be a page number, a range string or an array of pages".to_string()),
    }
}

/// Replaces `path` with `bytes` so that, whatever happens (a crash, a full
/// disk, a power cut), the file afterwards is either the old one or the new
/// one, never a mix. This is PdfCraft's writer (`craft-atomic`): the bytes go
/// to a file beside the target that is flushed to disk before it is renamed
/// over the target, and the folder is flushed after. It follows a symlink to
/// the file it points at, keeps an existing file's permissions (and Windows
/// attributes), writes a replacement owner-only until its bytes are in,
/// retries the rename while Windows briefly locks the file (antivirus,
/// indexers, sync clients), and on any error removes its temporary file and
/// leaves the target untouched.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    craft_atomic::atomic_write(path, bytes).map_err(|e| format!("Couldn't save {}: {e}", path.display()))
}

/// Applies what is still being typed into `doc` (an open paragraph, comment or
/// form field), so saving, closing or printing doesn't miss it.
pub fn commit_open_edits(doc: Doc) -> Result<(), String> {
    crate::edit_text::commit_open(doc)?;
    crate::fillsign::commit_text(doc)?;
    crate::annot::commit_open(doc)?;
    crate::forms::commit_open(doc)
}

/// What [`commit_open_edits`] would do to `doc`, without doing it.
pub fn draft_edit(doc: Doc) -> Option<Edit> {
    crate::edit_text::draft_edit(doc)
        .or_else(|| crate::fillsign::draft_edit(doc))
        .or_else(|| crate::annot::draft_edit(doc))
        .or_else(|| crate::forms::draft_edit(doc))
}

/// Whether something typed into `doc` hasn't been applied yet (tracked).
pub fn has_open_edits(doc: Doc) -> bool {
    crate::edit_text::has_open_edit(doc)
        || crate::fillsign::has_open_text(doc)
        || crate::annot::has_open_text(doc)
        || crate::forms::has_open_edit(doc)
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

    /// The document this file is open as.
    pub fn opened(&self, path: &Path) -> Option<Doc> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let same = |p: PathBuf| p.canonicalize().unwrap_or(p) == canonical;
        self.docs.with_untracked(|d| d.iter().find(|d| d.path.get_untracked().is_some_and(same)).copied())
    }

    /// Opens a file, or shows it if it's already open.
    pub fn open_path(&self, path: &Path) -> Result<Doc, String> {
        self.open_path_with_password(path, None).map_err(|e| e.message(path))
    }

    /// Opens a file (with an optional password), or shows it if it's already
    /// open. Password failures stay distinguishable for the password prompt.
    pub fn open_path_with_password(&self, path: &Path, password: Option<&str>) -> Result<Doc, OpenFailure> {
        if let Some(doc) = self.opened(path) {
            self.active.set(Some(doc.id));
            crate::home::record_opened(
                path,
                doc.pages.with_untracked(|p| p.len()),
                std::fs::metadata(path).map_or(0, |m| m.len()),
            );
            return Ok(doc);
        }
        Ok(self.show(Doc::open_with_password(path, password)?, path))
    }

    /// Shows a file read in the background, or the document it is open as by now.
    pub fn show_read(&self, file: ReadFile) -> Doc {
        let path = file.path.clone();
        if let Some(doc) = self.opened(&path) {
            self.active.set(Some(doc.id));
            return doc;
        }
        self.show(Doc::open_read(file), &path)
    }

    fn show(&self, doc: Doc, path: &Path) -> Doc {
        crate::reading::resume(doc, path);
        self.add(doc);
        crate::home::record_opened(
            path,
            doc.pages.with_untracked(|p| p.len()),
            std::fs::metadata(path).map_or(0, |m| m.len()),
        );
        crate::covers::remember(doc, path);
        doc
    }

    /// Closes a document and shows its neighbour.
    pub fn close(&self, id: DocId) {
        let docs = self.docs.get_untracked();
        let Some(i) = docs.iter().position(|d| d.id == id) else { return };
        let doc = docs[i];
        crate::reading::note(doc);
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
