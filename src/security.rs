//! Passwords, permissions and document security: the password prompt on
//! open, the owner-password unlock prompt, the restricted-document notice
//! bar, and the protection/unlock helpers commands use.
//!
//! A document opened with a user password keeps its restrictions until the
//! owner (permissions) password is entered through [`Session::unlock`].
//! Every password entry is masked, and a wrong password leaves the prompt
//! open with an error so it can be retried.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use pdfcraft_engine::{Algorithm, Changes, DocId, Document, Edit, Printing, Protection};
use ripplet::command::Args;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, OpenFailure, ReadFile, Workspace};
use crate::view::use_theme;

/// One permission bit of the opening password, as Document Properties shows
/// it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PermissionsInfo {
    pub printing: bool,
    pub printing_high_quality: bool,
    pub modification: bool,
    pub assembly: bool,
    pub copying: bool,
    pub accessibility: bool,
    pub annotation: bool,
    pub form_filling: bool,
    pub page_extraction: bool,
}

impl PermissionsInfo {
    fn all() -> Self {
        Self {
            printing: true,
            printing_high_quality: true,
            modification: true,
            assembly: true,
            copying: true,
            accessibility: true,
            annotation: true,
            form_filling: true,
            page_extraction: true,
        }
    }

    fn all_allowed(&self) -> bool {
        self.printing
            && self.printing_high_quality
            && self.modification
            && self.assembly
            && self.copying
            && self.accessibility
            && self.annotation
            && self.form_filling
            && self.page_extraction
    }

    /// The permissions as automation JSON.
    pub fn json(&self) -> Value {
        json!({
            "printing": self.printing,
            "printing_high_quality": self.printing_high_quality,
            "modification": self.modification,
            "modify": self.modification,
            "assembly": self.assembly,
            "copying": self.copying,
            "copy": self.copying,
            "accessibility": self.accessibility,
            "annotation": self.annotation,
            "annotate": self.annotation,
            "form_filling": self.form_filling,
            "fill_forms": self.form_filling,
            "page_extraction": self.page_extraction,
            "extract_pages": self.page_extraction,
        })
    }
}

/// A document's security as Document Properties ▸ Security shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SecurityInfo {
    pub encrypted: bool,
    pub method: Option<String>,
    /// "owner", "user", "none", "pending", "unknown" or "unencrypted".
    pub opened_with: String,
    pub owner: bool,
    pub pending: bool,
    pub permissions: PermissionsInfo,
    pub can_unlock: bool,
    pub allows_security_change: bool,
    pub restricted: bool,
}

impl SecurityInfo {
    /// Reads the security state from the live document.
    pub fn read(doc: &Document) -> Self {
        let summary = doc.security_summary();
        let encrypted = doc.info.encrypted || summary.is_some();
        let (method, owner, pending, permissions, opened_with) = match summary {
            Some(summary) => {
                let p = summary.permissions;
                let permissions = PermissionsInfo {
                    printing: p.print(),
                    printing_high_quality: p.print_high_quality(),
                    modification: p.modify(),
                    assembly: p.assemble(),
                    copying: p.copy(),
                    accessibility: p.extract_for_accessibility(),
                    annotation: p.annotate(),
                    form_filling: p.fill_forms(),
                    page_extraction: p.extract_pages(),
                };
                let opened_with = if summary.pending {
                    "pending"
                } else if summary.owner {
                    "owner"
                } else if doc.password.is_some() {
                    "user"
                } else {
                    "none"
                };
                (Some(summary.method), summary.owner, summary.pending, permissions, opened_with.to_string())
            }
            None if encrypted => (None, false, false, PermissionsInfo::default(), "unknown".to_string()),
            None => (None, false, false, PermissionsInfo::all(), "unencrypted".to_string()),
        };
        // Not by protection that was just added: that is for others.
        let restricted = encrypted && !owner && !pending && !permissions.all_allowed();
        Self {
            encrypted,
            method,
            opened_with,
            owner,
            pending,
            permissions,
            can_unlock: doc.can_unlock(),
            allows_security_change: doc.allows_security_change(),
            restricted,
        }
    }

    /// The human label for which password opened the document.
    pub fn opened_with_label(&self) -> &'static str {
        match self.opened_with.as_str() {
            "owner" => "Owner password (no restrictions apply)",
            "user" => "User password",
            "none" => "Opened without a password (restricted)",
            "pending" => "Protection applied in this session; written on save",
            "unknown" => "Unknown",
            _ => "Not encrypted",
        }
    }

    /// "none", "low" or "high", as automation clients name printing.
    pub fn printing_label(&self) -> &'static str {
        if !self.permissions.printing {
            "none"
        } else if self.permissions.printing_high_quality {
            "high"
        } else {
            "low"
        }
    }

    /// The security state as automation JSON.
    pub fn json(&self) -> Value {
        let p = &self.permissions;
        json!({
            "protected": self.encrypted,
            "encrypted": self.encrypted,
            "method": self.method,
            "encryption": self.method,
            "encryption_method": self.method,
            "opened_with": self.opened_with,
            "opened_with_label": self.opened_with_label(),
            "owner": self.owner,
            "opened_as_owner": self.owner,
            "pending": self.pending,
            "restricted": self.restricted,
            "can_unlock": self.can_unlock,
            "allows_security_change": self.allows_security_change,
            "security_method": if self.encrypted { "Password security" } else { "No security" },
            "printing": self.printing_label(),
            "modify": p.modification,
            "assemble": p.assembly,
            "extract_pages": p.page_extraction,
            "copy": p.copying,
            "annotate": p.annotation,
            "fill_forms": p.form_filling,
            "accessibility": p.accessibility,
            "permissions": p.json(),
        })
    }
}

/// Whether the document restricts any permission, as the notice bar shows.
/// `read_only` is the document's edit-restriction reason, if any.
pub fn restriction_notice(security: &SecurityInfo, read_only: Option<&str>) -> Option<String> {
    if !security.restricted {
        return read_only.map(|reason| {
            if reason.starts_with("This document") {
                reason.to_string()
            } else {
                format!("This document is read-only: {reason}")
            }
        });
    }
    let editing = !security.permissions.modification || !security.permissions.assembly;
    let printing = !security.permissions.printing;
    let copying = !security.permissions.copying;
    let text = match (editing, printing) {
        (true, true) => "This document restricts editing/printing",
        (true, false) => "This document restricts editing",
        (false, true) => "This document restricts printing",
        (false, false) if copying => "This document restricts copying",
        (false, false) => "This document restricts some actions",
    };
    Some(text.to_string())
}

/// The restricted-document notice bar, shown under the document tabs.
pub fn notice_bar(ws: Workspace) -> AnyElement {
    let t = use_theme();
    let Some(doc) = ws.doc() else { return div().into_any_element() };
    let security = doc.security.get();
    let read_only = doc.read_only.get();
    let Some(text) = restriction_notice(&security, read_only.as_deref()) else {
        return div().into_any_element();
    };
    let can_unlock = security.can_unlock;
    let mut bar = div()
        .id("security-notice")
        .debug_selector(|| "security-notice".into())
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .bg(t.accent.opacity(0.12))
        .border_b_1()
        .border_color(t.border)
        .text_size(t.scaled(12.))
        .text_color(t.text)
        .child(div().text_color(t.accent).child(icon(Icon::Lock).size(px(13.))))
        .child(div().flex_1().child(text));
    if can_unlock {
        bar = bar.child(
            button("notice-unlock", "Unlock…", Variant::Ghost)
                .on_click(|_, _, _| command::trigger("protect.unlock", Args::new())),
        );
    }
    bar = bar.child(button("notice-security", "Security…", Variant::Ghost).on_click(|_, _, _| {
        command::trigger("document.properties", Args::new().with("tab", "security"));
    }));
    bar.into_any_element()
}

// ===========================================================================
// Opening files with passwords
// ===========================================================================

/// Files up to this many bytes are opened at once.
const READ_AT_ONCE: u64 = 4 << 20;

/// Opens `path`, showing the password prompt when the file needs a password.
/// A large file is read in the background, so that the window goes on working.
pub fn open_path(ws: Workspace, path: &Path) {
    if !is_large(path) || ws.opened(path).is_some() {
        return open_path_now(ws, path);
    }
    let path = path.to_path_buf();
    // Asked for twice, it is still read once.
    if !READING.with(|r| r.borrow_mut().insert(path.clone())) {
        return;
    }
    let context = crate::doc::with_session(|s| s.open_context());
    let of = path.clone();
    let done = channel(move |read: Result<ReadFile, OpenFailure>| {
        READING.with(|r| r.borrow_mut().remove(&of));
        opened(ws, &of, read.map(|file| _ = ws.show_read(file)));
    });
    let from = path.clone();
    let reader = std::thread::Builder::new().name("quire-open".into()).spawn(move || {
        done.send(ReadFile::read(&context, &from, None));
    });
    if reader.is_err() {
        READING.with(|r| r.borrow_mut().remove(&path));
        open_path_now(ws, &path);
    }
}

type Reading = std::thread::JoinHandle<Result<ReadFile, OpenFailure>>;

thread_local! {
    /// Files being read before there is a window to show them in.
    static AHEAD: RefCell<HashMap<PathBuf, Reading>> = RefCell::default();
}

/// Starts to read the files Quire was launched with, while the window opens.
pub fn read_ahead(files: &[PathBuf]) {
    let context = crate::doc::with_session(|s| s.open_context());
    for path in files {
        let (context, from) = (context.clone(), path.clone());
        let read = move || ReadFile::read(&context, &from, None);
        if let Ok(reader) = std::thread::Builder::new().name("quire-open".into()).spawn(read) {
            AHEAD.with(|a| a.borrow_mut().insert(path.clone(), reader));
        }
    }
}

/// Opens `path` before going on, for what needs the document next.
pub fn open_path_now(ws: Workspace, path: &Path) {
    let ahead = AHEAD.with(|a| a.borrow_mut().remove(path));
    if let Some(read) = ahead.and_then(|reader| reader.join().ok()) {
        return opened(ws, path, read.map(|file| _ = ws.show_read(file)));
    }
    opened(ws, path, ws.open_path_with_password(path, None).map(|_| ()));
}

/// Whether a file takes long enough to read that the window shouldn't wait.
pub fn is_large(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() > READ_AT_ONCE)
}

/// Asks for the password of a file that needs one, and says why another
/// couldn't be opened.
fn opened(ws: Workspace, path: &Path, result: Result<(), OpenFailure>) {
    match result {
        Ok(()) => {}
        Err(OpenFailure::NeedsPassword | OpenFailure::WrongPassword) => {
            prompt_open(ws, path.to_path_buf());
        }
        Err(OpenFailure::Other(e)) => {
            toast::error(e);
        }
    }
}

// ===========================================================================
// Password prompt
// ===========================================================================

/// What to run after the owner password unlocks a restricted document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlockThen {
    /// Open the Protect Using Password dialog.
    Protect,
    /// Remove the document's security.
    Remove,
}

/// What confirming the password prompt does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptKind {
    /// Open a protected file.
    OpenFile,
    /// Enter the owner password of an open document to lift its restrictions.
    Unlock(DocId, Option<UnlockThen>),
    /// Restore protected documents after a crash.
    Recover,
}

#[derive(Clone, Copy)]
struct PasswordPrompt {
    open: Signal<bool>,
    kind: Signal<Option<PromptKind>>,
    path: Signal<String>,
    hint: Signal<String>,
    password: Signal<String>,
    error: Signal<String>,
    confirm_label: Signal<String>,
}

thread_local! {
    static PROMPT: RefCell<Option<PasswordPrompt>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
    /// Files being read in the background.
    static READING: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    /// Protected files waiting for their password, oldest first.
    static PENDING: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// Creates the password prompt's signals and remembers the workspace. Call
/// once in the app's setup, before opening any files.
pub fn init(ws: Workspace) {
    WORKSPACE.with(|w| *w.borrow_mut() = Some(ws));
    PROMPT.with(|slot| {
        *slot.borrow_mut() = Some(PasswordPrompt {
            open: signal(false),
            kind: signal(None),
            path: signal(String::new()),
            hint: signal(String::new()),
            password: signal(String::new()),
            error: signal(String::new()),
            confirm_label: signal("Open".to_string()),
        });
    });
    // However it is dismissed (Cancel, Escape, a click beside it), the files
    // still waiting are dropped with it, and so is what was typed.
    if let Some(prompt) = prompt() {
        effect(move || {
            if !prompt.open.get() {
                untrack(|| {
                    cancel_password();
                    // What wasn't restored is still on offer.
                    if prompt.kind.get_untracked() == Some(PromptKind::Recover) {
                        prompt.kind.set(None);
                        crate::recovery::offer();
                    }
                });
            }
        });
    }
    let dialog = ProtectDialog {
        open: signal(false),
        viewing: signal(true),
        password: signal(String::new()),
        confirm: signal(String::new()),
        advanced: signal(false),
        both: signal(false),
        second: signal(String::new()),
        second_confirm: signal(String::new()),
        algorithm: signal(Algorithm::Aes256),
        encrypt_metadata: signal(true),
        printing: signal(Printing::High),
        changes: signal(Changes::None),
        copy: signal(false),
        accessibility: signal(true),
        error: signal(String::new()),
    };
    PROTECT_DIALOG.with(|slot| *slot.borrow_mut() = Some(dialog));
    // Escape and a click beside it forget the passwords typed there too.
    effect(move || {
        if !dialog.open.get() {
            close_protect(dialog);
        }
    });
}

fn prompt() -> Option<PasswordPrompt> {
    PROMPT.with(|slot| *slot.borrow())
}

fn workspace() -> Option<Workspace> {
    WORKSPACE.with(|w| *w.borrow())
}

/// Queues `path` for the password prompt and shows it when the prompt is free.
pub fn prompt_open(ws: Workspace, path: PathBuf) {
    WORKSPACE.with(|w| *w.borrow_mut() = Some(ws));
    PENDING.with(|queue| queue.borrow_mut().push(path));
    let already_open = prompt().is_some_and(|prompt| prompt.open.get_untracked());
    if !already_open {
        show_next();
    }
}

/// The file the prompt is asking about.
#[cfg(test)]
pub fn prompt_path() -> PathBuf {
    PathBuf::from(prompt().unwrap().path.get_untracked())
}

fn show_next() {
    let path = PENDING.with(|queue| {
        let mut queue = queue.borrow_mut();
        if queue.is_empty() { None } else { Some(queue.remove(0)) }
    });
    let Some(path) = path else { return };
    let Some(prompt) = prompt() else { return };
    let name =
        path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    prompt.kind.set(Some(PromptKind::OpenFile));
    prompt.path.set(path.display().to_string());
    prompt.hint.set(format!(
        "{name} needs a password to open. Enter the owner password to open it with all restrictions lifted."
    ));
    prompt.confirm_label.set("Open".to_string());
    prompt.password.set(String::new());
    prompt.error.set(String::new());
    prompt.open.set(true);
}

/// Shows the owner-password prompt for an open restricted document.
pub fn prompt_unlock(doc: Doc) {
    prompt_unlock_then(doc, None);
}

/// Shows the owner-password prompt for an open restricted document, and runs
/// `then` once the password is accepted.
pub fn prompt_unlock_then(doc: Doc, then: Option<UnlockThen>) {
    let Some(prompt) = prompt() else { return };
    let name = doc.name.get_untracked();
    prompt.kind.set(Some(PromptKind::Unlock(doc.id, then)));
    prompt.path.set(name.clone());
    prompt.hint.set(format!(
        "Enter the owner (permissions) password for {name} to lift its editing and printing restrictions."
    ));
    prompt.confirm_label.set("Unlock".to_string());
    prompt.password.set(String::new());
    prompt.error.set(String::new());
    prompt.open.set(true);
}

fn cancel_password() {
    let Some(prompt) = prompt() else { return };
    PENDING.with(|queue| queue.borrow_mut().clear());
    prompt.password.set(String::new());
    prompt.error.set(String::new());
    prompt.open.set(false);
}

fn confirm_password() {
    let Some(prompt) = prompt() else { return };
    let password = prompt.password.get_untracked();
    if password.is_empty() {
        prompt.error.set("Enter a password.".to_string());
        return;
    }
    let Some(kind) = prompt.kind.get_untracked() else { return };
    match kind {
        PromptKind::OpenFile => confirm_open(prompt, &password),
        PromptKind::Unlock(id, then) => confirm_unlock(prompt, id, then, &password),
        PromptKind::Recover => confirm_recovered(prompt, &password),
    }
}

/// Asks for the password of `count` documents a crash left behind.
pub fn prompt_recovered(count: u64) {
    let Some(prompt) = prompt() else { return };
    prompt.kind.set(Some(PromptKind::Recover));
    prompt.path.set(String::new());
    prompt.hint.set(match count {
        1 => "A document to restore is protected. Enter its password.".to_string(),
        n => format!("{n} documents to restore are protected. Enter the password of one of them."),
    });
    prompt.confirm_label.set("Restore".to_string());
    prompt.password.set(String::new());
    prompt.error.set(String::new());
    prompt.open.set(true);
}

fn confirm_recovered(prompt: PasswordPrompt, password: &str) {
    let Some(ws) = workspace() else { return };
    let result = crate::recovery::restore(ws, Some(password));
    let number = |key: &str| result.as_ref().ok().and_then(|v| v[key].as_u64()).unwrap_or(0);
    let (restored, locked) = (number("count"), number("locked"));
    if let Err(e) = &result {
        prompt.error.set(e.clone());
    } else if restored == 0 && locked > 0 {
        prompt.password.set(String::new());
        prompt.error.set("Incorrect password. Try again.".to_string());
    } else if locked > 0 {
        prompt_recovered(locked);
    } else {
        accepted(prompt);
    }
}

/// The password was right: closes the prompt, or goes on to the next file
/// waiting for one.
fn accepted(prompt: PasswordPrompt) {
    batch(|| {
        prompt.password.set(String::new());
        prompt.error.set(String::new());
        prompt.open.set(false);
        show_next();
    });
}

fn confirm_open(prompt: PasswordPrompt, password: &str) {
    let Some(ws) = workspace() else { return };
    let path = PathBuf::from(prompt.path.get_untracked());
    match ws.open_path_with_password(&path, Some(password)) {
        Ok(_) => {
            accepted(prompt);
        }
        Err(OpenFailure::WrongPassword | OpenFailure::NeedsPassword) => {
            prompt.password.set(String::new());
            prompt.error.set("Incorrect password. Try again.".to_string());
        }
        Err(OpenFailure::Other(e)) => {
            prompt.password.set(String::new());
            prompt.error.set(e.clone());
            toast::error(e);
        }
    }
}

fn confirm_unlock(prompt: PasswordPrompt, id: DocId, then: Option<UnlockThen>, password: &str) {
    let Some(ws) = workspace() else { return };
    let Some(doc) = ws.docs.get_untracked().into_iter().find(|d| d.id == id) else {
        cancel_password();
        return;
    };
    let open_password_entered = crate::doc::with_document(id, |d| d.password.as_deref() == Some(password));
    match doc.unlock(password) {
        Ok(()) => {
            accepted(prompt);
            toast::success("Restrictions lifted");
            match then {
                Some(UnlockThen::Protect) => {
                    command::trigger("protect.password", Args::new());
                }
                Some(UnlockThen::Remove) => {
                    command::trigger("protect.remove", Args::new());
                }
                None => {}
            }
        }
        Err(e) if e == "the password is incorrect" => {
            prompt.password.set(String::new());
            prompt.error.set(
                if open_password_entered == Some(true) {
                    "That is the document's open password. Enter its owner (permissions) password."
                } else {
                    "Incorrect password. Try again."
                }
                .to_string(),
            );
        }
        Err(e) => {
            prompt.password.set(String::new());
            prompt.error.set(e);
        }
    }
}

/// The app-wide password prompt modal, shown while it is open.
pub fn dialog() -> AnyElement {
    let Some(prompt) = prompt() else { return div().into_any_element() };
    let title = match prompt.kind.get() {
        Some(PromptKind::Unlock(..)) => "Owner Password",
        _ => "Password Required",
    };
    crate::view::dialog(prompt.open, title, move || password_body(prompt)).into_any_element()
}

fn password_body(prompt: PasswordPrompt) -> impl IntoElement {
    let t = use_theme();
    let hint = prompt.hint.get();
    let error = prompt.error.get();
    let label = prompt.confirm_label.get();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(hint))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(13.)).text_color(t.danger).child(error))
        })
        .child(
            text_input(prompt.password)
                .key("password-input")
                .password()
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Password")
                .on_submit(move |_| confirm_password()),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("password-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| cancel_password()),
                )
                .child(
                    button("password-ok", label, Variant::Primary)
                        .on_click(move |_, _, _| confirm_password()),
                ),
        )
}

// ===========================================================================
// Protect Using Password dialog
// ===========================================================================

/// The protect dialog's signals while open.
#[derive(Clone, Copy)]
struct ProtectDialog {
    open: Signal<bool>,
    viewing: Signal<bool>,
    password: Signal<String>,
    confirm: Signal<String>,
    advanced: Signal<bool>,
    both: Signal<bool>,
    second: Signal<String>,
    second_confirm: Signal<String>,
    algorithm: Signal<Algorithm>,
    encrypt_metadata: Signal<bool>,
    printing: Signal<Printing>,
    changes: Signal<Changes>,
    copy: Signal<bool>,
    accessibility: Signal<bool>,
    error: Signal<String>,
}

thread_local! {
    static PROTECT_DIALOG: RefCell<Option<ProtectDialog>> = const { RefCell::new(None) };
    static PROTECT_DOC: RefCell<Option<Doc>> = const { RefCell::new(None) };
}

fn protect_dialog() -> Option<ProtectDialog> {
    PROTECT_DIALOG.with(|slot| *slot.borrow())
}

/// Opens Protect Using Password for `doc` with empty fields.
pub fn open_protect(doc: Doc) {
    PROTECT_DOC.with(|d| *d.borrow_mut() = Some(doc));
    let Some(dialog) = protect_dialog() else { return };
    untrack(|| {
        dialog.viewing.set(true);
        dialog.password.set(String::new());
        dialog.confirm.set(String::new());
        dialog.advanced.set(false);
        dialog.both.set(false);
        dialog.second.set(String::new());
        dialog.second_confirm.set(String::new());
        dialog.algorithm.set(Algorithm::Aes256);
        dialog.encrypt_metadata.set(true);
        dialog.printing.set(Printing::High);
        dialog.changes.set(Changes::None);
        dialog.copy.set(false);
        dialog.accessibility.set(true);
        dialog.error.set(String::new());
    });
    dialog.open.set(true);
}

/// Closes the protect dialog when the active document changes or closes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(dialog) = protect_dialog() else { return };
        if dialog.open.get_untracked()
            && PROTECT_DOC.with(|d| d.borrow().is_some_and(|doc| Some(doc.id) != active))
        {
            close_protect(dialog);
        }
    });
}

fn close_protect(dialog: ProtectDialog) {
    PROTECT_DOC.with(|d| *d.borrow_mut() = None);
    untrack(|| {
        dialog.open.set(false);
        dialog.password.set(String::new());
        dialog.confirm.set(String::new());
        dialog.second.set(String::new());
        dialog.second_confirm.set(String::new());
        dialog.error.set(String::new());
    });
}

/// Why Apply is disabled, if it is.
fn protect_problem(dialog: ProtectDialog) -> Option<String> {
    let viewing = dialog.viewing.get_untracked();
    let password = dialog.password.get_untracked();
    let confirm = dialog.confirm.get_untracked();
    let both = dialog.both.get_untracked();
    let second = dialog.second.get_untracked();
    let second_confirm = dialog.second_confirm.get_untracked();
    let algorithm = dialog.algorithm.get_untracked();
    let ascii_only =
        |pw: &str| algorithm != Algorithm::Aes256 && !pw.chars().all(|c| (' '..='~').contains(&c));
    if password.is_empty() {
        Some("Type a password.".to_string())
    } else if password != confirm {
        Some("The passwords don't match.".to_string())
    } else if ascii_only(&password) || (both && ascii_only(&second)) {
        Some("This compatibility level supports only plain ASCII passwords.".to_string())
    } else if both && second.is_empty() {
        Some(
            if viewing { "Type a permissions password." } else { "Type a document open password." }
                .to_string(),
        )
    } else if both && second != second_confirm {
        Some(
            if viewing {
                "The permissions passwords don't match."
            } else {
                "The document open passwords don't match."
            }
            .to_string(),
        )
    } else if both && second == password {
        Some("The document open password and the permissions password must be different.".to_string())
    } else {
        None
    }
}

fn confirm_protect(dialog: ProtectDialog) {
    if let Some(problem) = protect_problem(dialog) {
        dialog.error.set(problem);
        return;
    }
    let Some(doc) = PROTECT_DOC.with(|d| *d.borrow()) else {
        close_protect(dialog);
        return;
    };
    let viewing = dialog.viewing.get_untracked();
    let both = dialog.both.get_untracked();
    let password = dialog.password.get_untracked();
    let second = dialog.second.get_untracked();
    let (open_password, permissions_password) = match (viewing, both) {
        (true, false) => (Some(password), None),
        (false, false) => (None, Some(password)),
        (true, true) => (Some(password), Some(second)),
        (false, true) => (Some(second), Some(password)),
    };
    let algorithm = dialog.algorithm.get_untracked();
    let restrictions_apply = !viewing || both;
    let mut protection = Protection {
        open_password,
        permissions_password,
        algorithm,
        encrypt_metadata: dialog.encrypt_metadata.get_untracked(),
        printing: dialog.printing.get_untracked(),
        changes: dialog.changes.get_untracked(),
        copy: dialog.copy.get_untracked(),
        accessibility: dialog.accessibility.get_untracked(),
    };
    let rc4 = matches!(algorithm, Algorithm::Rc4_40 | Algorithm::Rc4_128);
    if rc4 {
        protection.encrypt_metadata = true;
    }
    if !restrictions_apply {
        protection.printing = Printing::High;
        protection.changes = Changes::None;
        protection.copy = false;
        protection.accessibility = true;
    }
    let no_low = algorithm == Algorithm::Rc4_40 && protection.printing == Printing::Low;
    if no_low {
        protection.printing = Printing::None;
    }
    let owner = protection.permissions_password.clone();
    match doc.apply(Edit::Protect(protection)) {
        Ok(()) => {
            close_protect(dialog);
            if let Some(owner) = owner {
                doc.keep_owner_password(&owner);
            }
            if no_low {
                toast::info(
                    "40-bit protection can't allow only low-resolution printing, so it forbids printing",
                );
            }
            toast::success("Password protection will be applied when you save");
        }
        Err(e) => {
            dialog.error.set(e);
        }
    }
}

/// The app-wide Protect Using Password modal, shown while open.
pub fn protect_dialog_ui() -> AnyElement {
    let Some(dialog) = protect_dialog() else {
        return div().into_any_element();
    };
    crate::view::dialog(dialog.open, "Protect Using Password", move || protect_body(dialog))
        .into_any_element()
}

fn protect_field_label(label: &'static str) -> impl IntoElement {
    let t = use_theme();
    div().text_size(t.scaled(12.)).text_color(t.muted).child(label)
}

fn protect_body(dialog: ProtectDialog) -> impl IntoElement {
    let t = use_theme();
    let viewing = dialog.viewing.get();
    let advanced = dialog.advanced.get();
    let both = dialog.both.get();
    let algorithm = dialog.algorithm.get();
    let encrypt_metadata = dialog.encrypt_metadata.get();
    let printing = dialog.printing.get();
    let changes = dialog.changes.get();
    let password = dialog.password.get();
    let confirm = dialog.confirm.get();
    let second = dialog.second.get();
    let second_confirm = dialog.second_confirm.get();
    let error = dialog.error.get();
    let problem =
        if !password.is_empty() || !confirm.is_empty() || !second.is_empty() || !second_confirm.is_empty() {
            protect_problem(dialog)
        } else {
            None
        };
    let restricts = !viewing || both;
    let rc4 = matches!(algorithm, Algorithm::Rc4_40 | Algorithm::Rc4_128);
    let mut body = div()
        .w(px(470.))
        .flex()
        .flex_col()
        .gap_3()
        .child(protect_field_label("Requires user to enter a password for:"))
        .child(segmented("protect-viewing", dialog.viewing, [(true, "Viewing"), (false, "Editing")]))
        .child(
            div().flex().flex_col().gap_1().child(protect_field_label("Type Password")).child(
                text_input(dialog.password)
                    .key("protect-password")
                    .password()
                    .text_size(t.scaled(13.))
                    .placeholder("Password")
                    .on_submit(move |_| confirm_protect(dialog)),
            ),
        )
        .child(
            div().flex().flex_col().gap_1().child(protect_field_label("Confirm Password")).child(
                text_input(dialog.confirm)
                    .key("protect-confirm")
                    .password()
                    .text_size(t.scaled(13.))
                    .placeholder("Re-type password")
                    .on_submit(move |_| confirm_protect(dialog)),
            ),
        )
        .child(checkbox("protect-advanced", dialog.advanced, "Advanced Options"));
    if advanced {
        let mut options = div().flex().flex_col().gap_3().pt_1();
        options = options.child(
            div().flex().flex_col().gap_1().child(protect_field_label("Compatibility")).child(select(
                "protect-algorithm",
                dialog.algorithm,
                vec![
                    (Algorithm::Aes256, SharedString::from("Acrobat X and later (256-bit AES)")),
                    (Algorithm::Aes128, SharedString::from("Acrobat 7.0 and later (128-bit AES)")),
                    (Algorithm::Rc4_128, SharedString::from("Acrobat 5.0 and later (128-bit RC4)")),
                    (Algorithm::Rc4_40, SharedString::from("Acrobat 3.0 and later (40-bit RC4)")),
                ],
            )),
        );
        let encrypt_options: Vec<(bool, SharedString)> = if rc4 {
            vec![(true, SharedString::from("All document contents"))]
        } else {
            vec![
                (true, SharedString::from("All document contents")),
                (false, SharedString::from("All document contents except metadata")),
            ]
        };
        options = options.child(
            div().flex().flex_col().gap_1().child(protect_field_label("Encrypt")).child(select(
                "protect-encrypt",
                dialog.encrypt_metadata,
                encrypt_options,
            )),
        );
        let both_label = if viewing {
            "Restrict editing and printing of the document"
        } else {
            "Require a password to open the document"
        };
        options = options.child(checkbox("protect-both", dialog.both, both_label));
        if both {
            let (first_label, second_label) = if viewing {
                ("Change Permissions Password", "Re-type Permissions Password")
            } else {
                ("Document Open Password", "Re-type Document Open Password")
            };
            options = options
                .child(
                    div().flex().flex_col().gap_1().child(protect_field_label(first_label)).child(
                        text_input(dialog.second)
                            .key("protect-second")
                            .password()
                            .text_size(t.scaled(13.))
                            .placeholder(first_label),
                    ),
                )
                .child(
                    div().flex().flex_col().gap_1().child(protect_field_label(second_label)).child(
                        text_input(dialog.second_confirm)
                            .key("protect-second-confirm")
                            .password()
                            .text_size(t.scaled(13.))
                            .placeholder(second_label),
                    ),
                );
        }
        if restricts {
            options = options
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(protect_field_label("Printing allowed"))
                        .child(select(
                            "protect-printing",
                            dialog.printing,
                            vec![
                                (Printing::None, SharedString::from("None")),
                                (
                                    Printing::Low,
                                    SharedString::from("Low Resolution (150 dpi)"),
                                ),
                                (Printing::High, SharedString::from("High Resolution")),
                            ],
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(protect_field_label("Changes allowed"))
                        .child(select(
                            "protect-changes",
                            dialog.changes,
                            vec![
                                (Changes::None, SharedString::from("None")),
                                (
                                    Changes::Pages,
                                    SharedString::from("Inserting, deleting, and rotating pages"),
                                ),
                                (
                                    Changes::FillSign,
                                    SharedString::from(
                                        "Filling in form fields and signing existing signature fields",
                                    ),
                                ),
                                (
                                    Changes::CommentFillSign,
                                    SharedString::from(
                                        "Commenting, filling in form fields, and signing existing signature fields",
                                    ),
                                ),
                                (
                                    Changes::AnyExceptExtract,
                                    SharedString::from("Any except extracting pages"),
                                ),
                            ],
                        )),
                )
                .child(checkbox(
                    "protect-copy",
                    dialog.copy,
                    "Enable copying of text, images, and other content",
                ))
                .child(checkbox(
                    "protect-accessibility",
                    dialog.accessibility,
                    "Enable text access for screen reader devices for the visually impaired",
                ));
        }
        let _ = (encrypt_metadata, printing, changes);
        body = body.child(
            div()
                .id("protect-advanced-body")
                .flex()
                .flex_col()
                .gap_2()
                .max_h(px(300.))
                .overflow_y_scroll()
                .pr_1()
                .child(options),
        );
    }
    let note = if both {
        "The document needs its open password to open, and its permissions password to change the restrictions. Both are applied when you save."
    } else if viewing {
        "Anyone opening the document will need this password. It's applied when you save."
    } else {
        "The document opens without a password; this password is needed to change the restrictions. It's applied when you save."
    };
    body = body.child(div().text_size(t.scaled(12.)).text_color(t.muted).child(note));
    if let Some(problem) = problem {
        body = body.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(problem));
    } else if !error.is_empty() {
        body = body.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error));
    }
    let ready = protect_problem(dialog).is_none();
    let mut apply =
        button("protect-apply", "Apply", Variant::Primary).on_click(move |_, _, _| confirm_protect(dialog));
    if !ready {
        apply = apply.opacity(0.55);
    }
    body.child(
        div()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                button("protect-cancel", "Cancel", Variant::Ghost)
                    .on_click(move |_, _, _| close_protect(dialog)),
            )
            .child(apply),
    )
}

// ===========================================================================
// Commands
// ===========================================================================

/// The document's security as automation JSON, with the document's read-only
/// state alongside.
pub fn snapshot_json(doc: Doc) -> Value {
    let security = doc.security.get_untracked();
    let mut value = security.json();
    if let Some(map) = value.as_object_mut() {
        map.insert("read_only".into(), json!(doc.read_only.get_untracked().is_some()));
        map.insert("read_only_reason".into(), json!(doc.read_only.get_untracked()));
    }
    value
}

/// Unlocks `doc` with its owner password (the direct, prompt-free command).
pub fn unlock_command(doc: Doc, password: &str) -> Result<Value, String> {
    doc.unlock(password)?;
    toast::success("Restrictions lifted");
    Ok(snapshot_json(doc))
}

fn parse_algorithm(text: &str) -> Result<Algorithm, String> {
    match text.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "aes-256" | "aes256" | "aes" | "r6" | "pdf-2.0" => Ok(Algorithm::Aes256),
        "aes-128" | "aes128" | "r4" => Ok(Algorithm::Aes128),
        "rc4-128" | "rc4128" | "r3" => Ok(Algorithm::Rc4_128),
        "rc4-40" | "rc440" | "r2" => Ok(Algorithm::Rc4_40),
        other => {
            Err(format!("unknown encryption algorithm `{other}` (use aes-256, aes-128, rc4-128 or rc4-40)"))
        }
    }
}

fn parse_printing(text: &str) -> Result<Printing, String> {
    match text.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "none" | "no" | "false" | "off" => Ok(Printing::None),
        "low" | "low-resolution" | "low resolution" => Ok(Printing::Low),
        "high" | "high-resolution" | "high resolution" | "yes" | "true" | "on" => Ok(Printing::High),
        other => Err(format!("unknown printing setting `{other}` (use none, low or high)")),
    }
}

fn parse_changes(text: &str) -> Result<Changes, String> {
    match text.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "none" | "no" | "off" => Ok(Changes::None),
        "pages" | "page" => Ok(Changes::Pages),
        "fill-sign" | "fill" | "forms" | "fill-and-sign" => Ok(Changes::FillSign),
        "comment-fill-sign" | "comment" | "comments" | "annotate" => Ok(Changes::CommentFillSign),
        "any-except-extract" | "any" | "all" => Ok(Changes::AnyExceptExtract),
        other => Err(format!(
            "unknown changes setting `{other}` (use none, pages, fill-sign, comment-fill-sign or any-except-extract)"
        )),
    }
}

/// Applies password protection from a command's arguments. Protection takes
/// effect when the document is saved, as the engine's `Edit::Protect` does.
pub fn protect_command(doc: Doc, args: &Args) -> Result<Value, String> {
    let open_password = match args.opt::<String>("open_password")? {
        Some(v) => Some(v),
        None => args.opt::<String>("user_password")?,
    };
    let permissions_password = match args.opt::<String>("permissions_password")? {
        Some(v) => Some(v),
        None => args.opt::<String>("owner_password")?,
    };
    let mut protection = Protection { open_password, permissions_password, ..Protection::default() };
    let printing = args.opt::<String>("printing")?;
    let changes = args.opt::<String>("changes")?;
    let copy = args.opt::<bool>("copy")?;
    let accessibility = args.opt::<bool>("accessibility")?;
    let restrictions_given =
        printing.is_some() || changes.is_some() || copy.is_some() || accessibility.is_some();
    if restrictions_given && protection.permissions_password.is_none() {
        return Err("printing, changes, copy and accessibility need a permissions password".to_string());
    }
    if let Some(text) = printing {
        protection.printing = parse_printing(&text)?;
    }
    if let Some(text) = changes {
        protection.changes = parse_changes(&text)?;
    }
    if let Some(copy) = copy {
        protection.copy = copy;
    }
    if let Some(accessibility) = accessibility {
        protection.accessibility = accessibility;
    }
    let algorithm = match args.opt::<String>("algorithm")? {
        Some(text) => Some(text),
        None => args.opt::<String>("compatibility")?,
    };
    if let Some(text) = algorithm {
        protection.algorithm = parse_algorithm(&text)?;
    }
    if let Some(encrypt_metadata) = args.opt::<bool>("encrypt_metadata")? {
        protection.encrypt_metadata = encrypt_metadata;
    }
    if matches!(protection.algorithm, Algorithm::Rc4_40 | Algorithm::Rc4_128) {
        protection.encrypt_metadata = true;
    }
    if protection.algorithm == Algorithm::Rc4_40 && protection.printing == Printing::Low {
        protection.printing = Printing::None;
    }
    let owner = protection.permissions_password.clone();
    doc.apply(Edit::Protect(protection))?;
    if let Some(owner) = owner {
        doc.keep_owner_password(&owner);
    }
    let mut security = snapshot_json(doc);
    if let Some(obj) = security.as_object_mut() {
        obj.insert("pending".into(), json!(true));
        obj.insert("protected".into(), json!(true));
    }
    Ok(json!({
        "pending": true,
        "protected": true,
        "security": security,
    }))
}

/// Removes password protection (an owner password is required by the engine
/// when the document is restricted).
pub fn remove_protection_command(doc: Doc) -> Result<Value, String> {
    doc.apply(Edit::RemoveProtection)?;
    Ok(snapshot_json(doc))
}
