//! Passwords, permissions and document security: the password prompt on
//! open, the owner-password unlock prompt, the restricted-document notice
//! bar, and the protection/unlock helpers commands use.
//!
//! A document opened with a user password keeps its restrictions until the
//! owner (permissions) password is entered through [`Session::unlock`].
//! Every password entry is masked, and a wrong password leaves the prompt
//! open with an error so it can be retried.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use pdfcraft_engine::{Algorithm, Changes, DocId, Document, Edit, Printing, Protection};
use ripplet::command::Args;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, OpenFailure, Workspace};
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
        let restricted = encrypted && !owner && !permissions.all_allowed();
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
                .on_click(|_, _, _| command::trigger("document.unlock", Args::new())),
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

/// Opens `path`, showing the password prompt when the file needs a password.
pub fn open_path(ws: Workspace, path: &Path) {
    match ws.open_path_with_password(path, None) {
        Ok(_) => {}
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

/// What confirming the password prompt does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptKind {
    /// Open a protected file.
    OpenFile,
    /// Enter the owner password of an open document to lift its restrictions.
    Unlock(DocId),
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
    let Some(prompt) = prompt() else { return };
    let name = doc.name.get_untracked();
    prompt.kind.set(Some(PromptKind::Unlock(doc.id)));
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
        PromptKind::Unlock(id) => confirm_unlock(prompt, id, &password),
    }
}

fn confirm_open(prompt: PasswordPrompt, password: &str) {
    let Some(ws) = workspace() else { return };
    let path = PathBuf::from(prompt.path.get_untracked());
    match ws.open_path_with_password(&path, Some(password)) {
        Ok(_) => {
            prompt.password.set(String::new());
            prompt.error.set(String::new());
            prompt.open.set(false);
            let more = PENDING.with(|queue| !queue.borrow().is_empty());
            if more {
                show_next();
            }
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

fn confirm_unlock(prompt: PasswordPrompt, id: DocId, password: &str) {
    let Some(ws) = workspace() else { return };
    let Some(doc) = ws.docs.get_untracked().into_iter().find(|d| d.id == id) else {
        cancel_password();
        return;
    };
    let open_password_entered = crate::doc::with_document(id, |d| d.password.as_deref() == Some(password));
    match doc.unlock(password) {
        Ok(()) => {
            prompt.password.set(String::new());
            prompt.error.set(String::new());
            prompt.open.set(false);
            toast::success("Restrictions lifted");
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
        Some(PromptKind::Unlock(_)) => "Owner Password",
        _ => "Password Required",
    };
    modal(prompt.open, title, move || password_body(prompt)).into_any_element()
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
    if let Some(text) = args.opt::<String>("printing")? {
        protection.printing = parse_printing(&text)?;
    }
    if let Some(text) = args.opt::<String>("changes")? {
        protection.changes = parse_changes(&text)?;
    }
    if let Some(copy) = args.opt::<bool>("copy")? {
        protection.copy = copy;
    }
    if let Some(accessibility) = args.opt::<bool>("accessibility")? {
        protection.accessibility = accessibility;
    }
    if let Some(text) = args.opt::<String>("algorithm")? {
        protection.algorithm = parse_algorithm(&text)?;
    }
    if let Some(encrypt_metadata) = args.opt::<bool>("encrypt_metadata")? {
        protection.encrypt_metadata = encrypt_metadata;
    }
    doc.apply(Edit::Protect(protection))?;
    Ok(json!({
        "pending": true,
        "security": snapshot_json(doc),
    }))
}

/// Removes password protection (an owner password is required by the engine
/// when the document is restricted).
pub fn remove_protection_command(doc: Doc) -> Result<Value, String> {
    doc.apply(Edit::RemoveProtection)?;
    Ok(snapshot_json(doc))
}
