//! Printing: a Print dialog (page range, copies, fit or actual size) that
//! imposes a print-ready PDF with the engine's print support and hands it to
//! the system spooler. On Linux it writes the print-ready PDF to a temporary
//! file and runs `lp`, telling the user when `lp` isn't installed instead.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use std::process::Command as ProcessCommand;

use pdfcraft_engine::print as engine_print;
use pdfcraft_engine::print::{Content, Layout, Orientation, Settings, SizeMode, Subset, spool};
use ripplet::command::ParamKind;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, WorkerCopy, Workspace, with_document};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// How printed pages are fitted to the paper.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PrintSize {
    /// Fit each page to the sheet's printable area.
    #[default]
    Fit,
    /// Print at actual size (100%).
    Actual,
}

impl PrintSize {
    fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "fit" | "fit-to-page" | "fit-to-paper" => Some(PrintSize::Fit),
            "actual" | "actual-size" | "100" | "100%" => Some(PrintSize::Actual),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            PrintSize::Fit => "Fit",
            PrintSize::Actual => "Actual size",
        }
    }
}

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    range: Signal<String>,
    copies: Signal<f32>,
    size: Signal<PrintSize>,
    error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Creates the print dialog signals. Call once in the app's root component.
pub fn init() {
    let ui = Ui {
        open: signal(false),
        doc: signal(None),
        range: signal(String::new()),
        copies: signal(1.0),
        size: signal(PrintSize::Fit),
        error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

/// Closes the dialog when another document is in front, or none.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    crate::doc::close_with_document(
        ws,
        move || ui.doc.get_untracked().map(|d| d.id),
        move || {
            ui.open.set(false);
            ui.doc.set(None);
        },
    );
}

/// Opens the Print dialog for `doc`.
pub fn open(doc: Doc) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    batch(|| {
        ui.doc.set(Some(doc));
        ui.range.set(String::new());
        ui.copies.set(1.0);
        ui.size.set(PrintSize::Fit);
        ui.error.set(String::new());
        ui.open.set(true);
    });
}

fn close() {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    untrack(|| {
        ui.open.set(false);
        ui.error.set(String::new());
    });
}

/// The `lp` executable on `PATH`, if there is one.
#[cfg(target_os = "linux")]
fn find_lp() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join("lp")).find(|candidate| {
        candidate.is_file() && candidate.metadata().is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    })
}

/// Lays the document out as a print-ready PDF and prints it, or writes it to
/// `path` instead.
#[allow(clippy::too_many_arguments)]
fn print_document(
    ws: Workspace,
    doc: Doc,
    range: Option<&str>,
    copies: i64,
    size: PrintSize,
    path: Option<&Path>,
    printer: Option<&str>,
) -> Result<Value, String> {
    if !(1..=999).contains(&copies) {
        return Err("Copies must be between 1 and 999".to_string());
    }
    let allows_printing = with_document(doc.id, |d| d.allows_printing()).unwrap_or(false);
    if !allows_printing {
        return Err("This document doesn't allow printing".to_string());
    }
    doc::commit_open_edits(doc)?;
    let pages_info = doc.pages.get_untracked();
    let count = pages_info.len();
    if count == 0 {
        return Err("The document has no pages".to_string());
    }
    let labels: Vec<String> = pages_info.iter().map(|p| p.label.clone()).collect();
    let pages = engine_print::select_pages(
        count,
        range.map(str::trim).filter(|r| !r.is_empty()),
        &labels,
        Subset::All,
        false,
    )
    .map_err(|e| e.to_string())?;
    let layout = Layout::Size(match size {
        PrintSize::Fit => SizeMode::Fit,
        PrintSize::Actual => SizeMode::Actual,
    });
    let paper = pages
        .first()
        .and_then(|&page| pages_info.get(page))
        .and_then(|p| engine_print::matching_paper((f64::from(p.width), f64::from(p.height))))
        .and_then(|i| engine_print::PAPERS.get(i))
        .map_or(engine_print::PAPERS[0].1, |(_, dims)| *dims);
    let settings = Settings {
        pages: pages.clone(),
        paper,
        orientation: Orientation::Auto,
        layout,
        content: Content::DocumentAndMarkups,
        raster: None,
        crops: Vec::new(),
        area: None,
    };
    let sizes: Vec<(f64, f64)> =
        pages_info.iter().map(|p| (f64::from(p.width), f64::from(p.height))).collect();
    let mut job = spool::Job {
        printer: printer.map(str::to_string),
        copies: u32::try_from(copies).unwrap_or(1),
        collate: true,
        duplex: None,
        // "Fit" is to the paper in the printer, which may not be the one
        // guessed from the first page.
        scaling: match size {
            PrintSize::Fit => spool::Scaling::ShrinkToFit,
            PrintSize::Actual => spool::Scaling::Exact,
        },
        grayscale: false,
        grey_pages: false,
        title: doc.name.get_untracked(),
        options: Vec::new(),
        driver_settings: None,
    };
    if let Ok(sheets) = engine_print::layout(&sizes, &settings) {
        engine_print::add_cups_orientation(&mut job.options, &sheets);
    }
    #[cfg(target_os = "linux")]
    if path.is_none() && find_lp().is_none() {
        let message = "Printing isn't available: the lp command was not found".to_string();
        toast::error(message.clone());
        return Ok(json!({
            "printed": false,
            "available": false,
            "reason": message,
            "pages": pages.len(),
            "copies": copies,
        }));
    }
    let source = WorkerCopy::of(doc.id)?;
    let path = path.map(Path::to_path_buf);
    jobs::run(
        "Preparing to print…",
        move |ctx| {
            let (session, id) = source.open()?;
            ctx.progress(0.3);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let bytes = session.print_pdf(id, &settings).map_err(|e| e.to_string())?;
            ctx.progress(0.9);
            // Last chance to cancel: after this it is with the printer.
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            if let Some(path) = path {
                doc::write_atomically(&path, &bytes)?;
                return Ok(Outcome::toast(
                    format!("Saved print-ready PDF to {}", path.display()),
                    json!({
                        "printed": false,
                        "saved": true,
                        "path": path.display().to_string(),
                        "pages": pages.len(),
                        "copies": copies,
                        "bytes": bytes.len(),
                    }),
                ));
            }
            crate::outside_the_app()?;
            let (job_id, method) = submit(&bytes, &job)?;
            Ok(Outcome::toast(
                format!("Sent {} page(s) to the printer", pages.len()),
                json!({
                    "printed": true,
                    "available": true,
                    "printer": job.printer.as_deref().unwrap_or("default"),
                    "pages": pages.len(),
                    "copies": copies,
                    "job": job_id,
                    "bytes": bytes.len(),
                    "method": method,
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Hands the print-ready PDF to the spooler, returning the job's id and how
/// it was sent.
#[cfg(target_os = "linux")]
fn submit(bytes: &[u8], job: &spool::Job) -> Result<(String, &'static str), String> {
    let lp = find_lp().ok_or_else(|| "Printing isn't available: the lp command was not found".to_string())?;
    let dir = crate::files::private_temp_dir("print")?;
    let tmp = dir.join("print.pdf");
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("Couldn't write the print file {}: {e}", tmp.display()));
    }
    let mut args = spool::lp_args(job);
    args.push(tmp.display().to_string());
    let output = ProcessCommand::new(&lp).args(&args).output();
    let _ = std::fs::remove_dir_all(&dir);
    let output = output.map_err(|e| format!("Couldn't run lp: {e}"))?;
    if output.status.success() {
        return Ok((String::from_utf8_lossy(&output.stdout).trim().to_string(), "lp"));
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        format!("Printing failed: lp exited with {}", output.status)
    } else {
        format!("Printing failed: {stderr}")
    })
}

/// Hands the print-ready PDF to the spooler, returning the job's id and how
/// it was sent.
#[cfg(not(target_os = "linux"))]
fn submit(bytes: &[u8], job: &spool::Job) -> Result<(String, &'static str), String> {
    let id = spool::submit(bytes, job).map_err(|e| e.to_string())?;
    Ok((id.to_string(), "system"))
}

fn confirm(ws: Workspace) {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else { return };
    let Some(doc) = ui.doc.get_untracked() else {
        close();
        return;
    };
    let copies = ui.copies.get_untracked();
    if !copies.is_finite() {
        ui.error.set("Copies must be a number from 1 to 999".to_string());
        return;
    }
    let copies = copies.round() as i64;
    let range = ui.range.get_untracked();
    let size = ui.size.get_untracked();
    match print_document(ws, doc, Some(&range), copies, size, None, None) {
        Ok(_) => close(),
        Err(error) => ui.error.set(error),
    }
}

/// The app-wide Print modal, shown while it is open.
pub fn dialog(ws: Workspace) -> AnyElement {
    let Some(ui) = UI.with(|slot| *slot.borrow()) else {
        return div().into_any_element();
    };
    crate::view::dialog(ui.open, "Print", move || dialog_body(ws, ui)).into_any_element()
}

fn field_row(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(96.)).flex_none().text_size(t.scaled(12.)).text_color(t.muted).child(label))
        .child(div().flex_1().min_w_0().child(control))
}

fn dialog_body(ws: Workspace, ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    let doc = ui.doc.get();
    div()
        .w(px(460.))
        .flex()
        .flex_col()
        .gap_3()
        .when_some(doc, |d, doc| {
            let pages = doc.pages.get();
            d.child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap_3()
                    .child(div().font_weight(ripplet::gpui::FontWeight::MEDIUM).child(doc.name.get()))
                    .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(format!(
                        "{} {}",
                        pages.len(),
                        if pages.len() == 1 { "page" } else { "pages" }
                    ))),
            )
        })
        .child(field_row(
            "Pages",
            text_input(ui.range)
                .key("print-range")
                .text_size(t.scaled(13.))
                .placeholder("All pages (e.g. 1-3, 5)")
                .on_submit(move |_| confirm(ws)),
        ))
        .child(field_row(
            "Copies",
            div().w(px(110.)).child(number_field("print-copies", ui.copies).range(1., 999.).step(1.)),
        ))
        .child(field_row(
            "Size",
            segmented(
                "print-size",
                ui.size,
                [(PrintSize::Fit, PrintSize::Fit.label()), (PrintSize::Actual, PrintSize::Actual.label())],
            ),
        ))
        .child(div().text_size(t.scaled(11.)).text_color(t.muted).child("Prints to your default printer."))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("print-cancel", "Cancel", Variant::Ghost).on_click(|_, _, _| close()))
                .child(
                    button("print-submit", "Print", Variant::Primary).on_click(move |_, _, _| confirm(ws)),
                ),
        )
}

/// Registers the `file.print` command on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("file.print", "Print…")
            .category("File")
            .description("Print the document with a page range, copies and fit or actual sizing; writes a print-ready PDF to a temp file and runs lp on Linux")
            .keys("mod-p")
            .param(Param::string("range", "Pages to print, e.g. 1-3, 5 (all pages when empty)").optional())
            .param(Param::new("copies", ParamKind::Integer, "Number of copies, 1 to 999").optional())
            .param(Param::string("size", "Page sizing: fit or actual").optional())
            .param(Param::string("path", "Write the print-ready PDF here instead of printing").optional())
            .param(Param::string("printer", "Printer queue to send the job to (default when left out)").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let range = args.opt::<String>("range")?;
                let copies = args.opt::<i64>("copies")?;
                let size = args.opt::<String>("size")?;
                let path = args.opt::<String>("path")?;
                let printer = args.opt::<String>("printer")?;
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let direct =
                    range.is_some() || copies.is_some() || size.is_some() || path.is_some() || printer.is_some();
                if !direct {
                    open(doc);
                    return Ok(json!({ "prompted": true, "pages": doc.page_count() }));
                }
                let size = match size.as_deref() {
                    None => PrintSize::Fit,
                    Some(name) => PrintSize::parse(name)
                        .ok_or_else(|| format!("Unknown page size `{name}` (use fit or actual)"))?,
                };
                let path = path.map(PathBuf::from);
                print_document(
                    ws,
                    doc,
                    range.as_deref(),
                    copies.unwrap_or(1),
                    size,
                    path.as_deref(),
                    printer.as_deref(),
                )
            }),
    );
}
