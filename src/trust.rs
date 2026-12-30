//! Which signers the user trusts: asking before one is added, with the
//! fingerprint to compare, and the list to take trust back.
//!
//! A signature by a trusted signer shows as valid in every document, and
//! anyone can make a certificate with any name in it.

use std::cell::{Cell, RefCell};

use pdfcraft_engine::sign::Certificate;
use ripplet::command::{self, Command, CommandResult, Param};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Workspace, with_session};
use crate::view::use_theme;

#[derive(Clone, Copy)]
struct State {
    ws: Workspace,
    asking: Signal<bool>,
    list: Signal<bool>,
    /// Bumped when the trusted certificates change.
    version: Signal<u64>,
}

thread_local! {
    static STATE: Cell<Option<State>> = const { Cell::new(None) };
    /// The certificates the question is about.
    static ASKED: RefCell<Vec<Certificate>> = const { RefCell::new(Vec::new()) };
}

/// Call once in the app's root component.
pub fn init(ws: Workspace) {
    STATE.set(Some(State { ws, asking: signal(false), list: signal(false), version: signal(0) }));
}

fn trusted() -> Vec<Certificate> {
    with_session(|s| s.trusted_certificates().to_vec())
}

/// Asks whether to trust the signers with these certificates.
pub fn ask(certs: Vec<Certificate>) {
    let Some(state) = STATE.get() else { return };
    ASKED.set(certs);
    state.asking.set(true);
}

fn confirm(state: State) {
    let certs = ASKED.take();
    match crate::sign::trust_certificates(state.ws, certs) {
        Ok((added, _)) => {
            state.version.update(|v| *v += 1);
            toast::success(format!("Trusted {added} signer{}", if added == 1 { "" } else { "s" }));
        }
        Err(e) => {
            toast::error(e);
        }
    }
    state.asking.set(false);
}

/// Stops trusting the certificate with this SHA-256 fingerprint.
fn untrust(ws: Workspace, fingerprint: &str) -> Result<(), String> {
    let hex = |s: &str| s.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_uppercase();
    let mut certs = trusted();
    let before = certs.len();
    certs.retain(|c| hex(&c.fingerprint()) != hex(fingerprint));
    if certs.len() == before {
        return Err("No trusted signer has this fingerprint".to_string());
    }
    crate::sign::set_trusted(ws, certs)?;
    if let Some(state) = STATE.get() {
        state.version.update(|v| *v += 1);
    }
    Ok(())
}

pub fn dialogs() -> AnyElement {
    let Some(state) = STATE.get() else { return div().into_any_element() };
    div()
        .child(crate::view::dialog(state.asking, "Trust this signer?", move || question(state)))
        .child(crate::view::dialog(state.list, "Trusted signers", move || list(state)))
        .into_any_element()
}

/// Who a certificate says it belongs to, and what tells it from others.
fn details(cert: &Certificate) -> Div {
    let t = use_theme();
    let row = |label: &'static str, value: String| {
        div()
            .flex()
            .gap_2()
            .text_size(t.scaled(12.))
            .child(div().w(px(84.)).flex_none().text_color(t.muted).child(label))
            .child(div().flex_1().min_w_0().text_color(t.text).child(short(&value, 300)))
    };
    let issuer = if cert.is_self_signed() { "Themselves".to_string() } else { cert.issuer.display_name() };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(row("Name", cert.subject.display_name()))
        .when_some(cert.subject.email().map(String::from), |d, email| d.child(row("Email", email)))
        .child(row("Issued by", issuer))
        .child(row("Valid", format!("{} to {}", cert.not_before, cert.not_after)))
        .child(row("SHA-256", cert.fingerprint()))
}

/// At most `most` characters of a text that a document supplied.
pub fn short(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

fn question(state: State) -> impl IntoElement {
    let t = use_theme();
    let certs = ASKED.with_borrow(|c| c.iter().map(details).collect::<Vec<_>>());
    let issues = ASKED.with_borrow(|c| c.iter().any(|c| c.is_ca));
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(
            "Their signatures will show as valid in every document. Anyone can make a certificate with \
             any name, so first compare the SHA-256 fingerprint with one you got from the signer some \
             other way.",
        ))
        .when(issues, |d| {
            d.child(div().text_size(t.scaled(13.)).font_weight(ripplet::gpui::FontWeight::MEDIUM).child(
                "This certificate can issue others. Trusting it also trusts everyone it issues one to, \
                 under any name.",
            ))
        })
        .children(certs)
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                // First, so that it has the focus: Enter must not trust anyone.
                .child(
                    button("trust-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| state.asking.set(false)),
                )
                .child(
                    button("trust-confirm", "Trust Signer", Variant::Primary)
                        .on_click(move |_, _, _| confirm(state)),
                ),
        )
}

fn list(state: State) -> impl IntoElement {
    let t = use_theme();
    state.version.track();
    let certs = trusted();
    let empty = certs.is_empty();
    let rows = certs.into_iter().enumerate().map(move |(i, cert)| {
        let fingerprint = cert.fingerprint();
        div()
            .flex()
            .items_start()
            .gap_3()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(t.border)
            .child(details(&cert).flex_1().min_w_0())
            .child(
                button(SharedString::from(format!("untrust-{i}")), "Stop Trusting", Variant::Ghost).on_click(
                    move |_, _, _| {
                        if let Err(e) = untrust(state.ws, &fingerprint) {
                            toast::error(e);
                        }
                    },
                ),
            )
    });
    div()
        .w(px(600.))
        .flex()
        .flex_col()
        .gap_3()
        .when(empty, |d| {
            d.child(div().text_size(t.scaled(13.)).text_color(t.muted).child(
                "You don't trust any signers yet. Open a signed document and choose Trust Signer in the \
                 Signatures panel.",
            ))
        })
        .child(
            div()
                .id("trusted-list")
                .max_h(px(380.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .children(rows),
        )
        .child(div().flex().justify_end().child(
            button("trusted-close", "Close", Variant::Primary).on_click(move |_, _, _| state.list.set(false)),
        ))
}

pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("sign.trusted", "Trusted Signers…")
            .category("Sign")
            .description("List the signers whose signatures count as valid, and stop trusting them")
            .run_with(move |_| -> CommandResult {
                if !command::from_automation() {
                    if let Some(state) = STATE.get() {
                        state.list.set(true);
                    }
                    return Ok(json!({ "prompted": true }));
                }
                let list: Vec<Value> = trusted()
                    .iter()
                    .map(|c| json!({ "name": c.subject.display_name(), "sha256": c.fingerprint() }))
                    .collect();
                Ok(json!({ "trusted": list }))
            }),
    );
    command::register(
        Command::new("sign.untrust", "Stop trusting a signer")
            .category("Sign")
            .description("Remove a certificate from the trusted signers, by its SHA-256 fingerprint")
            .param(Param::string("sha256", "The certificate's fingerprint, as sign.trusted lists it"))
            .hide_from_palette()
            .run_with(move |args| {
                untrust(ws, &args.get::<String>("sha256")?)?;
                Ok(json!({ "trusted_count": trusted().len() }))
            }),
    );
}
