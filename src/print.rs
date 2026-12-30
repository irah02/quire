//! Printing: a Print dialog (printer, page range, copies, both sides, black
//! and white, fit or actual size) that lays out a print-ready PDF with the
//! engine's print support, prepares it for the printer's driver and hands it to
//! the system spooler (`lp` on Linux and macOS).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use pdfcraft_engine::print as engine_print;
use pdfcraft_engine::print::{Content, Layout, Orientation, Settings, SizeMode, Subset, spool};
use pdfcraft_engine::spooler::spooler_copy;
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

/// Which sides of the paper are printed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sides {
    /// As the printer is set up.
    #[default]
    Printer,
    One,
    /// Both, turning on the long edge like a book.
    Long,
    /// Both, turning on the short edge like a wall calendar.
    Short,
}

impl Sides {
    const ALL: [(Sides, &'static str, &'static str); 4] = [
        (Sides::Printer, "printer", "As the printer is set"),
        (Sides::One, "one", "One side"),
        (Sides::Long, "both", "Both sides, turned like a book"),
        (Sides::Short, "both-short", "Both sides, turned like a calendar"),
    ];

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, id, _)| *id == name.trim()).map(|(sides, ..)| *sides)
    }

    fn duplex(self) -> Option<spool::Duplex> {
        match self {
            Sides::Printer => None,
            Sides::One => Some(spool::Duplex::Off),
            Sides::Long => Some(spool::Duplex::LongEdge),
            Sides::Short => Some(spool::Duplex::ShortEdge),
        }
    }
}

/// What to print and how.
#[derive(Clone, Debug)]
struct Request {
    /// Page range; every page when empty.
    range: String,
    copies: i64,
    size: PrintSize,
    sides: Sides,
    grayscale: bool,
    /// The queue to print to; the system's default when `None`.
    printer: Option<String>,
    /// Write the print-ready PDF here instead of printing.
    path: Option<PathBuf>,
}

#[derive(Clone, Copy)]
struct Ui {
    open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    range: Signal<String>,
    copies: Signal<f32>,
    size: Signal<PrintSize>,
    sides: Signal<Sides>,
    grayscale: Signal<bool>,
    /// The system's printers; `None` while they are looked up.
    printers: Signal<Option<Vec<spool::Printer>>>,
    /// The chosen printer; the system's default when empty.
    printer: Signal<String>,
    error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// Counts the lookups of the system's printers.
    static LOOKUP: Cell<u64> = const { Cell::new(0) };
}

/// Creates the print dialog signals. Call once in the app's root component.
pub fn init() {
    let ui = Ui {
        open: signal(false),
        doc: signal(None),
        range: signal(String::new()),
        copies: signal(1.0),
        size: signal(PrintSize::Fit),
        sides: signal(Sides::Printer),
        grayscale: signal(false),
        printers: signal(None),
        printer: signal(String::new()),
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
        ui.sides.set(Sides::Printer);
        ui.grayscale.set(false);
        ui.printers.set(None);
        ui.error.set(String::new());
        ui.open.set(true);
    });
    look_up_printers(ui);
}

/// Lists the system's printers off the window's thread: a print system that
/// doesn't answer takes seconds to give up on.
fn look_up_printers(ui: Ui) {
    let list = move |printers: Vec<spool::Printer>| {
        // One chosen before and gone now would only fail.
        let chosen = ui.printer.get_untracked();
        if !printers.iter().any(|p| p.name == chosen) {
            ui.printer.set(String::new());
        }
        ui.printers.set(Some(printers));
    };
    if crate::outside_the_app().is_err() {
        return list(Vec::new());
    }
    // Only the lookup of the latest opening of the dialog counts.
    let nth = LOOKUP.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let sender = channel(move |printers| {
        if LOOKUP.with(|n| n.get()) == nth {
            list(printers);
        }
    });
    let looked = std::thread::Builder::new().name("quire-printers".into()).spawn(move || {
        sender.send(spool::printer_queues());
    });
    if looked.is_err() {
        ui.printers.set(Some(Vec::new()));
    }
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

/// The paper and layout for sheets of `sizes`. Fitted pages go on the paper
/// the printer is set to, when that is known; otherwise on the standard paper
/// the first page matches, and the print system shrinks what doesn't fit.
fn lay_out(
    pages: Vec<usize>,
    sizes: &[(f64, f64)],
    size: PrintSize,
    printer_paper: Option<spool::Paper>,
    job: &mut spool::Job,
) -> Settings {
    let first = pages.first().and_then(|&page| sizes.get(page));
    let matching = first.and_then(|&dims| engine_print::matching_paper(dims));
    let papers = &engine_print::PAPERS;
    let mut paper = matching.and_then(|i| papers.get(i)).map_or(papers[0].1, |(_, dims)| *dims);
    match size {
        PrintSize::Fit => {
            job.scaling = spool::Scaling::ShrinkToFit;
            if let Some((name, dims)) = printer_paper {
                paper = dims;
                job.scaling = spool::Scaling::Exact;
                job.options.push(engine_print::paper_media_option(Some(&name), dims));
            }
        }
        PrintSize::Actual => {
            job.scaling = spool::Scaling::Exact;
            // Ask for the paper the page is made for, or it could be cut off on another.
            job.options.extend(matching.and_then(engine_print::media_option));
        }
    }
    let settings = Settings {
        pages,
        paper,
        orientation: Orientation::Auto,
        layout: Layout::Size(match size {
            PrintSize::Fit => SizeMode::Fit,
            PrintSize::Actual => SizeMode::Actual,
        }),
        content: Content::DocumentAndMarkups,
        raster: None,
        crops: Vec::new(),
        area: None,
    };
    if let Ok(sheets) = engine_print::layout(sizes, &settings) {
        engine_print::add_cups_orientation(&mut job.options, &sheets);
    }
    settings
}

/// The printer to use: the one asked for, or the system's default.
fn find_printer(asked: Option<&str>, printers: &[spool::Printer]) -> Result<String, String> {
    if let Some(name) = asked {
        // One the list misses, such as a network printer that answers late, still gets its job.
        let known = printers.iter().find(|p| p.name == name || p.description == name);
        return Ok(known.map_or(name, |p| &p.name).to_string());
    }
    if printers.is_empty() {
        return Err("No printer was found. Check that it is on and set up on this computer".to_string());
    }
    let default = printers.iter().find(|p| p.default).or(printers.first().filter(|_| printers.len() == 1));
    default.map(|p| p.name.clone()).ok_or_else(|| {
        "No printer is set as the default on this computer. Choose one in the Print dialog".to_string()
    })
}

/// Lays the document out as a print-ready PDF and prints it, or writes it to
/// a file instead.
fn print_document(ws: Workspace, doc: Doc, request: Request) -> Result<Value, String> {
    let Request { range, copies, size, sides, grayscale, printer, path } = request;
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
    let range = Some(range.trim()).filter(|r| !r.is_empty());
    let pages =
        engine_print::select_pages(count, range, &labels, Subset::All, false).map_err(|e| e.to_string())?;
    let sizes: Vec<(f64, f64)> =
        pages_info.iter().map(|p| (f64::from(p.width), f64::from(p.height))).collect();
    let mut job = spool::Job {
        printer: None,
        copies: u32::try_from(copies).unwrap_or(1),
        collate: true,
        duplex: sides.duplex(),
        scaling: spool::Scaling::Exact,
        grayscale,
        grey_pages: false,
        title: doc.name.get_untracked(),
        options: Vec::new(),
        driver_settings: None,
    };
    #[cfg(target_os = "linux")]
    if path.is_none() && find_lp().is_none() {
        let message =
            "Printing isn't available: the lp command was not found. Install CUPS to print".to_string();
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
    jobs::run(
        "Preparing to print…",
        move |ctx| {
            let go_on = || if ctx.cancelled() { Err(CANCELLED.to_string()) } else { Ok(()) };
            let mut paper = None;
            if path.is_none() {
                crate::outside_the_app()?;
                let name = find_printer(printer.as_deref(), &spool::printer_queues())?;
                paper = spool::printer_default_paper(&name);
                job.printer = Some(name);
            }
            go_on()?;
            ctx.progress(0.2);
            let count = pages.len();
            let settings = lay_out(pages, &sizes, size, paper, &mut job);
            let (session, id) = source.open()?;
            go_on()?;
            let bytes = session.print_pdf(id, &settings).map_err(|e| e.to_string())?;
            ctx.progress(0.5);
            go_on()?;
            // Makes the pages grey here, as not every driver does, and on Windows works around
            // drivers that print transparent parts and large pictures wrongly.
            let flatten = job.printer.as_deref().is_some_and(spool::gdi_driver);
            let bytes = spooler_copy(bytes, &mut job, flatten);
            // Last chance to cancel: after this it is with the printer.
            go_on()?;
            if let Some(path) = path {
                doc::write_atomically(&path, &bytes)?;
                return Ok(Outcome::toast(
                    format!("Saved print-ready PDF to {}", path.display()),
                    json!({
                        "printed": false,
                        "saved": true,
                        "path": path.display().to_string(),
                        "pages": count,
                        "copies": copies,
                        "bytes": bytes.len(),
                    }),
                ));
            }
            ctx.progress(0.6);
            let sent = spool::submit_with_progress(&bytes, &job, &mut |sent, sheets| {
                ctx.progress(0.6 + 0.4 * sent as f32 / sheets.max(1) as f32);
            })
            .map_err(|e| format!("Couldn't print: {e}"))?;
            let name = job.printer.unwrap_or_default();
            Ok(Outcome::toast(
                format!("Sent {count} {} to {name}", if count == 1 { "page" } else { "pages" }),
                json!({
                    "printed": true,
                    "available": true,
                    "printer": name,
                    "pages": count,
                    "copies": copies,
                    "job": sent,
                    "bytes": bytes.len(),
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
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
    let request = Request {
        range: ui.range.get_untracked(),
        copies,
        size: ui.size.get_untracked(),
        sides: ui.sides.get_untracked(),
        grayscale: ui.grayscale.get_untracked(),
        printer: Some(ui.printer.get_untracked()).filter(|name| !name.is_empty()),
        path: None,
    };
    match print_document(ws, doc, request) {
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

/// The printers to choose from, or why there are none.
fn printer_choice(ui: Ui) -> AnyElement {
    let t = use_theme();
    let note = |text: &'static str| {
        div().text_size(t.scaled(12.)).text_color(t.muted).child(text).into_any_element()
    };
    let Some(printers) = ui.printers.get() else { return note("Looking for printers…") };
    if printers.is_empty() {
        return note("No printer was found. Check that it is on and set up on this computer.");
    }
    let shown =
        |p: &spool::Printer| if p.description.is_empty() { p.name.clone() } else { p.description.clone() };
    let default = match printers.iter().find(|p| p.default) {
        Some(p) => format!("Default ({})", shown(p)),
        None => "Default".to_string(),
    };
    let mut choices = vec![(String::new(), default.into())];
    choices.extend(printers.iter().map(|p| (p.name.clone(), shown(p).into())));
    select("print-printer", ui.printer, choices).into_any_element()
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
        .child(field_row("Printer", printer_choice(ui)))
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
        .child(field_row(
            "Sides",
            select(
                "print-sides",
                ui.sides,
                Sides::ALL.map(|(sides, _, label)| (sides, label.into())).to_vec(),
            ),
        ))
        .child(field_row("", checkbox("print-grey", ui.grayscale, "Black and white")))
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
            .description("Print the document with a page range, copies and fit or actual sizing; can write the print-ready PDF to a file instead")
            .keys("mod-p")
            .param(Param::string("range", "Pages to print, e.g. 1-3, 5 (all pages when empty)").optional())
            .param(Param::new("copies", ParamKind::Integer, "Number of copies, 1 to 999").optional())
            .param(Param::string("size", "Page sizing: fit or actual").optional())
            .param(Param::string("sides", "Sides to print: printer (as it is set), one, both or both-short").optional())
            .param(Param::new("grayscale", ParamKind::Boolean, "Print in black and white").optional())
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
                let sides = args.opt::<String>("sides")?;
                let grayscale = args.opt::<bool>("grayscale")?;
                let direct = range.is_some()
                    || copies.is_some()
                    || size.is_some()
                    || path.is_some()
                    || printer.is_some()
                    || sides.is_some()
                    || grayscale.is_some();
                if !direct {
                    open(doc);
                    return Ok(json!({ "prompted": true, "pages": doc.page_count() }));
                }
                let size = match size.as_deref() {
                    None => PrintSize::Fit,
                    Some(name) => PrintSize::parse(name)
                        .ok_or_else(|| format!("Unknown page size `{name}` (use fit or actual)"))?,
                };
                let sides = match sides.as_deref() {
                    None => Sides::Printer,
                    Some(name) => Sides::parse(name).ok_or_else(|| {
                        format!("Unknown sides `{name}` (use printer, one, both or both-short)")
                    })?,
                };
                let request = Request {
                    range: range.unwrap_or_default(),
                    copies: copies.unwrap_or(1),
                    size,
                    sides,
                    grayscale: grayscale.unwrap_or(false),
                    printer,
                    path: path.map(PathBuf::from),
                };
                print_document(ws, doc, request)
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const A4: (f64, f64) = (595.0, 842.0);
    const LETTER: (f64, f64) = (612.0, 792.0);

    fn job() -> spool::Job {
        spool::Job {
            printer: Some("Office".into()),
            copies: 2,
            collate: true,
            duplex: Sides::Long.duplex(),
            scaling: spool::Scaling::Exact,
            grayscale: true,
            grey_pages: false,
            title: "Report".into(),
            options: Vec::new(),
            driver_settings: None,
        }
    }

    #[test]
    fn a_page_is_fitted_to_the_paper_in_the_printer() {
        let mut job = job();
        let paper = Some(("Letter".to_string(), LETTER));
        let settings = lay_out(vec![0], &[A4], PrintSize::Fit, paper, &mut job);
        assert_eq!(settings.paper, LETTER);
        let args = spool::lp_args(&job).join(" ");
        for part in
            ["-d Office", "-n 2", "media=Letter", "two-sided-long-edge", "monochrome", "fit-to-page=false"]
        {
            assert!(args.contains(part), "{part} in {args}");
        }
    }

    #[test]
    fn without_a_known_paper_the_print_system_fits_the_page() {
        let mut job = job();
        lay_out(vec![0], &[A4], PrintSize::Fit, None, &mut job);
        let args = spool::lp_args(&job).join(" ");
        assert!(args.contains("print-scaling=auto-fit") && !args.contains("media="), "{args}");
    }

    #[test]
    fn actual_size_asks_for_the_paper_of_the_page() {
        let mut job = job();
        lay_out(vec![0], &[A4], PrintSize::Actual, Some(("Letter".into(), LETTER)), &mut job);
        let args = spool::lp_args(&job).join(" ");
        assert!(args.contains("media=A4") && args.contains("fit-to-page=false"), "{args}");
    }

    #[test]
    fn the_default_printer_is_found_or_the_reason_said() {
        let printer = |name: &str, default| spool::Printer {
            name: name.into(),
            description: format!("The {name}"),
            default,
            two_sided: None,
        };
        let two = [printer("a", false), printer("b", true)];
        assert_eq!(find_printer(None, &two).unwrap(), "b");
        assert_eq!(find_printer(Some("The a"), &two).unwrap(), "a");
        assert_eq!(find_printer(Some("late"), &two).unwrap(), "late");
        assert_eq!(find_printer(None, &[printer("a", false)]).unwrap(), "a");
        assert!(
            find_printer(None, &[printer("a", false), printer("c", false)]).unwrap_err().contains("default")
        );
        assert!(find_printer(None, &[]).unwrap_err().contains("No printer was found"));
    }
}
