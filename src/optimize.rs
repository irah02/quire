//! Optimizing PDFs: Reduce File Size and Advanced optimization through the
//! engine's optimizer, off the UI thread with progress and cancel, and Audit
//! Space Usage.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use pdfcraft_engine::optimize::{
    Compatibility, Compression, ImageSettings, MonoCompression, MonoSettings, Preset, Settings, SpaceUse,
};
use pdfcraft_engine::{EditError, HIDDEN, Hidden, OptimizeReport};
use ripplet::command::CommandResult;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace, with_document, with_session};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// The name an optimized copy opens under.
fn optimized_name(name: &str, suffix: &str) -> String {
    let stem = std::path::Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("document");
    format!("{stem} ({suffix}).pdf")
}

fn parse_preset(name: Option<&str>) -> Result<Preset, String> {
    match name {
        None => Ok(Preset::Standard),
        Some(raw) => {
            let lower = raw.trim().to_ascii_lowercase();
            if matches!(lower.as_str(), "standard" | "reduce" | "default") {
                return Ok(Preset::Standard);
            }
            if lower == "mobile" || lower == "screen" {
                return Ok(Preset::Mobile);
            }
            Err(format!("Unknown optimization preset `{raw}` (use standard or mobile)"))
        }
    }
}

fn parse_discard_ids(ids: &[String]) -> Result<Vec<Hidden>, String> {
    let mut discard = Vec::with_capacity(ids.len());
    for id in ids {
        let hidden =
            Hidden::from_id(id).ok_or_else(|| format!("Unknown hidden-information category `{id}`"))?;
        if !discard.contains(&hidden) {
            discard.push(hidden);
        }
    }
    Ok(discard)
}

fn opt_bool(args: &Args, key: &str, slot: &mut bool) -> Result<(), String> {
    if let Some(value) = args.opt::<bool>(key)? {
        *slot = value;
    }
    Ok(())
}

/// Builds an advanced optimizer's settings from automation arguments.
fn settings_from_args(args: &Args) -> Result<Settings, String> {
    let mut settings = match args.opt::<String>("preset")? {
        Some(name) => parse_preset(Some(&name))?.settings(),
        None => Settings::default(),
    };
    if let Some(name) = args.opt::<String>("compatibility")? {
        settings.compatibility = Compatibility::from_name(&name).ok_or_else(|| {
            format!("Unknown compatibility `{name}` (use retain, 1.4, 1.5, 1.6, 1.7 or 2.0)")
        })?;
    }
    if let Some(ppi) = args.opt::<f64>("target_ppi")?.or(args.opt::<f64>("image_dpi")?) {
        if !ppi.is_finite() || !(10.0..=2400.0).contains(&ppi) {
            return Err("target_ppi must be between 10 and 2400".to_string());
        }
        settings.color.target_ppi = ppi;
        settings.gray.target_ppi = ppi;
    }
    if let Some(ppi) = args.opt::<f64>("above_ppi")? {
        if !ppi.is_finite() || !(10.0..=2400.0).contains(&ppi) {
            return Err("above_ppi must be between 10 and 2400".to_string());
        }
        settings.color.above_ppi = ppi;
        settings.gray.above_ppi = ppi;
    }
    if let Some(ppi) = args.opt::<f64>("mono_target_ppi")? {
        if !ppi.is_finite() || !(10.0..=2400.0).contains(&ppi) {
            return Err("mono_target_ppi must be between 10 and 2400".to_string());
        }
        settings.mono.target_ppi = ppi;
    }
    if let Some(ppi) = args.opt::<f64>("mono_above_ppi")? {
        if !ppi.is_finite() || !(10.0..=2400.0).contains(&ppi) {
            return Err("mono_above_ppi must be between 10 and 2400".to_string());
        }
        settings.mono.above_ppi = ppi;
    }
    if let Some(compression) = args.opt::<String>("compression")? {
        let quality = args.opt::<i64>("quality")?.unwrap_or(60);
        if !(1..=100).contains(&quality) {
            return Err("quality must be between 1 and 100".to_string());
        }
        let image = match compression.trim().to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Compression::Jpeg(quality as u8),
            "flate" | "lossless" => Compression::Flate,
            "retain" | "keep" => Compression::Retain,
            other => return Err(format!("Unknown image compression `{other}` (use jpeg, flate or retain)")),
        };
        settings.color.compression = image;
        settings.gray.compression = image;
    } else if let Some(quality) = args.opt::<i64>("quality")? {
        if !(1..=100).contains(&quality) {
            return Err("quality must be between 1 and 100".to_string());
        }
        let set = |s: &mut ImageSettings| {
            if matches!(s.compression, Compression::Jpeg(_)) {
                s.compression = Compression::Jpeg(quality as u8);
            }
        };
        set(&mut settings.color);
        set(&mut settings.gray);
    }
    if let Some(compression) = args.opt::<String>("mono_compression")? {
        settings.mono.compression = match compression.trim().to_ascii_lowercase().as_str() {
            "ccitt" | "ccittg4" | "g4" => MonoCompression::CcittG4,
            "jbig2" => MonoCompression::Jbig2,
            "retain" | "keep" => MonoCompression::Retain,
            other => return Err(format!("Unknown mono compression `{other}` (use ccitt, jbig2 or retain)")),
        };
    }
    for (key, slot) in [
        ("discard_thumbnails", &mut settings.discard_thumbnails),
        ("discard_alternate_images", &mut settings.discard_alternate_images),
        ("discard_tags", &mut settings.discard_tags),
        ("discard_search_index", &mut settings.discard_search_index),
        ("discard_print_settings", &mut settings.discard_print_settings),
        ("discard_form_actions", &mut settings.discard_form_actions),
        ("flate_unencoded", &mut settings.flate_unencoded),
        ("object_streams", &mut settings.object_streams),
        ("lzw_to_flate", &mut settings.lzw_to_flate),
        ("remove_invalid_links", &mut settings.remove_invalid_links),
        ("remove_unreferenced_dests", &mut settings.remove_unreferenced_dests),
        ("discard_external_refs", &mut settings.discard_external_refs),
        ("merge_fragments", &mut settings.merge_fragments),
    ] {
        opt_bool(args, key, slot)?;
    }
    if let Some(value) = args.opt::<bool>("mono_downsample")? {
        settings.mono.downsample = value;
    }
    if let Some(value) = args.opt::<bool>("image_downsample")? {
        settings.color.downsample = value;
        settings.gray.downsample = value;
    }
    if let Some(value) = args.opt::<bool>("gray_downsample")? {
        settings.gray.downsample = value;
    }
    Ok(settings)
}

/// The before/after summary and JSON details of an optimization run.
fn optimize_value(
    before_bytes: usize,
    after_bytes: usize,
    settings: &Settings,
    report: &OptimizeReport,
) -> (String, Value) {
    let percent_saved =
        if before_bytes > 0 { (1.0 - after_bytes as f64 / before_bytes as f64) * 100.0 } else { 0.0 };
    let optimize = &report.optimize;
    let value = json!({
        "preset": Preset::of(settings).map_or("custom", Preset::name),
        "compatibility": settings.compatibility.name(),
        "before_bytes": before_bytes,
        "before_size": doc::file_size(before_bytes),
        "after_bytes": after_bytes,
        "after_size": doc::file_size(after_bytes),
        "saved_bytes": before_bytes.saturating_sub(after_bytes),
        "percent_saved": (percent_saved * 10.0).round() / 10.0,
        "details": {
            "images": optimize.images,
            "images_resampled": optimize.images_resampled,
            "images_recompressed": optimize.images_recompressed,
            "images_refused": optimize.images_refused,
            "images_predicted": optimize.images_predicted,
            "merged": report.merged,
            "thumbnails": optimize.thumbnails,
            "alternate_images": optimize.alternate_images,
            "tags_removed": optimize.tags_removed,
            "streams_compressed": optimize.streams_compressed,
            "lzw_streams": optimize.lzw_streams,
            "invalid_links": optimize.invalid_links,
            "unused_xobjects": optimize.unused_xobjects,
            "discarded": report.discarded.iter().map(|(hidden, count)| json!({"category": hidden.id(), "count": count})).collect::<Vec<_>>(),
        },
    });
    let summary = format!(
        "Optimized: {} → {} ({:.0}% smaller)",
        doc::file_size(before_bytes),
        doc::file_size(after_bytes),
        percent_saved.max(0.0)
    );
    (summary, value)
}

/// Runs an optimization off the UI thread with progress and cancel, opening
/// the optimized copy or writing it to `path`.
fn start_optimize(
    ws: Workspace,
    doc: Doc,
    settings: Settings,
    discard: Vec<Hidden>,
    path: Option<PathBuf>,
    suffix: &'static str,
) -> Result<Value, String> {
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    // Written behind the open document's back, it would seem changed by another program.
    if let (Some(to), Some(own)) = (&path, doc.path.get_untracked())
        && let (Ok(to), Ok(own)) = (to.canonicalize(), own.canonicalize())
        && to == own
    {
        return Err("That is the open document's own file; choose another path".to_string());
    }
    let before_bytes =
        with_document(doc.id, |d| d.bytes.len()).ok_or_else(|| "No document is open".to_string())?;
    let job = with_session(|session| session.optimize_job(doc.id, &settings, &discard))
        .map_err(|e| e.to_string())?;
    let name = doc.name.get_untracked();
    let copy_name = optimized_name(&name, suffix);
    let path_display = path.as_ref().map(|p| p.display().to_string());
    jobs::run(
        "Optimizing PDF…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.01);
            let result = job.run(|stage| {
                ctx.progress(stage.fraction());
                !ctx.cancelled()
            });
            let (bytes, report) = match result {
                Ok(value) => value,
                Err(EditError::Cancelled) => return Err(CANCELLED.to_string()),
                Err(error) => return Err(error.to_string()),
            };
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            let (summary, mut value) = optimize_value(before_bytes, bytes.len(), &settings, &report);
            if let Some(path) = &path {
                ctx.commit()?;
                doc::write_atomically(path, &bytes)?;
                ctx.progress(1.0);
                if let Some(map) = value.as_object_mut() {
                    map.insert("saved".into(), json!(true));
                    map.insert("path".into(), json!(path.display().to_string()));
                }
                return Ok(Outcome::toast(summary, value));
            }
            ctx.progress(1.0);
            Ok(Outcome::open(
                copy_name.clone(),
                bytes,
                false,
                format!("{summary}; opened as {copy_name}"),
                value,
            ))
        },
        move |result| {
            let _ = (&path_display, ws);
            jobs::finish(ws, result)
        },
    )
}

// ===========================================================================
// Dialogs and commands
// ===========================================================================

/// One row of the space audit.
#[derive(Clone, Debug, PartialEq)]
struct AuditRow {
    label: String,
    bytes: u64,
    percent: f64,
}

#[derive(Clone, Copy)]
struct Ui {
    advanced_open: Signal<bool>,
    doc: Signal<Option<Doc>>,
    // advanced settings
    compatibility: Signal<usize>,
    target_ppi: Signal<String>,
    above_ppi: Signal<String>,
    mono_ppi: Signal<String>,
    mono_above: Signal<String>,
    quality: Signal<String>,
    compression: Signal<usize>,
    mono_compression: Signal<usize>,
    image_downsample: Signal<bool>,
    mono_downsample: Signal<bool>,
    toggles: [Signal<bool>; 12],
    discards: [Signal<bool>; 14],
    advanced_error: Signal<String>,
    // audit
    audit_open: Signal<bool>,
    audit_rows: Signal<Arc<Vec<AuditRow>>>,
    audit_total: Signal<u64>,
    audit_file_size: Signal<u64>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

const TOGGLES: [(&str, bool); 12] = [
    ("Discard embedded page thumbnails", true),
    ("Discard alternate images", true),
    ("Discard document tags", false),
    ("Discard embedded search index", false),
    ("Discard embedded print settings", false),
    ("Discard all form submission, import and reset actions", false),
    ("Compress unencoded streams with Flate", true),
    ("Compress document structure (object streams)", true),
    ("Use Flate instead of LZW", true),
    ("Remove invalid links and bookmarks", true),
    ("Remove unreferenced named destinations", true),
    ("Discard external cross-references", false),
];

/// Creates the optimizer dialog signals. Call once in the app's root.
pub fn init() {
    let ui = Ui {
        advanced_open: signal(false),
        doc: signal(None),
        compatibility: signal(0),
        target_ppi: signal("150".to_string()),
        above_ppi: signal("225".to_string()),
        mono_ppi: signal("300".to_string()),
        mono_above: signal("450".to_string()),
        quality: signal("60".to_string()),
        compression: signal(0),
        mono_compression: signal(0),
        image_downsample: signal(true),
        mono_downsample: signal(true),
        toggles: std::array::from_fn(|i| signal(TOGGLES.get(i).is_some_and(|(_, on)| *on))),
        discards: std::array::from_fn(|_| signal(false)),
        advanced_error: signal(String::new()),
        audit_open: signal(false),
        audit_rows: signal(Arc::new(Vec::new())),
        audit_total: signal(0),
        audit_file_size: signal(0),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

/// Closes the dialogs here when another document is in front.
pub fn watch_active(ws: Workspace) {
    let Some(ui) = try_ui() else { return };
    crate::doc::close_with_document(
        ws,
        move || ui.doc.get_untracked().map(|d| d.id),
        move || {
            ui.advanced_open.set(false);
            ui.doc.set(None);
        },
    );
}

fn open_advanced(doc: Doc) {
    let Some(ui) = try_ui() else { return };
    let settings = Settings::default();
    let quality = match settings.color.compression {
        Compression::Jpeg(q) => q,
        _ => 60,
    };
    untrack(|| {
        batch(|| {
            ui.doc.set(Some(doc));
            ui.compatibility.set(0);
            ui.target_ppi.set(format!("{:.0}", settings.color.target_ppi));
            ui.above_ppi.set(format!("{:.0}", settings.color.above_ppi));
            ui.mono_ppi.set(format!("{:.0}", settings.mono.target_ppi));
            ui.mono_above.set(format!("{:.0}", settings.mono.above_ppi));
            ui.quality.set(quality.to_string());
            ui.compression.set(0);
            ui.mono_compression.set(0);
            ui.image_downsample.set(settings.color.downsample);
            ui.mono_downsample.set(settings.mono.downsample);
            for (i, (_, default)) in TOGGLES.iter().enumerate() {
                ui.toggles[i].set(*default);
            }
            for check in ui.discards {
                check.set(false);
            }
            ui.advanced_error.set(String::new());
            ui.advanced_open.set(true);
        });
    });
}

fn parse_field_f64(signal: Signal<String>, what: &str, min: f64, max: f64) -> Result<f64, String> {
    let value: f64 =
        signal.get_untracked().trim().parse().map_err(|_| format!("Enter a number for {what}"))?;
    if !value.is_finite() || value < min || value > max {
        return Err(format!("{what} must be between {min:.0} and {max:.0}"));
    }
    Ok(value)
}

fn settings_from_modal(ui: Ui) -> Result<(Settings, Vec<Hidden>), String> {
    let mut settings = Settings {
        compatibility: Compatibility::ALL
            .get(ui.compatibility.get_untracked())
            .copied()
            .unwrap_or(Compatibility::Retain),
        ..Settings::default()
    };
    let target = parse_field_f64(ui.target_ppi, "Colour/grey target ppi", 10.0, 2400.0)?;
    let above = parse_field_f64(ui.above_ppi, "Colour/grey downsample above ppi", 10.0, 2400.0)?;
    let mono_target = parse_field_f64(ui.mono_ppi, "Mono target ppi", 10.0, 2400.0)?;
    let mono_above = parse_field_f64(ui.mono_above, "Mono downsample above ppi", 10.0, 2400.0)?;
    let quality: i64 = ui
        .quality
        .get_untracked()
        .trim()
        .parse()
        .map_err(|_| "Enter a JPEG quality from 1 to 100".to_string())?;
    if !(1..=100).contains(&quality) {
        return Err("JPEG quality must be between 1 and 100".to_string());
    }
    let compression = match ui.compression.get_untracked() {
        0 => Compression::Jpeg(quality as u8),
        1 => Compression::Flate,
        _ => Compression::Retain,
    };
    let color = ImageSettings {
        downsample: ui.image_downsample.get_untracked(),
        target_ppi: target,
        above_ppi: above,
        compression,
    };
    settings.color = color;
    settings.gray = color;
    settings.mono = MonoSettings {
        downsample: ui.mono_downsample.get_untracked(),
        target_ppi: mono_target,
        above_ppi: mono_above,
        compression: match ui.mono_compression.get_untracked() {
            0 => MonoCompression::CcittG4,
            1 => MonoCompression::Jbig2,
            _ => MonoCompression::Retain,
        },
    };
    let values: Vec<bool> = ui.toggles.iter().map(|s| s.get_untracked()).collect();
    settings.discard_thumbnails = values[0];
    settings.discard_alternate_images = values[1];
    settings.discard_tags = values[2];
    settings.discard_search_index = values[3];
    settings.discard_print_settings = values[4];
    settings.discard_form_actions = values[5];
    settings.flate_unencoded = values[6];
    settings.object_streams = values[7];
    settings.lzw_to_flate = values[8];
    settings.remove_invalid_links = values[9];
    settings.remove_unreferenced_dests = values[10];
    settings.discard_external_refs = values[11];
    let mut discard = Vec::new();
    for (i, hidden) in HIDDEN.iter().enumerate() {
        if ui.discards.get(i).is_some_and(|s| s.get_untracked()) {
            discard.push(*hidden);
        }
    }
    Ok((settings, discard))
}

fn confirm_advanced(ui: Ui, ws: Workspace) {
    let Some(doc) = ui.doc.get_untracked() else {
        ui.advanced_open.set(false);
        return;
    };
    match settings_from_modal(ui) {
        Ok((settings, discard)) => match start_optimize(ws, doc, settings, discard, None, "optimized") {
            Ok(_) => ui.advanced_open.set(false),
            Err(error) => ui.advanced_error.set(error),
        },
        Err(error) => ui.advanced_error.set(error),
    }
}

fn advanced_body(ui: Ui, ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let error = ui.advanced_error.get();
    let row = |label: &'static str, control: AnyElement| {
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(150.)).text_size(t.scaled(12.)).text_color(t.muted).child(label))
            .child(div().flex_1().child(control))
    };
    let input = |signal: Signal<String>| text_input(signal).text_size(t.scaled(13.)).into_any_element();
    div()
        .id("optimize-advanced-body")
        .w(px(560.))
        .max_h(px(560.))
        .flex()
        .flex_col()
        .gap_2()
        .overflow_y_scroll()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("Optimize a copy with detailed image, object and user-data settings. Signed documents cannot be optimized."),
        )
        .child(row(
            "Compatibility",
            select(
                "opt-compat",
                ui.compatibility,
                Compatibility::ALL
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, SharedString::from(c.name())))
                    .collect(),
            )
            .into_any_element(),
        ))
        .child(row("Image target ppi", input(ui.target_ppi)))
        .child(row("Downsample above ppi", input(ui.above_ppi)))
        .child(row(
            "Image compression",
            select(
                "opt-compression",
                ui.compression,
                vec![
                    (0usize, SharedString::from("JPEG")),
                    (1usize, SharedString::from("Flate (lossless)")),
                    (2usize, SharedString::from("Retain")),
                ],
            )
            .into_any_element(),
        ))
        .child(row("JPEG quality (1–100)", input(ui.quality)))
        .child(checkbox("opt-img-down", ui.image_downsample, "Downsample colour and grey images"))
        .child(row("Mono target ppi", input(ui.mono_ppi)))
        .child(row("Mono above ppi", input(ui.mono_above)))
        .child(row(
            "Mono compression",
            select(
                "opt-mono-compression",
                ui.mono_compression,
                vec![
                    (0usize, SharedString::from("CCITT Group 4")),
                    (1usize, SharedString::from("JBIG2")),
                    (2usize, SharedString::from("Retain")),
                ],
            )
            .into_any_element(),
        ))
        .child(checkbox("opt-mono-down", ui.mono_downsample, "Downsample black-and-white images"))
        .child(
            div()
                .text_size(t.scaled(11.))
                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                .text_color(t.muted)
                .pt_1()
                .child("Discard Objects and Clean Up"),
        )
        .children(TOGGLES.iter().enumerate().map(|(i, (label, _))| {
            checkbox(SharedString::from(format!("opt-toggle-{i}")), ui.toggles[i], *label).into_any_element()
        }))
        .child(
            div()
                .text_size(t.scaled(11.))
                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                .text_color(t.muted)
                .pt_1()
                .child("Discard User Data"),
        )
        .children(HIDDEN.iter().enumerate().map(|(i, hidden)| {
            checkbox(
                SharedString::from(format!("opt-discard-{}", hidden.id())),
                ui.discards[i],
                hidden.label(),
            )
            .into_any_element()
        }))
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("opt-cancel", "Cancel", Variant::Ghost).on_click(move |_, _, _| ui.advanced_open.set(false)))
                .child(button("opt-run", "Optimize", Variant::Primary).on_click(move |_, _, _| confirm_advanced(ui, ws))),
        )
}

/// The `document.optimize` command: Reduce File Size with the standard or
/// mobile preset, off the UI thread with progress and cancel.
fn command_optimize(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let preset = parse_preset(args.opt::<String>("preset")?.as_deref())?;
    let settings = preset.settings();
    let discard_ids: Vec<String> = args.opt("discard")?.unwrap_or_default();
    let discard = parse_discard_ids(&discard_ids)?;
    let path = args.opt::<String>("path")?.map(PathBuf::from);
    start_optimize(ws, doc, settings, discard, path, "optimized")
}

/// The `optimize.advanced` command: opens the PDF Optimizer dialog, or runs
/// with the supplied settings under automation.
fn command_advanced(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let has_args = args.opt::<String>("preset")?.is_some()
        || args.opt::<String>("compatibility")?.is_some()
        || args.opt::<f64>("target_ppi")?.is_some()
        || args.opt::<f64>("above_ppi")?.is_some()
        || args.opt::<f64>("mono_target_ppi")?.is_some()
        || args.opt::<f64>("mono_above_ppi")?.is_some()
        || args.opt::<String>("compression")?.is_some()
        || args.opt::<i64>("quality")?.is_some()
        || args.opt::<String>("mono_compression")?.is_some()
        || args.opt::<Value>("discard")?.is_some()
        || args.opt::<String>("path")?.is_some();
    if !has_args && !command::from_automation() {
        open_advanced(doc);
        return Ok(json!({ "prompted": true }));
    }
    let settings = settings_from_args(args)?;
    let discard_ids: Vec<String> = args.opt("discard")?.unwrap_or_default();
    let discard = parse_discard_ids(&discard_ids)?;
    let path = args.opt::<String>("path")?.map(PathBuf::from);
    start_optimize(ws, doc, settings, discard, path, "optimized")
}

fn start_audit(ws: Workspace, doc: Doc) -> CommandResult {
    let _ = ws;
    let job = with_session(|s| s.get(doc.id).map(|d| d.space_audit_job()))
        .ok_or_else(|| "The document is no longer open".to_string())?;
    let file_size = with_document(doc.id, |d| d.bytes.len() as u64).unwrap_or(0);
    jobs::run(
        "Auditing space usage…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.05);
            let uses: Vec<SpaceUse> = job.run();
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(1.0);
            let total: u64 = uses.iter().map(|u| u.bytes).sum();
            let rows: Vec<Value> = uses
                .iter()
                .map(|u| {
                    json!({
                        "category": u.category.label(),
                        "bytes": u.bytes,
                        "size": doc::file_size(u.bytes as usize),
                        "percent": (u.percent * 10.0).round() / 10.0,
                    })
                })
                .collect();
            let value = json!({
                "file_size": file_size,
                "file_size_text": doc::file_size(file_size as usize),
                "total_bytes": total,
                "categories": rows,
            });
            let uses2 = uses.clone();
            let mut outcome = Outcome::toast("", value);
            // Keep the typed rows for the interactive modal without changing the JSON shape.
            if let Some(map) = outcome.value.as_object_mut() {
                map.insert("audit_categories".into(), json!(uses2.len()));
            }
            Ok(outcome)
        },
        move |result| {
            let outcome = result?;
            let value = outcome.value.clone();
            if !command::from_automation()
                && let Some(ui) = try_ui()
            {
                let rows: Vec<AuditRow> = value
                    .get("categories")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .map(|row| AuditRow {
                                label: row["category"].as_str().unwrap_or("").to_string(),
                                bytes: row["bytes"].as_u64().unwrap_or(0),
                                percent: row["percent"].as_f64().unwrap_or(0.0),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let total = value["total_bytes"].as_u64().unwrap_or(0);
                batch(|| {
                    ui.audit_rows.set(Arc::new(rows));
                    ui.audit_total.set(total);
                    ui.audit_file_size.set(file_size);
                    ui.audit_open.set(true);
                });
            }
            Ok(value)
        },
    )
}

/// The `optimize.audit` command: measures how the file's bytes are spent,
/// off the UI thread with progress and cancel.
fn command_audit(ws: Workspace, _args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    start_audit(ws, doc)
}

fn audit_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let rows = ui.audit_rows.get();
    let total = ui.audit_total.get();
    let file_size = ui.audit_file_size.get();
    let max = rows.iter().map(|r| r.bytes).max().unwrap_or(1).max(1);
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(format!(
            "File size: {} ({} bytes). Categories with bytes are listed largest first.",
            doc::file_size(file_size as usize),
            file_size
        )))
        .child(div().id("audit-list").flex().flex_col().gap_1().max_h(px(380.)).overflow_y_scroll().children(
            rows.iter().filter(|r| r.bytes > 0).map(|row| {
                let width = (row.bytes as f64 / max as f64 * 180.0) as f32;
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(170.)).truncate().text_size(t.scaled(12.)).child(row.label.clone()))
                    .child(
                        div()
                            .w(px(180.))
                            .h(px(10.))
                            .rounded_sm()
                            .bg(t.border)
                            .overflow_hidden()
                            .child(div().h_full().w(px(width.max(1.))).bg(t.accent)),
                    )
                    .child(
                        div()
                            .text_size(t.scaled(11.))
                            .text_color(t.muted)
                            .child(doc::file_size(row.bytes as usize)),
                    )
                    .child(
                        div()
                            .text_size(t.scaled(11.))
                            .text_color(t.muted)
                            .child(format!("{:.1}%", row.percent)),
                    )
            }),
        ))
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(t.scaled(12.))
                        .text_color(t.muted)
                        .child(format!("Total measured: {}", doc::file_size(total as usize))),
                )
                .child(
                    button("audit-close", "Close", Variant::Primary)
                        .on_click(move |_, _, _| ui.audit_open.set(false)),
                ),
        )
}

/// The app-wide Optimize and Space Audit modals.
pub fn dialogs(ws: Workspace) -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    div()
        .child(crate::view::dialog(ui.advanced_open, "Optimize PDF", move || advanced_body(ui, ws)))
        .child(crate::view::dialog(ui.audit_open, "Space Audit", move || audit_body(ui)))
        .into_any_element()
}

/// Registers the optimizer commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("document.optimize", "Optimize PDF (Reduce File Size)")
            .category("Document")
            .description("Reduce the document's file size with the engine's optimizer off the UI thread with progress and cancel, and report the before and after size")
            .param(Param::string("preset", "Optimization preset: standard (default) or mobile").optional())
            .param(Param::string("path", "Write the optimized copy here instead of opening it as a new tab").optional())
            .param(Param::json("discard", "Hidden-information category ids to remove as well, as a JSON array").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_optimize(ws, args)),
    );
    command::register(
        Command::new("optimize.advanced", "Optimize PDF…")
            .category("Document")
            .description("Open the PDF Optimizer, or run it under automation with image, compatibility, clean-up and discard settings")
            .param(Param::string("preset", "Start from standard or mobile settings").optional())
            .param(Param::string("compatibility", "Target PDF version: retain, 1.4, 1.5, 1.6, 1.7 or 2.0").optional())
            .param(Param::number("target_ppi", "Colour and grey image target resolution").optional())
            .param(Param::number("above_ppi", "Downsample colour and grey images above this resolution").optional())
            .param(Param::number("mono_target_ppi", "Black-and-white image target resolution").optional())
            .param(Param::number("mono_above_ppi", "Downsample black-and-white images above this resolution").optional())
            .param(Param::string("compression", "Image compression: jpeg, flate or retain").optional())
            .param(Param::integer("quality", "JPEG quality 1 to 100").optional())
            .param(Param::string("mono_compression", "Mono compression: ccitt, jbig2 or retain").optional())
            .param(Param::boolean("image_downsample", "Resample colour and grey images").optional())
            .param(Param::boolean("discard_thumbnails", "Discard embedded page thumbnails").optional())
            .param(Param::boolean("discard_alternate_images", "Discard alternate images").optional())
            .param(Param::boolean("discard_tags", "Discard document tags").optional())
            .param(Param::boolean("discard_search_index", "Discard embedded search index").optional())
            .param(Param::boolean("discard_print_settings", "Discard embedded print settings").optional())
            .param(Param::boolean("discard_form_actions", "Discard form submission, import and reset actions").optional())
            .param(Param::boolean("discard_external_refs", "Discard external cross-references").optional())
            .param(Param::boolean("flate_unencoded", "Compress unencoded streams with Flate").optional())
            .param(Param::boolean("object_streams", "Compress document structure").optional())
            .param(Param::boolean("lzw_to_flate", "Replace LZW with Flate").optional())
            .param(Param::boolean("remove_invalid_links", "Remove invalid links and bookmarks").optional())
            .param(Param::boolean("remove_unreferenced_dests", "Remove unreferenced named destinations").optional())
            .param(Param::json("discard", "Hidden-information category ids to discard, as a JSON array").optional())
            .param(Param::string("path", "Write the optimized copy here instead of opening it as a new tab").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_advanced(ws, args)),
    );
    command::register(
        Command::new("optimize.audit", "Audit space usage…")
            .category("Document")
            .description("Measure how the file's bytes are spent by category, off the UI thread with progress and cancel")
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| command_audit(ws, args)),
    );
}
