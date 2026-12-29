//! Document Properties: a tabbed dialog over the document's description,
//! fonts, advanced facts and security, and the snapshot it shows.
//!
//! The editable Description fields are applied through `Doc::apply` as one
//! undoable `Edit::Batch` of `Edit::SetInfo` edits, so the engine keeps the
//! information dictionary and its XMP copy in step. Everything is read from
//! the signals [`Doc::sync`](crate::doc::Doc::sync) fills from the engine.

use std::cell::RefCell;

use pdfcraft_engine::{Document, Edit};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace, file_size};
use crate::view::use_theme;

/// One editable Description entry, as read from `/Info` (and XMP).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DescriptionInfo {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub creator: String,
    pub producer: String,
    /// Creation date, formatted for people.
    pub created: String,
    /// Modification date, formatted for people.
    pub modified: String,
    pub created_raw: Option<String>,
    pub modified_raw: Option<String>,
}

impl DescriptionInfo {
    /// Reads the description from the live document.
    pub fn read(doc: &Document) -> Self {
        let raw_text = |key: &str| doc.info_value(key).filter(|v| !v.is_empty());
        let created_raw = raw_text("CreationDate");
        let modified_raw = raw_text("ModDate");
        let pretty =
            |raw: &Option<String>| raw.as_deref().map(pdfcraft_render::pretty_date).unwrap_or_default();
        Self {
            title: raw_text("Title").unwrap_or_default(),
            author: raw_text("Author").unwrap_or_default(),
            subject: raw_text("Subject").unwrap_or_default(),
            keywords: raw_text("Keywords").unwrap_or_default(),
            creator: raw_text("Creator").or_else(|| doc.info.creator.clone()).unwrap_or_default(),
            producer: raw_text("Producer").or_else(|| doc.info.producer.clone()).unwrap_or_default(),
            created: pretty(&created_raw),
            modified: pretty(&modified_raw),
            created_raw,
            modified_raw,
        }
    }

    /// The value of an editable key ("Title", "Author", …).
    pub fn field(&self, key: &str) -> &str {
        match key {
            "Title" => &self.title,
            "Author" => &self.author,
            "Subject" => &self.subject,
            "Keywords" => &self.keywords,
            _ => "",
        }
    }

    /// The description as automation JSON.
    pub fn json(&self) -> Value {
        json!({
            "title": self.title,
            "author": self.author,
            "subject": self.subject,
            "keywords": self.keywords,
            "creator": self.creator,
            "producer": self.producer,
            "created": self.created,
            "modified": self.modified,
            "created_raw": self.created_raw,
            "modified_raw": self.modified_raw,
        })
    }
}

/// One font the document references.
#[derive(Clone, Debug, PartialEq)]
pub struct FontEntry {
    pub name: String,
    pub kind: String,
    pub embedded: bool,
    pub subset: bool,
    pub encoding: Option<String>,
    pub substitute: Option<String>,
    pub substitution: Option<String>,
}

impl FontEntry {
    /// Reads the font list from the live document.
    pub fn read(doc: &Document) -> Vec<Self> {
        doc.info
            .fonts
            .iter()
            .map(|f| Self {
                name: f.name.clone(),
                kind: f.kind.clone(),
                embedded: f.embedded,
                subset: f.subset,
                encoding: f.encoding.clone(),
                substitute: f.substitute.clone(),
                substitution: f.substitution.clone(),
            })
            .collect()
    }

    /// "Type1 · WinAnsiEncoding · Embedded subset".
    pub fn detail(&self) -> String {
        let mut detail = if self.kind.is_empty() { "Unknown type".to_string() } else { self.kind.clone() };
        if let Some(encoding) = &self.encoding {
            detail.push_str(&format!(" · {encoding}"));
        }
        detail.push_str(if self.subset {
            " · Embedded subset"
        } else if self.embedded {
            " · Embedded"
        } else {
            " · Not embedded (substituted)"
        });
        detail
    }

    /// The font as automation JSON.
    pub fn json(&self) -> Value {
        json!({
            "name": self.name,
            "type": self.kind,
            "kind": self.kind,
            "embedded": self.embedded,
            "subset": self.subset,
            "encoding": self.encoding,
            "substitute": self.substitute,
            "substitution": self.substitution,
        })
    }
}

/// The Advanced facts about a document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AdvancedInfo {
    pub pdf_version: String,
    pub location: String,
    pub file_size: usize,
    pub file_size_text: String,
    pub page_count: usize,
    pub page_size: String,
    pub page_width: Option<f32>,
    pub page_height: Option<f32>,
    pub tagged: bool,
    pub linearized: bool,
    pub form_fields: usize,
    pub layers: usize,
    pub attachments: usize,
    pub comments: usize,
    pub javascript: bool,
    pub encrypted: bool,
    pub revisions: usize,
}

impl AdvancedInfo {
    /// Reads the advanced facts from the live document.
    pub fn read(doc: &Document) -> Self {
        let pages = &doc.info.pages;
        let (page_width, page_height) =
            pages.first().map_or((None, None), |p| (Some(p.width), Some(p.height)));
        let page_size = pages
            .first()
            .map(|p| format!("{:.0} × {:.0} pt", p.width, p.height))
            .unwrap_or_else(|| "—".to_string());
        let bytes = doc.bytes.len();
        Self {
            pdf_version: doc.info.pdf_version.clone(),
            location: doc.path.clone().unwrap_or_default(),
            file_size: bytes,
            file_size_text: file_size(bytes),
            page_count: pages.len(),
            page_size,
            page_width,
            page_height,
            tagged: doc.info.tagged,
            linearized: is_linearized(&doc.bytes),
            form_fields: doc.info.fields.len(),
            layers: doc.info.layers.len(),
            attachments: doc.info.attachments.len(),
            comments: doc.info.annotations.len(),
            javascript: doc.info.has_javascript,
            encrypted: doc.info.encrypted,
            revisions: doc.revision_ends().len(),
        }
    }

    /// The advanced facts as automation JSON.
    pub fn json(&self) -> Value {
        let bytes = self.file_size;
        json!({
            "pdf_version": self.pdf_version,
            "location": self.location,
            "file_size": bytes,
            "file_size_bytes": bytes,
            "file_size_text": self.file_size_text,
            "page_count": self.page_count,
            "page_size": self.page_size,
            "page_width": self.page_width,
            "page_height": self.page_height,
            "tagged": self.tagged,
            "linearized": self.linearized,
            "form_fields": self.form_fields,
            "layers": self.layers,
            "attachments": self.attachments,
            "comments": self.comments,
            "javascript": self.javascript,
            "encrypted": self.encrypted,
            "revisions": self.revisions,
        })
    }
}

/// Whether the file says it is a linearized PDF (its first object is the
/// `/Linearized` dictionary). The engine does not expose the flag, so the
/// header region of the file is checked, as viewers do.
fn is_linearized(bytes: &[u8]) -> bool {
    let Some(start) = bytes.windows(5).position(|w| w == b"%PDF-") else { return false };
    let end = (start + 4096).min(bytes.len());
    let head = &bytes[start..end];
    let needle = b"/Linearized";
    head.windows(needle.len()).position(|w| w == needle).is_some_and(|at| {
        head[at + needle.len()..]
            .iter()
            .find(|b| !b.is_ascii_whitespace())
            .is_some_and(|b| b.is_ascii_digit())
    })
}

/// The tabs of Document Properties.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Description,
    Fonts,
    Advanced,
    Security,
}

impl Tab {
    /// The machine-facing tab name.
    pub fn as_str(self) -> &'static str {
        match self {
            Tab::Description => "description",
            Tab::Fonts => "fonts",
            Tab::Advanced => "advanced",
            Tab::Security => "security",
        }
    }

    /// The tab's label.
    pub fn label(self) -> &'static str {
        match self {
            Tab::Description => "Description",
            Tab::Fonts => "Fonts",
            Tab::Advanced => "Advanced",
            Tab::Security => "Security",
        }
    }

    /// Parses a tab name (case-insensitive).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "description" | "general" => Some(Tab::Description),
            "fonts" | "font" => Some(Tab::Fonts),
            "advanced" => Some(Tab::Advanced),
            "security" | "permissions" | "password" => Some(Tab::Security),
            _ => None,
        }
    }
}

/// The properties snapshot as automation JSON.
pub fn snapshot_json(doc: Doc) -> Value {
    let description = doc.description.get_untracked();
    let fonts = doc.fonts.get_untracked();
    let advanced = doc.advanced.get_untracked();
    let security = doc.security.get_untracked();
    let read_only = doc.read_only.get_untracked();
    json!({
        "name": doc.name.get_untracked(),
        "path": doc.path.get_untracked(),
        "description": description.json(),
        "fonts": fonts.iter().map(FontEntry::json).collect::<Vec<_>>(),
        "font_count": fonts.len(),
        "advanced": advanced.json(),
        "security": security.json(),
        "read_only": read_only.is_some(),
        "read_only_reason": read_only,
        "restricted": security.restricted,
        "encrypted": security.encrypted,
        "properties": doc.info.get_untracked().iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
    })
}

/// Applies description changes as one undoable engine edit. Values unchanged
/// up to surrounding whitespace are skipped, so a no-op leaves redo alone.
pub fn apply_description(doc: Doc, updates: &[(&str, String)]) -> Result<(), String> {
    let current = doc.description.get_untracked();
    let mut edits = Vec::new();
    for (key, value) in updates {
        let value = value.trim();
        if current.field(key).trim() != value {
            edits.push(Edit::SetInfo { key: (*key).to_string(), value: value.to_string() });
        }
    }
    if edits.is_empty() {
        return Ok(());
    }
    doc.apply(Edit::Batch { label: "Change document properties".to_string(), edits })
}

// ===========================================================================
// Dialog
// ===========================================================================

#[derive(Clone, Copy)]
struct PropertiesDialog {
    open: Signal<bool>,
    tab: Signal<Tab>,
    doc: Signal<Option<Doc>>,
    title: Signal<String>,
    author: Signal<String>,
    subject: Signal<String>,
    keywords: Signal<String>,
    error: Signal<String>,
}

thread_local! {
    static DIALOG: RefCell<Option<PropertiesDialog>> = const { RefCell::new(None) };
}

/// Creates the properties dialog's signals. Call once in the app's setup.
pub fn init() {
    DIALOG.with(|slot| {
        *slot.borrow_mut() = Some(PropertiesDialog {
            open: signal(false),
            tab: signal(Tab::Description),
            doc: signal(None),
            title: signal(String::new()),
            author: signal(String::new()),
            subject: signal(String::new()),
            keywords: signal(String::new()),
            error: signal(String::new()),
        });
    });
}

fn state() -> Option<PropertiesDialog> {
    DIALOG.with(|slot| *slot.borrow())
}

/// Opens Document Properties for `doc`, on `tab`.
pub fn open(doc: Doc, tab: Tab) {
    let Some(dialog) = state() else { return };
    let description = doc.description.get_untracked();
    dialog.title.set(description.title.clone());
    dialog.author.set(description.author.clone());
    dialog.subject.set(description.subject.clone());
    dialog.keywords.set(description.keywords.clone());
    dialog.error.set(String::new());
    dialog.tab.set(tab);
    dialog.doc.set(Some(doc));
    dialog.open.set(true);
}

fn close(dialog: PropertiesDialog) {
    dialog.open.set(false);
    dialog.error.set(String::new());
}

fn confirm(dialog: PropertiesDialog) {
    let Some(doc) = dialog.doc.get_untracked() else {
        close(dialog);
        return;
    };
    let updates = [
        ("Title", dialog.title.get_untracked()),
        ("Author", dialog.author.get_untracked()),
        ("Subject", dialog.subject.get_untracked()),
        ("Keywords", dialog.keywords.get_untracked()),
    ];
    match apply_description(doc, &updates) {
        Ok(()) => close(dialog),
        Err(e) => {
            dialog.error.set(e);
        }
    }
}

/// Closes Document Properties when the active document changes or closes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(dialog) = state() else { return };
        if dialog.open.get_untracked() && dialog.doc.get_untracked().is_some_and(|doc| Some(doc.id) != active)
        {
            dialog.open.set(false);
        }
    });
}

/// The app-wide Document Properties modal, shown while it is open.
pub fn dialog() -> AnyElement {
    let Some(dialog) = state() else { return div().into_any_element() };
    crate::view::dialog(dialog.open, "Document Properties", move || dialog_body(dialog)).into_any_element()
}

fn dialog_body(dialog: PropertiesDialog) -> impl IntoElement {
    let t = use_theme();
    let tab = dialog.tab.get();
    let error = dialog.error.get();
    div()
        .w(px(500.))
        .flex()
        .flex_col()
        .gap_3()
        .child(tab_bar(
            "properties-tabs",
            dialog.tab,
            [
                (Tab::Description, Tab::Description.label()),
                (Tab::Fonts, Tab::Fonts.label()),
                (Tab::Advanced, Tab::Advanced.label()),
                (Tab::Security, Tab::Security.label()),
            ],
        ))
        .child(
            div()
                .id("properties-body")
                .flex()
                .flex_col()
                .gap_2()
                .min_h(px(200.))
                .max_h(px(430.))
                .overflow_y_scroll()
                .pr_1()
                .child(match tab {
                    Tab::Description => description_body(dialog).into_any_element(),
                    Tab::Fonts => fonts_body(dialog).into_any_element(),
                    Tab::Advanced => advanced_body(dialog).into_any_element(),
                    Tab::Security => security_body(dialog).into_any_element(),
                }),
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
                    button("properties-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| close(dialog)),
                )
                .child(
                    button("properties-ok", "OK", Variant::Primary).on_click(move |_, _, _| confirm(dialog)),
                ),
        )
}

fn description_body(dialog: PropertiesDialog) -> impl IntoElement {
    let t = use_theme();
    let Some(doc) = dialog.doc.get() else {
        return div().child("No document");
    };
    let description = doc.description.get();
    let read_only = doc.read_only.get();
    let editable = read_only.is_none();
    let mut rows: Vec<AnyElement> = Vec::new();
    if !editable {
        let reason = read_only.unwrap_or_else(|| "This document restricts editing".to_string());
        let security = doc.security.get();
        let mut note = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().text_size(t.scaled(12.)).text_color(t.muted).child(reason));
        if security.can_unlock {
            note = note.child(button("properties-unlock", "Unlock…", Variant::Ghost).on_click(
                move |_, _, _| {
                    close(dialog);
                    command::trigger("protect.unlock", Args::new());
                },
            ));
        }
        rows.push(note.into_any_element());
    }
    let fields: [(&'static str, &str, Signal<String>); 4] = [
        ("Title", &description.title, dialog.title),
        ("Author", &description.author, dialog.author),
        ("Subject", &description.subject, dialog.subject),
        ("Keywords", &description.keywords, dialog.keywords),
    ];
    for (label, value, field) in fields {
        if editable {
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label_cell(label))
                    .child(
                        div().flex_1().min_w_0().child(
                            text_input(field)
                                .key(format!("properties-field-{label}"))
                                .text_size(t.scaled(13.))
                                .placeholder(label)
                                .on_submit(move |_| confirm(dialog)),
                        ),
                    )
                    .into_any_element(),
            );
        } else {
            rows.push(property_row(("description", label), label, value.to_string()).into_any_element());
        }
    }
    rows.push(
        property_row(("description", "Creator"), "Creator", description.creator.clone()).into_any_element(),
    );
    rows.push(
        property_row(("description", "Producer"), "Producer", description.producer.clone())
            .into_any_element(),
    );
    rows.push(
        property_row(("description", "Created"), "Created", description.created.clone()).into_any_element(),
    );
    rows.push(
        property_row(("description", "Modified"), "Modified", description.modified.clone())
            .into_any_element(),
    );
    div().flex().flex_col().gap_2().children(rows)
}

fn fonts_body(dialog: PropertiesDialog) -> impl IntoElement {
    let t = use_theme();
    let Some(doc) = dialog.doc.get() else {
        return div().child("No document");
    };
    let fonts = doc.fonts.get();
    if fonts.is_empty() {
        return div()
            .text_size(t.scaled(13.))
            .text_color(t.muted)
            .child("No fonts are referenced by the pages.");
    }
    div().flex().flex_col().gap_2().children(fonts.iter().enumerate().map(|(i, font)| {
        div()
            .id(("font-row", i))
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_size(t.scaled(13.)).text_color(t.text).child(font.name.clone()))
            .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(font.detail()))
            .when(font.substitution.is_some(), |d| {
                d.child(
                    div()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child(font.substitution.clone().unwrap_or_default()),
                )
            })
    }))
}

fn advanced_body(dialog: PropertiesDialog) -> impl IntoElement {
    let Some(doc) = dialog.doc.get() else {
        return div().child("No document");
    };
    let advanced = doc.advanced.get();
    let rows = [
        ("PDF version", advanced.pdf_version.clone()),
        ("Page size", advanced.page_size.clone()),
        ("Number of pages", advanced.page_count.to_string()),
        ("File size", advanced.file_size_text.clone()),
        ("Tagged PDF", yes_no(advanced.tagged)),
        ("Linearized", yes_no(advanced.linearized)),
        ("Form fields", advanced.form_fields.to_string()),
        ("Layers", advanced.layers.to_string()),
        ("Attachments", advanced.attachments.to_string()),
        ("Comments", advanced.comments.to_string()),
        ("JavaScript", yes_no(advanced.javascript)),
        ("Revisions", advanced.revisions.to_string()),
        ("Location", advanced.location.clone()),
    ];
    div().flex().flex_col().gap_2().children(
        rows.into_iter()
            .map(|(label, value)| property_row(("advanced", label), label, value).into_any_element()),
    )
}

fn security_body(dialog: PropertiesDialog) -> impl IntoElement {
    let t = use_theme();
    let Some(doc) = dialog.doc.get() else {
        return div().child("No document");
    };
    let security = doc.security.get();
    if !security.encrypted && security.method.is_none() {
        let mut rows: Vec<AnyElement> = vec![
            property_row(("security", "method"), "Security method", "No security").into_any_element(),
            property_row(("security", "restrictions"), "Restrictions", "None — everything is allowed")
                .into_any_element(),
        ];
        if security.allows_security_change {
            rows.push(
                div()
                    .flex()
                    .gap_2()
                    .child(button("security-protect", "Protect with Password…", Variant::Primary).on_click(
                        move |_, _, _| {
                            close(dialog);
                            command::trigger("protect.password", Args::new());
                        },
                    ))
                    .into_any_element(),
            );
        }
        return div().flex().flex_col().gap_2().children(rows);
    }
    let method = security.method.clone().unwrap_or_else(|| "Unknown".to_string());
    let mut rows: Vec<AnyElement> = vec![
        property_row(("security", "method"), "Security method", "Password security").into_any_element(),
        property_row(("security", "encryption"), "Encryption", method).into_any_element(),
        property_row(("security", "opened"), "Opened with", security.opened_with_label().to_string())
            .into_any_element(),
    ];
    if security.pending {
        rows.push(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child(
                    "This protection is applied in this session; it is written when the document is saved.",
                )
                .into_any_element(),
        );
    }
    rows.push(div().h(px(1.)).w_full().flex_none().bg(t.border).into_any_element());
    let perms = &security.permissions;
    let printing = if !perms.printing {
        "Not allowed".to_string()
    } else if perms.printing_high_quality {
        "Allowed (high resolution)".to_string()
    } else {
        "Allowed (low resolution)".to_string()
    };
    let allowed = |on: bool| if on { "Allowed" } else { "Not allowed" }.to_string();
    let permission_rows = [
        ("Printing", printing),
        ("Changing the document", allowed(perms.modification)),
        ("Document assembly", allowed(perms.assembly)),
        ("Content copying", allowed(perms.copying)),
        ("Content copying for accessibility", allowed(perms.accessibility)),
        ("Commenting", allowed(perms.annotation)),
        ("Filling of form fields", allowed(perms.form_filling)),
        ("Page extraction", allowed(perms.page_extraction)),
    ];
    for (label, value) in permission_rows {
        rows.push(property_row(("security-perm", label), label, value).into_any_element());
    }
    let mut actions: Vec<AnyElement> = Vec::new();
    if security.can_unlock {
        actions.push(
            button("security-unlock", "Unlock…", Variant::Primary)
                .on_click(move |_, _, _| {
                    close(dialog);
                    command::trigger("protect.unlock", Args::new());
                })
                .into_any_element(),
        );
    }
    if security.allows_security_change {
        actions.push(
            button("security-change", "Change settings…", Variant::Ghost)
                .on_click(move |_, _, _| {
                    close(dialog);
                    command::trigger("protect.password", Args::new());
                })
                .into_any_element(),
        );
        actions.push(
            button("security-remove", "Remove Security", Variant::Ghost)
                .on_click(move |_, _, _| {
                    close(dialog);
                    command::trigger("protect.remove", Args::new());
                })
                .into_any_element(),
        );
    }
    if !actions.is_empty() {
        rows.push(div().flex().flex_wrap().gap_2().children(actions).into_any_element());
    }
    div().flex().flex_col().gap_2().children(rows)
}

fn label_cell(label: impl Into<SharedString>) -> Div {
    let t = use_theme();
    div().w(px(96.)).flex_none().text_size(t.scaled(12.)).text_color(t.muted).child(label.into())
}

fn property_row(
    key: (&'static str, &'static str),
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> Div {
    let t = use_theme();
    let value = value.into();
    let shown: SharedString = if value.is_empty() { "—".into() } else { value };
    div().flex().items_start().gap_3().child(label_cell(label)).child(
        div()
            .flex_1()
            .min_w_0()
            .text_size(t.scaled(13.))
            .text_color(t.text)
            .child(selectable_text(shown).key(format!("{}-{}", key.0, key.1))),
    )
}

fn yes_no(on: bool) -> String {
    if on { "Yes" } else { "No" }.to_string()
}
