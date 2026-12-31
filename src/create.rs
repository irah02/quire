//! Creating PDFs: a blank document with a chosen page size, from images,
//! from a single converted file, from multiple files combined or separate,
//! and from the clipboard's text or image.
//!
//! File picking and the option dialogs run on the UI thread; turning the
//! chosen files into PDFs runs through [`crate::jobs`] so large image sets,
//! combines and Office conversions never block the interface.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfcraft_engine::{AddedText, Edit, EditError, ImageResolution, Session, SourceKind, TextAlign};
use ripplet::command::CommandResult;
use ripplet::dialogs::{self, OpenDialog};
use ripplet::gpui::{ClipboardEntry, ClipboardItem};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, OpenFailure, Workspace};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;
use crate::{security, view};

/// Page sizes offered for a new blank PDF, portrait, in points.
const BLANK_SIZES: &[(&str, (f64, f64))] = &[
    ("US Letter", (612.0, 792.0)),
    ("US Legal", (612.0, 1008.0)),
    ("Tabloid", (792.0, 1224.0)),
    ("A3", (841.89, 1190.55)),
    ("A4", (595.28, 841.89)),
    ("A5", (419.53, 595.28)),
    ("A6", (297.64, 419.53)),
];

/// The "Custom" page size name in the blank-PDF dialog.
const CUSTOM_SIZE: &str = "Custom";

/// How image files are placed on their pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolutionChoice {
    /// Use each image's embedded DPI, falling back to 72.
    Embedded,
    /// One point per pixel.
    SeventyTwo,
    /// A custom DPI.
    Custom,
}

#[derive(Clone, Copy)]
struct Ui {
    blank_open: Signal<bool>,
    blank_size: Signal<String>,
    blank_landscape: Signal<bool>,
    blank_pages: Signal<String>,
    blank_width: Signal<String>,
    blank_height: Signal<String>,
    blank_error: Signal<String>,
    images_open: Signal<bool>,
    images_paths: Signal<Vec<String>>,
    images_resolution: Signal<ResolutionChoice>,
    images_dpi: Signal<String>,
    images_error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// The app's workspace while option dialogs confirm.
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

fn ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

/// Creates the create dialogs' signals and records the workspace. Call once
/// in the app's root setup.
pub fn init(ws: Workspace) {
    let ui = Ui {
        blank_open: signal(false),
        blank_size: signal("US Letter".to_string()),
        blank_landscape: signal(false),
        blank_pages: signal("1".to_string()),
        blank_width: signal("612".to_string()),
        blank_height: signal("792".to_string()),
        blank_error: signal(String::new()),
        images_open: signal(false),
        images_paths: signal(Vec::new()),
        images_resolution: signal(ResolutionChoice::Embedded),
        images_dpi: signal("300".to_string()),
        images_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
}

fn workspace() -> Option<Workspace> {
    WORKSPACE.with(|slot| *slot.borrow())
}

/// The app-wide Create option modals.
pub fn dialogs() -> AnyElement {
    let Some(ui) = ui() else { return div().into_any_element() };
    div()
        .child(crate::view::dialog(ui.blank_open, "New Blank PDF", move || blank_body(ui)))
        .child(crate::view::dialog(ui.images_open, "Create PDF from Images", move || images_body(ui)))
        .into_any_element()
}

fn field_row(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(104.)).flex_none().text_size(t.scaled(12.)).text_color(t.muted).child(label))
        .child(div().flex_1().min_w_0().child(ripplet::labelled(label, control)))
}

fn blank_size_options() -> Vec<(String, SharedString)> {
    BLANK_SIZES
        .iter()
        .map(|(name, _)| ((*name).to_string(), SharedString::from(*name)))
        .chain(std::iter::once((CUSTOM_SIZE.to_string(), SharedString::from(CUSTOM_SIZE))))
        .collect()
}

fn blank_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let size = ui.blank_size.get();
    let custom = size == CUSTOM_SIZE;
    let error = ui.blank_error.get();
    div()
        .w(px(460.))
        .flex()
        .flex_col()
        .gap_3()
        .child(field_row("Page size", select("blank-size", ui.blank_size, blank_size_options())))
        .when(custom, |d| {
            d.child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            text_input(ui.blank_width)
                                .key("blank-width")
                                .text_size(t.scaled(13.))
                                .placeholder("Width (pt)"),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            text_input(ui.blank_height)
                                .key("blank-height")
                                .text_size(t.scaled(13.))
                                .placeholder("Height (pt)"),
                        ),
                    ),
            )
        })
        .child(field_row(
            "Orientation",
            segmented("blank-orientation", ui.blank_landscape, [(false, "Portrait"), (true, "Landscape")]),
        ))
        .child(field_row(
            "Pages",
            div().w(px(120.)).child(
                text_input(ui.blank_pages)
                    .key("blank-pages")
                    .autofocus()
                    .text_size(t.scaled(13.))
                    .placeholder("1"),
            ),
        ))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Creates a new, unsaved PDF with empty pages."),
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
                    button("blank-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.blank_open.set(false)),
                )
                .child(button("blank-create", "Create", Variant::Primary).on_click(move |_, _, _| {
                    if let Some(ws) = workspace() {
                        confirm_blank(ws, ui);
                    }
                })),
        )
}

fn images_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let resolution = ui.images_resolution.get();
    let count = ui.images_paths.get().len();
    let error = ui.images_error.get();
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(format!(
            "{count} image{} selected. One page per image, in the order chosen.",
            if count == 1 { "" } else { "s" }
        )))
        .child(field_row(
            "Resolution",
            segmented(
                "images-resolution",
                ui.images_resolution,
                [
                    (ResolutionChoice::Embedded, "Image resolution"),
                    (ResolutionChoice::SeventyTwo, "72 DPI"),
                    (ResolutionChoice::Custom, "Custom DPI"),
                ],
            ),
        ))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Image resolution uses each image's embedded DPI, falling back to 72 DPI."),
        )
        .when(resolution == ResolutionChoice::Custom, |d| {
            d.child(field_row(
                "DPI",
                div().w(px(120.)).child(
                    text_input(ui.images_dpi)
                        .key("images-dpi")
                        .autofocus()
                        .text_size(t.scaled(13.))
                        .placeholder("300"),
                ),
            ))
        })
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("DPI sets the printed page size without resampling the image."),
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
                    button("images-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.images_open.set(false)),
                )
                .child(button("images-create", "Create", Variant::Primary).on_click(move |_, _, _| {
                    if let Some(ws) = workspace() {
                        confirm_images(ws, ui);
                    }
                })),
        )
}

// ===========================================================================
// Dialog actions
// ===========================================================================

fn open_blank() {
    let Some(ui) = ui() else { return };
    batch(|| {
        ui.blank_error.set(String::new());
        ui.blank_pages.set("1".to_string());
        ui.blank_landscape.set(false);
        ui.blank_open.set(true);
    });
}

fn open_images(paths: Vec<PathBuf>) {
    let Some(ui) = ui() else { return };
    let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    batch(|| {
        ui.images_paths.set(names);
        ui.images_resolution.set(ResolutionChoice::Embedded);
        ui.images_error.set(String::new());
        ui.images_open.set(true);
    });
}

fn parse_f64(text: &str, what: &str) -> Result<f64, String> {
    text.trim().parse::<f64>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("Enter {what}"))
}

fn confirm_blank(ws: Workspace, ui: Ui) {
    let result = (|| -> Result<(), String> {
        let size = ui.blank_size.get_untracked();
        let (mut width, mut height) = if size == CUSTOM_SIZE {
            let w = parse_f64(&ui.blank_width.get_untracked(), "the width in points")?;
            let h = parse_f64(&ui.blank_height.get_untracked(), "the height in points")?;
            (w, h)
        } else {
            lookup_paper(&size).ok_or_else(|| format!("Unknown page size `{size}`"))?
        };
        let pages = ui
            .blank_pages
            .get_untracked()
            .trim()
            .parse::<usize>()
            .map_err(|_| "Enter how many pages to create".to_string())?;
        // Listed papers are upright; a size typed in may be either way.
        if ui.blank_landscape.get_untracked() != (width > height) {
            std::mem::swap(&mut width, &mut height);
        }
        validate_blank(width, height, pages)?;
        start_blank(ws, width, height, pages)?;
        Ok(())
    })();
    match result {
        Ok(()) => ui.blank_open.set(false),
        Err(error) => ui.blank_error.set(error),
    }
}

fn confirm_images(ws: Workspace, ui: Ui) {
    let result = (|| -> Result<(), String> {
        let resolution = match ui.images_resolution.get_untracked() {
            ResolutionChoice::Embedded => ImageResolution::Embedded,
            ResolutionChoice::SeventyTwo => ImageResolution::Dpi(72.0),
            ResolutionChoice::Custom => {
                let dpi = parse_f64(&ui.images_dpi.get_untracked(), "the DPI")?;
                check_dpi(dpi)?;
                ImageResolution::Dpi(dpi)
            }
        };
        let paths: Vec<PathBuf> = ui.images_paths.get_untracked().into_iter().map(PathBuf::from).collect();
        if paths.is_empty() {
            return Err("Choose at least one image".to_string());
        }
        start_create_images(ws, paths, resolution)?;
        Ok(())
    })();
    match result {
        Ok(()) => ui.images_open.set(false),
        Err(error) => ui.images_error.set(error),
    }
}

// ===========================================================================
// Shared parsing and helpers
// ===========================================================================

/// A standard paper name normalized to ASCII lowercase letters and digits.
fn normalize_key(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

/// Looks up a named paper size (common aliases and the engine's paper table).
fn lookup_paper(name: &str) -> Option<(f64, f64)> {
    let key = normalize_key(name);
    match key.as_str() {
        "letter" | "usletter" => Some((612.0, 792.0)),
        "legal" | "uslegal" => Some((612.0, 1008.0)),
        "tabloid" | "ledger" | "11x17" => Some((792.0, 1224.0)),
        "a3" => Some((841.89, 1190.55)),
        "a4" => Some((595.28, 841.89)),
        "a5" => Some((419.53, 595.28)),
        "a6" => Some((297.64, 419.53)),
        _ => pdfcraft_engine::print::PAPERS
            .iter()
            .find(|(candidate, _)| normalize_key(candidate) == key)
            .map(|(_, dims)| *dims),
    }
}

fn validate_blank(width: f64, height: f64, pages: usize) -> Result<(), String> {
    if !(3.0..=14_400.0).contains(&width) || !(3.0..=14_400.0).contains(&height) {
        return Err("Page width and height must be between 3 and 14400 points".to_string());
    }
    if !(1..=10_000).contains(&pages) {
        return Err("Pages must be between 1 and 10000".to_string());
    }
    Ok(())
}

fn check_dpi(dpi: f64) -> Result<(), String> {
    if !dpi.is_finite() || !(1.0..=1200.0).contains(&dpi) {
        return Err("DPI must be between 1 and 1200".to_string());
    }
    Ok(())
}

fn parse_blank_args(args: &Args) -> Result<(f64, f64, usize), String> {
    let pages = args.opt::<i64>("pages")?.unwrap_or(1);
    if !(1..=10_000).contains(&pages) {
        return Err("pages must be between 1 and 10000".to_string());
    }
    let width = args.opt::<f64>("width")?;
    let height = args.opt::<f64>("height")?;
    let size = args.opt::<String>("size")?.unwrap_or_else(|| "US Letter".to_string());
    let (mut w, mut h) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (None, None) => {
            if normalize_key(&size) == "custom" {
                return Err("A custom page size needs both width and height in points".to_string());
            }
            lookup_paper(&size).ok_or_else(|| format!("Unknown page size `{size}`"))?
        }
        _ => return Err("A custom page size needs both width and height in points".to_string()),
    };
    let orientation = args.opt::<String>("orientation")?;
    let landscape = match orientation.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("landscape") => true,
        Some("portrait") | None => args.opt::<bool>("landscape")?.unwrap_or(false),
        Some(other) => return Err(format!("Unknown orientation `{other}` (use portrait or landscape)")),
    };
    if landscape && h > w {
        std::mem::swap(&mut w, &mut h);
    }
    validate_blank(w, h, pages as usize)?;
    Ok((w, h, pages as usize))
}

fn parse_resolution(args: &Args) -> Result<ImageResolution, String> {
    let name = args.opt::<String>("resolution")?;
    let dpi = args.opt::<f64>("dpi")?;
    let choice = name.as_deref().map(normalize_key);
    match choice.as_deref() {
        None | Some("image") | Some("embedded") => match dpi {
            Some(dpi) => {
                check_dpi(dpi)?;
                Ok(ImageResolution::Dpi(dpi))
            }
            None => Ok(ImageResolution::Embedded),
        },
        Some("72") | Some("72dpi") => Ok(ImageResolution::Dpi(72.0)),
        Some("custom") | Some("dpi") => {
            let dpi = dpi.ok_or_else(|| "Custom resolution needs dpi".to_string())?;
            check_dpi(dpi)?;
            Ok(ImageResolution::Dpi(dpi))
        }
        Some("300") | Some("300dpi") => Ok(ImageResolution::Dpi(300.0)),
        Some(other) => Err(format!("Unknown resolution `{other}` (use image, 72, custom or pass dpi)")),
    }
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// Whether `path` is a PDF that should be opened as it is rather than converted.
fn looks_like_pdf(path: &Path) -> bool {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return true;
    }
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 1024];
    let read = file.read(&mut head).unwrap_or(0);
    head[..read].windows(5).any(|window| window == b"%PDF-")
}

/// A sanitized file stem for generated output names.
fn safe_stem(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\') { ' ' } else { c }).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { "document".to_string() } else { trimmed.to_string() }
}

/// A PDF file name in `dir` not yet used and not already on disk.
fn unique_pdf_name(base: &str, dir: &Path, used: &mut HashSet<String>) -> String {
    for n in 0.. {
        let candidate = if n == 0 { format!("{base}.pdf") } else { format!("{base} ({n}).pdf") };
        let lower = candidate.to_lowercase();
        if !used.contains(&lower) && !dir.join(&candidate).exists() {
            return candidate;
        }
    }
    unreachable!("the loop always returns")
}

// ===========================================================================
// Commands and jobs
// ===========================================================================

/// Creates a blank PDF in the background and opens it as an unsaved tab.
pub fn start_blank(ws: Workspace, width: f64, height: f64, pages: usize) -> CommandResult {
    validate_blank(width, height, pages)?;
    jobs::run(
        "Creating a blank PDF…",
        move |ctx| {
            ctx.progress(0.1);
            let session = crate::doc::worker_session();
            let bytes = session.create_blank(width, height, pages).map_err(|e| e.to_string())?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            Ok(Outcome::open(
                "Untitled.pdf",
                bytes,
                false,
                "Created a blank PDF",
                json!({ "created": true, "width": width, "height": height }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Creates a PDF with one page per image file.
pub fn start_create_images(ws: Workspace, paths: Vec<PathBuf>, resolution: ImageResolution) -> CommandResult {
    if paths.is_empty() {
        return Err("Choose at least one image".to_string());
    }
    let count = paths.len();
    jobs::run(
        "Creating a PDF from images…",
        move |ctx| {
            let mut images: Vec<(String, Vec<u8>)> = Vec::with_capacity(count);
            for (i, path) in paths.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let name = file_name(path);
                let bytes =
                    std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
                images.push((name, bytes));
                ctx.progress(0.15 * (i + 1) as f32 / count as f32);
            }
            let session = crate::doc::worker_session();
            let bytes =
                session.create_from_images_with_resolution(&images, resolution).map_err(|e| e.to_string())?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let name =
                if count == 1 { format!("{}.pdf", stem(&images[0].0)) } else { "Images.pdf".to_string() };
            let resolution_json = match resolution {
                ImageResolution::Embedded => json!("embedded"),
                ImageResolution::Dpi(dpi) => json!(dpi),
            };
            let message = format!("Created a PDF from {count} image{}", if count == 1 { "" } else { "s" });
            Ok(Outcome::open(
                name,
                bytes,
                false,
                message,
                json!({
                    "created": true,
                    "images": count,
                    "resolution": resolution_json,
                    "sources": paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// The size of the text and the edge around it, as the engine has them for
/// text it can set by itself.
const TEXT_SIZE: f64 = 11.;
const TEXT_MARGIN: f64 = 72.;
const MAX_TEXT_PAGES: usize = 5_000;

/// A PDF of plain text, on US Letter pages. The engine sets Latin, Greek and
/// Cyrillic; for the rest there are the fonts fetched on demand. The error for
/// a character without one names it.
fn text_to_pdf(title: &str, text: &str) -> Result<Arc<Vec<u8>>, String> {
    let mut session = crate::doc::worker_session();
    let refused = match session.create_from_text(title, text) {
        Ok(bytes) => return Ok(bytes),
        Err(e) => e.to_string(),
    };
    crate::font_files::ready();
    let text = text.replace("\r\n", "\n").replace('\t', "    ");
    if !text.chars().any(pdfcraft_fonts::added_has) {
        return Err(refused);
    }
    let (width, height) = (612., 792.);
    let room = width - 2. * TEXT_MARGIN;
    let measure = |s: &str, size: f64| {
        pdfcraft_fonts::shaped_text::fallback_width(s, size, true, true, pdfcraft_fonts::helvetica_width)
    };
    let rows = ((height - 2. * TEXT_MARGIN) / (TEXT_SIZE * 1.2)) as usize;
    // A form feed starts a page, as in the engine.
    let pages: Vec<Vec<String>> = text
        .split('\u{c}')
        .flat_map(|part| {
            // A little less than the box, which must not wrap them again.
            let lines = pdfcraft_fonts::wrap_with(part, TEXT_SIZE, room - 2., measure);
            lines.chunks(rows).map(<[String]>::to_vec).collect::<Vec<_>>()
        })
        .collect();
    if pages.len() > MAX_TEXT_PAGES {
        return Err(format!("This text is too long: it would take more than {MAX_TEXT_PAGES} pages"));
    }
    let blank = session.create_blank(width, height, pages.len()).map_err(|e| e.to_string())?;
    let id = session.open(title.to_string(), None, blank, None).map_err(|e| e.to_string())?;
    let mut edits = vec![Edit::SetInfo { key: "Title".into(), value: title.to_string() }];
    for (page, lines) in pages.into_iter().enumerate() {
        if lines.iter().all(|l| l.trim().is_empty()) {
            continue;
        }
        let side = |line: &String| {
            let first = line.chars().find(|c| c.is_alphabetic());
            first.is_some_and(pdfcraft_fonts::is_right_to_left).then_some(TextAlign::Right)
        };
        let text = AddedText {
            rect: [TEXT_MARGIN, TEXT_MARGIN, width - TEXT_MARGIN, height - TEXT_MARGIN],
            aligns: lines.iter().map(side).collect(),
            text: lines.join("\n"),
            size: TEXT_SIZE,
            ..AddedText::default()
        };
        edits.push(Edit::AddText { page, text });
    }
    let edit = Edit::Batch { label: "Write the text".into(), edits };
    session.apply(id, edit).map_err(|e| e.to_string())?;
    session.save_full_bytes(id).map_err(|e| e.to_string())
}

/// [`Session::convert_to_pdf`], also for text in any script.
fn to_pdf(session: &Session, name: &str, bytes: &Arc<Vec<u8>>) -> Result<(SourceKind, Arc<Vec<u8>>), String> {
    let converted = session.convert_to_pdf(name, bytes).map_err(|e| e.to_string());
    if converted.is_err()
        && pdfcraft_engine::source_kind(name, bytes) == Some(SourceKind::Text)
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        let text = text.trim_start_matches('\u{feff}');
        return text_to_pdf(stem(name), text).map(|pdf| (SourceKind::Text, pdf));
    }
    converted
}

/// Creates a PDF from plain text (the clipboard's text).
fn start_create_text(ws: Workspace, title: String, text: String, source: &'static str) -> CommandResult {
    let name = format!("{title}.pdf");
    let doc_title = title.clone();
    let name_for_value = name.clone();
    jobs::run(
        "Creating a PDF from text…",
        move |ctx| {
            ctx.progress(0.1);
            let bytes = text_to_pdf(&title, &text)?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            Ok(Outcome::open(
                name_for_value.clone(),
                bytes,
                false,
                format!("Created {doc_title}.pdf"),
                json!({
                    "created": true,
                    "source": source,
                    "kind": "text",
                    "characters": text.chars().count(),
                }),
            ))
        },
        move |result| jobs::finish(ws, result.map_err(crate::font_files::lacking)),
    )
}

/// Creates a PDF with one page holding clipboard image bytes.
fn start_clipboard_image(ws: Workspace, bytes: Vec<u8>) -> CommandResult {
    jobs::run(
        "Creating a PDF from the clipboard image…",
        move |ctx| {
            ctx.progress(0.1);
            let session = crate::doc::worker_session();
            let images = vec![("Clipboard.png".to_string(), bytes)];
            let pdf = session
                .create_from_images_with_resolution(&images, ImageResolution::Embedded)
                .map_err(|e| e.to_string())?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            Ok(Outcome::open(
                "Clipboard.pdf",
                pdf,
                false,
                "Created Clipboard.pdf",
                json!({ "created": true, "source": "clipboard", "kind": "image" }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Turns a copy of clipboard contents into a new PDF.
fn create_from_clipboard_item(ws: Workspace, item: Option<ClipboardItem>) -> CommandResult {
    let Some(item) = item else {
        toast::info("The clipboard has no image or text");
        return Ok(json!({ "created": false }));
    };
    if let Some(text) = item.text().filter(|text| !text.trim().is_empty()) {
        return start_create_text(ws, "Clipboard".to_string(), text, "clipboard");
    }
    if let Some(image) = item.entries().iter().find_map(|entry| match entry {
        ClipboardEntry::Image(image) => Some(image),
        _ => None,
    }) {
        return start_clipboard_image(ws, image.bytes().to_vec());
    }
    toast::info("The clipboard has no image or text");
    Ok(json!({ "created": false }))
}

enum CombineStop {
    Read(String),
    Build(EditError),
    Cancelled,
}

impl From<EditError> for CombineStop {
    fn from(error: EditError) -> Self {
        CombineStop::Build(error)
    }
}

/// Converts each file Create understands and combines them in order into one
/// new unsaved document, opened in the page organizer.
pub fn start_create_multiple(ws: Workspace, paths: Vec<PathBuf>) -> CommandResult {
    if paths.is_empty() {
        return Err("Choose at least one file".to_string());
    }
    let total = paths.len();
    jobs::run(
        "Creating a PDF from multiple files…",
        move |ctx| {
            let session = crate::doc::worker_session();
            let mut refused: Vec<String> = Vec::new();
            let mut converted = 0usize;
            let mut index = 0usize;
            let mut paths = paths.into_iter();
            let sources = std::iter::from_fn(|| {
                loop {
                    if ctx.cancelled() {
                        return Some(Err(CombineStop::Cancelled));
                    }
                    let path = paths.next()?;
                    index += 1;
                    ctx.progress((index - 1) as f32 / total as f32 * 0.9);
                    let name = file_name(&path);
                    let bytes = match std::fs::read(&path) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            return Some(Err(CombineStop::Read(format!(
                                "Couldn't read {}: {error}",
                                path.display()
                            ))));
                        }
                    };
                    match to_pdf(&session, &name, &Arc::new(bytes)) {
                        Ok((_, pdf)) => {
                            converted += 1;
                            return Some(Ok((stem(&name).to_string(), pdf, None)));
                        }
                        Err(error) => refused.push(format!("{name} ({error})")),
                    }
                }
            });
            let bytes = match session.combine_each::<_, CombineStop>(sources) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    return Err(format!(
                        "None of those files can be made into a PDF: {}",
                        refused.join(", ")
                    ));
                }
                Err(CombineStop::Read(message)) => return Err(message),
                Err(CombineStop::Build(error)) => return Err(error.to_string()),
                Err(CombineStop::Cancelled) => return Err(CANCELLED.to_string()),
            };
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let n = converted;
            let mut message = format!("Created a PDF from {n} {}", if n == 1 { "file" } else { "files" });
            if !refused.is_empty() {
                message.push_str(&format!("; left out: {}", refused.join(", ")));
            }
            Ok(Outcome::open(
                "Combined.pdf",
                bytes,
                true,
                message,
                json!({ "created": true, "sources": n, "left_out": refused }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Converts each selected file into its own PDF written to `dir`, without
/// opening tabs.
pub fn start_create_separate(ws: Workspace, paths: Vec<PathBuf>, dir: PathBuf) -> CommandResult {
    if paths.is_empty() {
        return Err("Choose at least one file".to_string());
    }
    if dir.as_os_str().is_empty() {
        return Err("Choose an output folder".to_string());
    }
    let total = paths.len();
    jobs::run(
        "Creating separate PDFs…",
        move |ctx| {
            std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
            let session = crate::doc::worker_session();
            let mut used: HashSet<String> = HashSet::new();
            let mut made: Vec<Value> = Vec::new();
            let mut refused: Vec<String> = Vec::new();
            for (i, path) in paths.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                ctx.progress(i as f32 / total as f32);
                let name = file_name(path);
                let bytes = match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        refused.push(format!("{name} ({error})"));
                        continue;
                    }
                };
                if matches!(pdfcraft_engine::source_kind(&name, &bytes), Some(SourceKind::Pdf)) {
                    refused.push(format!("{name} (already a PDF)"));
                    continue;
                }
                let pdf = match to_pdf(&session, &name, &Arc::new(bytes)) {
                    Ok((SourceKind::Pdf, _)) => {
                        refused.push(format!("{name} (already a PDF)"));
                        continue;
                    }
                    Ok((_, pdf)) => pdf,
                    Err(error) => {
                        refused.push(format!("{name} ({error})"));
                        continue;
                    }
                };
                let base = safe_stem(stem(&name));
                let file = unique_pdf_name(&base, &dir, &mut used);
                let out_path = dir.join(&file);
                if let Err(error) = doc::write_atomically(&out_path, pdf.as_slice()) {
                    refused.push(format!("{file} ({error})"));
                    continue;
                }
                used.insert(file.to_lowercase());
                made.push(json!({
                    "file": file,
                    "path": out_path.display().to_string(),
                    "source": path.display().to_string(),
                }));
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let n = made.len();
            if n == 0 {
                return Err(format!(
                    "No files were created; left out: {}",
                    if refused.is_empty() { "nothing to convert".to_string() } else { refused.join(", ") }
                ));
            }
            let mut message =
                format!("Wrote {n} {} to {}", if n == 1 { "file" } else { "files" }, dir.display());
            if !refused.is_empty() {
                message.push_str(&format!("; left out: {}", refused.join(", ")));
            }
            Ok(Outcome::toast(
                message,
                json!({
                    "created": true,
                    "count": n,
                    "dir": dir.display().to_string(),
                    "files": made,
                    "left_out": refused,
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Converts one non-PDF file (image, text or Office document) into a new
/// unsaved PDF.
fn start_create_from_file(ws: Workspace, path: PathBuf) -> CommandResult {
    let display = path.display().to_string();
    jobs::run(
        "Creating a PDF from file…",
        move |ctx| {
            ctx.progress(0.05);
            let name = file_name(&path);
            let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read {display}: {e}"))?;
            let session = crate::doc::worker_session();
            let (kind, pdf) = to_pdf(&session, &name, &Arc::new(bytes))?;
            if kind == SourceKind::Pdf {
                return Err("This file is already a PDF; open it with File > Open".to_string());
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let out_name = format!("{}.pdf", stem(&name));
            let kind_name = match kind {
                SourceKind::Image => "image",
                SourceKind::Text => "text",
                SourceKind::Office => "office",
                SourceKind::Pdf => "pdf",
            };
            Ok(Outcome::open(
                out_name.clone(),
                pdf,
                false,
                format!("Created {out_name}"),
                json!({ "created": true, "source": display, "kind": kind_name }),
            ))
        },
        move |result| jobs::finish(ws, result.map_err(crate::font_files::lacking)),
    )
}

/// Opens a PDF, or converts a supported non-PDF file into a new document.
fn open_or_create_file(ws: Workspace, path: PathBuf) -> CommandResult {
    if !path.is_file() {
        return Err(format!("Couldn't read {}: the file does not exist", path.display()));
    }
    if !looks_like_pdf(&path) {
        return start_create_from_file(ws, path);
    }
    let display = path.display().to_string();
    match ws.open_path_with_password(&path, None) {
        Ok(doc) => Ok(json!({
            "opened": true,
            "name": doc.name.get_untracked(),
            "path": display,
            "pages": doc.page_count(),
            "password_required": false,
        })),
        Err(OpenFailure::NeedsPassword | OpenFailure::WrongPassword) => {
            security::prompt_open(ws, path);
            Ok(json!({ "password_required": true, "path": display }))
        }
        Err(OpenFailure::Other(error)) => Err(error),
    }
}

/// Registers the `create.*` commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("create.blank", "New Blank PDF")
            .category("File")
            .description("Create a new, unsaved blank PDF with a chosen page size and page count")
            .param(
                Param::string("size", "Page size name: US Letter, US Legal, Tabloid, A3–A6 or Custom")
                    .optional(),
            )
            .param(Param::number("width", "Custom page width in points").optional())
            .param(Param::number("height", "Custom page height in points").optional())
            .param(Param::string("orientation", "Portrait or landscape").optional())
            .param(Param::boolean("landscape", "Use a landscape page").optional())
            .param(Param::integer("pages", "Number of blank pages (default 1)").optional())
            .run_with(move |args| {
                let has_args = args.as_map().values().any(|value| !value.is_null());
                if !has_args && !command::from_automation() {
                    open_blank();
                    return Ok(json!({ "prompted": true }));
                }
                let (width, height, pages) = parse_blank_args(args)?;
                start_blank(ws, width, height, pages)
            }),
    );
    command::register(
        Command::new("create.file", "Create PDF from File…")
            .category("File")
            .description("Open a PDF, or convert an image, text or Office file into a new PDF")
            .param(Param::string("path", "A file to open or convert (asks when left out)").optional())
            .run_with(move |args| {
                if let Some(path) = args.opt::<String>("path")? {
                    return open_or_create_file(ws, PathBuf::from(path));
                }
                if command::from_automation() {
                    return Err("pass path to create a PDF from a file from automation".to_string());
                }
                spawn_local(async move {
                    if let Some(paths) = dialogs::open(OpenDialog::files().prompt("Create")).await
                        && let Some(path) = paths.first()
                        && let Err(error) = open_or_create_file(ws, path.clone())
                    {
                        toast::error(error);
                    }
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );
    command::register(
        Command::new("create.images", "Create PDF from Images…")
            .category("File")
            .description("Create a new PDF with one page per image file, at embedded, 72 or custom DPI")
            .param(Param::json("paths", "Image files, as a JSON array (asks when left out)").optional())
            .param(Param::string("resolution", "image, 72 or custom").optional())
            .param(Param::number("dpi", "Custom resolution in dots per inch").optional())
            .run_with(move |args| {
                if let Some(paths) = args.opt::<Vec<String>>("paths")? {
                    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
                    if paths.is_empty() {
                        return Err("Choose at least one image".to_string());
                    }
                    let resolution = parse_resolution(args)?;
                    return start_create_images(ws, paths, resolution);
                }
                if command::from_automation() {
                    return Err("pass paths to create a PDF from images from automation".to_string());
                }
                spawn_local(async move {
                    if let Some(paths) = dialogs::open(OpenDialog::files().multiple().prompt("Create")).await
                        && !paths.is_empty()
                    {
                        open_images(paths);
                    }
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );
    command::register(
        Command::new("create.multiple", "Combine into One PDF…")
            .category("File")
            .description("Convert files and combine them in order into one new unsaved PDF")
            .param(
                Param::json("paths", "Files to combine, in order, as a JSON array (asks when left out)")
                    .optional(),
            )
            .run_with(move |args| {
                if let Some(paths) = args.opt::<Vec<String>>("paths")? {
                    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
                    return start_create_multiple(ws, paths);
                }
                if command::from_automation() {
                    return Err("pass paths to combine files from automation".to_string());
                }
                spawn_local(async move {
                    if let Some(paths) = dialogs::open(OpenDialog::files().multiple().prompt("Create")).await
                        && !paths.is_empty()
                        && let Err(error) = start_create_multiple(ws, paths)
                    {
                        toast::error(error);
                    }
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );
    command::register(
        Command::new("create.multiple_separate", "Convert to Separate PDFs…")
            .category("File")
            .description("Convert each selected file into its own PDF written to a chosen folder")
            .param(Param::json("paths", "Files to convert, as a JSON array (asks when left out)").optional())
            .param(Param::string("dir", "Output folder (asks when left out)").optional())
            .run_with(move |args| {
                let paths = args
                    .opt::<Vec<String>>("paths")?
                    .map(|paths| paths.into_iter().map(PathBuf::from).collect::<Vec<_>>());
                let dir = args.opt::<String>("dir")?.map(PathBuf::from);
                match (&paths, &dir) {
                    (Some(paths), Some(dir)) => return start_create_separate(ws, paths.clone(), dir.clone()),
                    _ if command::from_automation() => {
                        return Err("pass paths and dir to create separate PDFs from automation".to_string());
                    }
                    _ => {}
                }
                spawn_local(async move {
                    let paths = match paths {
                        Some(paths) if !paths.is_empty() => paths,
                        _ => match dialogs::open(OpenDialog::files().multiple().prompt("Create")).await {
                            Some(paths) if !paths.is_empty() => paths,
                            _ => return,
                        },
                    };
                    let dir = match dir {
                        Some(dir) if !dir.as_os_str().is_empty() => dir,
                        _ => match dialogs::open(OpenDialog::directories().prompt("Choose Folder")).await {
                            Some(paths) => match paths.first() {
                                Some(dir) => dir.clone(),
                                None => return,
                            },
                            None => return,
                        },
                    };
                    if let Err(error) = start_create_separate(ws, paths, dir) {
                        toast::error(error);
                    }
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );
    command::register(
        Command::new("create.clipboard", "Create PDF from Clipboard")
            .category("File")
            .description("Create a new PDF from the clipboard's text or image")
            .param(
                Param::string("text", "Text to turn into a PDF instead of reading the clipboard").optional(),
            )
            .run_with(move |args| {
                if let Some(text) = args.opt::<String>("text")? {
                    return start_create_text(ws, "Clipboard".to_string(), text, "automation");
                }
                if command::from_automation() {
                    return Err("pass text to create a PDF from the clipboard from automation".to_string());
                }
                spawn_local(async move {
                    view::read_clipboard_then(move |item| {
                        if let Err(error) = create_from_clipboard_item(ws, item) {
                            toast::error(error);
                        }
                    });
                })
                .detach();
                Ok(json!({ "prompted": true }))
            }),
    );
}
