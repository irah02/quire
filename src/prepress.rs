//! Prepress: printer marks, colour conversion and hairline fixing, with
//! settings dialogs, one undoable engine edit per action and background
//! counting for larger jobs.
//!
//! Printer marks are added as a removable page mark
//! ([`Edit::AddPrinterMarks`]) and removed the same way as other marks.
//! Converting colours and fixing hairlines first count what they would change
//! off the UI thread (with progress and cancel), then apply through
//! [`Doc::apply`].

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use pdfcraft_engine::{ColourTarget, ConvertColours, Edit, Hairlines, MarkKind, PrinterMarks};
use ripplet::command::{self, Args, Command, CommandResult, Param};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace, with_document, with_session};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

#[derive(Clone, Copy)]
struct Ui {
    doc: Signal<Option<Doc>>,
    marks_open: Signal<bool>,
    trim: Signal<bool>,
    bleed: Signal<bool>,
    registration: Signal<bool>,
    color_bars: Signal<bool>,
    page_info: Signal<bool>,
    line_weight: Signal<String>,
    make_room: Signal<bool>,
    room: Signal<String>,
    marks_range: Signal<String>,
    marks_error: Signal<String>,
    convert_open: Signal<bool>,
    convert_target: Signal<usize>,
    preserve_black: Signal<bool>,
    convert_images: Signal<bool>,
    convert_annotations: Signal<bool>,
    convert_range: Signal<String>,
    convert_error: Signal<String>,
    hair_open: Signal<bool>,
    h_narrower: Signal<String>,
    h_width: Signal<String>,
    h_type3: Signal<bool>,
    h_patterns: Signal<bool>,
    h_range: Signal<String>,
    h_error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

/// Creates the prepress dialog signals. Call once in the app's root setup.
pub fn init(ws: Workspace) {
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    let ui = Ui {
        doc: signal(None),
        marks_open: signal(false),
        trim: signal(true),
        bleed: signal(true),
        registration: signal(true),
        color_bars: signal(true),
        page_info: signal(true),
        line_weight: signal("0.25".to_string()),
        make_room: signal(true),
        room: signal("36".to_string()),
        marks_range: signal(String::new()),
        marks_error: signal(String::new()),
        convert_open: signal(false),
        convert_target: signal(0usize),
        preserve_black: signal(true),
        convert_images: signal(true),
        convert_annotations: signal(false),
        convert_range: signal(String::new()),
        convert_error: signal(String::new()),
        hair_open: signal(false),
        h_narrower: signal("0.216".to_string()),
        h_width: signal("0.72".to_string()),
        h_type3: signal(false),
        h_patterns: signal(false),
        h_range: signal(String::new()),
        h_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("prepress::init was not called"))
}

/// Closes the prepress dialogs when the shown document changes or closes.
pub fn watch_active(ws: Workspace) {
    effect(move || {
        let active = ws.active.get();
        let Some(ui) = try_ui() else { return };
        if ui.doc.get_untracked().is_some_and(|d| Some(d.id) != active) || active.is_none() {
            untrack(|| {
                ui.marks_open.set(false);
                ui.convert_open.set(false);
                ui.hair_open.set(false);
            });
        }
    });
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

fn has_any(args: &Args, keys: &[&str]) -> bool {
    let map = args.as_map();
    keys.iter().any(|key| map.get(*key).is_some_and(|v| !v.is_null()))
}

fn pages_from_args(doc: Doc, args: &Args) -> Result<Vec<usize>, String> {
    let pages = doc.pages.get_untracked();
    if let Some(value) = args.opt::<Value>("pages")? {
        return doc::parse_page_selection(&pages, doc.current.get_untracked(), &value);
    }
    if let Some(value) = args.opt::<Value>("page")? {
        return Ok(vec![doc::resolve_page(&pages, doc.current.get_untracked(), &value)?]);
    }
    if let Some(range) = args.opt::<String>("range")? {
        return doc::parse_page_range_text(&pages, &range);
    }
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    Ok((0..pages.len()).collect())
}

fn parse_f64_field(text: &str, what: &str) -> Result<f64, String> {
    let value = text.trim().parse::<f64>().map_err(|_| format!("{what} must be a number"))?;
    if !value.is_finite() {
        return Err(format!("{what} must be a finite number"));
    }
    Ok(value)
}

// ===========================================================================
// Printer marks
// ===========================================================================

fn marks_json(settings: &PrinterMarks) -> Value {
    json!({
        "trim": settings.trim,
        "bleed": settings.bleed,
        "registration": settings.registration,
        "color_bars": settings.color_bars,
        "page_info": settings.page_info,
        "line_weight": settings.line_weight,
        "make_room": settings.make_room,
        "label": settings.label,
        "date": settings.date,
    })
}

fn open_marks(doc: Doc) {
    let ui = ui();
    let defaults = PrinterMarks::default();
    batch(|| {
        ui.doc.set(Some(doc));
        ui.trim.set(defaults.trim);
        ui.bleed.set(defaults.bleed);
        ui.registration.set(defaults.registration);
        ui.color_bars.set(defaults.color_bars);
        ui.page_info.set(defaults.page_info);
        ui.line_weight.set(format!("{}", defaults.line_weight));
        ui.make_room.set(defaults.make_room.is_some());
        ui.room.set(format!("{}", defaults.make_room.unwrap_or(36.0)));
        ui.marks_range.set(String::new());
        ui.marks_error.set(String::new());
        ui.marks_open.set(true);
    });
}

fn marks_from_args(doc: Doc, args: &Args) -> Result<(Vec<usize>, PrinterMarks, bool), String> {
    let pages = pages_from_args(doc, args)?;
    let defaults = PrinterMarks::default();
    let mut settings = PrinterMarks {
        trim: args.opt::<bool>("trim")?.unwrap_or(defaults.trim),
        bleed: args.opt::<bool>("bleed")?.unwrap_or(defaults.bleed),
        registration: args.opt::<bool>("registration")?.unwrap_or(defaults.registration),
        color_bars: args.opt::<bool>("color_bars")?.unwrap_or(defaults.color_bars),
        page_info: args.opt::<bool>("page_info")?.unwrap_or(defaults.page_info),
        line_weight: args.opt::<f64>("line_weight")?.unwrap_or(defaults.line_weight),
        ..defaults.clone()
    };
    if !settings.trim
        && !settings.bleed
        && !settings.registration
        && !settings.color_bars
        && !settings.page_info
    {
        return Err("Choose at least one printer mark".to_string());
    }
    if !PrinterMarks::WEIGHTS.contains(&settings.line_weight) {
        return Err(format!(
            "Line weight must be between {} and {} pt",
            PrinterMarks::WEIGHTS.start(),
            PrinterMarks::WEIGHTS.end()
        ));
    }
    let room = args.opt::<f64>("room")?.unwrap_or(36.0);
    if !room.is_finite() || !(0.0..=PrinterMarks::MAX_ROOM).contains(&room) {
        return Err(format!("Room must be between 0 and {} pt", PrinterMarks::MAX_ROOM));
    }
    let make_room = args.opt::<bool>("make_room")?;
    settings.make_room = match make_room {
        Some(false) => None,
        Some(true) => Some(room),
        None => defaults.make_room.map(|_| room),
    };
    settings.label = args.opt::<String>("label")?.unwrap_or_else(|| doc.name.get_untracked());
    settings.date = args.opt::<String>("date")?.unwrap_or_else(|| {
        let (y, m, d) = with_session(|s| s.today());
        format!("{y:04}-{m:02}-{d:02}")
    });
    let replace = args.opt::<bool>("replace")?.unwrap_or(true);
    Ok((pages, settings, replace))
}

fn apply_marks(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.marks_open.set(false);
        return;
    };
    let result = (|| -> Result<PrinterMarks, String> {
        ensure_editable(doc)?;
        let mut settings = PrinterMarks {
            trim: ui.trim.get_untracked(),
            bleed: ui.bleed.get_untracked(),
            registration: ui.registration.get_untracked(),
            color_bars: ui.color_bars.get_untracked(),
            page_info: ui.page_info.get_untracked(),
            line_weight: parse_f64_field(&ui.line_weight.get_untracked(), "Line weight")?,
            make_room: None,
            label: doc.name.get_untracked(),
            date: {
                let (y, m, d) = with_session(|s| s.today());
                format!("{y:04}-{m:02}-{d:02}")
            },
        };
        if !settings.trim
            && !settings.bleed
            && !settings.registration
            && !settings.color_bars
            && !settings.page_info
        {
            return Err("Choose at least one printer mark".to_string());
        }
        if !PrinterMarks::WEIGHTS.contains(&settings.line_weight) {
            return Err(format!(
                "Line weight must be between {} and {} pt",
                PrinterMarks::WEIGHTS.start(),
                PrinterMarks::WEIGHTS.end()
            ));
        }
        if ui.make_room.get_untracked() {
            let room = parse_f64_field(&ui.room.get_untracked(), "Room on each side")?;
            if !(0.0..=PrinterMarks::MAX_ROOM).contains(&room) {
                return Err(format!("Room must be between 0 and {} pt", PrinterMarks::MAX_ROOM));
            }
            settings.make_room = Some(room);
        }
        let range = ui.marks_range.get_untracked();
        let pages = if range.trim().is_empty() {
            let list = doc.pages.get_untracked();
            if list.is_empty() {
                return Err("The document has no pages".to_string());
            }
            (0..list.len()).collect()
        } else {
            let list = doc.pages.get_untracked();
            doc::parse_page_range_text(&list, &range)?
        };
        doc.apply(Edit::AddPrinterMarks { pages, settings: settings.clone(), replace: true })?;
        Ok(settings)
    })();
    match result {
        Ok(_settings) => {
            toast::success("Printer marks added");
            ui.marks_open.set(false);
        }
        Err(e) => ui.marks_error.set(e),
    }
}

fn marks_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let keys = [
        "pages",
        "page",
        "range",
        "trim",
        "bleed",
        "registration",
        "color_bars",
        "page_info",
        "line_weight",
        "make_room",
        "room",
        "label",
        "date",
        "replace",
    ];
    if !has_any(args, &keys) {
        open_marks(doc);
        return Ok(json!({ "prompted": true }));
    }
    let (pages, settings, replace) = marks_from_args(doc, args)?;
    doc.apply(Edit::AddPrinterMarks { pages: pages.clone(), settings: settings.clone(), replace })?;
    toast::success("Printer marks added");
    Ok(json!({
        "applied": true,
        "kind": "printer_marks",
        "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
        "settings": marks_json(&settings),
    }))
}

fn remove_marks_command(ws: Workspace) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let present = with_document(doc.id, |d| d.marks().contains(&MarkKind::PrinterMarks)).unwrap_or(false);
    if !present {
        toast::info("There is nothing to remove");
        return Ok(json!({ "removed": false, "kind": "printer_marks" }));
    }
    doc.apply(Edit::RemoveMarks { kind: MarkKind::PrinterMarks })?;
    toast::success("Removed printer marks");
    Ok(json!({ "removed": true, "kind": "printer_marks" }))
}

// ===========================================================================
// Convert colours
// ===========================================================================

fn target_name(target: ColourTarget) -> &'static str {
    match target {
        ColourTarget::Gray => "gray",
        ColourTarget::Rgb => "rgb",
        ColourTarget::Cmyk => "cmyk",
    }
}

fn parse_target(name: &str) -> Result<ColourTarget, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "gray" | "grey" | "grayscale" | "greyscale" => Ok(ColourTarget::Gray),
        "rgb" => Ok(ColourTarget::Rgb),
        "cmyk" => Ok(ColourTarget::Cmyk),
        other => Err(format!("Unknown colour target `{other}` (use gray, rgb or cmyk)")),
    }
}

fn open_convert(doc: Doc) {
    let ui = ui();
    let defaults = ConvertColours::default();
    batch(|| {
        ui.doc.set(Some(doc));
        ui.convert_target.set(match defaults.target {
            ColourTarget::Gray => 0,
            ColourTarget::Rgb => 1,
            ColourTarget::Cmyk => 2,
        });
        ui.preserve_black.set(defaults.preserve_black);
        ui.convert_images.set(defaults.images);
        ui.convert_annotations.set(defaults.annotations);
        ui.convert_range.set(String::new());
        ui.convert_error.set(String::new());
        ui.convert_open.set(true);
    });
}

fn convert_draft(ui: Ui) -> ConvertColours {
    let target = match ui.convert_target.get_untracked() {
        1 => ColourTarget::Rgb,
        2 => ColourTarget::Cmyk,
        _ => ColourTarget::Gray,
    };
    ConvertColours {
        target,
        preserve_black: ui.preserve_black.get_untracked(),
        images: ui.convert_images.get_untracked(),
        annotations: ui.convert_annotations.get_untracked(),
        ..ConvertColours::default()
    }
}

fn apply_convert(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.convert_open.set(false);
        return;
    };
    let ws = match WORKSPACE.with(|slot| *slot.borrow()) {
        Some(ws) => ws,
        None => return,
    };
    let range = ui.convert_range.get_untracked();
    let pages = if range.trim().is_empty() {
        let list = doc.pages.get_untracked();
        (0..list.len()).collect()
    } else {
        let list = doc.pages.get_untracked();
        match doc::parse_page_range_text(&list, &range) {
            Ok(p) => p,
            Err(e) => {
                ui.convert_error.set(e);
                return;
            }
        }
    };
    let settings = convert_draft(ui);
    match start_convert(ws, doc, pages, settings) {
        Ok(_) => ui.convert_open.set(false),
        Err(e) => ui.convert_error.set(e),
    }
}

/// Counts the colours off the UI thread, then applies the edit on the UI thread.
fn start_convert(ws: Workspace, doc: Doc, pages: Vec<usize>, settings: ConvertColours) -> CommandResult {
    ensure_editable(doc)?;
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let doc_id = doc.id;
    let source = bytes.clone();
    let settings_worker = settings.clone();
    let settings_finish = settings.clone();
    let pages_finish = pages.clone();
    let pages_worker = pages.clone();
    let slot: Arc<Mutex<Option<pdfcraft_engine::ColoursConverted>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Counting colours…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name, None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.3);
            let found = session.count_colours(id, &pages_worker, &settings_worker);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.95);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
            ctx.progress(1.0);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(found) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Err("The colour count returned no result".to_string());
            };
            doc::ensure_unchanged(doc_id, &source)?;
            let doc = ws
                .docs
                .with_untracked(|docs| docs.iter().find(|d| d.id == doc_id).copied())
                .ok_or_else(|| "The document is no longer open".to_string())?;
            let mut value = json!({
                "target": target_name(settings_finish.target),
                "pages": found.pages,
                "colours": found.colours,
                "images": found.images,
                "images_left": found.images_left,
                "applied": false,
            });
            if found.colours == 0 && found.images == 0 {
                if !command::from_automation() {
                    toast::info("Nothing on those pages needed converting");
                }
                return Ok(value);
            }
            doc.apply(Edit::ConvertColours {
                pages: pages_finish.clone(),
                settings: settings_finish.clone(),
            })?;
            if let Some(map) = value.as_object_mut() {
                map.insert("applied".into(), json!(true));
                map.insert("pages".into(), json!(pages_finish.iter().map(|p| p + 1).collect::<Vec<_>>()));
                map.insert(
                    "settings".into(),
                    json!({
                        "target": target_name(settings_finish.target),
                        "preserve_black": settings_finish.preserve_black,
                        "images": settings_finish.images,
                        "annotations": settings_finish.annotations,
                    }),
                );
            }
            if !command::from_automation() {
                toast::success(format!(
                    "Converted {} colours and {} pictures on {} pages",
                    found.colours, found.images, found.pages
                ));
            }
            Ok(value)
        },
    )
}

fn convert_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let keys = ["pages", "page", "range", "target", "preserve_black", "images", "annotations"];
    if !has_any(args, &keys) {
        open_convert(doc);
        return Ok(json!({ "prompted": true }));
    }
    let pages = pages_from_args(doc, args)?;
    let mut settings = ConvertColours::default();
    if let Some(target) = args.opt::<String>("target")? {
        settings.target = parse_target(&target)?;
    }
    if let Some(v) = args.opt::<bool>("preserve_black")? {
        settings.preserve_black = v;
    }
    if let Some(v) = args.opt::<bool>("images")? {
        settings.images = v;
    }
    if let Some(v) = args.opt::<bool>("annotations")? {
        settings.annotations = v;
    }
    start_convert(ws, doc, pages, settings)
}

// ===========================================================================
// Hairlines
// ===========================================================================

fn open_hairlines(doc: Doc) {
    let ui = ui();
    let defaults = Hairlines::default();
    batch(|| {
        ui.doc.set(Some(doc));
        ui.h_narrower.set(format!("{}", defaults.narrower_than));
        ui.h_width.set(format!("{}", defaults.width));
        ui.h_type3.set(defaults.type3);
        ui.h_patterns.set(defaults.patterns);
        ui.h_range.set(String::new());
        ui.h_error.set(String::new());
        ui.hair_open.set(true);
    });
}

fn apply_hairlines(ui: Ui) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.hair_open.set(false);
        return;
    };
    let ws = match WORKSPACE.with(|slot| *slot.borrow()) {
        Some(ws) => ws,
        None => return,
    };
    let result = (|| -> Result<(Vec<usize>, Hairlines), String> {
        let settings = Hairlines {
            narrower_than: parse_f64_field(&ui.h_narrower.get_untracked(), "Narrower than")?,
            width: parse_f64_field(&ui.h_width.get_untracked(), "New width")?,
            type3: ui.h_type3.get_untracked(),
            patterns: ui.h_patterns.get_untracked(),
        };
        if !settings.in_range() {
            return Err(format!(
                "Widths must be between 0 and {} pt, with a new width above 0",
                Hairlines::MAX_POINTS
            ));
        }
        let range = ui.h_range.get_untracked();
        let pages = if range.trim().is_empty() {
            let list = doc.pages.get_untracked();
            (0..list.len()).collect()
        } else {
            let list = doc.pages.get_untracked();
            doc::parse_page_range_text(&list, &range)?
        };
        Ok((pages, settings))
    })();
    match result {
        Ok((pages, settings)) => match start_hairlines(ws, doc, pages, settings) {
            Ok(_) => ui.hair_open.set(false),
            Err(e) => ui.h_error.set(e),
        },
        Err(e) => ui.h_error.set(e),
    }
}

/// Counts the hairlines off the UI thread, then applies the edit on the UI thread.
fn start_hairlines(ws: Workspace, doc: Doc, pages: Vec<usize>, settings: Hairlines) -> CommandResult {
    ensure_editable(doc)?;
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let name = doc.name.get_untracked();
    let doc_id = doc.id;
    let source = bytes.clone();
    let settings_worker = settings.clone();
    let settings_finish = settings.clone();
    let pages_worker = pages.clone();
    let pages_finish = pages.clone();
    let slot: Arc<Mutex<Option<pdfcraft_engine::HairlinesFixed>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Counting hairlines…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name, None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.3);
            let found = session.count_hairlines(id, &pages_worker, &settings_worker);
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.95);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
            ctx.progress(1.0);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let Some(found) = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Err("The hairline count returned no result".to_string());
            };
            doc::ensure_unchanged(doc_id, &source)?;
            let doc = ws
                .docs
                .with_untracked(|docs| docs.iter().find(|d| d.id == doc_id).copied())
                .ok_or_else(|| "The document is no longer open".to_string())?;
            let mut value = json!({
                "lines": found.lines,
                "pages": found.pages,
                "elsewhere": found.elsewhere,
                "applied": false,
            });
            if found.lines == 0 {
                if !command::from_automation() {
                    toast::info("No hairlines found on those pages");
                }
                return Ok(value);
            }
            doc.apply(Edit::FixHairlines { pages: pages_finish.clone(), settings: settings_finish })?;
            if let Some(map) = value.as_object_mut() {
                map.insert("applied".into(), json!(true));
                map.insert(
                    "page_numbers".into(),
                    json!(pages_finish.iter().map(|p| p + 1).collect::<Vec<_>>()),
                );
            }
            if !command::from_automation() {
                let msg = match (found.lines, found.pages) {
                    (1, _) => "Fixed 1 hairline on 1 page".to_string(),
                    (n, 1) => format!("Fixed {n} hairlines on 1 page"),
                    (n, p) => format!("Fixed {n} hairlines on {p} pages"),
                };
                toast::success(msg);
            }
            Ok(value)
        },
    )
}

fn hairline_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    ensure_editable(doc)?;
    let keys = ["pages", "page", "range", "narrower_than", "narrower", "width", "type3", "patterns"];
    if !has_any(args, &keys) {
        open_hairlines(doc);
        return Ok(json!({ "prompted": true }));
    }
    let pages = pages_from_args(doc, args)?;
    let defaults = Hairlines::default();
    let settings = Hairlines {
        narrower_than: args
            .opt::<f64>("narrower_than")?
            .or(args.opt::<f64>("narrower")?)
            .unwrap_or(defaults.narrower_than),
        width: args.opt::<f64>("width")?.unwrap_or(defaults.width),
        type3: args.opt::<bool>("type3")?.unwrap_or(defaults.type3),
        patterns: args.opt::<bool>("patterns")?.unwrap_or(defaults.patterns),
    };
    if !settings.in_range() {
        return Err(format!(
            "Widths must be between 0 and {} pt, with a new width above 0",
            Hairlines::MAX_POINTS
        ));
    }
    start_hairlines(ws, doc, pages, settings)
}

// ===========================================================================
// Dialogs
// ===========================================================================

/// The app's prepress dialogs.
pub fn dialogs() -> AnyElement {
    if try_ui().is_none() {
        return div().into_any_element();
    }
    let ui = ui();
    div()
        .child(crate::view::dialog(ui.marks_open, "Add printer marks", move || marks_body(ui)))
        .child(crate::view::dialog(ui.convert_open, "Convert colours", move || convert_body(ui)))
        .child(crate::view::dialog(ui.hair_open, "Fix hairlines", move || hair_body(ui)))
        .into_any_element()
}

fn label_row(label: &'static str, control: impl IntoElement) -> Div {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(160.)).flex_none().text_size(t.scaled(12.)).text_color(t.muted).child(label))
        .child(div().flex_1().min_w_0().child(ripplet::labelled(label, control)))
}

fn marks_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.marks_error.get();
    let make_room = ui.make_room.get();
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Add trim and bleed marks, registration targets, colour bars and page information outside the trim box."),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(checkbox("pm-trim", ui.trim, "Trim marks"))
                .child(checkbox("pm-bleed", ui.bleed, "Bleed marks"))
                .child(checkbox("pm-registration", ui.registration, "Registration marks"))
                .child(checkbox("pm-color-bars", ui.color_bars, "Colour bars"))
                .child(checkbox("pm-page-info", ui.page_info, "Page information")),
        )
        .child(label_row(
            "Line weight (pt)",
            div().w(px(110.)).child(text_input(ui.line_weight).key("pm-weight").text_size(t.scaled(12.))),
        ))
        .child(checkbox("pm-make-room", ui.make_room, "Widen the page to make room"))
        .child(label_row(
            "Room on each side (pt)",
            div().w(px(110.)).when(!make_room, |d| d.opacity(0.5)).child(
                text_input(ui.room).key("pm-room").text_size(t.scaled(12.)),
            ),
        ))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("The trim box stays where it is, so the printed page cuts the same."),
        )
        .child(label_row(
            "Page range",
            text_input(ui.marks_range)
                .key("pm-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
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
                    button("pm-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.marks_open.set(false)),
                )
                .child(
                    button("pm-apply", "Add", Variant::Primary)
                        .on_click(move |_, _, _| apply_marks(ui)),
                ),
        )
}

fn convert_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.convert_error.get();
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Convert colours by the standard device formulas; profiles are not applied. Gradients and patterns keep \
                     their colours."),
        )
        .child(label_row(
            "Convert to",
            segmented(
                "convert-target",
                ui.convert_target,
                [(0usize, "Grayscale"), (1usize, "RGB"), (2usize, "CMYK")],
            ),
        ))
        .child(checkbox(
            "convert-black",
            ui.preserve_black,
            "Preserve black (pure black stays 100% K or gray 0)",
        ))
        .child(checkbox(
            "convert-images",
            ui.convert_images,
            "Pictures too (re-encoded in the target space; JPEGs stay JPEG)",
        ))
        .child(checkbox(
            "convert-annotations",
            ui.convert_annotations,
            "Comments and form fields (their appearances as well as the page)",
        ))
        .child(label_row(
            "Page range",
            text_input(ui.convert_range)
                .key("convert-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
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
                    button("convert-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.convert_open.set(false)),
                )
                .child(
                    button("convert-apply", "Convert", Variant::Primary)
                        .on_click(move |_, _, _| apply_convert(ui)),
                ),
        )
}

fn hair_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.h_error.get();
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Lines narrower than a width on the page become a chosen width."),
        )
        .child(label_row(
            "Narrower than (pt)",
            div().w(px(110.)).child(text_input(ui.h_narrower).key("hair-narrower").text_size(t.scaled(12.))),
        ))
        .child(label_row(
            "New width (pt)",
            div().w(px(110.)).child(text_input(ui.h_width).key("hair-width").text_size(t.scaled(12.))),
        ))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Zero-width lines always count as narrower."),
        )
        .child(checkbox("hair-type3", ui.h_type3, "Type 3 font glyphs"))
        .child(checkbox("hair-patterns", ui.h_patterns, "Pattern strokes"))
        .child(
            div()
                .text_size(t.scaled(11.))
                .text_color(t.muted)
                .child("Lines drawn inside Type 3 glyphs and tiling patterns; off by default."),
        )
        .child(label_row(
            "Page range",
            text_input(ui.h_range)
                .key("hair-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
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
                    button("hair-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.hair_open.set(false)),
                )
                .child(
                    button("hair-apply", "Fix", Variant::Primary)
                        .on_click(move |_, _, _| apply_hairlines(ui)),
                ),
        )
}

// ===========================================================================
// Commands
// ===========================================================================

/// Registers the prepress commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("prepress.marks", "Add printer marks…")
            .category("Prepress")
            .description(
                "Add trim and bleed marks, registration targets, colour bars and page information outside the trim box; opens a dialog when no settings are given",
            )
            .param(Param::json("pages", "Pages to mark: range string or JSON array (default all)").optional())
            .param(Param::json("page", "One page number or label to mark").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::boolean("trim", "Add trim marks").optional())
            .param(Param::boolean("bleed", "Add bleed marks").optional())
            .param(Param::boolean("registration", "Add registration targets").optional())
            .param(Param::boolean("color_bars", "Add colour bars").optional())
            .param(Param::boolean("page_info", "Add page information").optional())
            .param(Param::number("line_weight", "Mark line weight in points, 0.1 to 4").optional())
            .param(Param::boolean("make_room", "Widen the page to make room for the marks").optional())
            .param(Param::number("room", "Room on each side in points").optional())
            .param(Param::string("label", "Label on the page information line (default the file name)").optional())
            .param(Param::string("date", "Date on the page information line").optional())
            .param(Param::boolean("replace", "Replace existing printer marks on those pages (default true)").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| marks_command(ws, args)),
    );
    command::register(
        Command::new("prepress.marks.remove", "Remove printer marks")
            .category("Prepress")
            .description("Remove every printer mark from the document")
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |_| remove_marks_command(ws)),
    );
    command::register(
        Command::new("prepress.convert_colors", "Convert colours…")
            .category("Prepress")
            .description(
                "Convert page colours to grayscale, RGB or CMYK, counting first off the UI thread; opens a dialog when no settings are given",
            )
            .param(Param::json("pages", "Pages to convert: range string or JSON array (default all)").optional())
            .param(Param::json("page", "One page number or label to convert").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::string("target", "Colour target: gray (default), rgb or cmyk").optional())
            .param(Param::boolean("preserve_black", "Keep pure black as 100% K or gray 0").optional())
            .param(Param::boolean("images", "Re-encode pictures too").optional())
            .param(Param::boolean("annotations", "Convert comment and form field appearances too").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| convert_command(ws, args)),
    );
    command::register(
        Command::new("prepress.hairlines", "Fix hairlines…")
            .category("Prepress")
            .description(
                "Give lines narrower than a width a chosen width, counting first off the UI thread; opens a dialog when no settings are given",
            )
            .param(Param::json("pages", "Pages to fix: range string or JSON array (default all)").optional())
            .param(Param::json("page", "One page number or label to fix").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::number("narrower_than", "Lines narrower than this width in points").optional())
            .param(Param::number("width", "The width they are given in points").optional())
            .param(Param::boolean("type3", "Also strokes inside Type 3 font glyphs").optional())
            .param(Param::boolean("patterns", "Also strokes inside tiling patterns").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| hairline_command(ws, args)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_parse_case_insensitively() {
        assert_eq!(parse_target("Gray").ok(), Some(ColourTarget::Gray));
        assert_eq!(parse_target("rgb").ok(), Some(ColourTarget::Rgb));
        assert_eq!(parse_target("CMYK").ok(), Some(ColourTarget::Cmyk));
        assert!(parse_target("lab").is_err());
    }
}
