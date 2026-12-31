//! Measuring on the page: distance, perimeter and area tools with live
//! readings, content snapping, drawing scales, saved-measurement information
//! and CSV export.
//!
//! Drawn gestures live in signals and commit one undoable
//! `Edit::AddMeasurement` when a shape is finished. Snapping geometry is read
//! off the UI thread and cached per page and document look, so pointer moves
//! only do a bounded lookup. The engine owns all measurement geometry, scales,
//! annotations and CSV output.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pdfcraft_engine::measure::{self, Kind, NewMeasurement, PageUnit, Point, Reading, Scale};
use pdfcraft_engine::{DocId, Edit, Style};
use ripplet::command::{Command, CommandResult, Param};
use ripplet::gpui::{
    Bounds, Font, Hsla, PathBuilder, Pixels, TextAlign, TextRun, Window, fill, point, px, size,
};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, PageInfo, Workspace, with_document};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::{self, Tool, use_theme};
use crate::viewer::{self, Layout};

/// The kind of measurement the Measure tool is placing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasureTool {
    Distance,
    Perimeter,
    Area,
}

impl MeasureTool {
    /// Every tool in toolbar order.
    pub const ALL: [MeasureTool; 3] = [MeasureTool::Distance, MeasureTool::Perimeter, MeasureTool::Area];

    /// The stable name used in automation results.
    pub fn as_str(self) -> &'static str {
        match self {
            MeasureTool::Distance => "distance",
            MeasureTool::Perimeter => "perimeter",
            MeasureTool::Area => "area",
        }
    }

    /// The engine measurement kind.
    pub fn kind(self) -> Kind {
        match self {
            MeasureTool::Distance => Kind::Distance,
            MeasureTool::Perimeter => Kind::Perimeter,
            MeasureTool::Area => Kind::Area,
        }
    }

    /// The toolbar label.
    pub fn label(self) -> &'static str {
        match self {
            MeasureTool::Distance => "Distance",
            MeasureTool::Perimeter => "Perimeter",
            MeasureTool::Area => "Area",
        }
    }
}

/// A measurement being placed, in page view-space points.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    doc: DocId,
    page: usize,
    points: Vec<[f32; 2]>,
    scale: Scale,
    look: usize,
}

/// The snapped pointer position on a page, in page view-space points.
#[derive(Clone, Debug, PartialEq)]
struct Hover {
    doc: DocId,
    page: usize,
    point: [f32; 2],
    snap: Option<measure::snap::SnapKind>,
}

#[derive(Clone, Copy)]
struct Ui {
    tool: Signal<MeasureTool>,
    draft: Signal<Option<Draft>>,
    hover: Signal<Option<Hover>>,
    unit: Signal<String>,
    snap_enabled: Signal<bool>,
    snap_endpoints: Signal<bool>,
    snap_midpoints: Signal<bool>,
    snap_intersections: Signal<bool>,
    snap_paths: Signal<bool>,
    error: Signal<String>,
    label: Signal<String>,
    tick: Signal<u64>,
    scale_open: Signal<bool>,
    /// The page the scale dialog is about.
    scale_of: Signal<Option<(Doc, usize)>>,
    scale_page_distance: Signal<String>,
    scale_page_unit: Signal<String>,
    scale_real_distance: Signal<String>,
    scale_unit: Signal<String>,
    scale_precision: Signal<String>,
    scale_name: Signal<String>,
    scale_error: Signal<String>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// Snap geometry per (document, page, look), read in the background once per state.
    static SNAPS: RefCell<HashMap<(DocId, usize, usize), SnapState>> = RefCell::new(HashMap::new());
}

enum SnapState {
    Loading,
    Ready(Box<Result<measure::snap::Geometry, String>>),
}

/// Creates the measurement signals and records the workspace. Call once in the app's root setup.
pub fn init_with_workspace(ws: Workspace) {
    let unit = persisted_with(
        "measure_unit",
        "in".to_string(),
        |u| u.clone(),
        |u: String| Some(if per_point(&u).is_some() { u } else { "in".to_string() }),
    );
    let ui = Ui {
        tool: signal(MeasureTool::Distance),
        draft: signal(None),
        hover: signal(None),
        unit,
        snap_enabled: persisted("measure_snap_enabled", true),
        snap_endpoints: persisted("measure_snap_endpoints", true),
        snap_midpoints: persisted("measure_snap_midpoints", true),
        snap_intersections: persisted("measure_snap_intersections", true),
        snap_paths: persisted("measure_snap_paths", true),
        error: signal(String::new()),
        label: signal(String::new()),
        tick: signal(0u64),
        scale_open: signal(false),
        scale_of: signal(None),
        scale_page_distance: signal("1".to_string()),
        scale_page_unit: signal("mm".to_string()),
        scale_real_distance: signal("50".to_string()),
        scale_unit: signal("mm".to_string()),
        scale_precision: signal("2".to_string()),
        scale_name: signal("Drawing scale".to_string()),
        scale_error: signal(String::new()),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    doc::close_with_document(
        ws,
        move || ui.scale_of.get_untracked().map(|(doc, _)| doc.id),
        move || {
            ui.scale_open.set(false);
            ui.scale_of.set(None);
        },
    );
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("measure::init was not called"))
}

/// Read by the page view so draft, hover and snap completions repaint it.
pub fn paint_tick() {
    if let Some(ui) = try_ui() {
        let _ = ui.draft.get();
        let _ = ui.hover.get();
        let _ = ui.tick.get();
    }
}

/// Clears any draft or hover when another page tool is chosen.
pub fn leave_tool() {
    if let Some(ui) = try_ui() {
        untrack(|| {
            ui.draft.set(None);
            ui.hover.set(None);
            ui.error.set(String::new());
        });
    }
}

/// Drops a closed document's snap cache.
pub fn forget(doc: DocId) {
    SNAPS.with(|s| s.borrow_mut().retain(|(id, _, _), _| *id != doc));
    if let Some(ui) = try_ui()
        && ui.draft.get_untracked().is_some_and(|d| d.doc == doc)
    {
        untrack(|| {
            ui.draft.set(None);
            ui.hover.set(None);
        });
    }
}

/// Units offered in the measuring toolbar, with units per PDF point.
const UNITS: &[&str] = &["in", "mm", "cm", "pt", "m"];

/// How many of `unit` make one PDF point.
fn per_point(unit: &str) -> Option<f64> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "pt" => Some(1.0),
        "in" => Some(1.0 / 72.0),
        "mm" => Some(25.4 / 72.0),
        "cm" => Some(2.54 / 72.0),
        "m" => Some(0.0254 / 72.0),
        "ft" => Some(1.0 / 864.0),
        "yd" => Some(1.0 / 2592.0),
        _ => None,
    }
}

fn unit_label(_doc: &Doc) -> String {
    let Some(ui) = try_ui() else { return "in".to_string() };
    let unit = ui.unit.get_untracked();
    if per_point(&unit).is_some() { unit } else { "in".to_string() }
}

/// The page scale the current unit measures with, read once per command.
fn scale_for_point(doc: Doc, page: usize, user_point: Point, unit: Option<&str>) -> Result<Scale, String> {
    let chosen = match unit {
        Some(u) => u.trim().to_string(),
        None => unit_label(&doc),
    };
    let per =
        per_point(&chosen).ok_or_else(|| format!("unknown unit `{chosen}` (use in, mm, cm, pt or m)"))?;
    with_document(doc.id, |d| d.measurement_scale_or(page, user_point, per, &chosen))
        .ok_or_else(|| "The document is no longer open".to_string())?
        .map_err(|e| e.to_string())
}

fn scale_options(ui: Ui) -> measure::snap::SnapOptions {
    measure::snap::SnapOptions {
        endpoints: ui.snap_endpoints.get_untracked(),
        midpoints: ui.snap_midpoints.get_untracked(),
        intersections: ui.snap_intersections.get_untracked(),
        paths: ui.snap_paths.get_untracked(),
    }
}

/// Ensures the snapping geometry of `page` is cached or being read. Returns `true`
/// when a finished result is at hand.
fn ensure_snaps(doc: Doc, page: usize) -> bool {
    let key = (doc.id, page, doc.look.get_untracked());
    let cached = SNAPS.with(|s| match s.borrow().get(&key) {
        Some(SnapState::Ready(_)) => Some(true),
        Some(SnapState::Loading) => Some(false),
        None => None,
    });
    if let Some(ready) = cached {
        return ready;
    }
    if SNAPS.with(|s| s.borrow().len() >= 64) {
        // Keep the cache bounded; old document states are dropped together.
        SNAPS.with(|s| {
            let mut cache = s.borrow_mut();
            let keep = cache.iter().next().map(|(k, _)| *k);
            if let Some(keep) = keep {
                cache.retain(|k, _| *k == key || *k == keep);
            }
        });
    }
    SNAPS.with(|s| s.borrow_mut().insert(key, SnapState::Loading));
    let Some(tick) = try_ui().map(|u| u.tick) else { return false };
    let source = doc::working_source(doc.id);
    spawn_local(async move {
        let result = spawn_background(async move {
            let Some((bytes, password)) = source else {
                return Err("the document is no longer open".to_string());
            };
            pdfcraft_engine::guard(move || {
                let mut session = crate::doc::worker_session();
                let id = session
                    .open("measure-snap.pdf".to_string(), None, bytes, password.as_deref())
                    .map_err(|e| format!("Couldn't read the document for snapping: {e}"))?;
                let doc_ref = session.get(id).ok_or_else(|| "The document closed".to_string())?;
                doc_ref.measurement_paths(page)
            })
            .unwrap_or_else(|m| Err(format!("the snapping read stopped unexpectedly ({m})")))
        })
        .await;
        SNAPS.with(|s| {
            if let Some(slot) = s.borrow_mut().get_mut(&key)
                && matches!(slot, SnapState::Loading)
            {
                *slot = SnapState::Ready(Box::new(result));
            }
        });
        tick.update(|n| *n = n.wrapping_add(1));
    })
    .detach();
    false
}

enum SnapLookup {
    Loading,
    Point { point: [f32; 2], kind: Option<measure::snap::SnapKind>, note: Option<String> },
}

/// Snaps a page view-space point to the drawing using the cached geometry.
fn lookup_snap(doc: Doc, info: &PageInfo, page: usize, view_pt: [f32; 2], zoom: f32, ui: Ui) -> SnapLookup {
    if !ui.snap_enabled.get_untracked() {
        return SnapLookup::Point { point: view_pt, kind: None, note: None };
    }
    if !ensure_snaps(doc, page) {
        return SnapLookup::Loading;
    }
    let key = (doc.id, page, doc.look.get_untracked());
    SNAPS.with(|s| {
        let cache = s.borrow();
        let Some(SnapState::Ready(result)) = cache.get(&key) else { return SnapLookup::Loading };
        let geometry = match result.as_ref() {
            Ok(geometry) => geometry,
            Err(why) => {
                return SnapLookup::Point { point: view_pt, kind: None, note: Some(why.clone()) };
            }
        };
        let [ux, uy] = info.view_to_user_f64(f64::from(view_pt[0]), f64::from(view_pt[1]));
        let at = [ux, uy];
        let tolerance_view = (SENSITIVITY / zoom.max(0.001)).clamp(0.01, 10_000.0);
        let [tx, ty] = info.view_to_user_f64(f64::from(view_pt[0] + tolerance_view), f64::from(view_pt[1]));
        let tolerance = measure::distance(at, [tx, ty]);
        let options = scale_options(ui);
        let mut note = None;
        if geometry.truncated {
            note =
                Some("This drawing exceeds the snapping limit; only the first paths are used.".to_string());
        } else if geometry.unreadable > 0 {
            note = Some("Some page content couldn't be read; snapping uses the rest.".to_string());
        }
        if options.intersections && geometry.intersection_limited(at, tolerance) {
            note = Some(
                "This area has too many overlapping paths; intersection snapping is limited.".to_string(),
            );
        }
        match geometry.snap(at, tolerance, options) {
            Ok(Some(hit)) => {
                let [vx, vy] = info.user_to_view(hit.point[0] as f32, hit.point[1] as f32);
                SnapLookup::Point { point: [vx, vy], kind: Some(hit.kind), note }
            }
            Ok(None) => SnapLookup::Point { point: view_pt, kind: None, note },
            Err(e) => SnapLookup::Point { point: view_pt, kind: None, note: Some(e.to_string()) },
        }
    })
}

/// Snap sensitivity in screen pixels.
const SENSITIVITY: f32 = 8.0;

/// Updates the pointer hover on the active measure tool, snapping from cache only.
pub fn pointer_move(doc: Doc, layout: &Layout, pages: &[PageInfo], content_x: f32, content_y: f32) {
    let Some(ui) = try_ui() else { return };
    if view::tool() != Tool::Measure {
        if ui.hover.get_untracked().is_some() {
            untrack(|| ui.hover.set(None));
        }
        return;
    }
    let Some(page) = viewer::page_at_point_fast(layout, content_x, content_y) else {
        if ui.hover.get_untracked().is_some() {
            untrack(|| ui.hover.set(None));
        }
        return;
    };
    let Some(info) = pages.get(page) else { return };
    let Some(view_pt) = crate::annot::content_to_view_point(layout, page, info, content_x, content_y) else {
        return;
    };
    let view_pt = [view_pt[0].clamp(0.0, info.width), view_pt[1].clamp(0.0, info.height)];
    let (point, snap) = match lookup_snap(doc, info, page, view_pt, layout.zoom, ui) {
        SnapLookup::Loading => (view_pt, None),
        SnapLookup::Point { point, kind, note } => {
            let next_error = note.unwrap_or_default();
            if ui.error.get_untracked() != next_error {
                untrack(|| ui.error.set(next_error));
            }
            (point, kind)
        }
    };
    let next = Hover { doc: doc.id, page, point, snap };
    if ui.hover.with_untracked(|h| h.as_ref() != Some(&next)) {
        untrack(|| ui.hover.set(Some(next)));
    }
}

/// Places a vertex on a page, finishing a shape when it is complete.
pub fn pointer_click(
    doc: Doc,
    layout: &Layout,
    pages: &[PageInfo],
    content_x: f32,
    content_y: f32,
    click_count: usize,
) -> Result<(), String> {
    let ui = ui();
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let Some(page) = viewer::page_at_point_fast(layout, content_x, content_y) else { return Ok(()) };
    let Some(info) = pages.get(page) else { return Ok(()) };
    let Some(raw_pt) = crate::annot::content_to_view_point(layout, page, info, content_x, content_y) else {
        return Ok(());
    };
    let raw_pt = [raw_pt[0].clamp(0.0, info.width), raw_pt[1].clamp(0.0, info.height)];
    let (point, snap, note) = match lookup_snap(doc, info, page, raw_pt, layout.zoom, ui) {
        SnapLookup::Loading => {
            untrack(|| ui.error.set("Reading the drawing for snapping…".to_string()));
            return Ok(());
        }
        SnapLookup::Point { point, kind, note } => (point, kind, note),
    };
    untrack(|| ui.error.set(note.unwrap_or_default()));
    let tool = ui.tool.get_untracked();
    let mut draft = ui.draft.get_untracked();
    if draft.as_ref().is_some_and(|d| d.doc != doc.id || d.page != page || d.look != doc.look.get_untracked())
    {
        draft = None;
    }
    if draft.is_none() {
        let [ux, uy] = info.view_to_user_f64(f64::from(point[0]), f64::from(point[1]));
        let scale = scale_for_point(doc, page, [ux, uy], None)?;
        let new = Draft { doc: doc.id, page, points: vec![point], scale, look: doc.look.get_untracked() };
        untrack(|| {
            ui.draft.set(Some(new));
            ui.hover.set(Some(Hover { doc: doc.id, page, point, snap }));
        });
        // A distance finishes on its second click; one point is not complete yet.
        return Ok(());
    }
    let Some(mut draft) = draft else { return Ok(()) };
    if click_count >= 2 && matches!(tool, MeasureTool::Perimeter | MeasureTool::Area) {
        untrack(|| ui.draft.set(Some(draft)));
        return finish_draft(doc);
    }
    if tool == MeasureTool::Area && draft.points.len() >= 3 {
        let first = draft.points[0];
        let close_px = 10.0 / layout.zoom.max(0.001);
        if measure::distance(
            [f64::from(first[0]), f64::from(first[1])],
            [f64::from(point[0]), f64::from(point[1])],
        ) <= f64::from(close_px)
        {
            untrack(|| ui.draft.set(Some(draft)));
            return finish_draft(doc);
        }
    }
    let repeat = draft.points.last().is_some_and(|last| {
        measure::distance(
            [f64::from(last[0]), f64::from(last[1])],
            [f64::from(point[0]), f64::from(point[1])],
        ) < 1e-4
    });
    if !repeat && draft.points.len() < measure::MAX_POINTS {
        draft.points.push(point);
    }
    draft.look = doc.look.get_untracked();
    untrack(|| {
        ui.draft.set(Some(draft.clone()));
        ui.hover.set(Some(Hover { doc: doc.id, page, point, snap }));
    });
    if tool == MeasureTool::Distance && draft.points.len() >= 2 {
        return finish_draft(doc);
    }
    Ok(())
}

/// Removes the last vertex of the draft, if any.
pub fn undo_vertex() -> bool {
    let Some(ui) = try_ui() else { return false };
    let mut draft = ui.draft.get_untracked();
    let Some(draft) = draft.as_mut() else { return false };
    let removed = draft.points.pop().is_some();
    if draft.points.is_empty() {
        untrack(|| ui.draft.set(None));
    } else {
        let next = draft.clone();
        untrack(|| ui.draft.set(Some(next)));
    }
    removed
}

/// Cancels the current draft.
pub fn cancel_draft() {
    if let Some(ui) = try_ui() {
        untrack(|| {
            ui.draft.set(None);
            ui.hover.set(None);
            ui.error.set(String::new());
        });
    }
}

/// Finishes the current draft, committing one measurement edit.
pub fn finish_draft(doc: Doc) -> Result<(), String> {
    let ui = ui();
    let Some(draft) = ui.draft.get_untracked() else { return Ok(()) };
    if draft.doc != doc.id {
        return Ok(());
    }
    if draft.look != doc.look.get_untracked() {
        cancel_draft();
        return Err("The page changed in the meantime: measure again".to_string());
    }
    let tool = ui.tool.get_untracked();
    let minimum = if tool == MeasureTool::Area { 3 } else { 2 };
    if draft.points.len() < minimum {
        return Err(format!("This measurement needs at least {minimum} points"));
    }
    let pages = doc.pages.get_untracked();
    let info = pages.get(draft.page).ok_or_else(|| "The page no longer exists".to_string())?;
    let points: Vec<Point> =
        draft.points.iter().map(|p| info.view_to_user_f64(f64::from(p[0]), f64::from(p[1]))).collect();
    let label = ui.label.get_untracked().trim().to_string();
    let measurement = NewMeasurement {
        page: draft.page,
        kind: tool.kind(),
        points: points.clone(),
        scale: draft.scale.clone(),
        style: Style { color: [0.0, 0.47, 0.84], ..Style::default() },
        label: label.clone(),
        author: crate::annot::author(),
    };
    let reading = measure::reading(tool.kind(), &points, &draft.scale).map_err(|e| e.to_string())?;
    doc.apply(Edit::AddMeasurement(measurement))?;
    untrack(|| {
        ui.draft.set(None);
        ui.hover.set(None);
        ui.error.set(String::new());
        ui.label.set(String::new());
    });
    toast::success(format!("Added measurement: {}", reading.label));
    Ok(())
}

/// Reads a live value for a page's draft points plus an optional next point.
fn live_reading(info: &PageInfo, points: &[[f32; 2]], scale: &Scale, kind: Kind) -> Option<Reading> {
    let user_points: Vec<Point> =
        points.iter().map(|p| info.view_to_user_f64(f64::from(p[0]), f64::from(p[1]))).collect();
    measure::reading(kind, &user_points, scale).ok()
}

/// The page view points of the current draft with the hover point appended.
fn draft_points_with_hover(ui: Ui, doc: Doc, page: usize) -> Option<(Draft, Vec<[f32; 2]>)> {
    let draft = ui.draft.get_untracked()?;
    if draft.page != page || draft.look != doc.look.get_untracked() {
        return None;
    }
    let mut points = draft.points.clone();
    if let Some(hover) = ui.hover.get_untracked()
        && hover.doc == draft.doc
        && hover.page == draft.page
        && points.last().is_none_or(|last| {
            measure::distance(
                [f64::from(last[0]), f64::from(last[1])],
                [f64::from(hover.point[0]), f64::from(hover.point[1])],
            ) > 1e-4
        })
    {
        points.push(hover.point);
    }
    Some((draft, points))
}

/// Paints the draft geometry, vertices and live reading on a page canvas.
#[allow(clippy::too_many_arguments)]
pub fn paint_overlay(
    window: &mut Window,
    cx: &mut ripplet::gpui::App,
    doc: Doc,
    page: usize,
    page_bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    info: &PageInfo,
    accent: Hsla,
) {
    let Some(ui) = try_ui() else { return };
    let draft = ui.draft.get_untracked();
    let hover = ui.hover.get_untracked();
    let ox = f32::from(page_bounds.origin.x);
    let oy = f32::from(page_bounds.origin.y);
    let to_screen = |p: [f32; 2]| -> (f32, f32) {
        let (rx, ry) = viewer::rotate_point(p[0], p[1], info.width, info.height, rotation);
        (ox + rx * zoom, oy + ry * zoom)
    };
    if let Some(draft) = draft
        && draft.doc == doc.id
        && draft.page == page
        && draft.look == doc.look.get_untracked()
        && !draft.points.is_empty()
    {
        let mut points: Vec<[f32; 2]> = draft.points.clone();
        let hover_here = hover.as_ref().filter(|h| h.doc == doc.id && h.page == page).map(|h| h.point);
        let preview = hover_here.filter(|p| {
            points.last().is_none_or(|last| {
                measure::distance(
                    [f64::from(last[0]), f64::from(last[1])],
                    [f64::from(p[0]), f64::from(p[1])],
                ) > 1e-4
            })
        });
        if let Some(preview) = preview {
            points.push(preview);
        }
        let screen_points: Vec<(f32, f32)> = points.iter().map(|p| to_screen(*p)).collect();
        if screen_points.len() >= 2 {
            let mut path = PathBuilder::stroke(px(1.75));
            path.move_to(point(px(screen_points[0].0), px(screen_points[0].1)));
            for &(x, y) in screen_points.iter().skip(1) {
                path.line_to(point(px(x), px(y)));
            }
            let kind = ui.tool.get_untracked().kind();
            if kind == Kind::Area && screen_points.len() >= 3 {
                let (fx, fy) = screen_points[0];
                path.line_to(point(px(fx), px(fy)));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, accent);
            }
        }
        let r = 3.5f32;
        for &(x, y) in &screen_points {
            let b = Bounds::new(point(px(x - r), px(y - r)), size(px(r * 2.), px(r * 2.)));
            window.paint_quad(fill(b, accent));
        }
        // Live readout near the last placed/preview point.
        if let Some(reading) = live_reading(info, &points, &draft.scale, ui.tool.get_untracked().kind()) {
            let text = reading.label;
            if let Some(&(ax, ay)) = screen_points.last() {
                paint_label(window, cx, &text, ax + 12.0, ay + 12.0, accent);
            }
        }
    }
    // Snap marker and its kind name at the pointer.
    if let Some(hover) = hover
        && hover.doc == doc.id
        && hover.page == page
        && view::tool() == Tool::Measure
        && let Some(kind) = hover.snap
    {
        let (x, y) = to_screen(hover.point);
        let r = 6.0f32;
        let b = Bounds::new(point(px(x - r), px(y - r)), size(px(r * 2.), px(r * 2.)));
        window.paint_quad(fill(b, Hsla { a: 0.0, ..accent }).border_widths(px(1.5)).border_color(accent));
        let name = match kind {
            measure::snap::SnapKind::Endpoint => "Endpoint",
            measure::snap::SnapKind::Midpoint => "Midpoint",
            measure::snap::SnapKind::Intersection => "Intersection",
            measure::snap::SnapKind::Path => "Path",
        };
        paint_label(window, cx, name, x + 9.0, y - 18.0, accent);
    }
}

/// Paints a small rounded label plate with text at a canvas point.
fn paint_label(window: &mut Window, cx: &mut ripplet::gpui::App, text: &str, x: f32, y: f32, color: Hsla) {
    if text.is_empty() {
        return;
    }
    let size_px = 11.0f32;
    let line_height = px(size_px * 1.35);
    let line = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(size_px),
        &[TextRun {
            len: text.len(),
            font: Font::default(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
        None,
    );
    let w = f32::from(line.width()) + 10.0;
    let h = f32::from(line_height) + 4.0;
    let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let plate = Hsla { h: 0.0, s: 0.0, l: 0.08, a: 0.88 };
    window.paint_quad(fill(bounds, plate).border_widths(px(1.)).border_color(Hsla { a: 0.5, ..color }));
    let _ = line.paint(point(px(x + 5.0), px(y + 2.0)), line_height, TextAlign::Left, None, window, cx);
}

// ===========================================================================
// Toolbar
// ===========================================================================

/// The Measure toolbar shown above the page view while measuring.
pub fn toolbar(doc: Doc) -> Component {
    component_props(doc, |doc_signal| {
        let page_scale = signal(None::<Scale>);
        effect(move || {
            let doc = doc_signal.get();
            let _ = doc.current.get();
            let _ = doc.look.get();
            let ui = ui();
            let _ = ui.unit.get();
            let page = doc.current.get_untracked();
            let unit = unit_label(&doc);
            let per = per_point(&unit).unwrap_or(1.0 / 72.0);
            // The page's visible corner: a cropped page doesn't begin at 0, 0.
            let corner = page_info(doc, page).map_or([0.0, 0.0], |info| info.view_to_user_f64(0.0, 0.0));
            let scale = with_document(doc.id, |d| d.measurement_scale_or(page, corner, per, &unit))
                .and_then(|r| r.ok());
            untrack(|| {
                if page_scale.get_untracked() != scale {
                    page_scale.set(scale);
                }
            });
            if ui.snap_enabled.get_untracked() {
                let _ = ensure_snaps(doc, page);
            }
        });
        move |_, _| {
            let doc = doc_signal.get();
            let t = use_theme();
            let ui = ui();
            let draft = ui.draft.get();
            let hover = ui.hover.get();
            let error = ui.error.get();
            let snap_on = ui.snap_enabled.get();
            let tool = ui.tool.get();
            let page_scale = page_scale.get();
            let _ = ui.tick.get();
            let page = doc.current.get();
            let scale_text =
                page_scale.as_ref().map(|s| s.ratio.clone()).unwrap_or_else(|| "1 in = 1 in".to_string());
            let reading_text = draft.as_ref().filter(|d| d.doc == doc.id).and_then(|d| {
                let pages = doc.pages.get_untracked();
                let info = pages.get(d.page)?;
                let (_, points) = draft_points_with_hover(ui, doc, d.page)?;
                let reading = live_reading(info, &points, &d.scale, tool.kind())?;
                Some(format!(
                    "{}  ·  X {:.2}  Y {:.2}  ·  {:.1}°",
                    reading.label, reading.delta_x, reading.delta_y, reading.angle
                ))
            });
            let snap_status = hover.as_ref().and_then(|h| h.snap).map(|k| match k {
                measure::snap::SnapKind::Endpoint => "Snap: endpoint",
                measure::snap::SnapKind::Midpoint => "Snap: midpoint",
                measure::snap::SnapKind::Intersection => "Snap: intersection",
                measure::snap::SnapKind::Path => "Snap: path",
            });
            let unit_options: Vec<(String, SharedString)> =
                UNITS.iter().map(|u| ((*u).to_string(), SharedString::from(*u))).collect();
            div()
                .id("measure-toolbar")
                .debug_selector(|| "measure-toolbar".into())
                .flex_none()
                .flex()
                .flex_col()
                .px_2()
                .bg(t.surface)
                .mx(px(12.))
                .mb_1()
                .rounded(px(16.))
                .border_1()
                .border_color(t.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .h(px(crate::view::TOOL_ROW_HEIGHT))
                        .flex_none()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_1()
                                .text_color(t.accent)
                                .text_size(t.scaled(12.))
                                .child(icon(Icon::Ruler))
                                .child("Measure"),
                        )
                        .child(segmented(
                            "measure-tool-kind",
                            ui.tool,
                            MeasureTool::ALL.map(|m| (m, m.label())),
                        ))
                        .child(div().w(px(1.)).h(px(18.)).bg(t.border))
                        .child(div().w(px(70.)).child(select("measure-unit", ui.unit, unit_options)))
                        .child(checkbox("measure-snap", ui.snap_enabled, "Snap").text_size(t.scaled(12.)))
                        .when(snap_on, |d| {
                            d.child(
                                checkbox("measure-snap-endpoints", ui.snap_endpoints, "Ends")
                                    .text_size(t.scaled(11.)),
                            )
                            .child(
                                checkbox("measure-snap-midpoints", ui.snap_midpoints, "Mids")
                                    .text_size(t.scaled(11.)),
                            )
                            .child(
                                checkbox("measure-snap-intersections", ui.snap_intersections, "Cross")
                                    .text_size(t.scaled(11.)),
                            )
                            .child(
                                checkbox("measure-snap-paths", ui.snap_paths, "Paths")
                                    .text_size(t.scaled(11.)),
                            )
                        })
                        .child(div().flex_1())
                        .when(draft.is_some(), |d| {
                            d.child(
                                button("measure-undo-vertex", "Undo point", Variant::Ghost)
                                    .text_size(t.scaled(12.))
                                    .on_click(|_, _, _| {
                                        crate::measure::undo_vertex();
                                    }),
                            )
                            .child(
                                button("measure-finish", "Finish", Variant::Primary)
                                    .text_size(t.scaled(12.))
                                    .on_click(move |_, _, _| {
                                        if let Err(e) = crate::measure::finish_draft(doc) {
                                            toast::error(e);
                                        }
                                    }),
                            )
                        })
                        .child(
                            button("measure-cancel", "Cancel", Variant::Ghost)
                                .text_size(t.scaled(12.))
                                .on_click(|_, _, _| crate::measure::cancel_draft()),
                        )
                        .child(
                            button("measure-scale", "Scale…", Variant::Ghost)
                                .text_size(t.scaled(12.))
                                .on_click(|_, _, _| command::trigger("measure.scale", Args::new())),
                        )
                        .child(
                            button("measure-export", "Export CSV…", Variant::Ghost)
                                .text_size(t.scaled(12.))
                                .on_click(|_, _, _| command::trigger("measure.export", Args::new())),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_size(t.scaled(11.))
                        .text_color(t.muted)
                        .when_some(reading_text, |d, reading| {
                            d.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(4.))
                                    .bg(t.accent.opacity(0.14))
                                    .text_color(t.text)
                                    .child(reading),
                            )
                        })
                        .when_some(snap_status, |d, snap| d.child(div().child(snap)))
                        .when(!error.is_empty(), |d| d.child(div().text_color(t.danger).child(error)))
                        .when(draft.is_none(), |d| {
                            d.child(div().child(format!(
                                "Click a page to place the first point  ·  scale: {scale_text}  ·  page {}",
                                page + 1
                            )))
                        })
                        .child(
                            div().w(px(150.)).child(
                                text_input(ui.label)
                                    .key("measure-label-input")
                                    .text_size(t.scaled(11.))
                                    .placeholder("Label (optional)"),
                            ),
                        ),
                )
        }
    })
    .key(("measure-toolbar", doc.id.0 as usize))
}

/// Makes `tool` active (used by the commands).
fn set_tool(doc: Doc, tool: MeasureTool) -> CommandResult {
    let ui = ui();
    cancel_draft();
    crate::annot::cancel_draft();
    untrack(|| {
        ui.tool.set(tool);
        ui.error.set(String::new());
    });
    view::set_tool(Tool::Measure);
    let mut value = view::json(Some(doc));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("measure_tool".into(), json!(tool.as_str()));
        obj.insert("snap".into(), json!(ui.snap_enabled.get_untracked()));
    }
    Ok(value)
}

// ===========================================================================
// Commands
// ===========================================================================

fn parse_point_value(value: &Value, what: &str) -> Result<[f64; 2], String> {
    let items = value.as_array().ok_or_else(|| format!("{what} must be [x, y]"))?;
    if items.len() != 2 {
        return Err(format!("{what} must be [x, y]"));
    }
    let x = items[0].as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))?;
    let y = items[1].as_f64().ok_or_else(|| format!("{what} coordinates must be numbers"))?;
    if !x.is_finite() || !y.is_finite() || x.abs() > 1e9 || y.abs() > 1e9 {
        return Err(format!("{what} coordinates must be finite and within 1e9 points"));
    }
    Ok([x, y])
}

fn parse_points(args: &Args) -> Result<Option<Vec<[f64; 2]>>, String> {
    let Some(value) = args.opt::<Value>("points")? else { return Ok(None) };
    let items = value.as_array().ok_or_else(|| "points must be an array of [x, y] pairs".to_string())?;
    if items.len() > measure::MAX_POINTS {
        return Err("at most 2048 measurement vertices are allowed".to_string());
    }
    let mut points = Vec::with_capacity(items.len());
    for item in items {
        points.push(parse_point_value(item, "measurement point")?);
    }
    Ok(Some(points))
}

fn resolve_optional_page(doc: Doc, args: &Args, default_current: bool) -> Result<Option<usize>, String> {
    let pages = doc.pages.get_untracked();
    if pages.is_empty() {
        return Err("The document has no pages".to_string());
    }
    if let Some(spec) = args.opt::<Value>("page")? {
        return Ok(Some(doc::resolve_page(&pages, doc.current.get_untracked(), &spec)?));
    }
    Ok(default_current.then(|| doc.current.get_untracked().min(pages.len() - 1)))
}

fn page_info(doc: Doc, page: usize) -> Result<PageInfo, String> {
    doc.pages.get_untracked().get(page).cloned().ok_or_else(|| "The page no longer exists".to_string())
}

/// Converts page view-space points to PDF user space using the page geometry.
fn view_points_to_user(info: &PageInfo, points: &[[f64; 2]]) -> Vec<Point> {
    points.iter().map(|p| info.view_to_user_f64(p[0], p[1])).collect()
}

fn reading_json(doc: Doc, page: usize, mut reading: Reading) -> Result<Value, String> {
    // Circle centre/radius are reported in the same display points as the input points.
    if let Some(circle) = reading.circle.as_mut() {
        let info = page_info(doc, page)?;
        let origin = info.user_to_view_f64(0.0, 0.0);
        let unit = info.user_to_view_f64(1.0, 0.0);
        let factor = measure::distance(origin, unit);
        let centre = info.user_to_view_f64(circle.center[0], circle.center[1]);
        circle.center = centre;
        circle.radius *= factor;
        circle.residual *= factor;
    }
    Ok(json!(reading))
}

fn add_measurement_command(doc: Doc, args: &Args, tool: MeasureTool) -> CommandResult {
    let Some(raw_points) = parse_points(args)? else {
        return set_tool(doc, tool);
    };
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let page =
        resolve_optional_page(doc, args, true)?.ok_or_else(|| "The document has no pages".to_string())?;
    let info = page_info(doc, page)?;
    let points = view_points_to_user(&info, &raw_points);
    let at = points.first().copied().ok_or_else(|| "measurement needs points".to_string())?;
    let unit = args.opt::<String>("unit")?;
    let scale = scale_for_point(doc, page, at, unit.as_deref())?;
    let label = args.opt::<String>("label")?.unwrap_or_default();
    let author = args.opt::<String>("author")?.unwrap_or_else(crate::annot::author);
    let kind = match args.opt::<String>("type")? {
        Some(name) => Kind::from_name(&name)
            .ok_or_else(|| "type must be distance, perimeter, area, angle, radius or diameter".to_string())?,
        None => tool.kind(),
    };
    let reading = measure::reading(kind, &points, &scale).map_err(|e| e.to_string())?;
    doc.apply(Edit::AddMeasurement(NewMeasurement {
        page,
        kind,
        points: points.clone(),
        scale: scale.clone(),
        style: Style { color: [0.0, 0.47, 0.84], ..Style::default() },
        label,
        author,
    }))?;
    let listing = with_document(doc.id, |d| d.measurements().ok()).flatten();
    let index = listing
        .and_then(|l| l.measurements.into_iter().rev().find(|m| m.page == page && m.reading.kind == kind))
        .map(|m| m.index + 1);
    Ok(json!({
        "page": page + 1,
        "kind": kind.name(),
        "index": index,
        "points": raw_points,
        "reading": reading,
        "scale": scale,
        "label": reading.label,
        "undo": doc.undo.get_untracked(),
    }))
}

fn parse_real_distance(args: &Args, unit_arg: Option<&str>) -> Result<(Option<f64>, String), String> {
    let unit = unit_arg.unwrap_or("in");
    let distance = args.opt::<Value>("distance")?;
    let Some(distance) = distance else { return Ok((None, unit.to_string())) };
    if let Some(value) = distance.as_f64() {
        if !value.is_finite() || value <= 0.0 {
            return Err("distance must be a finite, positive length".to_string());
        }
        return Ok((Some(value), unit.to_string()));
    }
    let text = distance.as_str().ok_or_else(|| "distance must be a number or a length string".to_string())?;
    let typed = measure::length::parse_length(text).map_err(|e| e.to_string())?;
    match (typed.unit.map(|u| u.label()), unit_arg) {
        (Some(named), Some(given)) if !named.eq_ignore_ascii_case(given.trim()) => {
            Err(format!("distance {text:?} is in {named} but unit is {given}; pass one or make them agree"))
        }
        (Some(named), _) => Ok((Some(typed.value), named.to_string())),
        (None, _) => Ok((Some(typed.value), unit.to_string())),
    }
}

fn scale_result_json(scale: &Scale, page: usize, viewport: bool, name: Option<&str>) -> Value {
    json!({
        "page": page + 1,
        "scale": scale,
        "ratio": scale.ratio,
        "unit": scale.unit,
        "area_unit": scale.area_unit,
        "viewport": viewport,
        "name": name,
    })
}

fn apply_scale(
    doc: Doc,
    page: usize,
    rect_view: [f64; 4],
    name: &str,
    scale: &Scale,
) -> Result<Value, String> {
    let info = page_info(doc, page)?;
    let [x0, y0, x1, y1] = rect_view;
    let a = info.view_to_user_f64(x0.min(x1), y0.min(y1));
    let b = info.view_to_user_f64(x0.max(x1), y0.max(y1));
    let bbox = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
    doc.apply(Edit::SetMeasurementScale { page, bbox, name: name.to_string(), scale: scale.clone() })?;
    Ok(scale_result_json(scale, page, true, Some(name)))
}

fn scale_command(doc: Doc, args: &Args) -> CommandResult {
    let page =
        resolve_optional_page(doc, args, true)?.ok_or_else(|| "The document has no pages".to_string())?;
    let info = page_info(doc, page)?;
    let precision = match args.opt::<i64>("precision")? {
        None => 2u8,
        Some(p @ 0..=6) => p as u8,
        Some(_) => return Err("precision must be between 0 and 6".to_string()),
    };
    let unit_arg = args.opt::<String>("unit")?;
    let (real, unit) = parse_real_distance(args, unit_arg.as_deref())?;
    let has_points = args.opt::<Value>("points")?.is_some();
    let has_units_per_point = args.opt::<f64>("units_per_point")?.is_some();
    let has_page_distance = args.opt::<f64>("page_distance")?.is_some();
    if [has_points, has_units_per_point, has_page_distance].iter().filter(|b| **b).count() > 1 {
        return Err("pass one of calibration points, units_per_point or page_distance".to_string());
    }
    if args.opt::<String>("page_unit")?.is_some() && !has_page_distance {
        return Err("page_unit is the unit of page_distance; pass page_distance too".to_string());
    }
    let scale = if has_points {
        let raw = parse_points(args)?.unwrap_or_default();
        let [from, to] = raw.as_slice() else {
            return Err("scale calibration needs exactly two points".to_string());
        };
        let length = real.ok_or_else(|| "calibration needs a real-world distance".to_string())?;
        let a = info.view_to_user_f64(from[0], from[1]);
        let b = info.view_to_user_f64(to[0], to[1]);
        let raw_scale = Scale::calibrate(a, b, length, &unit, precision).map_err(|e| e.to_string())?;
        let per_point = raw_scale.x / user_unit(doc, page);
        raw_scale.worded_per_point(per_point).map_err(|e| e.to_string())?
    } else if let Some(page_distance) = args.opt::<f64>("page_distance")? {
        if !page_distance.is_finite() || page_distance <= 0.0 {
            return Err("page_distance must be finite and positive".to_string());
        }
        let page_unit = match args.opt::<String>("page_unit")? {
            Some(u) => {
                PageUnit::from_label(&u).ok_or_else(|| "page_unit must be pt, in, mm or cm".to_string())?
            }
            None => PageUnit::from_label(&unit).ok_or_else(|| {
                "pass page_unit (pt, in, mm or cm) when unit is not one of them".to_string()
            })?,
        };
        let length = real.ok_or_else(|| "a scale ratio needs the real-world distance".to_string())?;
        let from = info.view_to_user_f64(0.0, 0.0);
        let to = info.view_to_user_f64(1.0, 0.0);
        Scale::ratio(from, to, page_distance, page_unit, length, &unit, precision)
            .map_err(|e| e.to_string())?
    } else if let Some(factor) = args.opt::<f64>("units_per_point")? {
        if !factor.is_finite() || factor <= 0.0 {
            return Err("units_per_point must be finite and positive".to_string());
        }
        let from = info.view_to_user_f64(0.0, 0.0);
        let to = info.view_to_user_f64(1.0, 0.0);
        Scale::calibrate(from, to, factor, &unit, precision)
            .and_then(|s| s.worded_per_point(factor))
            .map_err(|e| e.to_string())?
    } else {
        // Read the scale at a point.
        let at = match args.opt::<Value>("at")? {
            Some(value) => {
                let p = parse_point_value(&value, "at")?;
                info.view_to_user_f64(p[0], p[1])
            }
            None => info.view_to_user_f64(0.0, 0.0),
        };
        let chosen = unit_arg.unwrap_or_else(|| unit_label(&doc));
        let per = per_point(&chosen).ok_or_else(|| format!("unknown unit `{chosen}`"))?;
        let scale = with_document(doc.id, |d| d.measurement_scale_or(page, at, per, &chosen))
            .ok_or_else(|| "The document is no longer open".to_string())?
            .map_err(|e| e.to_string())?;
        return Ok(scale_result_json(&scale, page, false, None));
    };
    if let Some(reason) = doc.read_only.get_untracked() {
        return Err(reason);
    }
    let rect = match args.opt::<Value>("rect")? {
        Some(value) => {
            let items = value.as_array().ok_or_else(|| "rect must be [x0, y0, x1, y1]".to_string())?;
            if items.len() != 4 {
                return Err("rect must be [x0, y0, x1, y1]".to_string());
            }
            let mut rect = [0f64; 4];
            for (i, item) in items.iter().enumerate() {
                rect[i] = item.as_f64().ok_or_else(|| "rect coordinates must be numbers".to_string())?;
            }
            rect
        }
        None => [0.0, 0.0, f64::from(info.width), f64::from(info.height)],
    };
    let name = args.opt::<String>("name")?.unwrap_or_else(|| "Drawing scale".to_string());
    apply_scale(doc, page, rect, &name, &scale)
}

/// How many points one unit of the page's own is: 1 on nearly every page.
pub fn user_unit(doc: Doc, page: usize) -> f64 {
    with_document(doc.id, |d| d.page_user_unit(page)).unwrap_or(1.0)
}

fn info_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    if let Some(raw_points) = parse_points(args)? {
        let page =
            resolve_optional_page(doc, args, true)?.ok_or_else(|| "The document has no pages".to_string())?;
        let info = page_info(doc, page)?;
        let kind = match args.opt::<String>("type")? {
            Some(name) => Kind::from_name(&name).ok_or_else(|| {
                "type must be distance, perimeter, area, angle, radius or diameter".to_string()
            })?,
            None => Kind::Distance,
        };
        let points = view_points_to_user(&info, &raw_points);
        let at = points.first().copied().ok_or_else(|| "measurement needs points".to_string())?;
        let unit = args.opt::<String>("unit")?;
        let scale = scale_for_point(doc, page, at, unit.as_deref())?;
        let reading = measure::reading(kind, &points, &scale).map_err(|e| e.to_string())?;
        return Ok(json!({
            "page": page + 1,
            "reading": reading_json(doc, page, reading)?,
            "scale": scale,
        }));
    }
    // Saved measurements: list off the UI thread, since a 1000-page document may hold many.
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let name = doc.name.get_untracked();
    let selected_page = resolve_optional_page(doc, args, false)?;
    let current_pages = doc.pages.get_untracked();
    let selected_info = selected_page.and_then(|p| current_pages.get(p).cloned());
    let slot: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Reading measurements…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name.clone(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let doc_ref = session.get(id).ok_or_else(|| "The document closed".to_string())?;
            let all = doc_ref.measurements()?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.8);
            let mut list = Vec::new();
            for m in all.measurements.iter().filter(|m| selected_page.is_none_or(|p| m.page == p)) {
                let mut reading = m.reading.clone();
                if let Some(circle) = reading.circle.as_mut()
                    && let Some(info) = current_pages.get(m.page)
                {
                    let origin = info.user_to_view_f64(0.0, 0.0);
                    let unit = info.user_to_view_f64(1.0, 0.0);
                    let factor = measure::distance(origin, unit);
                    let centre = info.user_to_view_f64(circle.center[0], circle.center[1]);
                    circle.center = centre;
                    circle.radius *= factor;
                    circle.residual *= factor;
                }
                let mut value = serde_json::to_value(m).map_err(|e| e.to_string())?;
                value["reading"] = serde_json::to_value(&reading).map_err(|e| e.to_string())?;
                value["page"] = json!(m.page + 1);
                value["index"] = json!(m.index + 1);
                let points = m
                    .points
                    .iter()
                    .map(|p| doc_ref.measurement_to_view(m.page, *p).map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>, _>>()?;
                value["points"] = json!(points);
                list.push(value);
            }
            let unsupported: Vec<Value> = all
                .unsupported
                .iter()
                .filter(|u| selected_page.is_none_or(|p| u.page == p))
                .map(|u| json!({"page": u.page + 1, "index": u.index + 1, "reason": u.reason}))
                .collect();
            let mut out = json!({
                "count": list.len(),
                "measurements": list,
                "unsupported": unsupported,
                "truncated": all.truncated,
            });
            if let Some(p) = selected_page {
                out["page"] = json!(p + 1);
            }
            let _ = selected_info;
            ctx.progress(1.0);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let out = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or(Value::Null);
            if !command::from_automation() {
                let count = out.get("count").and_then(Value::as_u64).unwrap_or(0);
                toast::info(format!(
                    "{count} saved {}",
                    if count == 1 { "measurement" } else { "measurements" }
                ));
            }
            Ok(out)
        },
    )
}

fn snap_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let page =
        resolve_optional_page(doc, args, true)?.ok_or_else(|| "The document has no pages".to_string())?;
    let Some(at_value) = args.opt::<Value>("at")? else {
        if command::from_automation() {
            return Err("missing argument `at`: [x, y] in page points".to_string());
        }
        let ui = ui();
        untrack(|| ui.snap_enabled.set(true));
        let result = set_tool(doc, ui.tool.get_untracked())?;
        toast::info("Snap to content is on in the Measure toolbar");
        return Ok(result);
    };
    let at = parse_point_value(&at_value, "at")?;
    let tolerance = args.opt::<f64>("tolerance")?.unwrap_or(6.0);
    if !tolerance.is_finite() || !(0.0..=10_000.0).contains(&tolerance) {
        return Err("tolerance must be finite, 0 or more, and no more than 10000 points".to_string());
    }
    let options = measure::snap::SnapOptions {
        endpoints: args.opt::<bool>("endpoints")?.unwrap_or(true),
        midpoints: args.opt::<bool>("midpoints")?.unwrap_or(true),
        intersections: args.opt::<bool>("intersections")?.unwrap_or(true),
        paths: args.opt::<bool>("paths")?.unwrap_or(true),
    };
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let name = doc.name.get_untracked();
    let info = page_info(doc, page)?;
    let slot: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Snapping to content…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name.clone(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let doc_ref = session.get(id).ok_or_else(|| "The document closed".to_string())?;
            let [ux, uy] = info.view_to_user_f64(at[0], at[1]);
            let geometry = doc_ref.measurement_paths(page).map_err(|e| e.to_string())?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.7);
            let [tx, ty] = info.view_to_user_f64(at[0] + tolerance, at[1]);
            let tolerance_user = measure::distance([ux, uy], [tx, ty]);
            let intersection_limited =
                options.intersections && geometry.intersection_limited([ux, uy], tolerance_user);
            let hit = geometry.snap([ux, uy], tolerance_user, options).map_err(|e| e.to_string())?;
            let snap = hit.map(|hit| {
                let [vx, vy] = info.user_to_view(hit.point[0] as f32, hit.point[1] as f32);
                json!({
                    "point": [vx, vy],
                    "kind": hit.kind,
                    "distance": measure::distance(at, [f64::from(vx), f64::from(vy)]),
                })
            });
            let out = json!({
                "page": page + 1,
                "at": at,
                "snap": snap,
                "truncated": geometry.truncated,
                "unreadable": geometry.unreadable,
                "intersection_limited": intersection_limited,
                "segments": geometry.segment_count(),
            });
            ctx.progress(1.0);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            Ok(slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or(Value::Null))
        },
    )
}

fn export_command(ws: Workspace, args: &Args) -> CommandResult {
    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
    let Some(out) = args.opt::<String>("out")? else {
        if command::from_automation() {
            return Err("missing argument `out`: the CSV file to write".to_string());
        }
        let dir = doc
            .path
            .get_untracked()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let stem = std::path::Path::new(&doc.name.get_untracked())
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("measurements")
            .to_string();
        let name = format!("{stem}-measurements.csv");
        spawn_local(async move {
            if let Some(path) = crate::doc::ask_save(doc, dir, &name).await
                && let Err(error) = start_export(ws, doc, path)
            {
                ripplet::toast::error(error);
            }
        })
        .detach();
        return Ok(json!({"prompted": true}));
    };
    start_export(ws, doc, PathBuf::from(out))
}

/// Writes the measurements of `doc`, which need not be in front any more.
fn start_export(ws: Workspace, doc: Doc, out: PathBuf) -> CommandResult {
    let Some((bytes, password)) = doc::working_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let name = doc.name.get_untracked();
    let slot: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        "Exporting measurements as CSV…",
        move |ctx| {
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.1);
            let mut session = crate::doc::worker_session();
            let id = session
                .open(name.clone(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let doc_ref = session.get(id).ok_or_else(|| "The document closed".to_string())?;
            let all = doc_ref.measurements()?;
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.7);
            let csv = measure::csv(&all.measurements);
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Couldn't create {}: {e}", parent.display()))?;
            }
            doc::write_atomically(&out, csv.as_bytes())?;
            ctx.progress(1.0);
            let value = json!({
                "path": out.display().to_string(),
                "count": all.measurements.len(),
                "unsupported": all.unsupported.len(),
                "truncated": all.truncated,
                "bytes": csv.len(),
            });
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
            Ok(Outcome::toast(
                format!("Exported {} measurements to {}", all.measurements.len(), out.display()),
                json!({}),
            ))
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            Ok(slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or(Value::Null))
        },
    )
}

/// Registers the measurement commands.
pub fn register_commands(ws: Workspace) {
    for (id, label, tool, desc) in [
        (
            "measure.distance",
            "Measure distance",
            MeasureTool::Distance,
            "Click two points on a page to measure their distance, or pass page and points [x,y] from automation",
        ),
        (
            "measure.perimeter",
            "Measure perimeter",
            MeasureTool::Perimeter,
            "Click points on a page and finish with Enter, a double click or Finish to measure a connected line, or pass page and points from automation",
        ),
        (
            "measure.area",
            "Measure area",
            MeasureTool::Area,
            "Click points on a page to measure a polygon's area; double-click, press Enter or click the first point to close it, or pass page and points from automation",
        ),
    ] {
        command::register(
            Command::new(id, label)
                .category("Measure")
                .description(desc)
                .param(
                    Param::json("page", "Page number from 1 or label (defaults to the shown page)")
                        .optional(),
                )
                .param(
                    Param::json(
                        "points",
                        "Measurement vertices [[x, y], …] in page points (top-left origin)",
                    )
                    .optional(),
                )
                .param(
                    Param::string(
                        "unit",
                        "Display unit when the page has no drawing scale: in, mm, cm, pt or m",
                    )
                    .optional(),
                )
                .param(Param::string("label", "A label for the measurement").optional())
                .param(Param::string("author", "The measurement's author").optional())
                .param(
                    Param::string(
                        "type",
                        "Alias/override kind: distance, perimeter, area, angle, radius or diameter",
                    )
                    .optional(),
                )
                .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
                .run_with(move |args| {
                    let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                    add_measurement_command(doc, args, tool)
                }),
        );
    }
    command::register(
        Command::new("measure.scale", "Set measurement scale")
            .category("Measure")
            .description(
                "Read the drawing scale at a point, or add a rectangular viewport from a ratio (page_distance page_unit on the page = distance in unit), units_per_point or two calibration points",
            )
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("at", "Point [x, y] in page points at which to read the current scale").optional())
            .param(Param::json("rect", "Viewport [x0, y0, x1, y1] in page points (defaults to the whole page)").optional())
            .param(Param::string("name", "Viewport name (default Drawing scale)").optional())
            .param(Param::string("unit", "Real-world unit: in, mm, cm, pt, m, ft, yd").optional())
            .param(Param::json("precision", "Decimal places, 0 to 6 (default 2)").optional())
            .param(Param::json("units_per_point", "Scale: real-world units per page point").optional())
            .param(Param::json("page_distance", "Page side of a ratio, in page_unit").optional())
            .param(Param::string("page_unit", "Unit of page_distance: pt, in, mm or cm").optional())
            .param(Param::json("points", "Calibration points [[x, y], [x, y]] in page points").optional())
            .param(Param::json("distance", "Real-world calibration distance: a number in unit or a length string like 55 5/8\"").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                let has_args = args.opt::<Value>("at")?.is_some()
                    || args.opt::<Value>("points")?.is_some()
                    || args.opt::<f64>("units_per_point")?.is_some()
                    || args.opt::<f64>("page_distance")?.is_some()
                    || args.opt::<Value>("distance")?.is_some()
                    || args.opt::<Value>("rect")?.is_some()
                    || args.opt::<Value>("page")?.is_some();
                if !has_args && !command::from_automation() {
                    open_scale_dialog(doc);
                    return Ok(json!({"prompted": true}));
                }
                scale_command(doc, args)
            }),
    );
    command::register(
        Command::new("measure.info", "Measurement information")
            .category("Measure")
            .description(
                "Calculate a live reading (distance, perimeter, area, angle, radius or diameter) from page and points, or list every saved measurement with its value and scale",
            )
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("points", "Points [[x, y], …] in page points for a live reading").optional())
            .param(Param::string("type", "distance, perimeter, area, angle, radius or diameter").optional())
            .param(Param::string("unit", "Display unit when the page has no drawing scale").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| info_command(ws, args)),
    );
    command::register(
        Command::new("measure.snap", "Measurement snapping")
            .category("Measure")
            .description(
                "Snap a point on a page to vector paths, endpoints, midpoints or intersections, reporting the snapped point and kind",
            )
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::json("at", "Point [x, y] in page points to snap"))
            .param(Param::json("tolerance", "Snap tolerance in page points (default 6)").optional())
            .param(Param::boolean("endpoints", "Snap to endpoints (default true)").optional())
            .param(Param::boolean("midpoints", "Snap to midpoints (default true)").optional())
            .param(Param::boolean("intersections", "Snap to intersections (default true)").optional())
            .param(Param::boolean("paths", "Snap to the nearest point on paths (default true)").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| snap_command(ws, args)),
    );
    command::register(
        Command::new("measure.export", "Export measurements as CSV")
            .category("Measure")
            .description(
                "Write saved measurement values, labels, authors and scale ratios as spreadsheet-safe CSV",
            )
            .param(Param::string("out", "The CSV file to write").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| export_command(ws, args)),
    );
}

// ===========================================================================
// Scale dialog
// ===========================================================================

fn open_scale_dialog(doc: Doc) {
    let ui = ui();
    untrack(|| {
        ui.scale_error.set(String::new());
        ui.scale_of.set(Some((doc, doc.current.get_untracked())));
        ui.scale_open.set(true);
    });
}

/// The app-wide measurement scale modal.
pub fn dialog() -> AnyElement {
    let Some(ui) = try_ui() else { return div().into_any_element() };
    crate::view::dialog(ui.scale_open, "Set Measurement Scale", move || scale_dialog_body(ui))
        .into_any_element()
}

fn scale_dialog_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.scale_error.get();
    let options: Vec<(String, SharedString)> =
        PageUnit::ALL.iter().map(|u| (u.label().to_string(), SharedString::from(u.label()))).collect();
    div()
        .w(px(460.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child("One page length equals a real-world length, for example 1 mm = 50 mm at 1:50. New measurements on this page use the scale; existing ones keep theirs."),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().w(px(56.)).child(
                        text_input(ui.scale_page_distance)
                            .key("measure-scale-page-distance")
                            .text_size(t.scaled(13.))
                            .placeholder("1"),
                    ),
                )
                .child(div().w(px(160.)).flex_none().child(select("measure-scale-page-unit", ui.scale_page_unit, options)))
                .child(div().text_size(t.scaled(13.)).text_color(t.muted).child("on the page ="))
                .child(
                    div().w(px(64.)).child(
                        text_input(ui.scale_real_distance)
                            .key("measure-scale-real-distance")
                            .text_size(t.scaled(13.))
                            .placeholder("50"),
                    ),
                )
                .child(
                    div().w(px(64.)).child(
                        text_input(ui.scale_unit)
                            .key("measure-scale-unit")
                            .text_size(t.scaled(13.))
                            .placeholder("mm"),
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Decimals"))
                .child(
                    div().w(px(60.)).child(
                        text_input(ui.scale_precision)
                            .key("measure-scale-precision")
                            .text_size(t.scaled(13.))
                            .placeholder("2"),
                    ),
                )
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child("Name"))
                .child(div().flex_1().child(
                    text_input(ui.scale_name)
                        .key("measure-scale-name")
                        .text_size(t.scaled(13.))
                        .placeholder("Drawing scale"),
                )),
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
                    button("measure-scale-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.scale_open.set(false)),
                )
                .child(button("measure-scale-apply", "Apply Scale", Variant::Primary).on_click(move |_, _, _| {
                    apply_scale_fields(ui);
                })),
        )
}

/// Applies the scale fields in the dialog to the page it was opened for.
fn apply_scale_fields(ui: Ui) {
    let Some((doc, page)) = ui.scale_of.get_untracked() else {
        ui.scale_error.set("No document is open".to_string());
        return;
    };
    let Ok(info) = page_info(doc, page) else {
        ui.scale_error.set("The document has no pages".to_string());
        return;
    };
    let parse_pos = |signal: Signal<String>, what: &str| -> Result<f64, String> {
        let text = signal.get_untracked();
        // "1,000" is a thousand to some and one to others.
        if text.trim().rsplit_once(',').is_some_and(|(_, d)| d.len() == 3 && !text.contains('.')) {
            return Err(format!(
                "{what}: write {} or use a point for decimals",
                text.trim().replace(',', "")
            ));
        }
        let value =
            text.trim().replace(',', ".").parse::<f64>().map_err(|_| format!("{what} must be a number"))?;
        if !value.is_finite() || value <= 0.0 {
            return Err(format!("{what} must be greater than zero"));
        }
        Ok(value)
    };
    let result = (|| -> Result<(), String> {
        let page_distance = parse_pos(ui.scale_page_distance, "Page length")?;
        let real = parse_pos(ui.scale_real_distance, "Real distance")?;
        let unit = ui.scale_unit.get_untracked().trim().to_string();
        if unit.is_empty() {
            return Err("Unit is required".to_string());
        }
        let page_unit = PageUnit::from_label(&ui.scale_page_unit.get_untracked())
            .ok_or_else(|| "Page unit must be pt, in, mm or cm".to_string())?;
        let precision = ui
            .scale_precision
            .get_untracked()
            .trim()
            .parse::<u8>()
            .map_err(|_| "Decimals must be a whole number from 0 to 6".to_string())?;
        if precision > 6 {
            return Err("Decimals must be a whole number from 0 to 6".to_string());
        }
        if let Some(reason) = doc.read_only.get_untracked() {
            return Err(reason);
        }
        let from = info.view_to_user_f64(0.0, 0.0);
        let to = info.view_to_user_f64(1.0, 0.0);
        let scale = Scale::ratio(from, to, page_distance, page_unit, real, &unit, precision)
            .map_err(|e| e.to_string())?;
        let name = ui.scale_name.get_untracked().trim().to_string();
        let name = if name.is_empty() { "Drawing scale".to_string() } else { name };
        apply_scale(doc, page, [0.0, 0.0, f64::from(info.width), f64::from(info.height)], &name, &scale)?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            untrack(|| {
                ui.scale_open.set(false);
                ui.scale_error.set(String::new());
            });
            toast::success("Measurement scale applied");
        }
        Err(e) => ui.scale_error.set(e),
    }
}

// The scale dialog needs the workspace; keep it in a thread-local set by init.
thread_local! {
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}
