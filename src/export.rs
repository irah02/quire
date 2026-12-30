//! Exporting: pages to PNG/JPEG/TIFF at a chosen DPI and page range, text in
//! reading order, all embedded images, and Word/PowerPoint/HTML/RTF through
//! the engine's office export.
//!
//! Every export reads the document's displayed bytes on the UI thread, then
//! renders or extracts on a worker through [`crate::jobs`] with progress and
//! cancellation.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use pdfcraft_engine::Session;
use pdfcraft_engine::compare::OfficeFormat;
use pdfcraft_engine::export::{Exporter, ImageFormat};
use ripplet::command::CommandResult;
use ripplet::dialogs::{self, OpenDialog};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace, with_document};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// Which export dialog is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    /// Pages as image files.
    Image,
    /// Reading-order text.
    Text,
    /// Every embedded image as its own file.
    AllImages,
}

/// Image formats offered by Export to image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageFormatChoice {
    Png,
    Jpeg,
    Tiff,
}

impl ImageFormatChoice {
    fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "png" => Some(ImageFormatChoice::Png),
            "jpeg" | "jpg" => Some(ImageFormatChoice::Jpeg),
            "tiff" | "tif" => Some(ImageFormatChoice::Tiff),
            _ => None,
        }
    }

    fn format_name(self) -> &'static str {
        match self {
            ImageFormatChoice::Png => "png",
            ImageFormatChoice::Jpeg => "jpeg",
            ImageFormatChoice::Tiff => "tiff",
        }
    }

    fn engine(self, quality: u8) -> ImageFormat {
        match self {
            ImageFormatChoice::Png => ImageFormat::Png,
            ImageFormatChoice::Jpeg => ImageFormat::Jpeg { quality },
            ImageFormatChoice::Tiff => ImageFormat::Tiff,
        }
    }
}

/// The office formats the engine's export crate writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfficeKind {
    Docx,
    Pptx,
    Html,
    Rtf,
}

impl OfficeKind {
    fn format(self) -> OfficeFormat {
        match self {
            OfficeKind::Docx => OfficeFormat::Docx,
            OfficeKind::Pptx => OfficeFormat::Pptx,
            OfficeKind::Html => OfficeFormat::Html,
            OfficeKind::Rtf => OfficeFormat::Rtf,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            OfficeKind::Docx => "docx",
            OfficeKind::Pptx => "pptx",
            OfficeKind::Html => "html",
            OfficeKind::Rtf => "rtf",
        }
    }

    fn label(self) -> &'static str {
        match self {
            OfficeKind::Docx => "Word",
            OfficeKind::Pptx => "PowerPoint",
            OfficeKind::Html => "HTML",
            OfficeKind::Rtf => "RTF",
        }
    }
}

#[derive(Clone, Copy)]
struct Ui {
    image_open: Signal<bool>,
    text_open: Signal<bool>,
    all_open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    format: Signal<ImageFormatChoice>,
    dpi: Signal<String>,
    quality: Signal<f32>,
    pages: Signal<String>,
    dir: Signal<String>,
    min_side: Signal<u32>,
    error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

/// Creates the export dialogs' signals. Call once in the app's root setup.
pub fn init() {
    let ui = Ui {
        image_open: signal(false),
        text_open: signal(false),
        all_open: signal(false),
        doc: signal(None),
        format: signal(ImageFormatChoice::Png),
        dpi: signal("150".to_string()),
        quality: signal(85.0),
        pages: signal(String::new()),
        dir: signal(String::new()),
        min_side: signal(0),
        error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

/// The app-wide export option modals.
pub fn dialogs(ws: Workspace) -> AnyElement {
    let Some(ui) = ui() else { return div().into_any_element() };
    div()
        .child(crate::view::dialog(ui.image_open, "Export to Image", move || image_body(ws, ui)))
        .child(crate::view::dialog(ui.text_open, "Export to Text", move || text_body(ws, ui)))
        .child(crate::view::dialog(ui.all_open, "Export All Images", move || all_images_body(ws, ui)))
        .into_any_element()
}

fn field_row(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(104.)).flex_none().text_size(t.scaled(12.)).text_color(t.muted).child(label))
        .child(div().flex_1().min_w_0().child(control))
}

fn directory_row(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Output folder"))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(
                    text_input(ui.dir).key("export-dir").text_size(t.scaled(13.)).placeholder("Folder"),
                ))
                .child(button("export-choose-dir", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                    let dir = ui.dir;
                    spawn_local(async move {
                        if let Some(paths) =
                            dialogs::open(OpenDialog::directories().prompt("Choose Folder")).await
                            && let Some(path) = paths.first()
                        {
                            dir.set(path.display().to_string());
                        }
                    })
                    .detach();
                })),
        )
}

fn error_row(error: String) -> impl IntoElement {
    let t = use_theme();
    div().text_size(t.scaled(12.)).text_color(t.danger).child(error)
}

fn image_body(ws: Workspace, ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let format = ui.format.get();
    let error = ui.error.get();
    div()
        .w(px(500.))
        .flex()
        .flex_col()
        .gap_3()
        .child(field_row(
            "Format",
            segmented(
                "export-image-format",
                ui.format,
                [
                    (ImageFormatChoice::Png, "PNG"),
                    (ImageFormatChoice::Jpeg, "JPEG"),
                    (ImageFormatChoice::Tiff, "TIFF"),
                ],
            ),
        ))
        .child(field_row(
            "Resolution",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().w(px(120.)).child(
                        text_input(ui.dpi).key("export-dpi").text_size(t.scaled(13.)).placeholder("150"),
                    ),
                )
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("pixels per inch")),
        ))
        .when(format == ImageFormatChoice::Jpeg, |d| {
            d.child(field_row(
                "Quality",
                div().w(px(120.)).child(number_field("export-quality", ui.quality).range(10., 100.).step(1.)),
            ))
        })
        .child(field_row(
            "Pages",
            text_input(ui.pages)
                .key("export-pages")
                .text_size(t.scaled(13.))
                .placeholder("All pages (e.g. 1-3, 5)"),
        ))
        .child(directory_row(ui))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("One file per page, named after the document."),
        )
        .when(!error.is_empty(), |d| d.child(error_row(error)))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("export-image-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.image_open.set(false)),
                )
                .child(
                    button("export-image-ok", "Export", Variant::Primary)
                        .on_click(move |_, _, _| confirm_image(ws, ui)),
                ),
        )
}

fn text_body(ws: Workspace, ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    div()
        .w(px(500.))
        .flex()
        .flex_col()
        .gap_3()
        .child(field_row(
            "Pages",
            text_input(ui.pages)
                .key("export-text-pages")
                .text_size(t.scaled(13.))
                .placeholder("All pages (e.g. 1-3, 5)"),
        ))
        .child(directory_row(ui))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Plain text in reading order; pages are separated by form feeds."),
        )
        .when(!error.is_empty(), |d| d.child(error_row(error)))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("export-text-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.text_open.set(false)),
                )
                .child(
                    button("export-text-ok", "Export", Variant::Primary)
                        .on_click(move |_, _, _| confirm_text(ws, ui)),
                ),
        )
}

fn min_side_options() -> Vec<(u32, SharedString)> {
    [0u32, 16, 32, 64, 128, 256]
        .iter()
        .map(|&n| {
            let label = if n == 0 { "No limit".to_string() } else { format!("{n} pixels") };
            (n, SharedString::from(label))
        })
        .collect()
}

fn all_images_body(ws: Workspace, ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.error.get();
    div()
        .w(px(500.))
        .flex()
        .flex_col()
        .gap_3()
        .child(field_row(
            "Minimum size",
            select("export-min-side", ui.min_side, min_side_options()),
        ))
        .child(field_row(
            "Pages",
            text_input(ui.pages)
                .key("export-all-pages")
                .text_size(t.scaled(13.))
                .placeholder("All pages (e.g. 1-3, 5)"),
        ))
        .child(directory_row(ui))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Each image once, named after the document and page. JPEG images are saved unchanged; others as PNG."),
        )
        .when(!error.is_empty(), |d| d.child(error_row(error)))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("export-all-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.all_open.set(false)),
                )
                .child(button("export-all-ok", "Export", Variant::Primary).on_click(
                    move |_, _, _| confirm_all_images(ws, ui),
                )),
        )
}

// ===========================================================================
// Dialog actions
// ===========================================================================

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = ui() else { return };
    crate::doc::close_with_document(
        ws,
        move || ui.doc.get_untracked().map(|d| d.id),
        move || {
            for open in [ui.image_open, ui.text_open, ui.all_open] {
                open.set(false);
            }
            ui.doc.set(None);
        },
    );
}

/// Opens the dialog for `kind` over `doc`.
pub fn open_dialog(doc: Doc, kind: ExportKind) {
    let Some(ui) = ui() else { return };
    let dir = default_folder(doc).display().to_string();
    batch(|| {
        ui.doc.set(Some(doc));
        ui.pages.set(String::new());
        ui.dir.set(dir);
        ui.error.set(String::new());
        match kind {
            ExportKind::Image => ui.image_open.set(true),
            ExportKind::Text => ui.text_open.set(true),
            ExportKind::AllImages => ui.all_open.set(true),
        }
    });
}

fn confirm_image(ws: Workspace, ui: Ui) {
    let result = (|| -> Result<(), String> {
        let doc = ui.doc.get_untracked().ok_or_else(|| "No document is open".to_string())?;
        let quality = ui.quality.get_untracked().round().clamp(1.0, 100.0) as u8;
        let format = ui.format.get_untracked().engine(quality);
        let dpi = parse_dpi(&ui.dpi.get_untracked())?;
        let pages = parse_range(&doc, &ui.pages.get_untracked())?;
        let dir = ui.dir.get_untracked().trim().to_string();
        if dir.is_empty() {
            return Err("Choose an output folder".to_string());
        }
        start_export_image(ws, doc, pages, dpi, format, ui.format.get_untracked(), PathBuf::from(dir))?;
        Ok(())
    })();
    match result {
        Ok(()) => ui.image_open.set(false),
        Err(error) => ui.error.set(error),
    }
}

fn confirm_text(ws: Workspace, ui: Ui) {
    let result = (|| -> Result<(), String> {
        let doc = ui.doc.get_untracked().ok_or_else(|| "No document is open".to_string())?;
        let pages = parse_range(&doc, &ui.pages.get_untracked())?;
        let dir = ui.dir.get_untracked().trim().to_string();
        if dir.is_empty() {
            return Err("Choose an output folder".to_string());
        }
        let stem = file_stem(&doc.name.get_untracked());
        let path = crate::files::free_path(Path::new(&dir), &format!("{stem}.txt"))?;
        start_export_text(ws, doc, pages, path)?;
        Ok(())
    })();
    match result {
        Ok(()) => ui.text_open.set(false),
        Err(error) => ui.error.set(error),
    }
}

fn confirm_all_images(ws: Workspace, ui: Ui) {
    let result = (|| -> Result<(), String> {
        let doc = ui.doc.get_untracked().ok_or_else(|| "No document is open".to_string())?;
        let pages = parse_range(&doc, &ui.pages.get_untracked())?;
        let dir = ui.dir.get_untracked().trim().to_string();
        if dir.is_empty() {
            return Err("Choose an output folder".to_string());
        }
        start_export_all_images(ws, doc, pages, ui.min_side.get_untracked(), PathBuf::from(dir))?;
        Ok(())
    })();
    match result {
        Ok(()) => ui.all_open.set(false),
        Err(error) => ui.error.set(error),
    }
}

// ===========================================================================
// Parsing and paths
// ===========================================================================

fn parse_dpi(text: &str) -> Result<f64, String> {
    let dpi = text
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| "Enter a resolution in pixels per inch".to_string())?;
    if !(18.0..=1200.0).contains(&dpi) {
        return Err("DPI must be between 18 and 1200".to_string());
    }
    Ok(dpi)
}

fn parse_range(doc: &Doc, range: &str) -> Result<Vec<usize>, String> {
    let info = doc.pages.get_untracked();
    let count = info.len();
    if count == 0 {
        return Err("The document has no pages".to_string());
    }
    let labels: Vec<String> = info.iter().map(|page| page.label.clone()).collect();
    let trimmed = range.trim();
    let range = (!trimmed.is_empty()).then_some(trimmed);
    let pages = pdfcraft_engine::print::select_pages(
        count,
        range,
        &labels,
        pdfcraft_engine::print::Subset::All,
        false,
    )
    .map_err(|e| e.to_string())?;
    if pages.is_empty() {
        return Err("Choose at least one page".to_string());
    }
    Ok(pages)
}

fn all_pages(doc: &Doc) -> Vec<usize> {
    (0..doc.page_count()).collect()
}

fn parse_pages_value(doc: &Doc, value: &Value) -> Result<Vec<usize>, String> {
    match value {
        Value::Null => Ok(all_pages(doc)),
        Value::String(text) => parse_range(doc, text),
        Value::Number(_) => {
            let info = doc.pages.get_untracked();
            let current = doc.current.get_untracked();
            let page = doc::resolve_page(info.as_slice(), current, value)?;
            Ok(vec![page])
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err("Choose at least one page".to_string());
            }
            let info = doc.pages.get_untracked();
            let current = doc.current.get_untracked();
            let mut pages = Vec::new();
            let mut seen = HashSet::new();
            for item in items {
                let page = doc::resolve_page(info.as_slice(), current, item)?;
                if seen.insert(page) {
                    pages.push(page);
                }
            }
            Ok(pages)
        }
        _ => Err("pages must be a range string or an array of page numbers".to_string()),
    }
}

fn pages_from_args(doc: &Doc, args: &Args) -> Result<Vec<usize>, String> {
    if let Some(value) = args.opt::<Value>("pages")? {
        return parse_pages_value(doc, &value);
    }
    if let Some(range) = args.opt::<String>("range")? {
        return parse_range(doc, &range);
    }
    Ok(all_pages(doc))
}

fn file_stem(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let base = base.strip_suffix(".pdf").or_else(|| base.strip_suffix(".PDF")).unwrap_or(base).trim();
    if base.is_empty() { "document".to_string() } else { base.to_string() }
}

fn default_folder(doc: Doc) -> PathBuf {
    doc.path
        .get_untracked()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(crate::files::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn output_path(
    path: Option<String>,
    dir: Option<String>,
    stem: &str,
    extension: &str,
) -> Result<PathBuf, String> {
    if let Some(path) = path.filter(|path| !path.trim().is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let dir = dir
        .filter(|dir| !dir.trim().is_empty())
        .ok_or_else(|| format!("pass path or dir to export .{extension} from automation"))?;
    Ok(PathBuf::from(dir).join(format!("{stem}.{extension}")))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
    }
    crate::doc::write_atomically(path, bytes)
}

/// Writes a file under this name or, if that is taken, the next free one, and
/// returns the name.
fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<String, String> {
    let path = crate::files::free_path(dir, name)?;
    write_file(&path, bytes)?;
    Ok(path.file_name().unwrap_or_default().to_string_lossy().into_owned())
}

/// An error if the document's author doesn't allow taking its content out.
pub(crate) fn ensure_copying(doc: Doc) -> Result<(), String> {
    let allowed = with_document(doc.id, |d| d.allows_copying())
        .ok_or_else(|| "The document is no longer open".to_string())?;
    if allowed { Ok(()) } else { Err("This document doesn't allow copying text and images".to_string()) }
}

// ===========================================================================
// Export jobs
// ===========================================================================

/// Exports `pages` as image files of `format` at `dpi` into `dir`.
fn start_export_image(
    ws: Workspace,
    doc: Doc,
    pages: Vec<usize>,
    dpi: f64,
    format: ImageFormat,
    choice: ImageFormatChoice,
    dir: PathBuf,
) -> CommandResult {
    ensure_copying(doc)?;
    if pages.is_empty() {
        return Err("Choose at least one page".to_string());
    }
    if !dpi.is_finite() || !(18.0..=1200.0).contains(&dpi) {
        return Err("DPI must be between 18 and 1200".to_string());
    }
    if dir.as_os_str().is_empty() {
        return Err("Choose an output folder".to_string());
    }
    let src = with_document(doc.id, |d| d.export_source())
        .ok_or_else(|| "The document is no longer open".to_string())?;
    let stem = file_stem(&doc.name.get_untracked());
    let total = pages.len();
    let dir_display = dir.display().to_string();
    let extension = format.extension().to_string();
    let format_name = choice.format_name();
    jobs::run(
        "Exporting pages to images…",
        move |ctx| {
            std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
            let mut exporter = Exporter::from_source(src);
            let mut files = Vec::with_capacity(total);
            let mut done = 0usize;
            let result = exporter.images(&pages, dpi, format, |page, bytes| {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let file = format!("{stem}_page_{}.{}", page + 1, extension);
                files.push(write_new(&dir, &file, &bytes)?);
                done += 1;
                ctx.progress(done as f32 / total as f32);
                Ok(())
            });
            if let Err(error) = result {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                return Err(error);
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let lowered: Vec<f64> = pages
                .iter()
                .map(|&page| exporter.dpi_used(page, dpi))
                .filter(|used| *used < dpi.clamp(18.0, 1200.0) - 0.5)
                .collect();
            let mut message =
                format!("Exported {total} {} to {dir_display}", if total == 1 { "image" } else { "images" });
            if let Some(lowest) = lowered.iter().copied().reduce(f64::min) {
                message.push_str(&format!(
                    " ({} at {} dpi, the largest size they can be drawn at)",
                    lowered.len(),
                    lowest.floor()
                ));
            }
            Ok(Outcome::toast(
                message,
                json!({
                    "exported": total,
                    "dir": dir_display,
                    "format": format_name,
                    "dpi": dpi,
                    "files": files,
                    "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
                    "dpi_lowered_pages": lowered.len(),
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Exports the reading-order text of `pages` to `path`.
pub fn start_export_text(ws: Workspace, doc: Doc, pages: Vec<usize>, path: PathBuf) -> CommandResult {
    ensure_copying(doc)?;
    if pages.is_empty() {
        return Err("Choose at least one page".to_string());
    }
    if path.as_os_str().is_empty() {
        return Err("Choose a file to export to".to_string());
    }
    let src = with_document(doc.id, |d| d.export_source())
        .ok_or_else(|| "The document is no longer open".to_string())?;
    let total = pages.len();
    let path_display = path.display().to_string();
    jobs::run(
        "Exporting text…",
        move |ctx| {
            let mut exporter = Exporter::from_source(src);
            let mut out = String::new();
            for (index, &page) in pages.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let text = exporter.text(page)?;
                if index > 0 {
                    out.push('\u{c}');
                }
                out.push_str(text.trim_end());
                out.push('\n');
                ctx.progress((index + 1) as f32 / total as f32);
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            write_file(&path, out.as_bytes())?;
            ctx.progress(1.0);
            let bytes = out.len();
            Ok(Outcome::toast(
                format!(
                    "Exported the text of {total} {} to {path_display}",
                    if total == 1 { "page" } else { "pages" }
                ),
                json!({
                    "exported": true,
                    "format": "text",
                    "path": path_display,
                    "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
                    "bytes": bytes,
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Exports every embedded image on `pages` (skipping those under `min_side`
/// pixels on their shorter side) into `dir`.
pub fn start_export_all_images(
    ws: Workspace,
    doc: Doc,
    pages: Vec<usize>,
    min_side: u32,
    dir: PathBuf,
) -> CommandResult {
    ensure_copying(doc)?;
    if pages.is_empty() {
        return Err("Choose at least one page".to_string());
    }
    if dir.as_os_str().is_empty() {
        return Err("Choose an output folder".to_string());
    }
    let src = with_document(doc.id, |d| d.export_source())
        .ok_or_else(|| "The document is no longer open".to_string())?;
    let page_count = src.pages;
    let stem = file_stem(&doc.name.get_untracked());
    let dir_display = dir.display().to_string();
    jobs::run(
        "Exporting embedded images…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.05);
            let extracted = pdfcraft_engine::export::extract_images(&src, &pages, min_side)?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
            let count = extracted.images.len();
            let mut files = Vec::with_capacity(count);
            for (index, image) in extracted.images.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                let file =
                    pdfcraft_engine::export::image_file_name(&stem, image, index + 1, page_count, count);
                files.push(write_new(&dir, &file, &image.data)?);
                ctx.progress(0.1 + 0.9 * (index + 1) as f32 / count.max(1) as f32);
            }
            ctx.progress(1.0);
            let mut message = match count {
                0 => "There are no pictures to export on these pages".to_string(),
                1 => "Exported 1 image".to_string(),
                _ => format!("Exported {count} images"),
            };
            if !extracted.skipped.is_empty() {
                message.push_str(&format!(
                    " ({} not exported: {})",
                    extracted.skipped.len(),
                    extracted.skipped[0].2
                ));
            }
            let skipped: Vec<Value> = extracted
                .skipped
                .iter()
                .map(|(page, _, why)| json!({ "page": page + 1, "reason": why }))
                .collect();
            Ok(Outcome::toast(
                message,
                json!({
                    "exported": count,
                    "dir": dir_display,
                    "files": files,
                    "skipped": skipped.len(),
                    "skipped_reasons": skipped,
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

/// Exports the document as Word, PowerPoint, HTML or RTF to `path`.
fn start_export_office(ws: Workspace, doc: Doc, kind: OfficeKind, path: PathBuf) -> CommandResult {
    ensure_copying(doc)?;
    if path.as_os_str().is_empty() {
        return Err("Choose a file to export to".to_string());
    }
    let src = with_document(doc.id, |d| d.export_source())
        .ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let format = kind.format();
    let extension = kind.extension();
    let label = kind.label();
    let path_display = path.display().to_string();
    jobs::run(
        format!("Exporting to {label}…"),
        move |ctx| {
            ctx.progress(0.05);
            let mut session = Session::new();
            let id = session
                .open(name, None, src.bytes.clone(), src.config.password.as_deref())
                .map_err(|e| e.to_string())?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.15);
            let document =
                session.get(id).ok_or_else(|| "The document could not be reopened for export".to_string())?;
            let exported = document.export_office_checked(format);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.85);
            write_file(&path, &exported.bytes)?;
            ctx.progress(1.0);
            let bytes = exported.bytes.len();
            let truncated: Vec<usize> = exported.truncated_pages.iter().map(|p| p + 1).collect();
            let mut message = format!("Exported to {path_display}");
            if !truncated.is_empty() {
                message.push_str(&format!(
                    " ({} had content left out)",
                    if truncated.len() == 1 {
                        "1 page".to_string()
                    } else {
                        format!("{} pages", truncated.len())
                    }
                ));
            }
            Ok(Outcome::toast(
                message,
                json!({
                    "exported": true,
                    "format": extension,
                    "path": path_display,
                    "bytes": bytes,
                    "truncated_pages": truncated,
                }),
            ))
        },
        move |result| jobs::finish(ws, result),
    )
}

// ===========================================================================
// Commands
// ===========================================================================

/// Registers the `export.*` commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("export.image", "Export Pages as Images…")
            .category("File")
            .description("Export pages to PNG, JPEG or TIFF images at a chosen DPI and page range")
            .param(Param::string("dir", "Output folder (asks in a dialog when left out)").optional())
            .param(Param::string("format", "png, jpeg or tiff (default png)").optional())
            .param(Param::number("dpi", "Resolution in pixels per inch (default 150)").optional())
            .param(Param::integer("quality", "JPEG quality 1 to 100 (default 85)").optional())
            .param(
                Param::json("pages", "Page range string like \"1-3, 5\" or an array of 1-based page numbers")
                    .optional(),
            )
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let dir = args.opt::<String>("dir")?;
                if dir.is_none() && !command::from_automation() {
                    open_dialog(doc, ExportKind::Image);
                    return Ok(json!({ "prompted": true }));
                }
                let dir = PathBuf::from(
                    dir.ok_or_else(|| "pass dir to export images from automation".to_string())?,
                );
                let choice = match args.opt::<String>("format")? {
                    Some(raw) => ImageFormatChoice::parse(&raw)
                        .ok_or_else(|| format!("Unknown image format `{raw}` (use png, jpeg or tiff)"))?,
                    None => ImageFormatChoice::Png,
                };
                let quality = args.opt::<i64>("quality")?.unwrap_or(85);
                if !(1..=100).contains(&quality) {
                    return Err("quality must be between 1 and 100".to_string());
                }
                let format = choice.engine(quality as u8);
                let dpi = args.opt::<f64>("dpi")?.unwrap_or(150.0);
                let pages = pages_from_args(&doc, args)?;
                start_export_image(ws, doc, pages, dpi, format, choice, dir)
            }),
    );
    command::register(
        Command::new("export.text", "Export Text…")
            .category("File")
            .description("Export the reading-order text of pages to a plain-text file")
            .param(Param::string("path", "The text file to write (asks when left out)").optional())
            .param(Param::string("dir", "Output folder for NAME.txt (asks when left out)").optional())
            .param(
                Param::json("pages", "Page range string like \"1-3, 5\" or an array of 1-based page numbers")
                    .optional(),
            )
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let path = args.opt::<String>("path")?;
                let dir = args.opt::<String>("dir")?;
                if path.is_none() && dir.is_none() && !command::from_automation() {
                    open_dialog(doc, ExportKind::Text);
                    return Ok(json!({ "prompted": true }));
                }
                let pages = pages_from_args(&doc, args)?;
                let stem = file_stem(&doc.name.get_untracked());
                let out_path = output_path(path, dir, &stem, "txt")?;
                start_export_text(ws, doc, pages, out_path)
            }),
    );
    command::register(
        Command::new("export.all_images", "Export All Images…")
            .category("File")
            .description("Export every embedded image on the chosen pages, each image once")
            .param(Param::string("dir", "Output folder (asks in a dialog when left out)").optional())
            .param(
                Param::integer(
                    "min_side",
                    "Skip images under this many pixels on their shorter side (default 0)",
                )
                .optional(),
            )
            .param(Param::integer("min", "Alias for min_side").optional())
            .param(
                Param::json("pages", "Page range string like \"1-3, 5\" or an array of 1-based page numbers")
                    .optional(),
            )
            .param(Param::string("range", "Alias for pages as a range string").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let dir = args.opt::<String>("dir")?;
                if dir.is_none() && !command::from_automation() {
                    open_dialog(doc, ExportKind::AllImages);
                    return Ok(json!({ "prompted": true }));
                }
                let dir = PathBuf::from(
                    dir.ok_or_else(|| "pass dir to export all images from automation".to_string())?,
                );
                let min_side = args.opt::<i64>("min_side")?.or(args.opt::<i64>("min")?).unwrap_or(0);
                if min_side < 0 || min_side > u32::MAX as i64 {
                    return Err("min_side must be 0 or greater".to_string());
                }
                let pages = pages_from_args(&doc, args)?;
                start_export_all_images(ws, doc, pages, min_side as u32, dir)
            }),
    );
    register_office(
        ws,
        "export.docx",
        "Export to Word…",
        OfficeKind::Docx,
        "Export the document to a Word (.docx) file",
    );
    register_office(
        ws,
        "export.pptx",
        "Export to PowerPoint…",
        OfficeKind::Pptx,
        "Export the document to a PowerPoint (.pptx) file",
    );
    register_office(
        ws,
        "export.html",
        "Export to HTML…",
        OfficeKind::Html,
        "Export the document to a styled HTML (.html) file",
    );
    register_office(
        ws,
        "export.rtf",
        "Export to RTF…",
        OfficeKind::Rtf,
        "Export the document to a Rich Text (.rtf) file",
    );
}

fn register_office(
    ws: Workspace,
    id: &'static str,
    label: &'static str,
    kind: OfficeKind,
    description: &'static str,
) {
    command::register(
        Command::new(id, label)
            .category("File")
            .description(description)
            .param(Param::string("path", "The file to write (asks when left out)").optional())
            .param(Param::string("dir", "Output folder for NAME with the format's extension").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let path = args.opt::<String>("path")?;
                let dir = args.opt::<String>("dir")?;
                if path.is_none() && dir.is_none() {
                    if command::from_automation() {
                        return Err(format!(
                            "pass path or dir to export .{} from automation",
                            kind.extension()
                        ));
                    }
                    let folder = default_folder(doc);
                    let stem = file_stem(&doc.name.get_untracked());
                    let name = format!("{stem}.{}", kind.extension());
                    spawn_local(async move {
                        if let Some(path) = crate::doc::ask_save(doc, &folder, &name).await
                            && let Err(error) = start_export_office(ws, doc, kind, path)
                        {
                            toast::error(error);
                        }
                    })
                    .detach();
                    return Ok(json!({ "prompted": true }));
                }
                let stem = file_stem(&doc.name.get_untracked());
                let out_path = output_path(path, dir, &stem, kind.extension())?;
                start_export_office(ws, doc, kind, out_path)
            }),
    );
}
