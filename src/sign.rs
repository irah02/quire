//! Digital signatures: signing with a PKCS #12 certificate, certifying
//! (visible and invisible), validation, the Signatures sidebar panel and the
//! `sign.*` commands.
//!
//! Signing uses the engine's PAdES implementation (`Session::sign`) and saves
//! the signed file like a Save As, off the UI thread through [`crate::jobs`]
//! with progress and cancel. The signature fields and their validation
//! results are mirrored from the engine into [`Doc::signatures`] by
//! [`Doc::sync`]; the page view paints the live drag rectangle and the
//! Signatures panel lists every signature with its signer, time and verdict.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pdfcraft_engine::sign::{
    self as digital, Appearance, AppearanceLabels, Certificate, Modification, SignOptions, SignatureInfo,
    Status as SigStatus,
};
use pdfcraft_engine::{DocId, Session};
use ripplet::command::{self, Command, CommandResult, Param};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::gpui::{Bounds, Hsla, Pixels, Window, fill, point, px, size};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, PageInfo, Workspace, with_session};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::sidebar::{self, Sidebar};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// The least side of a drawn signature area, in page points.
const MIN_SIGN_SIDE: f32 = 4.0;
/// Default DocMDP permission level: form fill-in and digital signatures.
const DEFAULT_PERMISSION: u8 = 2;

/// One signature field and its validation result, as views see it.
#[derive(Clone, Debug, PartialEq)]
pub struct SignatureEntry {
    pub field: String,
    pub signed: bool,
    pub read_only: bool,
    /// 0-based page of the widget, if it is placed on one.
    pub page: Option<usize>,
    /// Widget rectangle in user space [x0, y0, x1, y1].
    pub rect: Option<[f64; 4]>,
    /// Whether the widget is drawn on its page.
    pub visible: bool,
    /// The signer's display name.
    pub signer: Option<String>,
    pub certificate: Option<Certificate>,
    pub date: Option<String>,
    pub signing_time: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact: Option<String>,
    pub sub_filter: Option<String>,
    /// True for a standalone document timestamp.
    pub doc_timestamp: bool,
    /// DocMDP permission level when this is a certification signature.
    pub certify: Option<u8>,
    /// 1-based revision the signature covers.
    pub revision: usize,
    /// Length of the signed revision in bytes.
    pub signed_len: usize,
    pub digest: Option<String>,
    pub algorithm: Option<String>,
    pub timestamp: bool,
    pub timestamp_time: Option<String>,
    pub status: SigStatus,
    pub modification: Modification,
    pub details: Vec<String>,
}

impl SignatureEntry {
    /// Copies one engine signature field into UI data.
    pub fn from_info(info: &SignatureInfo) -> Self {
        SignatureEntry {
            field: info.field.clone(),
            signed: info.signed,
            read_only: info.read_only,
            page: info.page,
            rect: info.rect,
            visible: info.visible,
            signer: info.signer.clone(),
            certificate: info.certificate.clone(),
            date: info.date.clone(),
            signing_time: info.signing_time.map(|t| t.to_string()),
            reason: info.reason.clone(),
            location: info.location.clone(),
            contact: info.contact.clone(),
            sub_filter: info.sub_filter.clone(),
            doc_timestamp: info.doc_timestamp,
            certify: info.certify,
            revision: info.revision,
            signed_len: info.signed_len,
            digest: info.digest.map(|d| d.name().to_string()),
            algorithm: info.algorithm.clone(),
            timestamp: info.timestamp,
            timestamp_time: info.timestamp_time.map(|t| t.to_string()),
            status: info.status,
            modification: info.modification.clone(),
            details: info.details.iter().map(|d| d.message.clone()).collect(),
        }
    }

    /// The validity word used in automation results: valid, unknown or invalid.
    pub fn status_name(&self) -> &'static str {
        match self.status {
            SigStatus::Valid => "valid",
            SigStatus::Unknown => "unknown",
            SigStatus::Invalid => "invalid",
        }
    }

    /// The one-line verdict shown under a signature.
    pub fn summary(&self) -> &'static str {
        if !self.signed {
            return "Unsigned signature field";
        }
        match self.status {
            SigStatus::Valid => "Signature is valid",
            SigStatus::Unknown => "Signature validity is unknown",
            SigStatus::Invalid => "Signature is invalid",
        }
    }

    /// The signing time as a readable date, or "Unknown" for an unreadable one.
    pub fn display_time(&self) -> Option<String> {
        self.date
            .as_deref()
            .map(|d| digital::pdf::display_date_checked(d).unwrap_or_else(|| "Unknown".to_string()))
            .or_else(|| self.signing_time.clone())
    }

    /// The signature as automation JSON.
    pub fn json(&self, index: usize) -> Value {
        let certificate = self.certificate.as_ref().map(|c| {
            json!({
                "subject": c.subject.display(),
                "common_name": c.subject.common_name(),
                "organization": c.subject.organization(),
                "issuer": c.issuer.display(),
                "valid_from": c.not_before.to_string(),
                "valid_to": c.not_after.to_string(),
                "serial": c.serial_hex(),
                "sha256": c.fingerprint(),
                "self_signed": c.is_self_signed(),
            })
        });
        let modification = match &self.modification {
            Modification::None => json!({ "state": "none", "changes": [] }),
            Modification::Allowed(changes) => json!({ "state": "allowed", "changes": changes }),
            Modification::Disallowed(changes) => json!({ "state": "disallowed", "changes": changes }),
        };
        json!({
            "index": index,
            "field": self.field,
            "signed": self.signed,
            "read_only": self.read_only,
            "page": self.page.map(|p| p + 1),
            "rect": self.rect,
            "visible": self.visible,
            "signer": self.signer,
            "certificate": certificate,
            "date": self.date,
            "time": self.display_time(),
            "signing_time": self.signing_time,
            "reason": self.reason,
            "location": self.location,
            "contact": self.contact,
            "sub_filter": self.sub_filter,
            "doc_timestamp": self.doc_timestamp,
            "certify": self.certify,
            "revision": self.revision,
            "signed_len": self.signed_len,
            "algorithm": self.algorithm,
            "digest": self.digest,
            "timestamp": self.timestamp,
            "timestamp_time": self.timestamp_time,
            "status": self.status_name(),
            "validity": self.status_name(),
            "summary": self.summary(),
            "details": self.details,
            "modification": modification,
        })
    }
}

/// The engine's signature fields as UI data.
pub fn snapshot(doc: &pdfcraft_engine::Document) -> Vec<SignatureEntry> {
    doc.signatures.iter().map(SignatureEntry::from_info).collect()
}

/// Every signature field and a count of verdicts, as automation JSON.
fn summary_json(entries: &[SignatureEntry]) -> Value {
    let signed = entries.iter().filter(|e| e.signed).count();
    let valid = entries.iter().filter(|e| e.signed && e.status == SigStatus::Valid).count();
    let invalid = entries.iter().filter(|e| e.signed && e.status == SigStatus::Invalid).count();
    let unknown = entries.iter().filter(|e| e.signed && e.status == SigStatus::Unknown).count();
    json!({
        "count": entries.len(),
        "signed": signed,
        "unsigned": entries.len() - signed,
        "valid": valid,
        "unknown": unknown,
        "invalid": invalid,
        "all_valid": signed > 0 && valid == signed,
        "signatures": entries.iter().enumerate().map(|(i, e)| e.json(i)).collect::<Vec<_>>(),
    })
}

// ===========================================================================
// State
// ===========================================================================

/// What the Sign page tool will do once a rectangle is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Digital,
    Certify(u8),
}

/// A signature-area drag in progress on the page, in view-space points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Draft {
    doc: DocId,
    page: usize,
    start: [f32; 2],
    end: [f32; 2],
}

/// Where the signing dialog will put its signature.
#[derive(Clone, Debug, PartialEq)]
struct Target {
    doc: DocId,
    page: usize,
    /// Visible signature rectangle in user space; `None` for invisible or field targets.
    rect: Option<[f64; 4]>,
    /// Existing unsigned signature field to sign instead of creating one.
    field: Option<String>,
    /// DocMDP level for a certification signature.
    certify: Option<u8>,
}

/// Optional values typed into the command that opened the dialog.
#[derive(Clone, Debug, Default)]
struct Prefill {
    certificate: Option<String>,
    password: Option<String>,
    reason: Option<String>,
    location: Option<String>,
    contact: Option<String>,
    field_name: Option<String>,
}

/// Everything needed to sign and save a document in the worker job.
#[derive(Clone, Debug)]
struct SignRequest {
    certificate: PathBuf,
    password: String,
    page: usize,
    rect: Option<[f64; 4]>,
    field: Option<String>,
    certify: Option<u8>,
    reason: Option<String>,
    location: Option<String>,
    contact: Option<String>,
    new_field_name: Option<String>,
    appearance: Appearance,
    output: PathBuf,
}

#[derive(Clone, Copy)]
struct Ui {
    /// The pending Sign tool action, while the Sign tool is armed.
    mode: Signal<Option<Pending>>,
    draft: Signal<Option<Draft>>,
    dialog_open: Signal<bool>,
    target: Signal<Option<Target>>,
    certificate: Signal<String>,
    last_certificate: Signal<String>,
    password: Signal<String>,
    reason: Signal<String>,
    location: Signal<String>,
    contact: Signal<String>,
    field_name: Signal<String>,
    app_name: Signal<bool>,
    app_date: Signal<bool>,
    app_reason: Signal<bool>,
    app_location: Signal<bool>,
    app_dn: Signal<bool>,
    app_labels: Signal<bool>,
    permission: Signal<u8>,
    error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static APP: RefCell<Option<(Workspace, Sidebar)>> = const { RefCell::new(None) };
}

/// Creates the signature tool's signals and loads the trusted certificates.
/// Call once in the app's root component setup, before opening documents.
pub fn init() {
    let ui = Ui {
        mode: signal(None),
        draft: signal(None),
        dialog_open: signal(false),
        target: signal(None),
        certificate: signal(String::new()),
        last_certificate: signal(String::new()),
        password: signal(String::new()),
        reason: signal(String::new()),
        location: signal(String::new()),
        contact: signal(String::new()),
        field_name: signal(String::new()),
        app_name: signal(true),
        app_date: signal(true),
        app_reason: signal(false),
        app_location: signal(false),
        app_dn: signal(false),
        app_labels: signal(true),
        permission: signal(DEFAULT_PERMISSION),
        error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    let trusted = load_trusted();
    if !trusted.is_empty() {
        with_session(|s| s.set_trusted_certificates(trusted));
    }
    // A dismissed modal (Escape or backdrop) clears the certificate password.
    effect(move || {
        let open = ui.dialog_open.get();
        if !open {
            untrack(|| {
                if !ui.password.get_untracked().is_empty() {
                    ui.password.set(String::new());
                }
                if ui.target.get_untracked().is_some() {
                    ui.target.set(None);
                }
            });
        }
    });
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("sign::init was not called"))
}

fn workspace() -> Option<Workspace> {
    APP.with(|slot| slot.borrow().map(|(ws, _)| ws))
}

fn sidebar() -> Option<Sidebar> {
    APP.with(|slot| slot.borrow().map(|(_, side)| side))
}

/// Whether the signing dialog is open (so Escape belongs to it).
pub fn dialog_open() -> bool {
    try_ui().is_some_and(|ui| ui.dialog_open.get_untracked())
}

/// Closes the signing dialog and forgets its target and password.
fn close_dialog(ui: Ui) {
    untrack(|| {
        ui.dialog_open.set(false);
        ui.target.set(None);
        ui.password.set(String::new());
        ui.error.set(String::new());
    });
}

/// Closes per-document state when a document closes.
pub fn forget(id: DocId) {
    let Some(ui) = try_ui() else { return };
    if ui.target.get_untracked().is_some_and(|t| t.doc == id) {
        close_dialog(ui);
    }
    if ui.draft.get_untracked().is_some_and(|d| d.doc == id) {
        untrack(|| ui.draft.set(None));
    }
}

/// Clears the drag and pending action when another page tool is chosen.
pub fn leave_tool() {
    if let Some(ui) = try_ui() {
        untrack(|| {
            ui.draft.set(None);
            ui.mode.set(None);
        });
    }
}

/// Closes the dialog or cancels a drag when the active document changes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(ui) = try_ui() else { return };
        if ui.target.get_untracked().is_some_and(|t| Some(t.doc) != active) {
            close_dialog(ui);
        }
        if ui.draft.get_untracked().is_some_and(|d| Some(d.doc) != active) {
            untrack(|| ui.draft.set(None));
        }
    });
}

/// Read by the page view so draft changes repaint it.
pub fn paint_tick() {
    if let Some(ui) = try_ui() {
        let _ = ui.draft.get();
    }
}

// ===========================================================================
// Page drag gesture
// ===========================================================================

fn normalized(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

/// A rectangle in view-space points to user space, in f64.
fn view_rect_to_user(info: &PageInfo, r: [f32; 4]) -> [f64; 4] {
    let [ax, ay] = info.view_to_user_f64(f64::from(r[0]), f64::from(r[1]));
    let [bx, by] = info.view_to_user_f64(f64::from(r[2]), f64::from(r[3]));
    [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
}

/// A user-space rectangle to view-space points.
fn user_rect_to_view(info: &PageInfo, r: [f64; 4]) -> [f32; 4] {
    let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let [vx, vy] = info.user_to_view(x as f32, y as f32);
        out[0] = out[0].min(vx);
        out[1] = out[1].min(vy);
        out[2] = out[2].max(vx);
        out[3] = out[3].max(vy);
    }
    out
}

/// Starts dragging a signature area on `page` at a view-space point.
pub fn draft_start(doc: Doc, page: usize, view_pt: [f32; 2]) {
    let ui = ui();
    untrack(|| ui.draft.set(Some(Draft { doc: doc.id, page, start: view_pt, end: view_pt })));
}

/// Extends the signature-area drag to a content point, clamped to the page.
pub fn draft_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    let ui = ui();
    let mut draft = ui.draft.get_untracked();
    let Some(draft) = draft.as_mut() else { return };
    if draft.doc != doc.id {
        return;
    }
    let Some(info) = pages.get(draft.page) else { return };
    let Some(mut view_pt) =
        crate::annot::content_to_view_point(layout, draft.page, info, content_x, content_y)
    else {
        return;
    };
    view_pt[0] = view_pt[0].clamp(0.0, info.width);
    view_pt[1] = view_pt[1].clamp(0.0, info.height);
    draft.end = view_pt;
    untrack(|| ui.draft.set(Some(*draft)));
}

/// Cancels a signature-area drag in progress.
pub fn cancel_draft() {
    if let Some(ui) = try_ui() {
        untrack(|| ui.draft.set(None));
    }
}

/// The first unsigned signature field at a view point on `page`.
fn unsigned_field_at(doc: Doc, page: usize, info: &PageInfo, view_pt: [f32; 2]) -> Option<String> {
    let entries = doc.signatures.get_untracked();
    entries
        .iter()
        .find(|entry| {
            !entry.signed
                && !entry.read_only
                && entry.page == Some(page)
                && entry.rect.is_some_and(|rect| {
                    let r = user_rect_to_view(info, rect);
                    view_pt[0] >= r[0] && view_pt[0] <= r[2] && view_pt[1] >= r[1] && view_pt[1] <= r[3]
                })
        })
        .map(|entry| entry.field.clone())
}

/// Opens the signing dialog for the signature field `name` on `page`, or the
/// Signatures panel if it is signed.
pub fn press_field(doc: Doc, name: &str, page: Option<usize>) -> Result<(), String> {
    let signed = doc.signatures.with_untracked(|s| s.iter().any(|s| s.field == name && s.signed));
    if signed {
        ripplet::command::trigger("sign.panel", Args::new());
        return Ok(());
    }
    let page = page.unwrap_or_else(|| doc.current.get_untracked());
    let target = Target { doc: doc.id, page, rect: None, field: Some(name.to_string()), certify: None };
    open_dialog(doc, target, Prefill::default())
}

/// Finishes a drag: opens the signing dialog for the drawn rectangle, or for
/// an unsigned signature field that was clicked.
pub fn draft_finish(doc: Doc) -> Result<(), String> {
    let Some(ui) = try_ui() else { return Ok(()) };
    let Some(draft) = ui.draft.get_untracked() else { return Ok(()) };
    untrack(|| ui.draft.set(None));
    if draft.doc != doc.id {
        return Ok(());
    }
    let pages = doc.pages.get_untracked();
    let Some(info) = pages.get(draft.page).cloned() else { return Ok(()) };
    let pending = ui.mode.get_untracked().unwrap_or(Pending::Digital);
    let certify = match pending {
        Pending::Digital => None,
        Pending::Certify(level) => Some(level),
    };
    let rect = normalized(draft.start, draft.end);
    let big_enough = rect[2] - rect[0] >= MIN_SIGN_SIDE && rect[3] - rect[1] >= MIN_SIGN_SIDE;
    if !big_enough {
        let Some(field) = unsigned_field_at(doc, draft.page, &info, rect[0..2].try_into().unwrap()) else {
            toast::info("Drag on the page to draw the signature area");
            return Ok(());
        };
        view::set_tool(Tool::Select);
        return open_dialog(
            doc,
            Target { doc: doc.id, page: draft.page, rect: None, field: Some(field), certify },
            Prefill::default(),
        );
    }
    let user_rect = view_rect_to_user(&info, rect);
    view::set_tool(Tool::Select);
    open_dialog(
        doc,
        Target { doc: doc.id, page: draft.page, rect: Some(user_rect), field: None, certify },
        Prefill::default(),
    )
}

/// Paints the live signature-area rectangle on `page`.
#[allow(clippy::too_many_arguments)]
pub fn paint_page_overlays(
    window: &mut Window,
    doc: Doc,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    accent: Hsla,
) {
    let Some(ui) = try_ui() else { return };
    let Some(draft) = ui.draft.get_untracked() else { return };
    if draft.doc != doc.id || draft.page != page {
        return;
    }
    let rect = viewer::rotate_rect(normalized(draft.start, draft.end), info.width, info.height, rotation);
    let x = f32::from(page_bounds.origin.x) + rect[0] * zoom;
    let y = f32::from(page_bounds.origin.y) + rect[1] * zoom;
    let w = ((rect[2] - rect[0]) * zoom).max(1.0);
    let h = ((rect[3] - rect[1]) * zoom).max(1.0);
    let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    window.paint_quad(fill(bounds, Hsla { a: 0.16, ..accent }).border_widths(px(1.5)).border_color(accent));
}

/// The Sign tool's toolbar, shown while the tool is armed.
pub fn toolbar(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let pending = ui().mode.get().unwrap_or(Pending::Digital);
            let (label, hint, tool_icon) = match pending {
                Pending::Digital => (
                    "Digitally Sign",
                    "Drag on a page to place a visible signature, or click an empty signature field",
                    Icon::Signature,
                ),
                Pending::Certify(_) => (
                    "Certify",
                    "Drag on a page to place a visible certification signature",
                    Icon::ShieldCheck,
                ),
            };
            let _ = doc;
            div()
                .id("sign-toolbar")
                .debug_selector(|| "sign-toolbar".into())
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .h(px(crate::view::TOOL_ROW_HEIGHT))
                .flex_none()
                .bg(t.surface)
                .mx(px(12.))
                .mb_1()
                .rounded(px(16.))
                .border_1()
                .border_color(t.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_1()
                        .text_size(t.scaled(12.))
                        .text_color(t.text)
                        .child(icon(tool_icon))
                        .child(label),
                )
                .child(div().px_1().text_size(t.scaled(11.)).text_color(t.muted).child(hint))
                .child(div().flex_1())
                .child(
                    button("sign-toolbar-cancel", "Cancel", Variant::Ghost)
                        .on_click(|_, _, _| command::trigger("sign.cancel", Args::new())),
                )
        }
    })
    .key(("sign-toolbar", doc.id.0 as usize))
}

// ===========================================================================
// Signing dialog
// ===========================================================================

fn trim_opt(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Opens the signing dialog for `target`, filling whatever `<prefill>` names.
fn open_dialog(doc: Doc, target: Target, prefill: Prefill) -> Result<(), String> {
    with_session(|s| s.check_signable(doc.id)).map_err(|e| e.to_string())?;
    let ui = ui();
    let last_cert = ui.last_certificate.get_untracked();
    untrack(|| {
        ui.target.set(Some(target.clone()));
        let certificate = prefill.certificate.filter(|s| !s.trim().is_empty()).unwrap_or(last_cert);
        ui.certificate.set(certificate);
        ui.password.set(prefill.password.unwrap_or_default());
        ui.reason.set(prefill.reason.unwrap_or_default());
        ui.location.set(prefill.location.unwrap_or_default());
        ui.contact.set(prefill.contact.unwrap_or_default());
        ui.field_name.set(prefill.field_name.unwrap_or_default());
        ui.app_name.set(true);
        ui.app_date.set(true);
        ui.app_reason.set(false);
        ui.app_location.set(false);
        ui.app_dn.set(false);
        ui.app_labels.set(true);
        ui.permission.set(target.certify.unwrap_or(DEFAULT_PERMISSION).clamp(1, 3));
        ui.error.set(String::new());
    });
    ui.dialog_open.set(true);
    Ok(())
}

/// The app-wide signing modal, shown while it is open.
pub fn dialogs() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    crate::view::dialog(ui.dialog_open, "Digital Signature", move || dialog_body(ui)).into_any_element()
}

fn dialog_label(text: impl Into<SharedString>) -> Div {
    let t = use_theme();
    div().text_size(t.scaled(12.)).text_color(t.muted).child(text.into())
}

fn dialog_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let target = ui.target.get();
    let error = ui.error.get();
    let certify = target.as_ref().and_then(|t| t.certify);
    let visible = target.as_ref().is_some_and(|t| t.rect.is_some() || t.field.is_some());
    let target_text = match &target {
        Some(t) => {
            if let Some(field) = &t.field {
                format!("Signature field: {field}")
            } else if t.rect.is_some() {
                format!("Page {} · visible signature", t.page + 1)
            } else {
                "Invisible signature".to_string()
            }
        }
        None => String::new(),
    };
    let mut body = div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(t.scaled(13.))
                        .font_weight(ripplet::gpui::FontWeight::MEDIUM)
                        .child(if certify.is_some() { "Certify document" } else { "Sign document" }),
                )
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(target_text)),
        )
        .child(
            div().flex().flex_col().gap_1().child(dialog_label("Certificate (.p12, .pfx)")).child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            text_input(ui.certificate)
                                .key("sign-certificate")
                                .text_size(t.scaled(13.))
                                .placeholder("Path to a PKCS #12 certificate file"),
                        ),
                    )
                    .child(button("sign-browse", "Browse…", Variant::Ghost).on_click(move |_, _, _| {
                        spawn_local(async move {
                            if let Some(paths) =
                                dialogs::open(OpenDialog::files().prompt("Choose Certificate")).await
                                && let Some(path) = paths.first()
                            {
                                ui.certificate.set(path.display().to_string());
                                ui.error.set(String::new());
                            }
                        })
                        .detach();
                    })),
            ),
        )
        .child(
            div().flex().flex_col().gap_1().child(dialog_label("Password")).child(
                text_input(ui.password)
                    .key("sign-password")
                    .password()
                    .text_size(t.scaled(13.))
                    .placeholder("Certificate password"),
            ),
        );
    if visible {
        body = body.child(
            div().flex().flex_col().gap_1().child(dialog_label("Signature appearance")).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_1()
                    .child(checkbox("sign-app-name", ui.app_name, "Name"))
                    .child(checkbox("sign-app-date", ui.app_date, "Date"))
                    .child(checkbox("sign-app-reason", ui.app_reason, "Reason"))
                    .child(checkbox("sign-app-location", ui.app_location, "Location"))
                    .child(checkbox("sign-app-dn", ui.app_dn, "Distinguished name"))
                    .child(checkbox("sign-app-labels", ui.app_labels, "Labels")),
            ),
        );
        if target.as_ref().is_some_and(|t| t.field.is_none()) {
            body = body.child(
                div().flex().flex_col().gap_1().child(dialog_label("Field name (optional)")).child(
                    text_input(ui.field_name)
                        .key("sign-field-name")
                        .text_size(t.scaled(13.))
                        .placeholder("Automatic (Signature1, …)"),
                ),
            );
        }
    }
    if certify.is_some() {
        let options: Vec<(u8, SharedString)> = vec![
            (1u8, SharedString::from("No changes allowed")),
            (2u8, SharedString::from("Form fill-in and digital signatures")),
            (3u8, SharedString::from("Annotations, form fill-in, and digital signatures")),
        ];
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(dialog_label("Permitted actions after certifying"))
                .child(select("sign-permissions", ui.permission, options)),
        );
    }
    let reason_col = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(dialog_label("Reason (optional)"))
        .child(text_input(ui.reason).key("sign-reason").text_size(t.scaled(13.)).placeholder("Optional"));
    let location_col =
        div().flex().flex_col().gap_1().child(dialog_label("Location (optional)")).child(
            text_input(ui.location).key("sign-location").text_size(t.scaled(13.)).placeholder("Optional"),
        );
    body = body
        .child(
            div()
                .flex()
                .items_start()
                .gap_2()
                .child(div().flex_1().min_w_0().child(reason_col))
                .child(div().flex_1().min_w_0().child(location_col)),
        )
        .child(div().flex().flex_col().gap_1().child(dialog_label("Contact (optional)")).child(
            text_input(ui.contact).key("sign-contact").text_size(t.scaled(13.)).placeholder("Optional"),
        ))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("sign-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| close_dialog(ui)),
                )
                .child(
                    button(
                        "sign-confirm",
                        if certify.is_some() { "Certify" } else { "Sign" },
                        Variant::Primary,
                    )
                    .on_click(move |_, _, _| confirm_dialog(ui)),
                ),
        );
    body
}

fn suggested_output_name(doc: &Doc) -> String {
    let name = doc.name.get_untracked();
    let stem = name.trim_end_matches(".pdf").trim_end_matches(".PDF");
    format!("{stem}_signed.pdf")
}

/// Turns what was typed in the dialog into a signing request and asks where
/// to save the signed copy before starting the worker job.
fn confirm_dialog(ui: Ui) {
    let Some(target) = ui.target.get_untracked() else {
        close_dialog(ui);
        return;
    };
    let Some(ws) = workspace() else { return };
    let Some(doc) = ws.doc().filter(|d| d.id == target.doc) else {
        close_dialog(ui);
        return;
    };
    if let Err(e) = with_session(|s| s.check_signable(doc.id)).map_err(|e| e.to_string()) {
        ui.error.set(e);
        return;
    }
    let certificate = ui.certificate.get_untracked().trim().to_string();
    if certificate.is_empty() {
        ui.error.set("Choose a certificate file (.p12 or .pfx).".to_string());
        return;
    }
    ui.last_certificate.set(certificate.clone());
    let appearance = Appearance {
        name: ui.app_name.get_untracked(),
        date: ui.app_date.get_untracked(),
        reason: ui.app_reason.get_untracked(),
        location: ui.app_location.get_untracked(),
        distinguished_name: ui.app_dn.get_untracked(),
        labels: ui.app_labels.get_untracked(),
    };
    let request = SignRequest {
        certificate: PathBuf::from(certificate),
        password: ui.password.get_untracked(),
        page: target.page,
        rect: target.rect,
        field: target.field.clone(),
        certify: target.certify.map(|_| ui.permission.get_untracked()),
        reason: trim_opt(Some(ui.reason.get_untracked())),
        location: trim_opt(Some(ui.location.get_untracked())),
        contact: trim_opt(Some(ui.contact.get_untracked())),
        new_field_name: trim_opt(Some(ui.field_name.get_untracked())),
        appearance,
        output: PathBuf::new(),
    };
    ui.error.set(String::new());
    let target_doc = target.doc;
    spawn_local(async move {
        let folder = doc
            .path
            .get_untracked()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let name = suggested_output_name(&doc);
        let Some(path) = dialogs::save(folder, Some(&name)).await else { return };
        if doc::with_document(target_doc, |_| ()).is_none() {
            return;
        }
        let request = SignRequest { output: path, ..request };
        if let Err(e) = start_signing_job(doc, request, Some(ui)) {
            untrack(|| ui.error.set(e));
        }
    })
    .detach();
}

// ===========================================================================
// Signing job
// ===========================================================================

/// What the signing worker hands back to the UI thread.
struct WorkerSigned {
    bytes: Arc<Vec<u8>>,
    signer: String,
    target_field: Option<String>,
    page: usize,
    certify: Option<u8>,
}

/// Signs and saves the document off the UI thread. When `dialog` is set, its
/// error line receives a failure and it closes on success.
fn start_signing_job(doc: Doc, request: SignRequest, dialog: Option<Ui>) -> CommandResult {
    let doc_id = doc.id;
    // What is still being typed is part of what is signed.
    doc::commit_open_edits(doc)?;
    with_session(|s| s.check_signable(doc_id)).map_err(|e| e.to_string())?;
    if request.certificate.as_os_str().is_empty() {
        return Err("Choose a certificate file (.p12 or .pfx)".to_string());
    }
    if request.output.as_os_str().is_empty() {
        return Err("Choose where to save the signed document".to_string());
    }
    let own = doc.path.get_untracked().is_some_and(|path| {
        path == request.output
            || path.canonicalize().is_ok_and(|p| request.output.canonicalize().is_ok_and(|o| o == p))
    });
    if own && doc.changed_on_disk() {
        return Err(format!(
            "Another program changed {} since it was opened. Save the signed document under another name",
            doc.name.get_untracked()
        ));
    }
    let (bytes, doc_password) =
        doc::working_source(doc_id).ok_or_else(|| "The document is no longer open".to_string())?;
    let owner_password = doc.owner_password();
    let date = with_session(|s| s.signing_date());
    let doc_name = doc.name.get_untracked();
    let output = request.output.clone();
    let slot: Arc<Mutex<Option<WorkerSigned>>> = Arc::new(Mutex::new(None));
    let work_slot = slot.clone();
    let finish_slot = slot.clone();
    let label = if request.certify.is_some() { "Certifying document…" } else { "Signing document…" };
    jobs::run(
        label,
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.05);
            let cert_bytes = std::fs::read(&request.certificate)
                .map_err(|e| format!("Couldn't read {}: {e}", request.certificate.display()))?;
            let digital_id = digital::pkcs12::open(&cert_bytes, &request.password).map_err(|e| match e {
                digital::SignError::WrongPassword => "The certificate password is incorrect.".to_string(),
                other => format!("Couldn't open the certificate: {other}"),
            })?;
            let signer = digital_id.certificate.display_name();
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.25);
            let opts = SignOptions {
                field: request.field.clone(),
                page: request.page,
                rect: request.rect,
                new_field_name: request.new_field_name.clone(),
                reason: request.reason.clone(),
                location: request.location.clone(),
                contact: request.contact.clone(),
                date,
                certify: request.certify,
                appearance: request.appearance.clone(),
                appearance_labels: AppearanceLabels::default(),
                graphic: None,
            };
            let mut session = Session::new();
            // Its scripts have run where it is open.
            session.set_javascript(false);
            // With the password that lifts its restrictions, if one was given
            // and still is the one: signing may be among them.
            let as_owner = owner_password
                .and_then(|owner| session.open(doc_name.clone(), None, bytes.clone(), Some(&owner)).ok());
            let opened = as_owner
                .map_or_else(|| session.open(doc_name, None, bytes.clone(), doc_password.as_deref()), Ok)
                .map_err(|e| format!("Couldn't open the document for signing: {e}"))?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let signed = session.sign(opened, &digital_id, opts).map_err(|e| e.to_string())?;
            ctx.commit()?;
            ctx.progress(0.75);
            doc::write_atomically(&request.output, &signed)?;
            *work_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(WorkerSigned {
                bytes: signed,
                signer,
                target_field: request.field.clone(),
                page: request.page,
                certify: request.certify,
            });
            ctx.progress(1.0);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let attempt = (|| -> CommandResult {
                let _ = result?;
                let signed = finish_slot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .ok_or_else(|| "The signed document was not produced".to_string())?;
                if doc::with_document(doc_id, |_| ()).is_none() {
                    return Err(format!(
                        "The document was closed; the signed copy was saved to {}",
                        output.display()
                    ));
                }
                doc.mark_signed(signed.bytes.clone(), &output)?;
                if let Some(side) = sidebar() {
                    side.panel.set(Some(sidebar::SIGNATURES));
                }
                let entries = doc.signatures.get_untracked();
                let target = signed
                    .target_field
                    .clone()
                    .or_else(|| entries.iter().rev().find(|e| e.signed).map(|e| e.field.clone()));
                let entry = target
                    .as_deref()
                    .and_then(|field| entries.iter().rev().find(|e| e.field == field && e.signed));
                let index = entry
                    .and_then(|e| entries.iter().position(|x| x.field == e.field && x.revision == e.revision))
                    .unwrap_or(0);
                let value = json!({
                    "signed": true,
                    "saved": true,
                    "path": output.display().to_string(),
                    "output": output.display().to_string(),
                    "signer": signed.signer,
                    "field": entry.map(|e| e.field.clone()).or_else(|| signed.target_field.clone()),
                    "page": entry.and_then(|e| e.page).map(|p| p + 1).unwrap_or(signed.page + 1),
                    "certify": signed.certify,
                    "revision": entry.map(|e| e.revision),
                    "validity": entry.map(SignatureEntry::status_name),
                    "signatures": entries.len(),
                    "signature": entry.map(|e| e.json(index)),
                });
                if let Some(ui) = dialog {
                    close_dialog(ui);
                }
                if !command::from_automation() {
                    toast::success(format!("Signed and saved to {}", output.display()));
                }
                Ok(value)
            })();
            if let Err(error) = &attempt
                && let Some(ui) = dialog
            {
                untrack(|| {
                    ui.error.set(error.clone());
                    if error.to_ascii_lowercase().contains("password") {
                        ui.password.set(String::new());
                    }
                });
            }
            attempt
        },
    )
}

// ===========================================================================
// Validation & trust
// ===========================================================================

/// Validates every signature field in the active document off the UI thread
/// and returns the results as JSON.
fn validate_command(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let certs = with_session(|s| s.trusted_certificates().to_vec());
    let doc_id = doc.id;
    jobs::run(
        "Validating signatures…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let Ok(cos) = pdfcraft_cos::Document::open_with_password(bytes.clone(), password.as_deref())
            else {
                // The working bytes may hold an unsaved protection change; the
                // engine already validated the open document, so use that.
                ctx.progress(1.0);
                return Ok(Outcome { value: json!({ "fallback": true }), open: None, toast: None });
            };
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.4);
            let trust = pdfcraft_engine::TrustStore { certs, lists: Vec::new() };
            let infos = digital::pdf::list(&cos, bytes.as_slice(), &trust);
            let entries: Vec<SignatureEntry> = infos.iter().map(SignatureEntry::from_info).collect();
            let value = summary_json(&entries);
            ctx.progress(1.0);
            Ok(Outcome { value, open: None, toast: None })
        },
        move |result| {
            let outcome = result?;
            let value = if outcome.value.get("fallback").and_then(Value::as_bool) == Some(true) {
                let Some(doc) = ws.doc().filter(|d| d.id == doc_id) else {
                    return Err("The document is no longer open".to_string());
                };
                doc.sync();
                summary_json(&doc.signatures.get_untracked())
            } else {
                if let Some(doc) = ws.doc().filter(|d| d.id == doc_id) {
                    doc.sync();
                }
                outcome.value
            };
            if !command::from_automation() {
                let signed = value.get("signed").and_then(Value::as_u64).unwrap_or(0);
                let invalid = value.get("invalid").and_then(Value::as_u64).unwrap_or(0);
                let unknown = value.get("unknown").and_then(Value::as_u64).unwrap_or(0);
                let message = if signed == 0 {
                    "This document has no signatures".to_string()
                } else if invalid > 0 {
                    format!("{invalid} signature{} invalid", if invalid == 1 { "" } else { "s" })
                } else if unknown > 0 {
                    format!(
                        "{unknown} signature{} with unknown validity",
                        if unknown == 1 { "" } else { "s" }
                    )
                } else {
                    format!("All {signed} signature{} valid", if signed == 1 { "" } else { "s" })
                };
                toast::info(message);
            }
            Ok(value)
        },
    )
}

fn trust_path() -> Option<PathBuf> {
    Some(crate::data_dir()?.join("trusted-certificates.json"))
}

/// Loads the user's saved trusted certificates (PEM strings in the app data
/// folder). Unreadable entries are skipped.
fn load_trusted() -> Vec<Certificate> {
    let Some(path) = trust_path() else { return Vec::new() };
    let Ok(bytes) = std::fs::read(&path) else { return Vec::new() };
    let Ok(list) = serde_json::from_slice::<Vec<String>>(&bytes) else { return Vec::new() };
    list.iter().filter_map(|pem| digital::x509::load_certificates(pem.as_bytes()).ok()).flatten().collect()
}

fn save_trusted(certs: &[Certificate]) -> Result<(), String> {
    let path = trust_path().ok_or_else(|| "Couldn't find the app data folder".to_string())?;
    let dir = path.parent().ok_or_else(|| "Couldn't find the app data folder".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let pems: Vec<String> = certs.iter().map(digital::x509::to_pem).collect();
    let bytes =
        serde_json::to_vec_pretty(&pems).map_err(|e| format!("Couldn't save trusted certificates: {e}"))?;
    crate::doc::write_atomically(&path, &bytes)
}

/// Adds certificates to the session's trust store, saves them, revalidates
/// every open document and syncs its signatures into signals.
pub fn trust_certificates(ws: Workspace, certs: Vec<Certificate>) -> Result<(usize, usize), String> {
    let mut trusted = with_session(|s| s.trusted_certificates().to_vec());
    let mut added = 0usize;
    for cert in certs {
        if !trusted.iter().any(|t| t.raw == cert.raw) {
            trusted.push(cert);
            added += 1;
        }
    }
    if added > 0 {
        set_trusted(ws, trusted.clone())?;
    }
    Ok((added, trusted.len()))
}

/// Replaces the trusted certificates, saves them and checks every open
/// document's signatures again.
pub fn set_trusted(ws: Workspace, certs: Vec<Certificate>) -> Result<(), String> {
    save_trusted(&certs)?;
    with_session(|s| s.set_trusted_certificates(certs));
    for doc in ws.docs.get_untracked() {
        doc.sync();
    }
    Ok(())
}

fn command_trust(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let mut certs = Vec::new();
    if let Some(field) = args.opt::<String>("field")? {
        let entry = doc
            .signatures
            .get_untracked()
            .iter()
            .find(|e| e.field == field && e.certificate.is_some())
            .cloned()
            .ok_or_else(|| format!("The signature field \"{field}\" has no certificate to trust"))?;
        if let Some(cert) = entry.certificate {
            certs.push(cert);
        }
    }
    if let Some(path) = args.opt::<String>("certificate")? {
        let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read {path}: {e}"))?;
        let loaded = digital::x509::load_certificates(&bytes)
            .map_err(|e| format!("Couldn't read the certificate: {e}"))?;
        if loaded.is_empty() {
            return Err("The file holds no certificate".to_string());
        }
        certs.extend(loaded);
    }
    if certs.is_empty() && !command::from_automation() {
        return Err("Open the Signatures panel and choose Trust Signer on a signature".to_string());
    }
    if certs.is_empty() {
        return Err("pass field (a signature to trust) or certificate (a .pem/.cer file)".to_string());
    }
    if !command::from_automation() {
        crate::trust::ask(certs);
        return Ok(json!({ "prompted": true }));
    }
    let (added, total) = trust_certificates(ws, certs)?;
    let entries = doc.signatures.get_untracked();
    let mut value = summary_json(&entries);
    if let Some(obj) = value.as_object_mut() {
        obj.insert("trusted_added".into(), json!(added));
        obj.insert("trusted_count".into(), json!(total));
    }
    Ok(value)
}

// ===========================================================================
// Signatures panel
// ===========================================================================

/// The Signatures sidebar panel: each signature field with its signer, time,
/// validity and details, plus Sign and Trust actions.
pub fn panel(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let entries = doc.signatures.get();
            let header = div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(format!("{}", entries.len())))
                .child(
                    icon_button("signatures-validate", Icon::RefreshCw, "Validate all signatures", false)
                        .on_click(|_, _, _| command::trigger("sign.validate", Args::new())),
                )
                .child(
                    icon_button("signatures-trusted", Icon::ShieldCheck, "Trusted signers…", false)
                        .on_click(|_, _, _| command::trigger("sign.trusted", Args::new())),
                );
            let body: AnyElement = if entries.is_empty() {
                div()
                    .id("signatures-empty")
                    .debug_selector(|| "signatures-empty".into())
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(
                        div()
                            .text_size(t.scaled(13.))
                            .text_color(t.muted)
                            .text_center()
                            .child("This document has no signatures"),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("signatures-list")
                    .debug_selector(|| "signatures-list".into())
                    .size_full()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(entries.iter().enumerate().map(|(i, entry)| signature_card(doc, i, entry)))
                    .into_any_element()
            };
            sidebar::panel_frame(sidebar::SIGNATURES, Some(header.into_any_element()), body)
        }
    })
    .key(("signatures", doc.id.0 as usize))
}

fn status_look(entry: &SignatureEntry) -> (Icon, Hsla) {
    let t = use_theme();
    if !entry.signed {
        return (Icon::Signature, t.muted);
    }
    match entry.status {
        SigStatus::Valid => (Icon::ShieldCheck, t.accent),
        SigStatus::Unknown => (Icon::TriangleAlert, t.muted),
        SigStatus::Invalid => (Icon::X, t.danger),
    }
}

fn info_row(label: &'static str, value: impl Into<SharedString>) -> Div {
    let t = use_theme();
    div()
        .flex()
        .items_start()
        .gap_2()
        .child(div().w(px(48.)).flex_none().text_size(t.scaled(10.5)).text_color(t.muted).child(label))
        .child(div().flex_1().min_w_0().text_size(t.scaled(11.5)).text_color(t.text).child(value.into()))
}

fn signature_card(doc: Doc, index: usize, entry: &SignatureEntry) -> AnyElement {
    let t = use_theme();
    let (status_icon, tone) = status_look(entry);
    let selector = format!("signature-{index}");
    let title = if !entry.signed {
        "Unsigned signature field".to_string()
    } else {
        let who = entry
            .signer
            .clone()
            .or_else(|| entry.certificate.as_ref().map(|c| c.display_name()))
            .unwrap_or_else(|| "Unknown signer".to_string());
        if entry.certify.is_some() { format!("Certified by {who}") } else { format!("Signed by {who}") }
    };
    let subtitle = if entry.signed {
        format!("{} · Rev. {}", entry.field, entry.revision)
    } else {
        entry.field.clone()
    };
    let mut card = div()
        .id(("signature-card", index))
        .debug_selector(move || selector.clone())
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(t.border)
        .bg(t.background)
        .p_2()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .flex()
                .items_start()
                .gap_1p5()
                .child(div().flex_none().text_color(tone).child(icon(status_icon)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(t.scaled(12.))
                                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(div().text_size(t.scaled(10.5)).text_color(t.muted).child(subtitle)),
                ),
        )
        .child(
            div()
                .text_size(t.scaled(11.5))
                .text_color(tone)
                .font_weight(ripplet::gpui::FontWeight::MEDIUM)
                .child(entry.summary()),
        );
    if entry.signed {
        if let Some(signer) =
            entry.signer.clone().or_else(|| entry.certificate.as_ref().map(|c| c.subject.display()))
        {
            card = card.child(info_row("Signer", signer));
        }
        let time = entry.display_time().unwrap_or_else(|| "Unknown".to_string());
        card = card.child(info_row("Time", time));
        if let Some(reason) = entry.reason.clone().filter(|s| !s.is_empty()) {
            card = card.child(info_row("Reason", reason));
        }
        if let Some(location) = entry.location.clone().filter(|s| !s.is_empty()) {
            card = card.child(info_row("Location", location));
        }
        if let Some(contact) = entry.contact.clone().filter(|s| !s.is_empty()) {
            card = card.child(info_row("Contact", contact));
        }
        if let Some(cert) = &entry.certificate {
            card = card.child(info_row("Issued by", cert.issuer.display()));
            card = card.child(info_row("Valid", format!("{} to {}", cert.not_before, cert.not_after)));
        }
        if let Some(algorithm) = entry.algorithm.clone().filter(|s| !s.is_empty()) {
            card = card.child(info_row("Algorithm", algorithm));
        }
        if let Some(digest) = entry.digest.clone() {
            card = card.child(info_row("Digest", digest));
        }
        if let Some(timestamp_time) = entry.timestamp_time.clone() {
            card = card.child(info_row("Timestamp", timestamp_time));
        }
        if let Some(page) = entry.page
            && page < doc.pages.with_untracked(|p| p.len())
        {
            let info = doc.pages.with_untracked(|p| p.get(page).cloned());
            let rect = entry.rect;
            card = card.child(
                div()
                    .id(("signature-page", index))
                    .debug_selector(move || format!("signature-page-{index}"))
                    .text_size(t.scaled(11.5))
                    .text_color(t.accent)
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.text))
                    .on_click(move |_, _, _| {
                        viewer::show_page(doc, page);
                        if let (Some(rect), Some(info)) = (rect, info.clone()) {
                            let view_rect = user_rect_to_view(&info, rect);
                            viewer::reveal(doc, page, view_rect);
                        }
                    })
                    .child(format!("Go to page {}", page + 1)),
            );
        }
        if !entry.details.is_empty() {
            let details =
                div().flex().flex_col().gap_1().children(entry.details.iter().map(|line| {
                    div().text_size(t.scaled(10.5)).text_color(t.muted).child(format!("• {line}"))
                }));
            card = card.child(details);
        }
    }
    if !entry.signed {
        if entry.read_only {
            card = card.child(
                div()
                    .text_size(t.scaled(11.))
                    .text_color(t.muted)
                    .child("This field is read-only, so it can't be signed."),
            );
        } else {
            let field = entry.field.clone();
            card = card.child(
                button(SharedString::from(format!("sign-field-{index}")), "Sign this field…", Variant::Ghost)
                    .on_click(move |_, _, _| {
                        command::trigger("sign.digital", Args::new().with("field", field.clone()));
                    }),
            );
        }
    } else if entry.status == SigStatus::Unknown && entry.certificate.is_some() {
        let field = entry.field.clone();
        card = card.child(
            button(SharedString::from(format!("trust-signer-{index}")), "Trust Signer…", Variant::Ghost)
                .on_click(move |_, _, _| {
                    command::trigger("sign.trust", Args::new().with("field", field.clone()));
                }),
        );
    }
    card.into_any_element()
}

// ===========================================================================
// Commands
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignKind {
    Digital,
    Certify,
    CertifyInvisible,
}

impl SignKind {
    fn visible(self) -> bool {
        matches!(self, SignKind::Digital | SignKind::Certify)
    }

    fn is_certify(self) -> bool {
        matches!(self, SignKind::Certify | SignKind::CertifyInvisible)
    }
}

/// Parses a `[x0, y0, x1, y1]` rectangle argument in displayed-page points.
fn parse_rect_value(value: &Value) -> Result<[f32; 4], String> {
    let items = value.as_array().ok_or_else(|| "rect must be [x0, y0, x1, y1]".to_string())?;
    if items.len() != 4 {
        return Err("rect must be [x0, y0, x1, y1]".to_string());
    }
    let mut rect = [0f32; 4];
    for (i, item) in items.iter().enumerate() {
        let number = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())?;
        if !number.is_finite() {
            return Err("rect coordinates must be finite".to_string());
        }
        rect[i] = number as f32;
    }
    rect = [rect[0].min(rect[2]), rect[1].min(rect[3]), rect[0].max(rect[2]), rect[1].max(rect[3])];
    if rect[2] - rect[0] < MIN_SIGN_SIDE || rect[3] - rect[1] < MIN_SIGN_SIDE {
        return Err("rect is too small: draw a larger signature area".to_string());
    }
    Ok(rect)
}

fn permissions_arg(args: &Args) -> Result<Option<u8>, String> {
    let raw =
        args.opt::<i64>("permissions")?.or(args.opt::<i64>("permission")?).or(args.opt::<i64>("level")?);
    match raw {
        None => Ok(None),
        Some(value) if (1..=3).contains(&value) => Ok(Some(value as u8)),
        Some(_) => {
            Err("permissions must be 1 (none), 2 (form fill and signing) or 3 (also comments)".to_string())
        }
    }
}

fn certificate_arg(args: &Args) -> Result<Option<String>, String> {
    Ok(args
        .opt::<String>("certificate")?
        .or(args.opt::<String>("p12")?)
        .or(args.opt::<String>("cert")?)
        .or(args.opt::<String>("id")?)
        .or(args.opt::<String>("file")?))
}

fn arm_tool(doc: Doc, pending: Pending) -> CommandResult {
    let ui = ui();
    cancel_draft();
    ui.mode.set(Some(pending));
    if view::tool() != Tool::Sign {
        view::set_tool(Tool::Sign);
    }
    let _ = doc;
    let mode = match pending {
        Pending::Digital => "digital",
        Pending::Certify(_) => "certify",
    };
    Ok(json!({ "armed": true, "tool": "sign", "active": true, "mode": mode }))
}

fn command_sign(ws: Workspace, kind: SignKind, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let certificate = certificate_arg(args)?;
    let password = args.opt::<String>("password")?.or(args.opt::<String>("passphrase")?);
    let field = trim_opt(args.opt::<String>("field")?);
    let reason = args.opt::<String>("reason")?;
    let location = args.opt::<String>("location")?;
    let contact = args.opt::<String>("contact")?;
    let new_field_name = args.opt::<String>("name")?.or(args.opt::<String>("field_name")?);
    let output = args.opt::<String>("output")?.or(args.opt::<String>("out")?).map(PathBuf::from);
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    let current = doc.current.get_untracked().min(pages.len() - 1);
    let page = match args.opt::<Value>("page")? {
        Some(spec) => doc::resolve_page(&pages, current, &spec)?,
        None => current,
    };
    let view_rect = args.opt::<Value>("rect")?.as_ref().map(parse_rect_value).transpose()?;
    if kind == SignKind::CertifyInvisible && view_rect.is_some() {
        return Err(
            "sign.certify_invisible takes no rect; use sign.certify for a visible certification".to_string()
        );
    }
    let permission = permissions_arg(args)?;
    let certify = if kind.is_certify() { Some(permission.unwrap_or(DEFAULT_PERMISSION)) } else { None };
    if let Some(field) = &field {
        let signatures = doc.signatures.get_untracked();
        if let Some(entry) = signatures.iter().find(|e| e.field == *field) {
            if entry.signed {
                return Err(format!("The signature field \"{field}\" is already signed"));
            }
            if entry.read_only {
                return Err(format!("The signature field \"{field}\" is read-only"));
            }
        }
    }
    let user_rect = match view_rect {
        Some(rect) => {
            let info = pages.get(page).ok_or_else(|| "The page no longer exists".to_string())?;
            Some(view_rect_to_user(info, rect))
        }
        None => None,
    };
    if command::from_automation() {
        let certificate = certificate
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "pass certificate (a .p12 or .pfx file) to sign from automation".to_string())?;
        if kind.visible() && field.is_none() && user_rect.is_none() {
            return Err("pass rect [x0, y0, x1, y1] or field to sign from automation".to_string());
        }
        let output = match output {
            Some(path) => path,
            None => doc.path.get_untracked().ok_or_else(|| {
                "The document has no file yet; pass output to save the signed document".to_string()
            })?,
        };
        let request = SignRequest {
            certificate: PathBuf::from(certificate),
            password: password.unwrap_or_default(),
            page,
            rect: user_rect,
            field,
            certify,
            reason: trim_opt(reason),
            location: trim_opt(location),
            contact: trim_opt(contact),
            new_field_name: trim_opt(new_field_name),
            appearance: Appearance::default(),
            output,
        };
        return start_signing_job(doc, request, None);
    }
    with_session(|s| s.check_signable(doc.id)).map_err(|e| e.to_string())?;
    let prefill = Prefill { certificate, password, reason, location, contact, field_name: new_field_name };
    match kind {
        SignKind::Digital | SignKind::Certify => {
            if field.is_some() || user_rect.is_some() {
                let target = Target { doc: doc.id, page, rect: user_rect, field, certify };
                open_dialog(doc, target, prefill)?;
                return Ok(json!({
                    "prompted": true,
                    "mode": if certify.is_some() { "certify" } else { "digital" },
                }));
            }
            let pending = match certify {
                Some(level) => Pending::Certify(level),
                None => Pending::Digital,
            };
            arm_tool(doc, pending)
        }
        SignKind::CertifyInvisible => {
            open_dialog(doc, Target { doc: doc.id, page, rect: None, field, certify }, prefill)?;
            Ok(json!({ "prompted": true, "mode": "certify_invisible" }))
        }
    }
}

fn command_panel(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let Some(side) = sidebar() else {
        return Err("The sidebar is not ready".to_string());
    };
    let open = args.opt::<bool>("open")?.unwrap_or(true);
    side.panel.set(open.then_some(sidebar::SIGNATURES));
    let entries = doc.signatures.get_untracked();
    let mut value = summary_json(&entries);
    if let Some(obj) = value.as_object_mut() {
        obj.insert("panel".into(), json!("signatures"));
        obj.insert("open".into(), json!(open));
    }
    Ok(value)
}

/// Registers the `sign.*` commands and the Signatures panel command.
pub fn register_commands(ws: Workspace, side: Sidebar) {
    APP.with(|slot| *slot.borrow_mut() = Some((ws, side)));
    let common = |cmd: Command| {
        cmd.category("Sign")
            .param(Param::string("certificate", "PKCS #12 certificate file (.p12 or .pfx)").optional())
            .param(Param::string("password", "Certificate password").optional())
            .param(Param::string("field", "Existing unsigned signature field to sign").optional())
            .param(Param::json("page", "Page number from 1 or label for a visible signature (defaults to the shown page)").optional())
            .param(Param::json("rect", "Visible signature box [x0, y0, x1, y1] in page points (top-left origin)").optional())
            .param(Param::string("reason", "Reason for signing").optional())
            .param(Param::string("location", "Location of signing").optional())
            .param(Param::string("contact", "Contact information for the signer").optional())
            .param(Param::string("name", "Name for the new signature field (default Signature1, Signature2, …)").optional())
            .param(Param::string("output", "Where to save the signed PDF (asks in a dialog when left out interactively; defaults to the document's file from automation)").optional())
            .enabled_when(move || ws.doc().is_some())
    };
    command::register(
        common(Command::new("sign.digital", "Digitally sign"))
            .description(
                "Sign with a PKCS #12 (.p12/.pfx) certificate: drag a signature rectangle on the page, click an empty signature field, or sign from automation with `certificate`, `password`, `page` and `rect` (or `field`) and `output`",
            )
            .run_with(move |args| command_sign(ws, SignKind::Digital, args)),
    );
    command::register(
        common(Command::new("sign.certify", "Certify (visible signature)"))
            .description(
                "Certify the document with a visible signature (DocMDP), choosing a PKCS #12 certificate and password in the dialog, or from automation with `certificate`, `password`, `page`, `rect` and `output`",
            )
            .param(Param::integer("permissions", "Permitted actions after certifying: 1 none, 2 form fill and signing (default), 3 also comments").optional())
            .run_with(move |args| command_sign(ws, SignKind::Certify, args)),
    );
    command::register(
        common(Command::new("sign.certify_invisible", "Certify (invisible signature)"))
            .description(
                "Certify the document with an invisible signature (DocMDP), choosing a PKCS #12 certificate and password in the dialog, or from automation with `certificate`, `password` and `output`",
            )
            .param(Param::integer("permissions", "Permitted actions after certifying: 1 none, 2 form fill and signing (default), 3 also comments").optional())
            .run_with(move |args| command_sign(ws, SignKind::CertifyInvisible, args)),
    );
    command::register(
        Command::new("sign.validate", "Validate all signatures")
            .category("Sign")
            .description("Validate every signature field in the document and report each signature's signer, signing time and validity")
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| validate_command(ws)),
    );
    command::register(
        Command::new("sign.panel", "Signatures panel")
            .category("Sign")
            .description(
                "Open the Signatures panel listing each signature's signer, signing time and validity",
            )
            .param(Param::boolean("open", "Open (true, default) or close the Signatures panel").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_panel(ws, args)),
    );
    command::register(
        Command::new("sign.trust", "Trust signer certificate")
            .category("Sign")
            .description("Add a signature's signer certificate (by `field`) or a certificate file (by `certificate`, PEM or DER) to the trusted certificates and revalidate")
            .param(Param::string("field", "Signature field whose signer certificate to trust").optional())
            .param(Param::string("certificate", "PEM or DER certificate file to trust").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_trust(ws, args)),
    );
    command::register(
        Command::new("sign.cancel", "Cancel signing")
            .category("Sign")
            .description("Leave the Sign tool and clear any signature rectangle being drawn")
            .keys("escape")
            .hide_from_palette()
            .enabled_when(move || {
                view::tool() == Tool::Sign
                    && ws.doc().is_some()
                    && !dialog_open()
                    && !crate::safety::prompt_open()
                    && !view::is_read_mode()
            })
            .run_with(move |_| {
                cancel_draft();
                view::set_tool(Tool::Select);
                Ok(json!({ "active": view::tool() == Tool::Sign, "cancelled": true }))
            }),
    );
}
