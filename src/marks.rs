//! Page decoration: headers and footers, watermarks, backgrounds and Bates
//! numbering, with a settings dialog and a live page preview for each.
//!
//! Every edit goes through [`Doc::apply`] as one undoable engine edit
//! (`AddHeaderFooter`, `UpdateHeaderFooter`, `AddWatermark`, `AddBackground`,
//! `RemoveMarks` or `RemoveBates`). Bates numbering across several files runs
//! off the UI thread as a cancellable background job and never changes the
//! originals. Commands accept the same settings as arguments for automation.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pdfcraft_engine::{
    Background, BatesFormat, Edit, FontFamily, HeaderFooter, MarkFile, MarkKind, Rgb, Watermark,
};
use ripplet::command::{self, Command, CommandResult, Param};
use ripplet::gpui::{Bounds, Hsla, Pixels, Window, canvas, fill, point, px, size};
use ripplet::paint::{FrameImages, PixelBuffer};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::annot::{hsla_to_rgb, parse_color, rgb_to_hsla};
use crate::doc::{self, Doc, PageInfo, WorkerCopy, Workspace, with_document};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// The header and footer boxes in engine order: top left/centre/right, then
/// bottom left/centre/right.
const BOX_LABELS: [&str; 6] =
    ["Top left", "Top centre", "Top right", "Bottom left", "Bottom centre", "Bottom right"];
/// The Bates destinations, in [`BatesFormat::position`] order.
const POSITIONS: [&str; 6] =
    ["Top left", "Top centre", "Top right", "Bottom left", "Bottom centre", "Bottom right"];
/// The standard faces offered by the decoration dialogs.
const FONTS: [&str; 3] = ["Helvetica", "Times", "Courier"];
/// How many pages a Bates run may number, as the engine's format allows.
const MAX_BATES_FILES: usize = 1000;
/// How wide a dialog's preview is.
const PREVIEW_WIDTH: f32 = 196.;

/// Which dialog's preview is being painted.
#[derive(Clone, Copy, PartialEq)]
enum PreviewKind {
    HeaderFooter,
    Watermark,
    Background,
    Bates,
    BatesFiles,
}

impl PreviewKind {
    fn key(self) -> &'static str {
        match self {
            PreviewKind::HeaderFooter => "hf",
            PreviewKind::Watermark => "wm",
            PreviewKind::Background => "bg",
            PreviewKind::Bates => "bates",
            PreviewKind::BatesFiles => "bf",
        }
    }
}

/// What a dialog would do to the document, with its picture file still to be
/// read.
#[derive(Clone, Debug, PartialEq)]
struct Draft {
    edit: Edit,
    picture: Option<(PathBuf, usize)>,
}

impl Draft {
    /// The edit with its picture file read.
    fn ready(self) -> Result<Edit, String> {
        let mut edit = self.edit;
        if let (Some((path, page)), Edit::AddWatermark { file, .. } | Edit::AddBackground { file, .. }) =
            (self.picture, &mut edit)
        {
            *file = Some(mark_file(&path, page)?);
        }
        Ok(edit)
    }
}

/// A preview to make: `page` of the document with the draft applied to it.
#[derive(Clone)]
struct Ask {
    doc: pdfcraft_engine::DocId,
    page: usize,
    width: f32,
    draft: Result<Draft, String>,
    copy: WorkerCopy,
}

impl PartialEq for Ask {
    fn eq(&self, other: &Self) -> bool {
        self.doc == other.doc
            && self.page == other.page
            && self.width == other.width
            && self.draft == other.draft
            && self.copy.same_content(&other.copy)
    }
}

/// A finished preview: the page as it will be, or why there is none.
#[derive(Clone)]
struct Preview {
    doc: pdfcraft_engine::DocId,
    page: usize,
    pixels: Result<Arc<PixelBuffer>, String>,
    /// Which preview this is, for the graphics card.
    serial: u64,
    /// Said below the page, such as that the page is outside the range.
    note: Option<String>,
}

#[derive(Clone, Copy)]
struct Ui {
    doc: Signal<Option<Doc>>,
    hf_open: Signal<bool>,
    hf_update: Signal<bool>,
    hf_old: Signal<Option<usize>>,
    hf_box: [Signal<String>; 6],
    hf_font: Signal<usize>,
    hf_size: Signal<String>,
    hf_color: Signal<Hsla>,
    hf_underline: Signal<bool>,
    hf_margin_top: Signal<String>,
    hf_margin_bottom: Signal<String>,
    hf_margin_left: Signal<String>,
    hf_margin_right: Signal<String>,
    hf_start: Signal<String>,
    hf_shrink: Signal<bool>,
    hf_range: Signal<String>,
    hf_preview: Signal<usize>,
    hf_error: Signal<String>,
    wm_open: Signal<bool>,
    wm_update: Signal<bool>,
    wm_text: Signal<String>,
    wm_file: Signal<String>,
    wm_fit: Signal<bool>,
    wm_size: Signal<String>,
    wm_color: Signal<Hsla>,
    wm_opacity: Signal<f32>,
    wm_rotation: Signal<String>,
    wm_behind: Signal<bool>,
    wm_offset_x: Signal<String>,
    wm_offset_y: Signal<String>,
    wm_scale: Signal<String>,
    wm_file_page: Signal<String>,
    wm_range: Signal<String>,
    wm_preview: Signal<usize>,
    wm_error: Signal<String>,
    bg_open: Signal<bool>,
    bg_update: Signal<bool>,
    bg_color: Signal<Hsla>,
    bg_opacity: Signal<f32>,
    bg_scale: Signal<String>,
    bg_file: Signal<String>,
    bg_file_page: Signal<String>,
    bg_replace_backdrop: Signal<bool>,
    bg_range: Signal<String>,
    bg_preview: Signal<usize>,
    bg_error: Signal<String>,
    bates_open: Signal<bool>,
    bates_start: Signal<String>,
    bates_digits: Signal<String>,
    bates_prefix: Signal<String>,
    bates_suffix: Signal<String>,
    bates_position: Signal<usize>,
    bates_size: Signal<String>,
    bates_color: Signal<Hsla>,
    bates_range: Signal<String>,
    bates_preview: Signal<usize>,
    bates_error: Signal<String>,
    bf_open: Signal<bool>,
    bf_files: Signal<Vec<String>>,
    bf_start: Signal<String>,
    bf_digits: Signal<String>,
    bf_prefix: Signal<String>,
    bf_suffix: Signal<String>,
    bf_position: Signal<usize>,
    bf_ending: Signal<String>,
    bf_folder: Signal<String>,
    bf_error: Signal<String>,
    preview: Signal<Option<Preview>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
    /// The preview's picture on the graphics card, and the task that makes it.
    static PICTURE: RefCell<FrameImages> = RefCell::new(FrameImages::new());
    static MAKER: RefCell<Option<TaskHandle<Preview>>> = const { RefCell::new(None) };
}

/// Creates the decoration dialog signals. Call once in the app's root setup.
pub fn init(ws: Workspace) {
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    let ui = Ui {
        doc: signal(None),
        hf_open: signal(false),
        hf_update: signal(false),
        hf_old: signal(None),
        hf_box: std::array::from_fn(|_| signal(String::new())),
        hf_font: signal(0usize),
        hf_size: signal("12".to_string()),
        hf_color: signal(rgb_to_hsla([0.0; 3])),
        hf_underline: signal(false),
        hf_margin_top: signal("36".to_string()),
        hf_margin_bottom: signal("36".to_string()),
        hf_margin_left: signal("72".to_string()),
        hf_margin_right: signal("72".to_string()),
        hf_start: signal("1".to_string()),
        hf_shrink: signal(false),
        hf_range: signal(String::new()),
        hf_preview: signal(0usize),
        hf_error: signal(String::new()),
        wm_open: signal(false),
        wm_update: signal(false),
        wm_text: signal(String::new()),
        wm_file: signal(String::new()),
        wm_fit: signal(true),
        wm_size: signal("72".to_string()),
        wm_color: signal(rgb_to_hsla([0.6; 3])),
        wm_opacity: signal(0.5f32),
        wm_rotation: signal("45".to_string()),
        wm_behind: signal(false),
        wm_offset_x: signal("0".to_string()),
        wm_offset_y: signal("0".to_string()),
        wm_scale: signal("0.5".to_string()),
        wm_file_page: signal("1".to_string()),
        wm_range: signal(String::new()),
        wm_preview: signal(0usize),
        wm_error: signal(String::new()),
        bg_open: signal(false),
        bg_update: signal(false),
        bg_color: signal(rgb_to_hsla([1.0, 0.95, 0.7])),
        bg_opacity: signal(1.0f32),
        bg_scale: signal("1".to_string()),
        bg_file: signal(String::new()),
        bg_file_page: signal("1".to_string()),
        bg_replace_backdrop: signal(true),
        bg_range: signal(String::new()),
        bg_preview: signal(0usize),
        bg_error: signal(String::new()),
        bates_open: signal(false),
        bates_start: signal("1".to_string()),
        bates_digits: signal("6".to_string()),
        bates_prefix: signal(String::new()),
        bates_suffix: signal(String::new()),
        bates_position: signal(5usize),
        bates_size: signal("8".to_string()),
        bates_color: signal(rgb_to_hsla([0.0; 3])),
        bates_range: signal(String::new()),
        bates_preview: signal(0usize),
        bates_error: signal(String::new()),
        bf_open: signal(false),
        bf_files: signal(Vec::new()),
        bf_start: signal("1".to_string()),
        bf_digits: signal("6".to_string()),
        bf_prefix: signal(String::new()),
        bf_suffix: signal(String::new()),
        bf_position: signal(5usize),
        bf_ending: signal("_Bates".to_string()),
        bf_folder: signal(String::new()),
        bf_error: signal(String::new()),
        preview: signal(None),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    // Off the UI thread, and only once typing pauses: the document is read anew.
    let maker = restartable(move || ask(ui), |ask: Option<Ask>, ctx: TaskCtx| make_preview(ask?, &ctx))
        .debounce(Duration::from_millis(120));
    MAKER.with(|slot| *slot.borrow_mut() = Some(maker));
    effect(move || {
        let made = MAKER.with(|slot| slot.borrow().as_ref().and_then(TaskHandle::result));
        let open = open_dialog(ui).is_some();
        // The last one stays in view while the next is made.
        if made.is_some() || !open {
            untrack(|| ui.preview.set_always(made.filter(|_| open)));
        }
    });
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("marks::init was not called"))
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

// ===========================================================================
// Argument parsing helpers
// ===========================================================================

/// Whether any of `keys` is present and not null in `args`.
fn has_any(args: &Args, keys: &[&str]) -> bool {
    let map = args.as_map();
    keys.iter().any(|key| map.get(*key).is_some_and(|v| !v.is_null()))
}

fn parse_font(name: &str) -> Result<FontFamily, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "helvetica" | "sans" | "sans-serif" => Ok(FontFamily::Helvetica),
        "times" | "serif" => Ok(FontFamily::Times),
        "courier" | "mono" | "monospace" => Ok(FontFamily::Courier),
        other => Err(format!("Unknown font `{other}` (use Helvetica, Times or Courier)")),
    }
}

fn font_index(font: FontFamily) -> usize {
    match font {
        FontFamily::Helvetica => 0,
        FontFamily::Times => 1,
        FontFamily::Courier => 2,
    }
}

fn font_from_index(index: usize) -> FontFamily {
    match index {
        1 => FontFamily::Times,
        2 => FontFamily::Courier,
        _ => FontFamily::Helvetica,
    }
}

fn font_label(font: FontFamily) -> &'static str {
    FONTS[font_index(font)]
}

fn parse_position(name: &str) -> Result<usize, String> {
    match name.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
        "top-left" | "header-left" | "0" => Ok(0),
        "top-center" | "top-centre" | "header-center" | "header-centre" | "1" => Ok(1),
        "top-right" | "header-right" | "2" => Ok(2),
        "bottom-left" | "footer-left" | "3" => Ok(3),
        "bottom-center" | "bottom-centre" | "footer-center" | "footer-centre" | "4" => Ok(4),
        "bottom-right" | "footer-right" | "5" => Ok(5),
        other => Err(format!(
            "Unknown position `{other}` (use top-left, top-center, top-right, bottom-left, bottom-center or bottom-right)"
        )),
    }
}

fn position_from_arg(args: &Args, key: &str, default: usize) -> Result<usize, String> {
    match args.opt::<Value>(key)? {
        None => Ok(default),
        Some(Value::Number(n)) => {
            let i = n.as_u64().ok_or_else(|| format!("{key} must be an integer from 0 to 5"))?;
            usize::try_from(i).ok().filter(|i| *i < 6).ok_or_else(|| format!("{key} must be 0 to 5"))
        }
        Some(Value::String(s)) => parse_position(&s),
        Some(_) => Err(format!("{key} must be a position name or 0 to 5")),
    }
}

fn opt_float(args: &Args, key: &str, default: f64) -> Result<f64, String> {
    let value = match args.opt::<Value>(key)? {
        None => return Ok(default),
        Some(Value::Number(n)) => n.as_f64().ok_or_else(|| format!("{key} must be a number"))?,
        Some(Value::String(s)) => s.trim().parse::<f64>().map_err(|_| format!("{key} must be a number"))?,
        Some(_) => return Err(format!("{key} must be a number")),
    };
    if !value.is_finite() {
        return Err(format!("{key} must be a finite number"));
    }
    Ok(value)
}

fn opt_int(args: &Args, key: &str, default: i64) -> Result<i64, String> {
    let value = match args.opt::<Value>(key)? {
        None => return Ok(default),
        Some(Value::Number(n)) => n.as_i64().ok_or_else(|| format!("{key} must be an integer"))?,
        Some(Value::String(s)) => s.trim().parse::<i64>().map_err(|_| format!("{key} must be an integer"))?,
        Some(_) => return Err(format!("{key} must be an integer")),
    };
    Ok(value)
}

fn opt_color(args: &Args, keys: &[&str], default: Rgb) -> Result<Rgb, String> {
    for key in keys {
        if let Some(value) = args.opt::<Value>(key)? {
            return parse_color(&value);
        }
    }
    Ok(default)
}

fn pages_from_args(doc: Doc, args: &Args) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if let Some(value) = args.opt::<Value>("pages")? {
        return doc::parse_page_selection(&pages, doc.current.get_untracked(), &value);
    }
    if let Some(range) = args.opt::<String>("range")? {
        return doc::parse_page_range_text(&pages, &range);
    }
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    Ok((0..pages.len()).collect())
}

fn file_from_args(args: &Args) -> Result<Option<MarkFile>, String> {
    let path = args.opt::<String>("file")?.or(args.opt::<String>("path")?);
    let Some(path) = path.filter(|p| !p.trim().is_empty()) else { return Ok(None) };
    let path = std::path::PathBuf::from(path);
    let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let page = opt_int(args, "file_page", 1)?.max(1) as usize - 1;
    Ok(Some(MarkFile { name, bytes: std::sync::Arc::new(bytes), page }))
}

/// The six boxes: those named in `args` change, the others stay as in `text`.
fn text_from_row(args: &Args, mut text: [String; 6]) -> Result<[String; 6], String> {
    let names =
        ["header_left", "header_center", "header_right", "footer_left", "footer_center", "footer_right"];
    let mut named = false;
    for (box_text, name) in text.iter_mut().zip(names) {
        if let Some(value) = args.opt::<String>(name)? {
            *box_text = value;
            named = true;
        }
    }
    if let Some(plain) = args.opt::<String>("text")?
        && !named
    {
        // Without a position, the one box in use is the one meant.
        let mut used = (0..6).filter(|i| !text[*i].trim().is_empty());
        let default = used.next().filter(|_| used.next().is_none()).unwrap_or(4);
        text[position_from_arg(args, "position", default)?] = plain;
    }
    Ok(text)
}

fn header_footer_from_args(args: &Args, base: HeaderFooter) -> Result<HeaderFooter, String> {
    let mut hf = base;
    hf.text = text_from_row(args, hf.text)?;
    if let Some(font) = args.opt::<String>("font")? {
        hf.font = parse_font(&font)?;
    }
    hf.font_size = opt_float(args, "font_size", hf.font_size.max(1.0))?;
    hf.color = opt_color(args, &["color", "colour"], hf.color)?;
    hf.underline = args.opt::<bool>("underline")?.unwrap_or(hf.underline);
    if let Some(margins) = args.opt::<Value>("margins")?.filter(|m| !m.is_null()) {
        if let Value::Array(items) = margins
            && items.len() == 4
        {
            let mut m = [0.0; 4];
            for (i, item) in items.iter().enumerate() {
                m[i] = item.as_f64().ok_or_else(|| "margins must be four numbers".to_string())?;
            }
            hf.margins = m;
        } else {
            return Err("margins must be [top, bottom, left, right]".to_string());
        }
    }
    for (key, index) in [("margin_top", 0), ("margin_bottom", 1), ("margin_left", 2), ("margin_right", 3)] {
        hf.margins[index] = opt_float(args, key, hf.margins[index])?;
    }
    hf.start_number = u32::try_from(opt_int(args, "start_number", i64::from(hf.start_number))?)
        .ok()
        .filter(|n| *n >= 1)
        .ok_or("start_number must be from 1 to 4294967295")?;
    hf.shrink = args.opt::<bool>("shrink")?.unwrap_or(hf.shrink);
    Ok(hf)
}

fn watermark_from_args(args: &Args) -> Result<(Watermark, Option<MarkFile>), String> {
    let defaults = Watermark::default();
    let file = file_from_args(args)?;
    let text = match &file {
        Some(_) => args.opt::<String>("text")?.unwrap_or_default(),
        None => args.opt::<String>("text")?.unwrap_or_default(),
    };
    let fit = args.opt::<bool>("fit")?.unwrap_or(false);
    let font_size = if fit {
        0.0
    } else {
        opt_float(args, "font_size", if text.trim().is_empty() { defaults.font_size } else { 0.0 })?
    };
    let opacity = opt_float(args, "opacity", defaults.opacity)?;
    if !(0.0..=1.0).contains(&opacity) {
        return Err("opacity must be between 0 and 1".to_string());
    }
    let offset_x = opt_float(args, "offset_x", 0.0)?;
    let offset_y = opt_float(args, "offset_y", 0.0)?;
    let scale = opt_float(args, "scale", defaults.scale)?;
    if !(scale > 0.0 && scale <= 1.0) {
        return Err("scale must be greater than 0 and at most 1".to_string());
    }
    let wm = Watermark {
        text,
        source: None,
        scale,
        font_size,
        color: opt_color(args, &["color", "colour"], defaults.color)?,
        opacity,
        rotation: opt_float(args, "rotation", defaults.rotation)?,
        behind: args.opt::<bool>("behind")?.unwrap_or(defaults.behind),
        offset: [offset_x, offset_y],
    };
    Ok((wm, file))
}

fn background_from_args(args: &Args) -> Result<(Background, Option<MarkFile>), String> {
    let defaults = Background::default();
    let file = file_from_args(args)?;
    let opacity = opt_float(args, "opacity", defaults.opacity)?;
    if !(0.0..=1.0).contains(&opacity) {
        return Err("opacity must be between 0 and 1".to_string());
    }
    let scale = opt_float(args, "scale", defaults.scale)?;
    if !(scale > 0.0 && scale <= 1.0) {
        return Err("scale must be greater than 0 and at most 1".to_string());
    }
    let bg = Background {
        color: opt_color(
            args,
            &["color", "colour"],
            if file.is_some() { defaults.color } else { [1.0, 0.95, 0.7] },
        )?,
        opacity,
        source: None,
        scale,
        replace_backdrop: args.opt::<bool>("replace_backdrop")?.unwrap_or(defaults.replace_backdrop),
    };
    Ok((bg, file))
}

fn bates_format_from_args(args: &Args) -> Result<BatesFormat, String> {
    let start = opt_int(args, "start_number", opt_int(args, "start", 1)?)?;
    let start = u64::try_from(start)
        .ok()
        .filter(|s| *s >= 1)
        .ok_or_else(|| "start_number must be at least 1".to_string())?;
    let digits = opt_int(args, "digits", 6)?;
    let digits = u8::try_from(digits)
        .ok()
        .filter(|d| (1..=12).contains(d))
        .ok_or_else(|| "digits must be from 1 to 12".to_string())?;
    let position = position_from_arg(args, "position", 5)?;
    let format = BatesFormat {
        start,
        digits,
        prefix: args.opt::<String>("prefix")?.unwrap_or_default(),
        suffix: args.opt::<String>("suffix")?.unwrap_or_default(),
        position,
    };
    format.check().map_err(|e| e.to_string())?;
    Ok(format)
}

fn notices_json(doc: Doc) -> Vec<String> {
    with_document(doc.id, |d| d.edit_notices.iter().map(ToString::to_string).collect()).unwrap_or_default()
}

// ===========================================================================
// Commands
// ===========================================================================

/// Registers the decoration commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("edit.header_footer", "Add header & footer…")
            .category("Edit")
            .description(
                "Add a header and/or footer to pages (text boxes, font, size, colour, margins, underline, starting number, shrink, page range); opens a dialog with a preview when no settings are given",
            )
            .param(Param::json("pages", "Pages to mark: range string or JSON array of 1-based pages (default all)").optional())
            .param(Param::string("range", "Alias for pages: e.g. all, 1-3, 5, even, odd").optional())
            .param(Param::string("text", "Shortcut for one text box (position, default bottom center)").optional())
            .param(Param::string("position", "Box for `text`: top-left, top-center, top-right, bottom-left, bottom-center or bottom-right").optional())
            .param(Param::string("header_left", "Top left header text; tokens like <<1>>, <<n>>, dates").optional())
            .param(Param::string("header_center", "Top centre header text").optional())
            .param(Param::string("header_right", "Top right header text").optional())
            .param(Param::string("footer_left", "Bottom left footer text").optional())
            .param(Param::string("footer_center", "Bottom centre footer text").optional())
            .param(Param::string("footer_right", "Bottom right footer text").optional())
            .param(Param::string("font", "Helvetica, Times or Courier").optional())
            .param(Param::number("font_size", "Font size in points").optional())
            .param(Param::json("color", "Text colour as #rrggbb or [r, g, b]").optional())
            .param(Param::boolean("underline", "Underline the text").optional())
            .param(Param::json("margins", "Margins [top, bottom, left, right] in points").optional())
            .param(Param::integer("start_number", "The number <<1>> shows on the first page").optional())
            .param(Param::boolean("shrink", "Shrink page content into the band the header and footer leave free").optional())
            .param(Param::boolean("replace", "Replace existing headers and footers on those pages").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_header_footer(ws, args, false)),
    );
    command::register(
        Command::new("edit.header_footer.update", "Update header & footer…")
            .category("Edit")
            .description(
                "Update an existing header and footer, or replace the ones on the given pages; opens the dialog when no settings are given",
            )
            .param(Param::json("pages", "Pages to change (default the existing header and footer's pages)").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::json("index", "Which listed header and footer to update (0-based, default 0)").optional())
            .param(Param::string("text", "Shortcut for one text box").optional())
            .param(Param::string("position", "Box for `text`").optional())
            .param(Param::string("header_left", "Top left header text").optional())
            .param(Param::string("header_center", "Top centre header text").optional())
            .param(Param::string("header_right", "Top right header text").optional())
            .param(Param::string("footer_left", "Bottom left footer text").optional())
            .param(Param::string("footer_center", "Bottom centre footer text").optional())
            .param(Param::string("footer_right", "Bottom right footer text").optional())
            .param(Param::string("font", "Helvetica, Times or Courier").optional())
            .param(Param::number("font_size", "Font size in points").optional())
            .param(Param::json("color", "Text colour as #rrggbb or [r, g, b]").optional())
            .param(Param::boolean("underline", "Underline the text").optional())
            .param(Param::json("margins", "Margins [top, bottom, left, right] in points").optional())
            .param(Param::integer("start_number", "The number <<1>> shows on the first page").optional())
            .param(Param::boolean("shrink", "Shrink page content").optional())
            .param(Param::boolean("replace", "Replace existing headers and footers on those pages").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_header_footer(ws, args, true)),
    );
    command::register(
        Command::new("edit.header_footer.remove", "Remove header & footer")
            .category("Edit")
            .description("Remove every header and footer from the document")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| remove_marks(ws, MarkKind::HeaderFooter)),
    );
    command::register(
        Command::new("edit.watermark", "Add watermark…")
            .category("Edit")
            .description(
                "Add a text or picture watermark (text, font size, colour, opacity, rotation, behind, offset, page range); opens a dialog with a preview when no settings are given",
            )
            .param(Param::json("pages", "Pages to mark: range string or JSON array (default all)").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::string("text", "Watermark text").optional())
            .param(Param::string("file", "Picture file (image or PDF page) instead of text colour").optional())
            .param(Param::integer("file_page", "1-based page of a PDF picture file").optional())
            .param(Param::number("scale", "Picture size relative to the page (0-1)").optional())
            .param(Param::boolean("fit", "Fit text to the page (font_size 0)").optional())
            .param(Param::number("font_size", "Font size in points (0 fits the page)").optional())
            .param(Param::json("color", "Colour as #rrggbb or [r, g, b]").optional())
            .param(Param::number("opacity", "Opacity from 0 to 1").optional())
            .param(Param::number("rotation", "Rotation in degrees counter-clockwise").optional())
            .param(Param::boolean("behind", "Draw behind the page content").optional())
            .param(Param::number("offset_x", "Horizontal offset from the page centre in points").optional())
            .param(Param::number("offset_y", "Vertical offset from the page centre in points").optional())
            .param(Param::boolean("replace", "Replace existing watermarks on those pages").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_watermark(ws, args, false)),
    );
    command::register(
        Command::new("edit.watermark.update", "Update watermark…")
            .category("Edit")
            .description(
                "Replace existing watermarks with new settings; opens the dialog when no settings are given",
            )
            .param(Param::json("pages", "Pages to change (default all)").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::string("text", "Watermark text").optional())
            .param(Param::string("file", "Picture file").optional())
            .param(Param::integer("file_page", "1-based page of a PDF picture file").optional())
            .param(Param::number("scale", "Picture size relative to the page (0-1)").optional())
            .param(Param::boolean("fit", "Fit text to the page").optional())
            .param(Param::number("font_size", "Font size in points").optional())
            .param(Param::json("color", "Colour as #rrggbb or [r, g, b]").optional())
            .param(Param::number("opacity", "Opacity from 0 to 1").optional())
            .param(Param::number("rotation", "Rotation in degrees counter-clockwise").optional())
            .param(Param::boolean("behind", "Draw behind the page content").optional())
            .param(Param::number("offset_x", "Horizontal offset in points").optional())
            .param(Param::number("offset_y", "Vertical offset in points").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_watermark(ws, args, true)),
    );
    command::register(
        Command::new("edit.watermark.remove", "Remove watermark")
            .category("Edit")
            .description("Remove every watermark from the document")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| remove_marks(ws, MarkKind::Watermark)),
    );
    command::register(
        Command::new("edit.background", "Add background…")
            .category("Edit")
            .description(
                "Fill page backgrounds with a colour or picture (colour, opacity, scale, replace backdrop, page range); opens a dialog with a preview when no settings are given",
            )
            .param(Param::json("pages", "Pages to fill: range string or JSON array (default all)").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::json("color", "Background colour as #rrggbb or [r, g, b]").optional())
            .param(Param::number("opacity", "Opacity from 0 to 1").optional())
            .param(Param::number("scale", "Picture size relative to the page (0-1)").optional())
            .param(Param::string("file", "Picture file (image or PDF page)").optional())
            .param(Param::integer("file_page", "1-based page of a PDF picture file").optional())
            .param(Param::boolean("replace_backdrop", "Replace a page's own white backdrop so the background shows").optional())
            .param(Param::boolean("replace", "Replace existing backgrounds on those pages").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_background(ws, args, false)),
    );
    command::register(
        Command::new("edit.background.update", "Update background…")
            .category("Edit")
            .description(
                "Replace existing backgrounds with new settings; opens the dialog when no settings are given",
            )
            .param(Param::json("pages", "Pages to change (default all)").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::json("color", "Background colour").optional())
            .param(Param::number("opacity", "Opacity from 0 to 1").optional())
            .param(Param::number("scale", "Picture size relative to the page (0-1)").optional())
            .param(Param::string("file", "Picture file").optional())
            .param(Param::integer("file_page", "1-based page of a PDF picture file").optional())
            .param(Param::boolean("replace_backdrop", "Replace a page's own white backdrop").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_background(ws, args, true)),
    );
    command::register(
        Command::new("edit.background.remove", "Remove background")
            .category("Edit")
            .description("Remove every background from the document")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| remove_marks(ws, MarkKind::Background)),
    );
    command::register(
        Command::new("edit.bates", "Add Bates numbering…")
            .category("Edit")
            .description(
                "Add Bates numbering to the document's pages (prefix, suffix, start number, digits, position, font size, page range); opens a dialog with a preview when no settings are given",
            )
            .param(Param::json("pages", "Pages to number: range string or JSON array (default all)").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::integer("start_number", "First number (default 1)").optional())
            .param(Param::integer("digits", "Zero-padded digits, 1 to 12 (default 6)").optional())
            .param(Param::string("prefix", "Prefix before the number").optional())
            .param(Param::string("suffix", "Suffix after the number").optional())
            .param(Param::json("position", "Box: top-left, top-center, top-right, bottom-left, bottom-center, bottom-right or 0-5").optional())
            .param(Param::number("font_size", "Font size in points").optional())
            .param(Param::json("color", "Text colour as #rrggbb or [r, g, b]").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_bates(ws, args)),
    );
    command::register(
        Command::new("edit.bates_files", "Add Bates numbering to files…")
            .category("Edit")
            .description(
                "Number several PDF files as one continuous Bates run, writing numbered copies (originals unchanged) off the UI thread; opens a dialog when no files are given",
            )
            .param(Param::json("files", "PDF paths in numbering order, as a JSON array of strings or {input, output} objects").optional())
            .param(Param::string("folder", "Output folder (copies beside originals when omitted)").optional())
            .param(Param::string("ending", "Copy name ending when copies go beside originals (default _Bates)").optional())
            .param(Param::integer("start_number", "First number of the run (default 1)").optional())
            .param(Param::integer("digits", "Zero-padded digits, 1 to 12 (default 6)").optional())
            .param(Param::string("prefix", "Prefix before each number").optional())
            .param(Param::string("suffix", "Suffix after each number").optional())
            .param(Param::json("position", "Box: top-left, top-center, top-right, bottom-left, bottom-center, bottom-right or 0-5").optional())
            .param(Param::boolean("dry_run", "Return the number spans without writing copies").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_bates_files(ws, args)),
    );
}

fn command_header_footer(ws: Workspace, args: &Args, update: bool) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let settings_keys = [
        "pages",
        "range",
        "text",
        "position",
        "header_left",
        "header_center",
        "header_right",
        "footer_left",
        "footer_center",
        "footer_right",
        "font",
        "font_size",
        "color",
        "colour",
        "underline",
        "margins",
        "margin_top",
        "margin_bottom",
        "margin_left",
        "margin_right",
        "start_number",
        "shrink",
        "replace",
        "index",
    ];
    if !has_any(args, &settings_keys) {
        open_hf(doc, update);
        return Ok(json!({ "prompted": true, "update": update }));
    }
    let pages = doc.pages.get_untracked();
    let marks =
        if update { with_document(doc.id, |d| d.header_footers()).unwrap_or_default() } else { Vec::new() };
    let index = opt_int(args, "index", 0)?;
    let chosen = usize::try_from(index).ok().and_then(|i| marks.get(i));
    if update && chosen.is_none() && has_any(args, &["index"]) {
        return Err(format!("There is no header and footer {index}: the document has {}", marks.len()));
    }
    let default = chosen.map(|m| m.settings.clone()).unwrap_or_default();
    let settings = header_footer_from_args(args, default)?;
    let replace = args.opt::<bool>("replace")?.unwrap_or(update);
    let page_list = if has_any(args, &["pages", "range"]) {
        pages_from_args(doc, args)?
    } else if update {
        chosen
            .map(|m| m.pages.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| (0..pages.len()).collect())
    } else {
        if pages.is_empty() {
            return Err("The document has no pages".to_string());
        }
        (0..pages.len()).collect()
    };
    let edit = if update {
        if !has_any(args, &["replace"])
            && let Some(mark) = chosen
        {
            Edit::UpdateHeaderFooter {
                old: mark.settings.clone(),
                pages: page_list.clone(),
                settings: settings.clone(),
            }
        } else {
            Edit::AddHeaderFooter { pages: page_list.clone(), settings: settings.clone(), replace }
        }
    } else {
        Edit::AddHeaderFooter { pages: page_list.clone(), settings: settings.clone(), replace }
    };
    doc.apply(edit)?;
    toast::success("Header and footer applied");
    Ok(json!({
        "applied": true,
        "kind": "header_footer",
        "pages": page_list.iter().map(|p| p + 1).collect::<Vec<_>>(),
        "settings": header_footer_json(&settings),
        "header_footers": header_footers_json(doc),
        "notices": notices_json(doc),
    }))
}

fn command_watermark(ws: Workspace, args: &Args, update: bool) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let keys = [
        "pages",
        "range",
        "text",
        "file",
        "path",
        "file_page",
        "scale",
        "fit",
        "font_size",
        "color",
        "colour",
        "opacity",
        "rotation",
        "behind",
        "offset_x",
        "offset_y",
        "replace",
    ];
    if !has_any(args, &keys) {
        open_watermark(doc, update);
        return Ok(json!({ "prompted": true, "update": update }));
    }
    let pages = pages_from_args(doc, args)?;
    let (settings, file) = watermark_from_args(args)?;
    let replace = if update { true } else { args.opt::<bool>("replace")?.unwrap_or(false) };
    if settings.text.trim().is_empty() && file.is_none() {
        return Err("Type the watermark text or choose a picture file".to_string());
    }
    doc.apply(Edit::AddWatermark { pages: pages.clone(), settings: settings.clone(), replace, file })?;
    toast::success(if update { "Watermark updated" } else { "Watermark applied" });
    Ok(json!({
        "applied": true,
        "kind": "watermark",
        "update": update,
        "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
        "settings": watermark_json(&settings),
        "notices": notices_json(doc),
    }))
}

fn command_background(ws: Workspace, args: &Args, update: bool) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let keys = [
        "pages",
        "range",
        "color",
        "colour",
        "opacity",
        "scale",
        "file",
        "path",
        "file_page",
        "replace_backdrop",
        "replace",
    ];
    if !has_any(args, &keys) {
        open_background(doc, update);
        return Ok(json!({ "prompted": true, "update": update }));
    }
    let pages = pages_from_args(doc, args)?;
    let (settings, file) = background_from_args(args)?;
    let replace = if update { true } else { args.opt::<bool>("replace")?.unwrap_or(false) };
    doc.apply(Edit::AddBackground { pages: pages.clone(), settings: settings.clone(), replace, file })?;
    toast::success(if update { "Background updated" } else { "Background applied" });
    Ok(json!({
        "applied": true,
        "kind": "background",
        "update": update,
        "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
        "settings": background_json(&settings),
        "notices": notices_json(doc),
    }))
}

fn remove_marks(ws: Workspace, kind: MarkKind) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let present = with_document(doc.id, |d| d.marks().contains(&kind)).unwrap_or(false);
    if !present {
        toast::info("There is nothing to remove");
        return Ok(json!({ "removed": false, "kind": mark_kind_name(kind) }));
    }
    doc.apply(Edit::RemoveMarks { kind })?;
    toast::success(format!("Removed {}", mark_kind_name(kind).replace('_', " ")));
    Ok(json!({
        "removed": true,
        "kind": mark_kind_name(kind),
        "notices": notices_json(doc),
    }))
}

fn mark_kind_name(kind: MarkKind) -> &'static str {
    match kind {
        MarkKind::HeaderFooter => "header_footer",
        MarkKind::Watermark => "watermark",
        MarkKind::Background => "background",
        MarkKind::PrinterMarks => "printer_marks",
    }
}

fn command_bates(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let keys = [
        "pages",
        "range",
        "start_number",
        "start",
        "digits",
        "prefix",
        "suffix",
        "position",
        "font_size",
        "color",
        "colour",
    ];
    if !has_any(args, &keys) {
        open_bates(doc);
        return Ok(json!({ "prompted": true }));
    }
    let pages = pages_from_args(doc, args)?;
    let pages_info = doc.pages.get_untracked();
    let format = bates_format_from_args(args)?;
    let first = format.start;
    if first.checked_add(pages.len().saturating_sub(1) as u64).is_none() {
        return Err("The Bates numbers run past the largest number".to_string());
    }
    let mut settings = format.settings(first);
    settings.font_size = opt_float(args, "font_size", settings.font_size)?;
    settings.color = opt_color(args, &["color", "colour"], settings.color)?;
    doc.apply(Edit::AddHeaderFooter { pages: pages.clone(), settings, replace: false })?;
    let last = first.saturating_add(pages.len().saturating_sub(1) as u64);
    toast::success(format!("Bates numbering applied ({}–{})", format.label(first), format.label(last)));
    Ok(json!({
        "applied": true,
        "kind": "bates",
        "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
        "start_number": first,
        "last_number": last,
        "label_first": format.label(first),
        "label_last": format.label(last),
        "digits": format.digits,
        "prefix": format.prefix,
        "suffix": format.suffix,
        "position": format.position,
        "header_footers": header_footers_json(doc),
        "notices": notices_json(doc),
        "page_count": pages_info.len(),
    }))
}

// ===========================================================================
// Serialization
// ===========================================================================

fn header_footer_json(hf: &HeaderFooter) -> Value {
    json!({
        "text": hf.text,
        "font": font_label(hf.font),
        "font_size": hf.font_size,
        "color": hf.color,
        "underline": hf.underline,
        "margins": hf.margins,
        "start_number": hf.start_number,
        "shrink": hf.shrink,
    })
}

fn header_footers_json(doc: Doc) -> Vec<Value> {
    let marks = with_document(doc.id, |d| d.header_footers()).unwrap_or_default();
    marks
        .iter()
        .enumerate()
        .map(|(index, mark)| {
            json!({
                "id": index.to_string(),
                "index": index,
                "pages": mark.pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
                "settings": header_footer_json(&mark.settings),
            })
        })
        .collect()
}

fn watermark_json(wm: &Watermark) -> Value {
    json!({
        "text": wm.text,
        "font_size": wm.font_size,
        "color": wm.color,
        "opacity": wm.opacity,
        "rotation": wm.rotation,
        "behind": wm.behind,
        "offset": wm.offset,
        "scale": wm.scale,
        "picture": wm.source.is_some(),
    })
}

fn background_json(bg: &Background) -> Value {
    json!({
        "color": bg.color,
        "opacity": bg.opacity,
        "scale": bg.scale,
        "replace_backdrop": bg.replace_backdrop,
        "picture": bg.source.is_some(),
    })
}

// ===========================================================================
// Dialog open/close/apply
// ===========================================================================

fn set_doc(ui: Ui, doc: Doc) {
    untrack(|| ui.doc.set(Some(doc)));
}

fn open_hf(doc: Doc, update: bool) {
    let ui = ui();
    let current = doc.current.get_untracked();
    let (settings, old, range) = if update {
        let marks_list = with_document(doc.id, |d| d.header_footers()).unwrap_or_default();
        let newest = with_document(doc.id, |d| d.newest_header_footer(current)).flatten().flatten();
        let index = newest
            .as_ref()
            .and_then(|hf| marks_list.iter().position(|m| &m.settings == hf))
            .or_else(|| (!marks_list.is_empty()).then_some(0));
        let chosen = index.and_then(|i| marks_list.get(i).map(|m| (i, m)));
        match chosen {
            Some((index, mark)) => (
                mark.settings.clone(),
                Some(index),
                doc::page_range_text(&doc.pages.get_untracked(), &mark.pages),
            ),
            None => (HeaderFooter::default(), None, String::new()),
        }
    } else {
        (HeaderFooter::default(), None, String::new())
    };
    batch(|| {
        set_doc(ui, doc);
        for (i, box_signal) in ui.hf_box.iter().enumerate() {
            box_signal.set(settings.text.get(i).cloned().unwrap_or_default());
        }
        ui.hf_font.set(font_index(settings.font));
        ui.hf_size.set(format_num(settings.font_size));
        ui.hf_color.set(rgb_to_hsla(settings.color));
        ui.hf_underline.set(settings.underline);
        ui.hf_margin_top.set(format_num(settings.margins[0]));
        ui.hf_margin_bottom.set(format_num(settings.margins[1]));
        ui.hf_margin_left.set(format_num(settings.margins[2]));
        ui.hf_margin_right.set(format_num(settings.margins[3]));
        ui.hf_start.set(settings.start_number.to_string());
        ui.hf_shrink.set(settings.shrink);
        ui.hf_range.set(range);
        ui.hf_old.set(old);
        ui.hf_update.set(update);
        ui.hf_preview.set(current.min(doc.page_count().saturating_sub(1)));
        ui.hf_error.set(String::new());
        ui.hf_open.set(true);
    });
}

fn open_watermark(doc: Doc, update: bool) {
    let ui = ui();
    let current = doc.current.get_untracked();
    let defaults = Watermark::default();
    batch(|| {
        set_doc(ui, doc);
        ui.wm_text.set(String::new());
        ui.wm_file.set(String::new());
        ui.wm_fit.set(true);
        ui.wm_size.set(format_num(if defaults.font_size > 0.0 { defaults.font_size } else { 72.0 }));
        ui.wm_color.set(rgb_to_hsla(defaults.color));
        ui.wm_opacity.set(defaults.opacity as f32);
        ui.wm_rotation.set(format_num(defaults.rotation));
        ui.wm_behind.set(defaults.behind);
        ui.wm_offset_x.set("0".to_string());
        ui.wm_offset_y.set("0".to_string());
        ui.wm_scale.set(format_num(defaults.scale));
        ui.wm_file_page.set("1".to_string());
        ui.wm_range.set(String::new());
        ui.wm_update.set(update);
        ui.wm_preview.set(current.min(doc.page_count().saturating_sub(1)));
        ui.wm_error.set(String::new());
        ui.wm_open.set(true);
    });
}

fn open_background(doc: Doc, update: bool) {
    let ui = ui();
    let current = doc.current.get_untracked();
    let defaults = Background::default();
    batch(|| {
        set_doc(ui, doc);
        ui.bg_color.set(rgb_to_hsla(defaults.color));
        ui.bg_opacity.set(defaults.opacity as f32);
        ui.bg_scale.set(format_num(defaults.scale));
        ui.bg_file.set(String::new());
        ui.bg_file_page.set("1".to_string());
        ui.bg_replace_backdrop.set(defaults.replace_backdrop);
        ui.bg_range.set(String::new());
        ui.bg_update.set(update);
        ui.bg_preview.set(current.min(doc.page_count().saturating_sub(1)));
        ui.bg_error.set(String::new());
        ui.bg_open.set(true);
    });
}

fn open_bates(doc: Doc) {
    let ui = ui();
    let current = doc.current.get_untracked();
    batch(|| {
        set_doc(ui, doc);
        ui.bates_start.set("1".to_string());
        ui.bates_digits.set("6".to_string());
        ui.bates_prefix.set(String::new());
        ui.bates_suffix.set(String::new());
        ui.bates_position.set(5);
        ui.bates_size.set("8".to_string());
        ui.bates_color.set(rgb_to_hsla([0.0; 3]));
        ui.bates_range.set(String::new());
        ui.bates_preview.set(current.min(doc.page_count().saturating_sub(1)));
        ui.bates_error.set(String::new());
        ui.bates_open.set(true);
    });
}

fn open_bates_files(ws: Workspace) {
    let ui = ui();
    let open: Vec<String> = ws
        .docs
        .get_untracked()
        .iter()
        .filter_map(|d| d.path.get_untracked().map(|p| p.display().to_string()))
        .collect();
    batch(|| {
        ui.doc.set(ws.doc());
        ui.bates_preview.set(0);
        ui.bf_files.set(open);
        ui.bf_start.set("1".to_string());
        ui.bf_digits.set("6".to_string());
        ui.bf_prefix.set(String::new());
        ui.bf_suffix.set(String::new());
        ui.bf_position.set(5);
        ui.bf_ending.set("_Bates".to_string());
        ui.bf_folder.set(String::new());
        ui.bf_error.set(String::new());
        ui.bf_open.set(true);
    });
}

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: Workspace) {
    let ui = ui();
    for open in [ui.hf_open, ui.wm_open, ui.bg_open, ui.bates_open, ui.bf_open] {
        crate::doc::close_with_document(ws, open, move || ui.doc.get().map(|d| d.id));
    }
}

fn close_all(ui: Ui) {
    untrack(|| {
        ui.hf_open.set(false);
        ui.wm_open.set(false);
        ui.bg_open.set(false);
        ui.bates_open.set(false);
        ui.bf_open.set(false);
    });
}

fn format_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{:.0}", v)
    } else {
        format!("{:.*}", 2, v).trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn parse_field_f64(text: &str, what: &str) -> Result<f64, String> {
    let value = text.trim().parse::<f64>().map_err(|_| format!("{what} must be a number"))?;
    if !value.is_finite() {
        return Err(format!("{what} must be a finite number"));
    }
    Ok(value)
}

fn page_range_field(doc: Doc, text: &str, fallback_all: bool) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    if text.trim().is_empty() && fallback_all {
        return Ok((0..pages.len()).collect());
    }
    doc::parse_page_range_text(&pages, text)
}

/// Applies what the open dialog describes, and closes it.
fn apply_draft(ui: Ui, kind: PreviewKind, error: Signal<String>, done: &'static str) {
    let Some(doc) = ui.doc.get_untracked() else {
        close_all(ui);
        return;
    };
    let applied = ensure_editable(doc)
        .and_then(|()| untrack(|| draft(ui, kind, doc)))
        .and_then(Draft::ready)
        .and_then(|edit| doc.apply(edit));
    match applied {
        Ok(()) => {
            toast::success(done);
            close_all(ui);
        }
        Err(why) => error.set(why),
    }
}

/// What the dialog describes right now (tracked).
fn draft(ui: Ui, kind: PreviewKind, doc: Doc) -> Result<Draft, String> {
    match kind {
        PreviewKind::HeaderFooter => hf_draft(ui, doc),
        PreviewKind::Watermark => wm_draft(ui, doc),
        PreviewKind::Background => bg_draft(ui, doc),
        PreviewKind::Bates => bates_draft(ui, doc),
        PreviewKind::BatesFiles => {
            let format = bf_format(ui)?;
            let pages = (0..doc.page_count()).collect();
            let settings = format.settings(format.start);
            Ok(Draft { edit: Edit::AddHeaderFooter { pages, settings, replace: false }, picture: None })
        }
    }
}

fn hf_draft(ui: Ui, doc: Doc) -> Result<Draft, String> {
    let size = parse_field_f64(&ui.hf_size.get(), "Font size")?;
    if !(size > 0.0 && size <= 200.0) {
        return Err("Font size must be greater than 0 and at most 200".to_string());
    }
    let margins = [
        parse_field_f64(&ui.hf_margin_top.get(), "Top margin")?,
        parse_field_f64(&ui.hf_margin_bottom.get(), "Bottom margin")?,
        parse_field_f64(&ui.hf_margin_left.get(), "Left margin")?,
        parse_field_f64(&ui.hf_margin_right.get(), "Right margin")?,
    ];
    let start = ui
        .hf_start
        .get()
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or("Start number must be a whole number of at least 1")?;
    let settings = HeaderFooter {
        text: std::array::from_fn(|i| ui.hf_box[i].get()),
        font: font_from_index(ui.hf_font.get()),
        font_size: size,
        color: hsla_to_rgb(ui.hf_color.get()),
        underline: ui.hf_underline.get(),
        margins,
        start_number: start,
        shrink: ui.hf_shrink.get(),
    };
    let update = ui.hf_update.get();
    let range = ui.hf_range.get();
    let old = ui.hf_old.get();
    let pages = page_range_field(doc, &range, !update || old.is_none())?;
    let marks = with_document(doc.id, |d| d.header_footers()).unwrap_or_default();
    let mark = old.and_then(|i| marks.get(i)).or_else(|| marks.first());
    let edit = match (update, mark) {
        (true, Some(mark)) => Edit::UpdateHeaderFooter {
            old: mark.settings.clone(),
            pages: if range.trim().is_empty() && !mark.pages.is_empty() { mark.pages.clone() } else { pages },
            settings,
        },
        _ => Edit::AddHeaderFooter { pages, settings, replace: update },
    };
    Ok(Draft { edit, picture: None })
}

/// The picture file and page a dialog names, if any.
fn picture_field(file: Signal<String>, page: Signal<String>) -> Result<Option<(PathBuf, usize)>, String> {
    let file = file.get();
    if file.trim().is_empty() {
        return Ok(None);
    }
    let page = match page.get().trim() {
        "" => 1,
        text => text
            .parse::<usize>()
            .ok()
            .filter(|page| *page >= 1)
            .ok_or("The picture's page must be a whole number of at least 1")?,
    };
    Ok(Some((PathBuf::from(file.trim()), page - 1)))
}

/// Reads a picture for a watermark or background.
fn mark_file(path: &std::path::Path, page: usize) -> Result<MarkFile, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(MarkFile { name, bytes: Arc::new(bytes), page })
}

fn wm_draft(ui: Ui, doc: Doc) -> Result<Draft, String> {
    let picture = picture_field(ui.wm_file, ui.wm_file_page)?;
    let text = ui.wm_text.get();
    if picture.is_none() && text.trim().is_empty() {
        return Err("Type the watermark text or choose a picture file".to_string());
    }
    let fit = ui.wm_fit.get();
    let size = if fit { 0.0 } else { parse_field_f64(&ui.wm_size.get(), "Font size")? };
    if !fit && !(size > 0.0 && size <= 1000.0) {
        return Err("Font size must be greater than 0".to_string());
    }
    let opacity = f64::from(ui.wm_opacity.get()).clamp(0.0, 1.0);
    let settings = Watermark {
        text,
        source: None,
        scale: parse_field_f64(&ui.wm_scale.get(), "Picture scale")?.clamp(0.01, 1.0),
        font_size: size,
        color: hsla_to_rgb(ui.wm_color.get()),
        opacity,
        rotation: parse_field_f64(&ui.wm_rotation.get(), "Rotation")?,
        behind: ui.wm_behind.get(),
        offset: [
            parse_field_f64(&ui.wm_offset_x.get(), "Horizontal offset")?,
            parse_field_f64(&ui.wm_offset_y.get(), "Vertical offset")?,
        ],
    };
    let pages = page_range_field(doc, &ui.wm_range.get(), true)?;
    let update = ui.wm_update.get();
    Ok(Draft { edit: Edit::AddWatermark { pages, settings, replace: update, file: None }, picture })
}

fn bg_draft(ui: Ui, doc: Doc) -> Result<Draft, String> {
    let picture = picture_field(ui.bg_file, ui.bg_file_page)?;
    let settings = Background {
        color: hsla_to_rgb(ui.bg_color.get()),
        opacity: f64::from(ui.bg_opacity.get()).clamp(0.0, 1.0),
        source: None,
        scale: parse_field_f64(&ui.bg_scale.get(), "Picture scale")?.clamp(0.01, 1.0),
        replace_backdrop: ui.bg_replace_backdrop.get(),
    };
    let pages = page_range_field(doc, &ui.bg_range.get(), true)?;
    let update = ui.bg_update.get();
    Ok(Draft { edit: Edit::AddBackground { pages, settings, replace: update, file: None }, picture })
}

fn bates_draft(ui: Ui, doc: Doc) -> Result<Draft, String> {
    let start = ui
        .bates_start
        .get()
        .trim()
        .parse::<u64>()
        .map_err(|_| "Start number must be a whole number of at least 1".to_string())?;
    let digits =
        ui.bates_digits.get().trim().parse::<u8>().map_err(|_| "Digits must be from 1 to 12".to_string())?;
    let format = BatesFormat {
        start,
        digits,
        prefix: ui.bates_prefix.get(),
        suffix: ui.bates_suffix.get(),
        position: ui.bates_position.get(),
    };
    format.check().map_err(|e| e.to_string())?;
    let size = parse_field_f64(&ui.bates_size.get(), "Font size")?;
    if !(size > 0.0 && size <= 200.0) {
        return Err("Font size must be greater than 0 and at most 200".to_string());
    }
    let pages = page_range_field(doc, &ui.bates_range.get(), true)?;
    if start.checked_add(pages.len().saturating_sub(1) as u64).is_none() {
        return Err("The Bates numbers run past the largest number".to_string());
    }
    let mut settings = format.settings(start);
    settings.font_size = size;
    settings.color = hsla_to_rgb(ui.bates_color.get());
    Ok(Draft { edit: Edit::AddHeaderFooter { pages, settings, replace: false }, picture: None })
}

/// Asks for a watermark's or background's picture file.
fn choose_picture(ui: Ui, file: Signal<String>) {
    let Some(doc) = ui.doc.get_untracked() else { return };
    spawn_local(async move {
        let options = ripplet::dialogs::OpenDialog::files().prompt("Choose");
        if let Some(path) = doc::ask_open(doc, options).await.and_then(|paths| paths.into_iter().next()) {
            file.set(path.display().to_string());
        }
    })
    .detach();
}

/// The numbering the dialog for several files describes.
fn bf_format(ui: Ui) -> Result<BatesFormat, String> {
    let start =
        ui.bf_start.get().trim().parse::<u64>().map_err(|_| "Start number must be at least 1".to_string())?;
    let digits =
        ui.bf_digits.get().trim().parse::<u8>().map_err(|_| "Digits must be from 1 to 12".to_string())?;
    let format = BatesFormat {
        start,
        digits,
        prefix: ui.bf_prefix.get(),
        suffix: ui.bf_suffix.get(),
        position: ui.bf_position.get(),
    };
    format.check().map_err(|e| e.to_string())?;
    Ok(format)
}

fn apply_bates_files(ui: Ui) {
    let files = ui.bf_files.get_untracked();
    if files.is_empty() {
        ui.bf_error.set("Add the files to number".to_string());
        return;
    }
    let parse = (|| -> Result<BatesFilesRequest, String> {
        let format = untrack(|| bf_format(ui))?;
        let folder = ui.bf_folder.get_untracked();
        Ok(BatesFilesRequest {
            sources: files.iter().map(std::path::PathBuf::from).collect(),
            format,
            ending: ui.bf_ending.get_untracked(),
            folder: (!folder.trim().is_empty()).then(|| std::path::PathBuf::from(folder.trim())),
            dry_run: false,
        })
    })();
    match parse {
        Ok(request) => match start_bates_files(&request) {
            Ok(_) => close_all(ui),
            Err(error) => ui.bf_error.set(error),
        },
        Err(error) => ui.bf_error.set(error),
    }
}

// ===========================================================================
// Bates numbering across files
// ===========================================================================

#[derive(Clone, Debug)]
struct BatesFilesRequest {
    sources: Vec<std::path::PathBuf>,
    format: BatesFormat,
    ending: String,
    folder: Option<std::path::PathBuf>,
    dry_run: bool,
}

/// A source and its target path for a Bates run.
#[derive(Clone, Debug)]
struct BatesTarget {
    source: std::path::PathBuf,
    target: Option<std::path::PathBuf>,
}

fn parse_bates_files_request(args: &Args) -> Result<(BatesFilesRequest, Vec<BatesTarget>), String> {
    let format = bates_format_from_args(args)?;
    let folder = args.opt::<String>("folder")?.filter(|s| !s.trim().is_empty()).map(std::path::PathBuf::from);
    let ending = args.opt::<String>("ending")?.unwrap_or_else(|| "_Bates".to_string());
    check_ending(&ending, folder.is_some())?;
    let dry_run = args.opt::<bool>("dry_run")?.unwrap_or(false);
    let mut sources = Vec::new();
    let mut explicit_targets = Vec::new();
    match args.opt::<Value>("files")? {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::String(path) => {
                        sources.push(std::path::PathBuf::from(path));
                        explicit_targets.push(None);
                    }
                    Value::Object(map) => {
                        let input = map
                            .get("input")
                            .and_then(Value::as_str)
                            .ok_or_else(|| "each file object needs `input`".to_string())?;
                        let output = map.get("output").and_then(Value::as_str).map(std::path::PathBuf::from);
                        sources.push(std::path::PathBuf::from(input));
                        explicit_targets.push(output);
                    }
                    _ => return Err("files must be paths or {input, output} objects".to_string()),
                }
            }
        }
        Some(Value::String(path)) => {
            sources.push(std::path::PathBuf::from(path));
            explicit_targets.push(None);
        }
        Some(_) => return Err("files must be a JSON array of PDF paths".to_string()),
    }
    if sources.is_empty() {
        return Err("Add the files to number".to_string());
    }
    let mut targets = Vec::with_capacity(sources.len());
    for (source, explicit) in sources.into_iter().zip(explicit_targets) {
        let target = if dry_run {
            None
        } else if let Some(output) = explicit {
            Some(output)
        } else {
            let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let dir = folder
                .clone()
                .unwrap_or_else(|| source.parent().map(std::path::Path::to_path_buf).unwrap_or_default());
            Some(dir.join(format!("{stem}{ending}.pdf")))
        };
        targets.push(BatesTarget { source, target });
    }
    check_targets(&targets)?;
    let request = BatesFilesRequest {
        sources: targets.iter().map(|t| t.source.clone()).collect(),
        format,
        ending,
        folder,
        dry_run,
    };
    Ok((request, targets))
}

/// A copy's name ending must fit into a file name.
fn check_ending(ending: &str, folder: bool) -> Result<(), String> {
    if ending.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || ending.chars().any(char::is_control)
    {
        return Err("The copy name ending can't contain / \\ : * ? \" < > |".to_string());
    }
    if ending.is_empty() && !folder {
        return Err("Copies beside the originals need a name ending".to_string());
    }
    Ok(())
}

/// No copy may take the place of an original, another copy or any other file.
fn check_targets(targets: &[BatesTarget]) -> Result<(), String> {
    // One spelling for each place, also where the file isn't there yet.
    let place = |path: &std::path::Path| {
        let real = path.canonicalize().ok().or_else(|| {
            let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(".".as_ref());
            Some(folder.canonicalize().ok()?.join(path.file_name()?))
        });
        real.unwrap_or_else(|| path.to_path_buf()).to_string_lossy().to_lowercase()
    };
    let sources: std::collections::HashSet<String> = targets.iter().map(|t| place(&t.source)).collect();
    let mut copies = std::collections::HashSet::new();
    for target in targets.iter().filter_map(|t| t.target.as_ref()) {
        let at = place(target);
        if sources.contains(&at) {
            return Err(format!("The copy {} would replace an original", target.display()));
        }
        // Not `exists`: a link to nothing is in the way too.
        if target.symlink_metadata().is_ok() {
            return Err(format!("{} already exists", target.display()));
        }
        if !copies.insert(at) {
            return Err(format!("Two copies would be named {}", target.display()));
        }
    }
    Ok(())
}

fn command_bates_files(ws: Workspace, args: &Args) -> CommandResult {
    let keys = [
        "files",
        "folder",
        "ending",
        "start_number",
        "start",
        "digits",
        "prefix",
        "suffix",
        "position",
        "dry_run",
    ];
    if !has_any(args, &keys) {
        open_bates_files(ws);
        return Ok(json!({ "prompted": true }));
    }
    let (request, targets) = parse_bates_files_request(args)?;
    start_bates_files_with_targets(ws, request, targets)
}

fn start_bates_files(request: &BatesFilesRequest) -> Result<Value, String> {
    check_ending(&request.ending, request.folder.is_some())?;
    let targets: Vec<BatesTarget> = request
        .sources
        .iter()
        .map(|source| {
            let target = if request.dry_run {
                None
            } else {
                let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let dir = request
                    .folder
                    .clone()
                    .unwrap_or_else(|| source.parent().map(std::path::Path::to_path_buf).unwrap_or_default());
                Some(dir.join(format!("{stem}{}.pdf", request.ending)))
            };
            BatesTarget { source: source.clone(), target }
        })
        .collect();
    // Validate collisions before starting a job.
    check_targets(&targets)?;
    let ws = WORKSPACE.with(|slot| *slot.borrow()).ok_or_else(|| "The workspace is not ready".to_string())?;
    start_bates_files_with_targets(ws, request.clone(), targets)
}

/// Files written so far, deleted again when dropped.
#[derive(Default)]
struct Written(Vec<PathBuf>);

impl Drop for Written {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn start_bates_files_with_targets(
    ws: Workspace,
    request: BatesFilesRequest,
    targets: Vec<BatesTarget>,
) -> Result<Value, String> {
    let count = request.sources.len();
    if count == 0 {
        return Err("Add the files to number".to_string());
    }
    if count > MAX_BATES_FILES {
        return Err(format!("A run numbers at most {MAX_BATES_FILES} files"));
    }
    let format = request.format.clone();
    let dry_run = request.dry_run;
    jobs::run(
        "Numbering files…",
        move |ctx| {
            let mut session = crate::doc::worker_session();
            let mut ids = Vec::with_capacity(count);
            let mut page_counts = Vec::with_capacity(count);
            let mut read_total = 0u64;
            for (index, source) in request.sources.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                ctx.progress(index as f32 / count as f32);
                let name = source
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| source.display().to_string());
                let bytes = std::fs::read(source).map_err(|e| format!("Couldn't read {name}: {e}"))?;
                read_total = read_total.saturating_add(bytes.len() as u64);
                if read_total > 512 * 1024 * 1024 {
                    return Err("The files come to more than 512 MB".to_string());
                }
                let id = session
                    .open(name.clone(), None, std::sync::Arc::new(bytes), None)
                    .map_err(|e| format!("Couldn't open {name}: {e}"))?;
                if session.get(id).is_some_and(|d| d.is_signed()) {
                    return Err(format!("{name} is signed, and numbering it would break the signature"));
                }
                let pages = session.get(id).map_or(0, |d| d.info.pages.len());
                ids.push(id);
                page_counts.push(pages);
            }
            let spans = format.spans(&page_counts).map_err(|e| e.to_string())?;
            // The copies of a run that stops half way are taken away again:
            // they would be in the way of the next try.
            let mut written = Written::default();
            let mut files = Vec::with_capacity(count);
            let mut first_overall = None;
            let mut last_overall = 0u64;
            for (index, ((&id, span), target)) in ids.iter().zip(&spans).zip(&targets).enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                session
                    .add_bates(id, &format, span.first)
                    .map_err(|e| format!("Couldn't number file {}: {e}", index + 1))?;
                if first_overall.is_none() {
                    first_overall = Some(span.first);
                }
                last_overall = span.last;
                let entry = json!({
                    "source": target.source.display().to_string(),
                    "target": target.target.as_ref().map(|p| p.display().to_string()),
                    "first": format.label(span.first),
                    "last": format.label(span.last),
                    "pages": span.last - span.first + 1,
                });
                if !dry_run {
                    let bytes = session.save_full_bytes(id).map_err(|e| e.to_string())?;
                    session.check_save(id, &bytes).map_err(|e| e.to_string())?;
                    if let Some(path) = &target.target {
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        doc::write_atomically(path, &bytes)?;
                        written.0.push(path.clone());
                    }
                }
                files.push(entry);
                ctx.progress((index + 1) as f32 / count as f32);
            }
            ctx.commit()?;
            written.0.clear();
            let first = first_overall.unwrap_or(format.start);
            let value = json!({
                "numbered": count,
                "dry_run": dry_run,
                "start_number": first,
                "last_number": last_overall,
                "label_first": format.label(first),
                "label_last": format.label(last_overall),
                "next_start_number": last_overall.saturating_add(1),
                "files": files,
            });
            let message = if dry_run {
                format!(
                    "Numbered {count} file(s) from {} to {}",
                    format.label(first),
                    format.label(last_overall)
                )
            } else {
                format!(
                    "Wrote {count} numbered {} from {} to {}",
                    if count == 1 { "copy" } else { "copies" },
                    format.label(first),
                    format.label(last_overall)
                )
            };
            Ok(Outcome::toast(message, value))
        },
        move |result| jobs::finish(ws, result),
    )
}

// ===========================================================================
// Dialogs
// ===========================================================================

/// The app-wide decoration modals.
pub fn dialogs() -> AnyElement {
    if UI.with(|slot| slot.borrow().is_none()) {
        return div().into_any_element();
    }
    let ui = ui();
    div()
        .child(crate::view::dialog(ui.hf_open, "Header and Footer", move || hf_body(ui)))
        .child(crate::view::dialog(ui.wm_open, "Watermark", move || wm_body(ui)))
        .child(crate::view::dialog(ui.bg_open, "Background", move || bg_body(ui)))
        .child(crate::view::dialog(ui.bates_open, "Bates Numbering", move || bates_body(ui)))
        .child(crate::view::dialog(ui.bf_open, "Bates Numbering to Files", move || bf_body(ui)))
        .into_any_element()
}

fn label_row(label: &str, control: impl IntoElement) -> Div {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(112.))
                .flex_none()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child(label.to_string()),
        )
        .child(div().flex_1().min_w_0().child(ripplet::labelled(label.to_string(), control)))
}

fn preview_panel(kind: PreviewKind) -> AnyElement {
    let t = use_theme();
    let ui = ui();
    let Some(doc) = ui.doc.get() else { return div().into_any_element() };
    let pages = doc.pages.get();
    if pages.is_empty() {
        return div().into_any_element();
    }
    let preview_signal = preview_page(ui, kind);
    let current = preview_signal.get().min(pages.len() - 1);
    let page = pages.get(current).cloned();
    let look = doc.look.get();
    let _ = crate::pages::tick();
    let made = ui.preview.get().filter(|p| p.doc == doc.id && p.page == current);
    let note = made.as_ref().and_then(|p| p.pixels.as_ref().err().or(p.note.as_ref())).cloned();
    let pixels = made.and_then(|p| Some((p.serial, p.pixels.ok()?)));
    let page_for_nav = pages.len();
    div()
        .w(px(PREVIEW_WIDTH))
        .flex_none()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .w(px(PREVIEW_WIDTH))
                // As high as the fields beside it have room, with the line below.
                .h(px((window_size().1 - 290.).clamp(100., 250.)))
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.background)
                .overflow_hidden()
                .child(preview_canvas(doc, look, current, page, pixels)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    icon_button(
                        SharedString::from(format!("marks-prev-{}", kind.key())),
                        Icon::ChevronLeft,
                        "Previous page",
                        false,
                    )
                    .on_click(move |_, _, _| {
                        if current > 0 {
                            preview_signal.set(current - 1);
                        }
                    }),
                )
                .child(
                    div()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .child(format!("Preview page {} of {page_for_nav}", current + 1)),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("marks-next-{}", kind.key())),
                        Icon::ChevronRight,
                        "Next page",
                        false,
                    )
                    .on_click(move |_, _, _| {
                        if current + 1 < page_for_nav {
                            preview_signal.set(current + 1);
                        }
                    }),
                ),
        )
        .when_some(note, |d, note| d.child(div().text_size(t.scaled(11.)).text_color(t.muted).child(note)))
        .into_any_element()
}

/// The finished preview: its pixels and what is said below it.
#[cfg(test)]
pub fn previewed() -> Option<(Vec<u8>, Option<String>)> {
    let made = ui().preview.get_untracked()?;
    Some((made.pixels.ok()?.bgra.clone(), made.note))
}

/// The dialog that is open (tracked).
fn open_dialog(ui: Ui) -> Option<PreviewKind> {
    [
        (ui.hf_open, PreviewKind::HeaderFooter),
        (ui.wm_open, PreviewKind::Watermark),
        (ui.bg_open, PreviewKind::Background),
        (ui.bates_open, PreviewKind::Bates),
        (ui.bf_open, PreviewKind::BatesFiles),
    ]
    .into_iter()
    .find_map(|(open, kind)| open.get().then_some(kind))
}

/// The preview the open dialog needs (tracked).
fn ask(ui: Ui) -> Option<Ask> {
    let kind = open_dialog(ui)?;
    let doc = ui.doc.get()?;
    let copy = WorkerCopy::of(doc.id).ok()?;
    let pages = doc.pages.get();
    let page = preview_page(ui, kind).get().min(pages.len().checked_sub(1)?);
    Some(Ask { doc: doc.id, page, width: pages[page].width.max(1.), draft: draft(ui, kind, doc), copy })
}

fn preview_page(ui: Ui, kind: PreviewKind) -> Signal<usize> {
    match kind {
        PreviewKind::HeaderFooter => ui.hf_preview,
        PreviewKind::Watermark => ui.wm_preview,
        PreviewKind::Background => ui.bg_preview,
        PreviewKind::Bates | PreviewKind::BatesFiles => ui.bates_preview,
    }
}

/// The page with the draft applied, drawn by the engine: what the dialog
/// shows is what it makes.
fn make_preview(ask: Ask, ctx: &TaskCtx) -> Option<Preview> {
    let (doc, page) = (ask.doc, ask.page);
    let mut note = None;
    let pixels = (|| {
        let edit = match ask.draft.and_then(Draft::ready) {
            Ok(edit) => {
                let here = only_on(edit, page);
                if here.is_none() {
                    note = Some("This page is outside the page range".to_string());
                }
                here
            }
            // Something is still to be filled in: the page as it is.
            Err(why) => {
                note = Some(why);
                None
            }
        };
        let (mut session, id) = ask.copy.open()?;
        if ctx.cancelled() {
            return Err(CANCELLED.to_string());
        }
        if let Some(edit) = edit
            && let Err(why) = session.apply(id, edit)
        {
            note = Some(why.to_string());
        }
        if ctx.cancelled() {
            return Err(CANCELLED.to_string());
        }
        let config = session.render_config(id).ok_or("The document can't be drawn")?;
        let bytes = session.get(id).ok_or("The document can't be drawn")?.bytes.clone();
        let drawn =
            pdfcraft_render::PageRenderer::new(bytes, config).render(pdfcraft_render::RenderRequest {
                page,
                kind: pdfcraft_render::RequestKind::Pixels,
                scale: (PREVIEW_WIDTH * 2. / ask.width).min(4.),
                ..Default::default()
            });
        if let Some(why) = drawn.error {
            return Err(why);
        }
        PixelBuffer::from_rgba(drawn.width, drawn.height, drawn.rgba.to_vec())
            .map(Arc::new)
            .ok_or_else(|| "The page can't be drawn".to_string())
    })();
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    Some(Preview { doc, page, pixels, serial: SERIAL.fetch_add(1, Ordering::Relaxed), note })
}

/// `edit` for `page` alone, numbered as it is there: `None` if the edit
/// leaves that page out.
fn only_on(mut edit: Edit, page: usize) -> Option<Edit> {
    let (Edit::AddHeaderFooter { pages, .. }
    | Edit::UpdateHeaderFooter { pages, .. }
    | Edit::AddWatermark { pages, .. }
    | Edit::AddBackground { pages, .. }) = &mut edit
    else {
        return None;
    };
    let at = pages.iter().position(|p| *p == page)?;
    *pages = vec![page];
    if let Edit::AddHeaderFooter { settings, .. } | Edit::UpdateHeaderFooter { settings, .. } = &mut edit {
        settings.start_number = settings.start_number.saturating_add(u32::try_from(at).unwrap_or(u32::MAX));
        for text in &mut settings.text {
            *text = later_bates(text, at as u64);
        }
    }
    Some(edit)
}

/// `text` with its Bates numbers starting `by` later.
fn later_bates(text: &str, by: u64) -> String {
    const TOKEN: &str = "<<Bates Number";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(TOKEN)
        && let Some(length) = rest[start..].find(">>")
    {
        let (before, token) = (&rest[..start], &rest[start..start + length]);
        let mut parts: Vec<String> = token.split('#').map(str::to_string).collect();
        if parts.len() == 1 {
            parts.push("6".into());
        }
        let first = parts.get(2).and_then(|n| n.parse::<u64>().ok()).unwrap_or(1).saturating_add(by);
        match parts.get_mut(2) {
            Some(part) => *part = first.to_string(),
            None => parts.push(first.to_string()),
        }
        out.push_str(before);
        out.push_str(&parts.join("#"));
        out.push_str(">>");
        rest = &rest[start + length + 2..];
    }
    out + rest
}

fn preview_canvas(
    doc: Doc,
    look: usize,
    page: usize,
    info: Option<PageInfo>,
    pixels: Option<(u64, Arc<PixelBuffer>)>,
) -> impl IntoElement {
    let t = use_theme();
    let edge = t.border;
    let backdrop = t.background;
    canvas(
        move |_, _, _| (),
        move |bounds, (), window, _| {
            if let Some(info) = &info {
                paint_preview(window, bounds, (doc, look, page), info, pixels.as_ref(), (edge, backdrop));
            }
        },
    )
    .size_full()
}

fn paint_preview(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    (doc, look, page): (Doc, usize, usize),
    info: &PageInfo,
    pixels: Option<&(u64, Arc<PixelBuffer>)>,
    (edge, backdrop): (Hsla, Hsla),
) {
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if bw <= 1. || bh <= 1. {
        return;
    }
    let pad = 8.0;
    let (pw, ph) = (info.width.max(1.), info.height.max(1.));
    let scale = ((bw - pad * 2.) / pw).min((bh - pad * 2.) / ph).max(0.01);
    let (dw, dh) = (pw * scale, ph * scale);
    let ox = f32::from(bounds.origin.x) + (bw - dw) / 2.;
    let oy = f32::from(bounds.origin.y) + (bh - dh) / 2.;
    let page_bounds = Bounds::new(point(px(ox), px(oy)), size(px(dw), px(dh)));
    window.paint_quad(fill(bounds, backdrop));
    // The page as it is stands in until its preview is there.
    crate::pages::paint_page(window, doc.id, look, page, (pw, ph), page_bounds, edge, true);
    PICTURE.with(|pictures| {
        let mut pictures = pictures.borrow_mut();
        if let Some((serial, pixels)) = pixels {
            pictures.paint_in(window, *serial, page_bounds, || {
                PixelBuffer::from_bgra(pixels.width, pixels.height, pixels.bgra.clone())
            });
        }
        pictures.finish(window);
    });
}

fn hf_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.hf_error.get();
    let update = ui.hf_update.get();
    let mut fields = div().flex().flex_col().gap_2().min_w(px(290.));
    for (i, label) in BOX_LABELS.iter().enumerate() {
        fields = fields.child(label_row(
            label,
            text_input(ui.hf_box[i])
                .key(SharedString::from(format!("hf-box-{i}")))
                .text_size(t.scaled(12.))
                .placeholder("<<1>> of <<n>>"),
        ));
    }
    fields = fields
        .child(label_row(
            "Font",
            select("hf-font", ui.hf_font, (0..3).map(|i| (i, SharedString::from(FONTS[i]))).collect()),
        ))
        .child(label_row(
            "Size (pt)",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(80.)).child(text_input(ui.hf_size).key("hf-size").text_size(t.scaled(12.))))
                .child(checkbox("hf-underline", ui.hf_underline, "Underline")),
        ))
        .child(label_row(
            "Margins",
            div()
                .flex()
                .gap_2()
                .child(div().flex_1().child(
                    text_input(ui.hf_margin_top).key("hf-mt").text_size(t.scaled(12.)).placeholder("Top"),
                ))
                .child(
                    div().flex_1().child(
                        text_input(ui.hf_margin_bottom)
                            .key("hf-mb")
                            .text_size(t.scaled(12.))
                            .placeholder("Bottom"),
                    ),
                ),
        ))
        .child(label_row(
            "",
            div()
                .flex()
                .gap_2()
                .child(div().flex_1().child(
                    text_input(ui.hf_margin_left).key("hf-ml").text_size(t.scaled(12.)).placeholder("Left"),
                ))
                .child(div().flex_1().child(
                    text_input(ui.hf_margin_right).key("hf-mr").text_size(t.scaled(12.)).placeholder("Right"),
                )),
        ))
        .child(label_row("Colour", div().w(px(210.)).child(color_picker("hf-color", ui.hf_color).no_alpha())))
        .child(label_row("Start number", text_input(ui.hf_start).key("hf-start").text_size(t.scaled(12.))))
        .child(label_row(
            "Page range",
            text_input(ui.hf_range)
                .key("hf-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
        ))
        .child(label_row("", checkbox("hf-shrink", ui.hf_shrink, "Shrink page content to make room")));
    let footer = div()
        .flex()
        .flex_col()
        .gap_3()
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("hf-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| close_all(ui)))
                .child(button("hf-apply", if update { "Update" } else { "Add" }, Variant::Primary).on_click(
                    move |_, _, _| {
                        apply_draft(ui, PreviewKind::HeaderFooter, ui.hf_error, "Header and footer applied")
                    },
                )),
        );
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w(px(520.))
                .flex()
                .gap_3()
                .child(crate::view::scrolling("marks-hf-scroll", 540., 200., fields).flex_1())
                .child(preview_panel(PreviewKind::HeaderFooter)),
        )
        .child(footer)
}

fn wm_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.wm_error.get();
    let update = ui.wm_update.get();
    let fit = ui.wm_fit.get();
    let fields = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row(
            "Text",
            text_input(ui.wm_text)
                .key("wm-text")
                .autofocus()
                .text_size(t.scaled(12.))
                .placeholder("CONFIDENTIAL"),
        ))
        .child(label_row(
            "Picture file",
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    div().w_full().child(
                        text_input(ui.wm_file)
                            .key("wm-file")
                            .text_size(t.scaled(12.))
                            .placeholder("Optional image or PDF"),
                    ),
                )
                .child(button("wm-browse", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                    choose_picture(ui, ui.wm_file);
                }))
                .child(
                    div().w(px(54.)).child(
                        text_input(ui.wm_file_page)
                            .key("wm-file-page")
                            .text_size(t.scaled(12.))
                            .placeholder("Page"),
                    ),
                ),
        ))
        .child(label_row("", checkbox("wm-fit", ui.wm_fit, "Fit text to page")))
        .child(label_row(
            "Font size (pt)",
            text_input(ui.wm_size).key("wm-size").text_size(t.scaled(12.)).placeholder(if fit {
                "Fitted"
            } else {
                "72"
            }),
        ))
        .child(label_row("Colour", div().w(px(210.)).child(color_picker("wm-color", ui.wm_color).no_alpha())))
        .child(label_row(
            "Opacity",
            div().w(px(170.)).child(
                number_field("wm-opacity", ui.wm_opacity).range(0.0, 1.0).step(0.05).precision(2).label("O"),
            ),
        ))
        .child(label_row(
            "Rotation",
            text_input(ui.wm_rotation).key("wm-rotation").text_size(t.scaled(12.)).placeholder("45"),
        ))
        .child(label_row(
            "Offset (pt)",
            div()
                .flex()
                .gap_2()
                .child(
                    div().flex_1().child(
                        text_input(ui.wm_offset_x).key("wm-ox").text_size(t.scaled(12.)).placeholder("X"),
                    ),
                )
                .child(div().flex_1().child(
                    text_input(ui.wm_offset_y).key("wm-oy").text_size(t.scaled(12.)).placeholder("Y"),
                )),
        ))
        .child(label_row(
            "Picture scale",
            text_input(ui.wm_scale).key("wm-scale").text_size(t.scaled(12.)).placeholder("0.5"),
        ))
        .child(label_row("", checkbox("wm-behind", ui.wm_behind, "Appear behind page content")))
        .child(label_row(
            "Page range",
            text_input(ui.wm_range)
                .key("wm-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
        ));
    let footer = div()
        .flex()
        .flex_col()
        .gap_3()
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("wm-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| close_all(ui)))
                .child(button("wm-apply", if update { "Update" } else { "Add" }, Variant::Primary).on_click(
                    move |_, _, _| apply_draft(ui, PreviewKind::Watermark, ui.wm_error, "Watermark applied"),
                )),
        );
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w(px(520.))
                .flex()
                .gap_3()
                .child(crate::view::scrolling("marks-wm-scroll", 540., 200., fields).flex_1())
                .child(preview_panel(PreviewKind::Watermark)),
        )
        .child(footer)
}

fn bg_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.bg_error.get();
    let update = ui.bg_update.get();
    let fields = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row("Colour", div().w(px(210.)).child(color_picker("bg-color", ui.bg_color).no_alpha())))
        .child(label_row(
            "Opacity",
            div().w(px(170.)).child(
                number_field("bg-opacity", ui.bg_opacity).range(0.0, 1.0).step(0.05).precision(2).label("O"),
            ),
        ))
        .child(label_row(
            "Picture file",
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    div().w_full().child(
                        text_input(ui.bg_file)
                            .key("bg-file")
                            .text_size(t.scaled(12.))
                            .placeholder("Optional image or PDF"),
                    ),
                )
                .child(button("bg-browse", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                    choose_picture(ui, ui.bg_file);
                }))
                .child(
                    div().w(px(54.)).child(
                        text_input(ui.bg_file_page)
                            .key("bg-file-page")
                            .text_size(t.scaled(12.))
                            .placeholder("Page"),
                    ),
                ),
        ))
        .child(label_row(
            "Picture scale",
            text_input(ui.bg_scale).key("bg-scale").text_size(t.scaled(12.)).placeholder("1"),
        ))
        .child(label_row(
            "",
            checkbox("bg-replace-backdrop", ui.bg_replace_backdrop, "Replace a white page backdrop"),
        ))
        .child(label_row(
            "Page range",
            text_input(ui.bg_range)
                .key("bg-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
        ));
    let footer = div()
        .flex()
        .flex_col()
        .gap_3()
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("bg-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| close_all(ui)))
                .child(button("bg-apply", if update { "Update" } else { "Add" }, Variant::Primary).on_click(
                    move |_, _, _| {
                        apply_draft(ui, PreviewKind::Background, ui.bg_error, "Background applied")
                    },
                )),
        );
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w(px(520.))
                .flex()
                .gap_3()
                .child(crate::view::scrolling("marks-bg-scroll", 540., 200., fields).flex_1())
                .child(preview_panel(PreviewKind::Background)),
        )
        .child(footer)
}

fn bates_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.bates_error.get();
    let options: Vec<(usize, SharedString)> =
        POSITIONS.iter().enumerate().map(|(i, p)| (i, SharedString::from(*p))).collect();
    let fields = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row(
            "Prefix",
            text_input(ui.bates_prefix).key("bates-prefix").text_size(t.scaled(12.)).placeholder("CASE-"),
        ))
        .child(label_row("Suffix", text_input(ui.bates_suffix).key("bates-suffix").text_size(t.scaled(12.))))
        .child(label_row(
            "Start number",
            text_input(ui.bates_start).key("bates-start").text_size(t.scaled(12.)).placeholder("1"),
        ))
        .child(label_row(
            "Digits",
            text_input(ui.bates_digits).key("bates-digits").text_size(t.scaled(12.)).placeholder("6"),
        ))
        .child(label_row("Position", select("bates-position", ui.bates_position, options)))
        .child(label_row(
            "Font size (pt)",
            text_input(ui.bates_size).key("bates-size").text_size(t.scaled(12.)).placeholder("8"),
        ))
        .child(label_row(
            "Page range",
            text_input(ui.bates_range)
                .key("bates-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
        ));
    let footer = div()
        .flex()
        .flex_col()
        .gap_3()
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("bates-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| close_all(ui)),
                )
                .child(button("bates-apply", "Add", Variant::Primary).on_click(move |_, _, _| {
                    apply_draft(ui, PreviewKind::Bates, ui.bates_error, "Bates numbering applied")
                })),
        );
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w(px(520.))
                .flex()
                .gap_3()
                .child(crate::view::scrolling("marks-bates-scroll", 540., 200., fields).flex_1())
                .child(preview_panel(PreviewKind::Bates)),
        )
        .child(footer)
}

fn bf_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.bf_error.get();
    let files = ui.bf_files.get();
    let options: Vec<(usize, SharedString)> =
        POSITIONS.iter().enumerate().map(|(i, p)| (i, SharedString::from(*p))).collect();
    let ui_browse = ui;
    let list = if files.is_empty() {
        div().text_size(t.scaled(12.)).text_color(t.muted).child("No files chosen").into_any_element()
    } else {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .children(files.iter().enumerate().map(|(i, path)| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(t.scaled(11.))
                    .child(div().flex_1().min_w_0().truncate().child(path.clone()))
                    .child(
                        icon_button(
                            SharedString::from(format!("bf-remove-{i}")),
                            Icon::X,
                            "Remove file",
                            false,
                        )
                        .on_click(move |_, _, _| {
                            ui.bf_files.update(|list| {
                                if i < list.len() {
                                    list.remove(i);
                                }
                            });
                        }),
                    )
            }))
            .into_any_element()
    };
    let fields = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(format!("Files ({})", files.len())),
                )
                .child(button("bf-browse", "Add files…", Variant::Ghost).on_click(move |_, _, _| {
                    spawn_local(async move {
                        if let Some(paths) = ripplet::dialogs::open(
                            ripplet::dialogs::OpenDialog::files().multiple().prompt("Add"),
                        )
                        .await
                        {
                            ui_browse.bf_files.update(|list| {
                                for path in paths {
                                    let text = path.display().to_string();
                                    if !list.contains(&text) {
                                        list.push(text);
                                    }
                                }
                            });
                        }
                    })
                    .detach();
                })),
        )
        .child(div().id("marks-bf-files-scroll").max_h(px(110.)).overflow_y_scroll().child(list))
        .child(label_row(
            "Prefix",
            text_input(ui.bf_prefix).key("bf-prefix").text_size(t.scaled(12.)).placeholder("CASE-"),
        ))
        .child(label_row("Suffix", text_input(ui.bf_suffix).key("bf-suffix").text_size(t.scaled(12.))))
        .child(label_row(
            "Start number",
            text_input(ui.bf_start).key("bf-start").text_size(t.scaled(12.)).placeholder("1"),
        ))
        .child(label_row(
            "Digits",
            text_input(ui.bf_digits).key("bf-digits").text_size(t.scaled(12.)).placeholder("6"),
        ))
        .child(label_row("Position", select("bf-position", ui.bf_position, options)))
        .child(label_row(
            "Name ending",
            text_input(ui.bf_ending).key("bf-ending").text_size(t.scaled(12.)).placeholder("_Bates"),
        ))
        .child(label_row(
            "Output folder",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        text_input(ui.bf_folder)
                            .key("bf-folder")
                            .text_size(t.scaled(12.))
                            .placeholder("Beside each original"),
                    ),
                )
                .child(button("bf-folder-browse", "Choose…", Variant::Ghost).on_click(move |_, _, _| {
                    spawn_local(async move {
                        let options = ripplet::dialogs::OpenDialog::directories().prompt("Choose");
                        if let Some(path) =
                            ripplet::dialogs::open(options).await.and_then(|paths| paths.into_iter().next())
                        {
                            ui.bf_folder.set(path.display().to_string());
                        }
                    })
                    .detach();
                })),
        ))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Numbered copies are written; the original files are not changed."),
        );
    let footer = div()
        .flex()
        .flex_col()
        .gap_3()
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("bf-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| close_all(ui)))
                .child(
                    button("bf-apply", "Number Files", Variant::Primary)
                        .on_click(move |_, _, _| apply_bates_files(ui)),
                ),
        );
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .w(px(520.))
                .flex()
                .gap_3()
                .child(crate::view::scrolling("marks-bf-scroll", 540., 200., fields).flex_1())
                .child(preview_panel(PreviewKind::BatesFiles)),
        )
        .child(footer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_alone_is_numbered_as_in_its_range() {
        let mut settings = HeaderFooter { start_number: 5, ..Default::default() };
        settings.text[4] = "<<1>>, <<Bates Number#4#7#A-#>> and <<Bates Number>>".into();
        let edit = Edit::AddHeaderFooter { pages: vec![2, 4, 6], settings, replace: false };
        assert!(only_on(edit.clone(), 3).is_none());
        let Some(Edit::AddHeaderFooter { pages, settings, .. }) = only_on(edit, 6) else { panic!() };
        assert_eq!((pages, settings.start_number), (vec![6], 7));
        assert_eq!(settings.text[4], "<<1>>, <<Bates Number#4#9#A-#>> and <<Bates Number#6#3>>");
        assert_eq!(later_bates("<<Bates Number", 2), "<<Bates Number");
    }
}
