//! Embedded file attachments: the engine's attachment list mirrored into
//! signals, the Attachments sidebar panel and the `attachments.*` commands.
//!
//! Reading an attachment decodes its embedded stream, which can be large, so
//! extraction runs off the UI thread through [`crate::jobs`] with progress and
//! cancel. Open writes the file to a temporary folder and hands it to the
//! desktop's default handler; Save as writes it to the chosen path.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use pdfcraft_engine::Document;
use pdfcraft_render::AttachmentSource;
use ripplet::command::{self, Command, Param};
use ripplet::prelude::*;
use ripplet::ui::icon_button;
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace, file_size, with_document};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::sidebar::{ATTACHMENTS, panel_frame};
use crate::view::use_theme;

/// One embedded file (or file-attachment annotation) as the UI sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentInfo {
    /// The attachment's displayed file name.
    pub name: String,
    /// Name-tree key for a document-level attachment.
    pub key: Option<String>,
    /// 0-based page index of a file-attachment annotation.
    pub page: Option<usize>,
    pub description: Option<String>,
    /// The file's size in bytes, when the document reports one.
    pub size: Option<usize>,
    /// The `/Params /Size` the file declares when it differs from `size`.
    pub declared_size: Option<usize>,
    /// Whether the file specification contains a `/Desc` entry.
    pub has_description: bool,
}

impl AttachmentInfo {
    /// Whether the attachment lives in the document's `/EmbeddedFiles`
    /// name tree (rather than on a page annotation).
    pub fn is_document(&self) -> bool {
        self.key.is_some()
    }

    /// The attachment's detail line for the panel and automation.
    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if let Some(size) = self.size {
            parts.push(file_size(size));
        }
        if let Some(page) = self.page {
            parts.push(format!("page {}", page + 1));
        }
        if let Some(description) = &self.description
            && !description.trim().is_empty()
        {
            parts.push(description.trim().to_string());
        }
        parts.join(" · ")
    }

    /// The attachment as automation JSON.
    pub fn json(&self) -> Value {
        json!({
            "name": self.name,
            "key": self.key,
            "source": if self.is_document() { "document" } else { "annotation" },
            "page": self.page.map(|p| p + 1),
            "size": self.size,
            "size_text": self.size.map(file_size),
            "declared_size": self.declared_size,
            "description": self.description,
            "has_description": self.has_description,
        })
    }
}

/// Copies the engine's attachment list into UI data, in engine order so an
/// attachment's index addresses the live engine list too.
pub fn snapshot(doc: &Document) -> Vec<AttachmentInfo> {
    doc.info
        .attachments
        .iter()
        .map(|attachment| {
            let (key, page) = match &attachment.source {
                AttachmentSource::Document { key } => (Some(key.clone()), None),
                AttachmentSource::Annotation { page, .. } => (None, Some(*page)),
            };
            AttachmentInfo {
                name: attachment.name.clone(),
                key,
                page,
                description: attachment.description.clone(),
                size: attachment.size,
                declared_size: attachment.declared_size,
                has_description: attachment.has_description,
            }
        })
        .collect()
}

/// The attachments as automation JSON.
fn attachments_json(list: &[AttachmentInfo]) -> Vec<Value> {
    list.iter().map(AttachmentInfo::json).collect()
}

/// The `attachments.list` result.
fn list_json(doc: Doc) -> Value {
    let list = doc.attachments.get_untracked();
    json!({
        "count": list.len(),
        "attachments": attachments_json(&list),
    })
}

/// The attachment a command is about: by its place in the list, from 1, as
/// several can have one name, or by name or document-level key.
fn wanted(list: &[AttachmentInfo], args: &Args) -> Result<usize, String> {
    match args.opt::<usize>("index")? {
        Some(at) if (1..=list.len()).contains(&at) => Ok(at - 1),
        Some(at) => Err(format!("There is no attachment {at}: the document has {}", list.len())),
        None => find_index(list, &args.get::<String>("name")?),
    }
}

/// Finds an attachment by its name or document-level key.
fn find_index(list: &[AttachmentInfo], name: &str) -> Result<usize, String> {
    if let Some(index) = list.iter().position(|a| a.key.as_deref() == Some(name) || a.name == name) {
        return Ok(index);
    }
    if list.is_empty() {
        return Err("This document has no attachments".to_string());
    }
    let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
    Err(format!("The document has no attachment named \"{name}\" (it has {})", names.join(", ")))
}

/// A file name safe to use under the temporary folder or the save dialog.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String =
        base.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':') { '_' } else { c }).collect();
    let trimmed = cleaned.trim().trim_matches('.');
    let name = if trimmed.is_empty() { "attachment" } else { trimmed };
    // File systems allow 255 bytes. Cut the stem, so the type stays visible.
    const MAX: usize = 200;
    if name.len() <= MAX {
        return name.to_string();
    }
    let ext = name.rfind('.').map(|i| &name[i..]).filter(|ext| ext.len() <= 20).unwrap_or("");
    format!("{}{ext}", &name[..name.floor_char_boundary(MAX - ext.len())])
}

/// File types the desktop may run rather than show.
const RUNNABLE: &[&str] = &[
    "action",
    "app",
    "appimage",
    "application",
    "appref-ms",
    "bash",
    "bat",
    "chm",
    "cmd",
    "com",
    "command",
    "cpl",
    "csh",
    "deb",
    "desktop",
    "dmg",
    "exe",
    "fileloc",
    "flatpakref",
    "gadget",
    "hta",
    "inetloc",
    "inf",
    "jar",
    "jnlp",
    "js",
    "jse",
    "ksh",
    "lnk",
    "mpkg",
    "msc",
    "msi",
    "msix",
    "msp",
    "pif",
    "pkg",
    "pl",
    "ps1",
    "py",
    "pyw",
    "pyz",
    "pyzw",
    "rb",
    "reg",
    "rpm",
    "run",
    "scf",
    "scpt",
    "scr",
    "sct",
    "settingcontent-ms",
    "sh",
    "snap",
    "terminal",
    "tool",
    "url",
    "vb",
    "vbe",
    "vbs",
    "webloc",
    "workflow",
    "ws",
    "wsf",
    "wsh",
    "xll",
    "zsh",
];

/// Whether opening a file called `name` could run it. A PDF's attachments
/// come from whoever made the PDF, so those are only ever saved.
fn could_run(name: &str) -> bool {
    let name = name.trim_end_matches([' ', '.']);
    name.rsplit_once('.').is_some_and(|(_, ext)| RUNNABLE.iter().any(|r| ext.eq_ignore_ascii_case(r)))
}

/// Hands `path` to the desktop's default handler. An error when nothing
/// opens files like it, where the system says so.
fn open_in_default(path: &Path) -> Result<(), String> {
    crate::outside_the_app()?;
    let program = match std::env::consts::OS {
        "macos" => "open",
        "windows" => "explorer",
        _ => "xdg-open",
    };
    let mut child = ripplet::program(program)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn't open {}: {e}", path.display()))?;
    if cfg!(windows) {
        // Explorer ends with an error even when it worked.
        return Ok(());
    }
    opened(&mut child)
}

/// Waits a moment for a program that hands a file on. One that still runs
/// then shows the file itself.
fn opened(child: &mut std::process::Child) -> Result<(), String> {
    for _ in 0..30 {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                return Err("No program on this computer opens this kind of file. Use Save As".to_string());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(_) => break,
        }
    }
    Ok(())
}

/// The bytes and password needed to decode an attachment off the UI thread.
fn extraction_source(doc: Doc, index: usize) -> Result<(std::sync::Arc<Vec<u8>>, Option<String>), String> {
    with_document(doc.id, |d| d.info.attachments.get(index).map(|_| (d.bytes.clone(), d.password.clone())))
        .flatten()
        .ok_or_else(|| "The attachment no longer exists".to_string())
}

/// Extracts attachment `index` into a temporary file and opens it with the
/// desktop's default handler, off the UI thread.
pub fn start_open(ws: Workspace, doc: Doc, index: usize) -> Result<Value, String> {
    let attachment = with_document(doc.id, |d| d.info.attachments.get(index).cloned())
        .flatten()
        .ok_or_else(|| "The attachment no longer exists".to_string())?;
    let file_name = safe_name(&attachment.name);
    if could_run(&file_name) {
        return Err(format!("{file_name} could run as a program. Use Save As if you trust it."));
    }
    let (bytes, password) = extraction_source(doc, index)?;
    let name = attachment.name.clone();
    jobs::run(
        "Opening attachment…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.15);
            let data = pdfcraft_render::attachment_data(&bytes, password.as_deref(), &attachment)?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.75);
            let path = crate::files::lend(&file_name, &data)?;
            if let Err(e) = open_in_default(&path) {
                crate::files::take_back(&path);
                return Err(e);
            }
            ctx.progress(1.0);
            Ok(Outcome {
                value: json!({
                    "opened": true,
                    "name": name,
                    "path": path.display().to_string(),
                    "temp": true,
                    "bytes": data.len(),
                }),
                open: None,
                toast: None,
            })
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Decodes attachment `index` and writes it to `path`, off the UI thread.
pub fn start_save(ws: Workspace, doc: Doc, index: usize, path: PathBuf) -> Result<Value, String> {
    let attachment = with_document(doc.id, |d| d.info.attachments.get(index).cloned())
        .flatten()
        .ok_or_else(|| "The attachment no longer exists".to_string())?;
    let (bytes, password) = extraction_source(doc, index)?;
    let name = attachment.name.clone();
    let path_display = path.display().to_string();
    jobs::run(
        "Saving attachment…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.15);
            let data = pdfcraft_render::attachment_data(&bytes, password.as_deref(), &attachment)?;
            ctx.commit()?;
            ctx.progress(0.75);
            crate::doc::write_atomically(&path, &data)?;
            ctx.progress(1.0);
            Ok(Outcome::toast(
                format!("Saved {name} to {path_display}"),
                json!({
                    "saved": true,
                    "name": name,
                    "path": path_display,
                    "bytes": data.len(),
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Asks where to save attachment `index`, then writes it there.
fn prompt_save(ws: Workspace, doc: Doc, index: usize) {
    let Some(attachment) = doc.attachments.with_untracked(|list| list.get(index).cloned()) else {
        return;
    };
    let dir = doc
        .path
        .get_untracked()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(crate::files::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    let file_name = safe_name(&attachment.name);
    spawn_local(async move {
        if let Some(path) = crate::doc::ask_save(doc, dir, &file_name).await
            && let Err(error) = start_save(ws, doc, index, path)
        {
            toast::error(error);
        }
    })
    .detach();
}

/// The Attachments sidebar panel: embedded files with name, size, description
/// and Open / Save as actions.
pub fn attachments_panel(doc: Doc) -> Component {
    component(move || {
        let rows = derived(move || doc.attachments.get().as_ref().clone());
        move |_, _| {
            let t = use_theme();
            let attachments = doc.attachments.get();
            let editable = doc.read_only.get().is_none();
            let header = div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child(format!("{}", attachments.len())),
                )
                .when(editable, |d| {
                    d.child(
                        icon_button("attachments-attach", Icon::FilePlus, "Attach a file…", false)
                            .on_click(|_, _, _| command::trigger("edit.attach", Args::new())),
                    )
                });
            let body: AnyElement = if attachments.is_empty() {
                div()
                    .id("attachments-empty")
                    .debug_selector(|| "attachments-empty".into())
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
                            .child("This document has no attachments"),
                    )
                    .into_any_element()
            } else {
                let list = virtual_list(
                    SharedString::from(format!("attachments-list-{}", doc.id.0)),
                    rows,
                    move |i, attachment: &AttachmentInfo| attachment_row(i, attachment),
                );
                div()
                    .id("attachments-list")
                    .debug_selector(|| "attachments-list".into())
                    .size_full()
                    .child(list.h_full())
                    .into_any_element()
            };
            panel_frame(ATTACHMENTS, Some(header.into_any_element()), body)
        }
    })
    .key(("attachments", doc.id.0 as usize))
}

/// One attachment row with its name, detail line and Open / Save as buttons.
fn attachment_row(index: usize, attachment: &AttachmentInfo) -> ripplet::gpui::Stateful<Div> {
    let t = use_theme();
    let name = attachment.name.clone();
    let open_name = attachment.name.clone();
    let save_name = attachment.name.clone();
    let detail = attachment.detail();
    let selector = format!("attachment-row-{index}");
    let open_selector = format!("attachment-open-{index}");
    let save_selector = format!("attachment-save-{index}");
    div()
        .id(("attachment-row", index))
        .debug_selector(move || selector.clone())
        .w_full()
        .h(px(48.))
        .flex()
        .flex_col()
        .justify_center()
        .gap_0p5()
        .px_2()
        .rounded_md()
        .hover(move |s| s.bg(t.border.opacity(0.25)))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(icon(Icon::FileText).size(px(14.)).text_color(t.muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(t.scaled(12.5))
                        .text_color(t.text)
                        .child(name),
                )
                .child(
                    div().debug_selector(move || open_selector.clone()).child(
                        icon_button(
                            ("attachment-open-btn", index),
                            Icon::ExternalLink,
                            format!("Open {open_name}"),
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            command::trigger("attachments.open", Args::new().with("index", index + 1));
                        }),
                    ),
                )
                .child(
                    div().debug_selector(move || save_selector.clone()).child(
                        icon_button(
                            ("attachment-save-btn", index),
                            Icon::Download,
                            format!("Save {save_name} as…"),
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            command::trigger("attachments.save", Args::new().with("index", index + 1));
                        }),
                    ),
                ),
        )
        .child(div().pl(px(20.)).truncate().text_size(t.scaled(11.)).text_color(t.muted).child(detail))
}

/// Registers the `attachments.*` commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("attachments.list", "List Attachments")
            .category("Document")
            .description("List the document's embedded files with name, size and description as JSON")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                Ok(list_json(doc))
            }),
    );
    command::register(
        Command::new("attachments.open", "Open Attachment")
            .category("Document")
            .description("Write an embedded file to a temporary file and open it with the default app")
            .param(Param::string("name", "The attachment's name or key").optional())
            .param(
                Param::integer("index", "Its place in the list, from 1, when several have one name")
                    .optional(),
            )
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let list = doc.attachments.get_untracked();
                let index = wanted(&list, args)?;
                start_open(ws, doc, index)
            }),
    );
    command::register(
        Command::new("attachments.save", "Save Attachment")
            .category("Document")
            .description("Save an embedded file to a path; asks for the path interactively when left out")
            .param(Param::string("name", "The attachment's name or key").optional())
            .param(
                Param::integer("index", "Its place in the list, from 1, when several have one name")
                    .optional(),
            )
            .param(
                Param::string("path", "Where to save the file (asks in a dialog when left out)").optional(),
            )
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let path = args.opt::<String>("path")?;
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let list = doc.attachments.get_untracked();
                let index = wanted(&list, args)?;
                if let Some(path) = path {
                    if path.trim().is_empty() {
                        return Err("Choose a path to save the attachment to".to_string());
                    }
                    return start_save(ws, doc, index, PathBuf::from(path));
                }
                if command::from_automation() {
                    return Err("pass path to save an attachment from automation".to_string());
                }
                prompt_save(ws, doc, index);
                Ok(json!({ "prompted": true, "name": list[index].name }))
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_file_nothing_opens_is_an_error() {
        let run = |name: &str| std::process::Command::new(name).spawn().unwrap();
        assert!(opened(&mut run("true")).is_ok());
        assert!(opened(&mut run("false")).unwrap_err().contains("Save As"));
    }

    #[test]
    fn programs_are_recognised_whatever_their_spelling() {
        for name in ["setup.exe", "Invoice.pdf.EXE", "run.sh", "a.desktop", "a.exe. ", "x.Jar"] {
            assert!(could_run(name), "{name}");
        }
        for name in ["report.pdf", "data.csv", "photo.png", "exe", "notes.txt", "README"] {
            assert!(!could_run(name), "{name}");
        }
    }

    #[test]
    fn long_names_fit_the_file_system_and_keep_their_type() {
        let name = safe_name(&format!("{}.exe", "\u{6587}".repeat(200)));
        assert!(name.len() <= 200, "{} bytes", name.len());
        assert!(could_run(&name));
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("a.pdf"), "a.pdf");
    }
}
