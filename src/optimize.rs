//! Reduce File Size: the engine's optimizer through `document.optimize`,
//! reporting the size before and after and opening the reduced copy as a new
//! unsaved document (or writing it to a chosen path).

use pdfcraft_engine::Hidden;
use pdfcraft_engine::optimize::Preset;
use ripplet::prelude::*;
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace, with_document, with_session};

/// The name an optimized copy opens under.
fn optimized_name(name: &str) -> String {
    let stem = std::path::Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("document");
    format!("{stem} (optimized).pdf")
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

/// Runs the optimizer on `doc` and reports the before and after sizes.
fn command_optimize(ws: Workspace, args: &Args) -> Result<Value, String> {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let preset = parse_preset(args.opt::<String>("preset")?.as_deref())?;
    let settings = preset.settings();
    let discard_ids: Vec<String> = args.opt("discard")?.unwrap_or_default();
    let mut discard = Vec::with_capacity(discard_ids.len());
    for id in &discard_ids {
        let hidden =
            Hidden::from_id(id).ok_or_else(|| format!("Unknown hidden-information category `{id}`"))?;
        if !discard.contains(&hidden) {
            discard.push(hidden);
        }
    }
    let before_bytes =
        with_document(doc.id, |d| d.bytes.len()).ok_or_else(|| "No document is open".to_string())?;
    let (bytes, report) = with_session(|session| session.optimized_bytes(doc.id, &settings, &discard))
        .map_err(|e| e.to_string())?;
    let after_bytes = bytes.len();
    let percent_saved =
        if before_bytes > 0 { (1.0 - after_bytes as f64 / before_bytes as f64) * 100.0 } else { 0.0 };
    let optimize = &report.optimize;
    let mut value = json!({
        "preset": preset.name(),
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
    if let Some(path) = args.opt::<String>("path")? {
        let path = std::path::PathBuf::from(path);
        doc::write_atomically(&path, &bytes)?;
        toast::success(summary);
        if let Some(map) = value.as_object_mut() {
            map.insert("saved".into(), json!(true));
            map.insert("path".into(), json!(path.display().to_string()));
        }
        return Ok(value);
    }
    let name = optimized_name(&doc.name.get_untracked());
    let new_doc = Doc::open_new(name.clone(), bytes.to_vec())?;
    ws.add(new_doc);
    toast::success(format!("{summary}; opened as {name}"));
    if let Some(map) = value.as_object_mut() {
        map.insert("opened".into(), json!(true));
        map.insert("name".into(), json!(name));
        map.insert("dirty".into(), json!(new_doc.dirty.get_untracked()));
    }
    Ok(value)
}

/// Registers the `document.optimize` command on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("document.optimize", "Optimize PDF (Reduce File Size)")
            .category("Document")
            .description("Reduce the document's file size with the engine's optimizer and report the before and after size")
            .param(Param::string("preset", "Optimization preset: standard (default) or mobile").optional())
            .param(Param::string("path", "Write the optimized copy here instead of opening it as a new tab").optional())
            .param(Param::json("discard", "Hidden-information category ids to remove as well, as a JSON array").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| command_optimize(ws, args)),
    );
}
