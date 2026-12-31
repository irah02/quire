//! Find and Replace, and Advanced Search across the PDF files of a folder.
//!
//! Replace uses the engine's paragraph-aware planner (`Document::plan_replace`)
//! on the document's working bytes in a worker thread, chunked page by page so
//! it reports progress and can be cancelled; the resulting edits are applied
//! on the UI thread as one undoable `Edit::Batch`. Advanced Search scans every
//! PDF in a folder off the UI thread, lists matches with context and opens the
//! chosen file at the matching page.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pdfcraft_engine::Edit;
use pdfcraft_engine::find_replace::{Replace, Replacement, Which};
use pdfcraft_render::{PageRenderer, RenderRequest, RequestKind};
use ripplet::command::{self, Command, CommandResult, Param};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{self, Doc, Workspace};
use crate::jobs::{self, CANCELLED, Outcome};
use crate::view::use_theme;

/// How many pages of Replace planning run per progress step.
const REPLACE_CHUNK: usize = 20;
/// The most files Advanced Search reads in one run.
const MAX_SEARCH_FILES: usize = 1000;
/// How many matches Advanced Search returns at most (the limit can lower it).
const MAX_SEARCH_MATCHES: usize = 2000;
/// Glyphs of context shown on each side of an Advanced Search match.
const CONTEXT_GLYPHS: usize = 40;

#[derive(Clone, Debug, PartialEq)]
struct SearchHit {
    path: String,
    name: String,
    page: usize,
    label: String,
    text: String,
    before: String,
    after: String,
    rects: Vec<[f32; 4]>,
}

impl SearchHit {
    fn json(&self) -> Value {
        json!({
            "file": self.path,
            "name": self.name,
            "page": self.page + 1,
            "label": self.label,
            "text": self.text,
            "before": self.before,
            "after": self.after,
            "rects": self.rects,
        })
    }
}

struct SearchWork {
    hits: Vec<SearchHit>,
    files: usize,
    errors: Vec<String>,
}

#[derive(Clone, Copy)]
struct Ui {
    /// Replace dialog.
    rep_open: Signal<bool>,
    rep_find: Signal<String>,
    rep_with: Signal<String>,
    rep_case: Signal<bool>,
    rep_whole: Signal<bool>,
    rep_all: Signal<bool>,
    rep_range: Signal<String>,
    rep_error: Signal<String>,
    /// Advanced Search dialog.
    adv_open: Signal<bool>,
    adv_query: Signal<String>,
    adv_folder: Signal<String>,
    adv_case: Signal<bool>,
    adv_whole: Signal<bool>,
    adv_recursive: Signal<bool>,
    adv_status: Signal<String>,
    adv_error: Signal<String>,
    adv_results: Signal<Arc<Vec<SearchHit>>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static WORKSPACE: RefCell<Option<Workspace>> = const { RefCell::new(None) };
}

/// Creates the replace and advanced-search state. Call once in app setup.
pub fn init(ws: Workspace) {
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(ws));
    let ui = Ui {
        rep_open: signal(false),
        rep_find: signal(String::new()),
        rep_with: signal(String::new()),
        rep_case: signal(false),
        rep_whole: signal(false),
        rep_all: signal(true),
        rep_range: signal(String::new()),
        rep_error: signal(String::new()),
        adv_open: signal(false),
        adv_query: signal(String::new()),
        adv_folder: signal(String::new()),
        adv_case: signal(false),
        adv_whole: signal(false),
        adv_recursive: signal(true),
        adv_status: signal(String::new()),
        adv_error: signal(String::new()),
        adv_results: signal(Arc::new(Vec::new())),
    };
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
}

fn ui() -> Ui {
    UI.with(|slot| slot.borrow().expect("search::init was not called"))
}

fn try_ui() -> Option<Ui> {
    UI.with(|slot| *slot.borrow())
}

fn ensure_editable(doc: Doc) -> Result<(), String> {
    match doc.read_only.get_untracked() {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

// ===========================================================================
// Replace
// ===========================================================================

#[derive(Clone)]
struct ReplaceRequest {
    find: String,
    with: String,
    case_sensitive: bool,
    whole_words: bool,
    all: bool,
    pages: Option<Vec<usize>>,
}

fn parse_page_request(doc: Doc, args: &Args) -> Result<Option<Vec<usize>>, String> {
    let pages = doc.pages.get_untracked();
    if let Some(value) = args.opt::<Value>("pages")? {
        return Ok(Some(doc::parse_page_selection(&pages, doc.current.get_untracked(), &value)?));
    }
    if let Some(range) = args.opt::<String>("range")?
        && !range.trim().is_empty()
    {
        return Ok(Some(doc::parse_page_range_text(&pages, &range)?));
    }
    Ok(None)
}

fn skipped_json(plan: &Replacement) -> Value {
    let mut map = serde_json::Map::new();
    for (why, count) in &plan.skipped {
        map.insert(why.key().to_string(), json!(count));
    }
    Value::Object(map)
}

/// How many matches were left alone, and why: "3 skipped: the font can't draw it".
fn skipped_words(plan: &Replacement) -> String {
    let whys: Vec<String> = plan
        .skipped
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(why, n)| format!("{n} skipped: {}", why.wording()))
        .collect();
    whys.join("; ")
}

fn start_replace(ws: Workspace, doc: Doc, request: ReplaceRequest) -> CommandResult {
    ensure_editable(doc)?;
    if request.find.trim().is_empty() {
        return Err("Type the text to find".to_string());
    }
    let pages_count = doc.page_count();
    if pages_count == 0 {
        return Err("The document has no pages".to_string());
    }
    let pages: Vec<usize> = request
        .pages
        .clone()
        .unwrap_or_else(|| (0..pages_count).collect())
        .into_iter()
        .filter(|p| *p < pages_count)
        .collect();
    if pages.is_empty() {
        return Err("Select at least one page".to_string());
    }
    let (bytes, password) =
        doc::working_source(doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
    let source = bytes.clone();
    let query = Replace {
        find: request.find.clone(),
        with: request.with.clone(),
        case_sensitive: request.case_sensitive,
        whole_words: request.whole_words,
    };
    let all = request.all;
    let slot: Arc<Mutex<Option<Replacement>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    jobs::run(
        if all { "Replacing text…" } else { "Replacing match…" },
        move |ctx| {
            let mut session = crate::doc::worker_session();
            let id = session
                .open("replace.pdf".to_string(), None, bytes, password.as_deref())
                .map_err(|e| format!("Couldn't read the document: {e}"))?;
            let doc_ref = session.get(id).ok_or_else(|| "The document closed".to_string())?;
            let plan = if all {
                let chunks: Vec<Vec<usize>> = pages.chunks(REPLACE_CHUNK).map(|c| c.to_vec()).collect();
                let total = chunks.len().max(1);
                let mut combined = Replacement::default();
                let mut edits = Vec::new();
                for (index, chunk) in chunks.iter().enumerate() {
                    if ctx.cancelled() {
                        return Err(CANCELLED.to_string());
                    }
                    ctx.progress(index as f32 / total as f32);
                    let part =
                        doc_ref.plan_replace(chunk, &query, Which::All, None).map_err(|e| e.to_string())?;
                    combined.replaced = combined.replaced.saturating_add(part.replaced);
                    combined.pages.extend(part.pages);
                    for (why, count) in part.skipped {
                        *combined.skipped.entry(why).or_insert(0) += count;
                    }
                    for refusal in part.refusals {
                        if combined.refusals.len() < 10 {
                            combined.refusals.push(refusal);
                        }
                    }
                    if let Some(edit) = part.edit {
                        match edit {
                            Edit::Batch { edits: inner, .. } => edits.extend(inner),
                            other => edits.push(other),
                        }
                    }
                }
                combined.pages.sort_unstable();
                combined.pages.dedup();
                combined.edit = if edits.is_empty() {
                    None
                } else {
                    Some(Edit::Batch { label: "Replace all".to_string(), edits })
                };
                combined
            } else {
                let total = pages.len().max(1);
                let (render_bytes, config) = {
                    let d = session.get(id).ok_or_else(|| "The document closed".to_string())?;
                    let config =
                        session.render_config(id).ok_or_else(|| "Couldn't prepare rendering".to_string())?;
                    (d.bytes.clone(), config)
                };
                let mut renderer = PageRenderer::new(render_bytes, config);
                let mut found = None;
                for (index, &page) in pages.iter().enumerate() {
                    if ctx.cancelled() {
                        return Err(CANCELLED.to_string());
                    }
                    ctx.progress(index as f32 / total as f32);
                    let rendered = renderer.render(RenderRequest {
                        page,
                        kind: RequestKind::Text,
                        scale: 1.0,
                        ..Default::default()
                    });
                    let Some(text) = rendered.text else { continue };
                    let ranges =
                        text.find_opts_limited(&query.find, query.case_sensitive, query.whole_words, 1);
                    if let Some(range) = ranges.into_iter().next() {
                        if let Some([start, end]) = pdfcraft_engine::find_replace::match_ends(&text, &range) {
                            found = Some((page, start, end));
                        }
                        break;
                    }
                }
                match found {
                    Some((page, start, end)) => doc_ref
                        .plan_replace(&[page], &query, Which::At { page, start, end }, None)
                        .map_err(|e| e.to_string())?,
                    None => Replacement::default(),
                }
            };
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.99);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) = Some(plan);
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            let _ = jobs::finish(ws, result)?;
            let plan = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let applied = plan.edit.is_some();
            if let Some(edit) = plan.edit.clone() {
                doc::ensure_unchanged(doc.id, &source)?;
                doc.apply(edit)?;
            }
            let skipped = plan.skipped_total();
            let pages: Vec<usize> = plan.pages.iter().map(|p| p + 1).collect();
            let value = json!({
                "replaced": plan.replaced,
                "skipped": skipped,
                "skipped_by": skipped_json(&plan),
                "pages": pages,
                "refusals": plan.refusals,
                "applied": applied,
                "changed": applied,
            });
            if plan.replaced > 0 {
                toast::success(format!(
                    "Replaced {} match(es) on {} page(s){}",
                    plan.replaced,
                    plan.pages.len(),
                    if skipped > 0 { format!("; {}", skipped_words(&plan)) } else { String::new() }
                ));
            } else if skipped > 0 {
                toast::info(format!("Nothing replaced; {}", skipped_words(&plan)));
            } else {
                toast::info("No matches to replace");
            }
            Ok(value)
        },
    )
}

fn open_replace_dialog(doc: Doc) {
    let ui = ui();
    let selected = crate::find::query_text();
    batch(|| {
        untrack(|| {
            ui.rep_find.set(selected);
            ui.rep_with.set(String::new());
            ui.rep_case.set(false);
            ui.rep_whole.set(false);
            ui.rep_all.set(true);
            ui.rep_range.set(String::new());
            ui.rep_error.set(String::new());
            let _ = doc;
            ui.rep_open.set(true);
        });
    });
}

fn apply_replace_dialog(ui: Ui) {
    let Some(ws) = WORKSPACE.with(|slot| *slot.borrow()) else {
        ui.rep_open.set(false);
        return;
    };
    let Some(doc) = ws.doc() else {
        ui.rep_error.set("No document is open".to_string());
        return;
    };
    let pages = match ui.rep_range.get_untracked() {
        range if range.trim().is_empty() => None,
        range => match doc::parse_page_range_text(&doc.pages.get_untracked(), &range) {
            Ok(pages) => Some(pages),
            Err(error) => {
                ui.rep_error.set(error);
                return;
            }
        },
    };
    let request = ReplaceRequest {
        find: ui.rep_find.get_untracked(),
        with: ui.rep_with.get_untracked(),
        case_sensitive: ui.rep_case.get_untracked(),
        whole_words: ui.rep_whole.get_untracked(),
        all: ui.rep_all.get_untracked(),
        pages,
    };
    match start_replace(ws, doc, request) {
        Ok(_) => {
            ui.rep_open.set(false);
        }
        Err(error) => ui.rep_error.set(error),
    }
}

// ===========================================================================
// Advanced Search
// ===========================================================================

/// Collects PDF files in `folder` (or the single file when `folder` is a PDF).
fn collect_pdfs(folder: &Path, recursive: bool, stop: &dyn Fn() -> bool) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let meta = std::fs::metadata(folder).map_err(|e| format!("Couldn't read {}: {e}", folder.display()))?;
    if meta.is_file() {
        if folder.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
            out.push(folder.to_path_buf());
        }
        return Ok(out);
    }
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let mut stack = vec![(folder.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if stop() {
            return Err(CANCELLED.to_string());
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths {
            if out.len() >= MAX_SEARCH_FILES {
                return Ok(out);
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let Ok(kind) = std::fs::symlink_metadata(&path) else { continue };
            if kind.is_dir() {
                if recursive && depth < 32 && !name.starts_with('.') {
                    stack.push((path, depth + 1));
                }
            } else if kind.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How many results the dialog lists.
const SHOWN: usize = 500;

#[derive(Clone)]
struct AdvRequest {
    query: String,
    folder: String,
    case_sensitive: bool,
    whole_words: bool,
    recursive: bool,
    limit: usize,
    open_index: Option<usize>,
}

fn start_advanced_search(ws: Workspace, request: AdvRequest) -> CommandResult {
    let AdvRequest { query, folder, case_sensitive, whole_words, recursive, limit, open_index } = request;
    if query.trim().is_empty() {
        return Err("Type what to search for".to_string());
    }
    if folder.trim().is_empty() {
        return Err("Choose a folder to search".to_string());
    }
    let folder_path = PathBuf::from(folder.trim());
    let ui = ui();
    let query_work = query.clone();
    let limit = limit.clamp(1, MAX_SEARCH_MATCHES);
    let folder_display = folder_path.display().to_string();
    let slot: Arc<Mutex<Option<SearchWork>>> = Arc::new(Mutex::new(None));
    let slot_work = slot.clone();
    let slot_finish = slot.clone();
    let folder_for_status = folder_display.clone();
    let interactive = !command::from_automation();
    batch(|| {
        untrack(|| {
            ui.adv_status.set("Searching…".to_string());
            ui.adv_error.set(String::new());
            ui.adv_results.set(Arc::new(Vec::new()));
            if interactive {
                ui.adv_query.set(query.clone());
                ui.adv_folder.set(folder.clone());
                ui.adv_open.set(true);
            }
        });
    });
    jobs::run(
        "Searching PDFs…",
        move |ctx| {
            // Here, as walking through a large or remote folder takes long.
            let files = collect_pdfs(&folder_path, recursive, &|| ctx.cancelled())?;
            if files.is_empty() {
                return Err(format!("No PDF files were found in {}", folder_path.display()));
            }
            let total_files = files.len().max(1);
            let mut hits = Vec::new();
            let mut errors = Vec::new();
            let mut files_searched = 0usize;
            'files: for (file_index, path) in files.iter().enumerate() {
                if ctx.cancelled() {
                    return Err(CANCELLED.to_string());
                }
                ctx.progress(file_index as f32 / total_files as f32);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let bytes = match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        errors.push(format!("{name}: {error}"));
                        continue;
                    }
                };
                let mut session = crate::doc::worker_session();
                let id =
                    match session.open(name.clone(), Some(path.display().to_string()), Arc::new(bytes), None)
                    {
                        Ok(id) => id,
                        Err(error) => {
                            errors.push(format!("{name}: {error}"));
                            continue;
                        }
                    };
                files_searched += 1;
                let (render_bytes, config, pages) = {
                    let Some(doc) = session.get(id) else { continue };
                    let Some(config) = session.render_config(id) else {
                        errors.push(format!("{name}: couldn't prepare rendering"));
                        continue;
                    };
                    (doc.bytes.clone(), config, doc.info.pages.clone())
                };
                let total_pages = pages.len().max(1);
                let mut renderer = PageRenderer::new(render_bytes, config);
                for page in 0..pages.len() {
                    if ctx.cancelled() {
                        return Err(CANCELLED.to_string());
                    }
                    ctx.progress(
                        (file_index as f32 + (page as f32 / total_pages as f32)) / total_files as f32 * 0.96,
                    );
                    let rendered = renderer.render(RenderRequest {
                        page,
                        kind: RequestKind::Text,
                        scale: 1.0,
                        ..Default::default()
                    });
                    let Some(text) = rendered.text else { continue };
                    let ranges = text.find_opts(&query_work, case_sensitive, whole_words);
                    for range in ranges {
                        if hits.len() >= limit {
                            break 'files;
                        }
                        let start = range.start;
                        let end = range.end;
                        let count = text.glyphs.len();
                        let before =
                            flatten(&text.text_of(start.saturating_sub(CONTEXT_GLYPHS)..start.min(count)));
                        let hit = flatten(&text.text_of(start.min(count)..end.min(count)));
                        let after = flatten(
                            &text.text_of(end.min(count)..end.saturating_add(CONTEXT_GLYPHS).min(count)),
                        );
                        hits.push(SearchHit {
                            path: path.display().to_string(),
                            name: name.clone(),
                            page,
                            label: pages.get(page).map(|p| p.label.clone()).unwrap_or_default(),
                            text: hit,
                            before,
                            after,
                            rects: text.line_rects(range),
                        });
                    }
                }
            }
            if ctx.cancelled() {
                return Err(CANCELLED.to_string());
            }
            ctx.progress(0.99);
            *slot_work.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(SearchWork { hits, files: files_searched, errors });
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            if let Err(error) = jobs::finish(ws, result) {
                if let Some(ui) = try_ui() {
                    ui.adv_status.set(String::new());
                    ui.adv_error.set(error.clone());
                }
                return Err(error);
            }
            let work = slot_finish.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or(SearchWork {
                hits: Vec::new(),
                files: 0,
                errors: Vec::new(),
            });
            let count = work.hits.len();
            let matches: Vec<Value> = work.hits.iter().map(SearchHit::json).collect();
            let mut value = json!({
                "query": query,
                "folder": folder_for_status,
                "files_searched": work.files,
                "count": count,
                "matches": matches,
                "errors": work.errors,
            });
            if let Some(index) = open_index
                && let Some(hit) = work.hits.get(index)
            {
                match open_hit(ws, hit) {
                    Ok(opened) => {
                        if let Some(map) = value.as_object_mut() {
                            map.insert("opened".into(), opened);
                        }
                    }
                    Err(error) => {
                        if let Some(map) = value.as_object_mut() {
                            map.insert("open_error".into(), json!(error));
                        }
                    }
                }
            }
            if let Some(ui) = try_ui() {
                let files = |n: usize| if n == 1 { "1 file".to_string() } else { format!("{n} files") };
                let mut status = match count {
                    0 => format!("No matches in {}", files(work.files)),
                    1 => format!("1 match in {}", files(work.files)),
                    _ => format!("{count} matches in {}", files(work.files)),
                };
                if count >= limit {
                    status.push_str(". The search stopped there: there may be more");
                } else if work.files + work.errors.len() >= MAX_SEARCH_FILES {
                    status.push_str(&format!(". Only the first {MAX_SEARCH_FILES} files were read"));
                }
                if count > SHOWN {
                    status.push_str(&format!(". The first {SHOWN} are shown"));
                }
                if !work.errors.is_empty() {
                    let some = work.errors.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
                    let more = if work.errors.len() > 3 { "…" } else { "" };
                    status
                        .push_str(&format!(". {} couldn't be read: {some}{more}", files(work.errors.len())));
                }
                batch(|| {
                    untrack(|| {
                        ui.adv_status.set(status);
                        ui.adv_results.set(Arc::new(work.hits));
                    });
                });
            }
            Ok(value)
        },
    )
}

/// Opens a search hit's file and reveals its page and matching rectangle.
fn open_hit(ws: Workspace, hit: &SearchHit) -> Result<Value, String> {
    let path = PathBuf::from(&hit.path);
    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
    let doc = if let Some(doc) = ws.docs.with_untracked(|docs| {
        docs.iter()
            .find(|d| d.path.get_untracked().is_some_and(|p| p.canonicalize().unwrap_or(p) == canonical))
            .copied()
    }) {
        ws.active.set(Some(doc.id));
        doc
    } else {
        ws.open_path(&path)?
    };
    if doc.page_count() > 0 {
        let page = hit.page.min(doc.page_count() - 1);
        if let Some(rect) = union_rects(&hit.rects) {
            crate::viewer::reveal(doc, page, rect);
            crate::a11y::flash(doc, page, rect);
        } else {
            crate::viewer::show_page(doc, page);
            doc.current.set(page);
        }
    }
    if let Some(ui) = try_ui() {
        untrack(|| ui.adv_open.set(false));
    }
    Ok(json!({ "name": doc.name.get_untracked(), "page": hit.page + 1, "path": hit.path }))
}

fn union_rects(rects: &[[f32; 4]]) -> Option<[f32; 4]> {
    let mut iter = rects.iter();
    let first = *iter.next()?;
    let mut out = first;
    for r in iter {
        out[0] = out[0].min(r[0]);
        out[1] = out[1].min(r[1]);
        out[2] = out[2].max(r[2]);
        out[3] = out[3].max(r[3]);
    }
    Some(out)
}

fn current_folder(ws: Workspace) -> String {
    ws.doc()
        .and_then(|doc| doc.path.get_untracked())
        .and_then(|p| p.parent().map(|p| p.display().to_string()))
        .unwrap_or_default()
}

fn open_adv_dialog(ws: Workspace, prefill_query: Option<String>) {
    let ui = ui();
    let folder = current_folder(ws);
    batch(|| {
        untrack(|| {
            if let Some(query) = prefill_query {
                ui.adv_query.set(query);
            }
            if ui.adv_folder.get_untracked().trim().is_empty() {
                ui.adv_folder.set(folder);
            }
            ui.adv_status.set(String::new());
            ui.adv_error.set(String::new());
            ui.adv_results.set(Arc::new(Vec::new()));
            ui.adv_open.set(true);
        });
    });
}

fn apply_adv_dialog(ws: Workspace) {
    let ui = ui();
    let query = ui.adv_query.get_untracked();
    let folder = ui.adv_folder.get_untracked();
    let case_sensitive = ui.adv_case.get_untracked();
    let whole_words = ui.adv_whole.get_untracked();
    let recursive = ui.adv_recursive.get_untracked();
    match start_advanced_search(
        ws,
        AdvRequest {
            query,
            folder,
            case_sensitive,
            whole_words,
            recursive,
            limit: MAX_SEARCH_MATCHES,
            open_index: None,
        },
    ) {
        Ok(_) => {
            ui.adv_error.set(String::new());
            ui.adv_open.set(true);
            ui.adv_status.set("Searching…".to_string());
        }
        Err(error) => ui.adv_error.set(error),
    }
}

// ===========================================================================
// Commands
// ===========================================================================

/// Registers the replace and advanced-search commands.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("edit.replace", "Replace…")
            .category("Edit")
            .description("Find and replace text in paragraphs, keeping fonts, sizes and colours; replaces all matches as one undoable edit")
            .param(Param::string("find", "Text to find; omit to open the Replace dialog").optional())
            .param(Param::string("replace", "Replacement text (empty deletes the match)").optional())
            .param(Param::json("pages", "Pages to search as a range or JSON array (default all)").optional())
            .param(Param::string("range", "Alias for pages").optional())
            .param(Param::boolean("case_sensitive", "Match case").optional())
            .param(Param::boolean("whole_words", "Match whole words only").optional())
            .param(Param::boolean("all", "Replace every match (default true) or only the first").optional())
            .enabled_when(move || ws.doc().is_some_and(|d| d.read_only.get().is_none()))
            .run_with(move |args| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                ensure_editable(doc)?;
                let find = args.opt::<String>("find")?.unwrap_or_default();
                if find.trim().is_empty() {
                    open_replace_dialog(doc);
                    return Ok(json!({ "prompted": true }));
                }
                let request = ReplaceRequest {
                    find,
                    with: args.opt::<String>("replace")?.unwrap_or_default(),
                    case_sensitive: args.opt::<bool>("case_sensitive")?.unwrap_or(false),
                    whole_words: args.opt::<bool>("whole_words")?.unwrap_or(false),
                    all: args.opt::<bool>("all")?.unwrap_or(true),
                    pages: parse_page_request(doc, args)?,
                };
                start_replace(ws, doc, request)
            }),
    );
    command::register(
        Command::new("edit.advanced_search", "Advanced search…")
            .category("Edit")
            .description("Search across PDF files in a folder off the UI thread, list matches with context and open at a match")
            .param(Param::string("query", "Word or phrase to search for; omit to open the dialog").optional())
            .param(Param::string("folder", "Folder to search (or one PDF); defaults to the shown document's folder").optional())
            .param(Param::boolean("case_sensitive", "Match case").optional())
            .param(Param::boolean("whole_words", "Match whole words only").optional())
            .param(Param::boolean("recursive", "Search subfolders (default true)").optional())
            .param(Param::integer("limit", "Maximum matches to return (default 2000)").optional())
            .param(Param::json("open", "Open this result: true for the first, or a 0-based match index").optional())
            .run_with(move |args| {
                let query = args.opt::<String>("query")?.unwrap_or_default();
                if query.trim().is_empty() {
                    open_adv_dialog(ws, None);
                    return Ok(json!({ "prompted": true }));
                }
                let folder = args.opt::<String>("folder")?.filter(|f| !f.trim().is_empty()).unwrap_or_else(|| current_folder(ws));
                let open_index = match args.opt::<Value>("open")? {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(true)) => Some(0usize),
                    Some(Value::Bool(false)) => None,
                    Some(Value::Number(n)) => n.as_u64().and_then(|v| usize::try_from(v).ok()),
                    Some(Value::String(s)) => s.trim().parse::<usize>().ok(),
                    Some(_) => return Err("open must be true, false or a result index".to_string()),
                };
                let limit = args.opt::<i64>("limit")?.unwrap_or(MAX_SEARCH_MATCHES as i64).clamp(1, MAX_SEARCH_MATCHES as i64) as usize;
                start_advanced_search(
                    ws,
                    AdvRequest {
                        query,
                        folder,
                        case_sensitive: args.opt::<bool>("case_sensitive")?.unwrap_or(false),
                        whole_words: args.opt::<bool>("whole_words")?.unwrap_or(false),
                        recursive: args.opt::<bool>("recursive")?.unwrap_or(true),
                        limit,
                        open_index,
                    },
                )
            }),
    );
}

// ===========================================================================
// Dialogs
// ===========================================================================

/// The Replace and Advanced Search modals.
pub fn dialogs(ws: Workspace) -> AnyElement {
    if try_ui().is_none() {
        return div().into_any_element();
    }
    let ui = ui();
    div()
        .child(crate::view::dialog(ui.rep_open, "Replace", move || replace_body(ui)))
        .child(crate::view::dialog(ui.adv_open, "Advanced Search", move || adv_body(ui, ws)))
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
                .w(px(104.))
                .flex_none()
                .text_size(t.scaled(12.))
                .text_color(t.muted)
                .child(label.to_string()),
        )
        .child(div().flex_1().min_w_0().child(ripplet::labelled(label.to_string(), control)))
}

fn replace_body(ui: Ui) -> impl IntoElement {
    let t = use_theme();
    let error = ui.rep_error.get();
    div()
        .w(px(460.))
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row(
            "Find",
            text_input(ui.rep_find)
                .key("replace-find")
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Text to find"),
        ))
        .child(label_row(
            "Replace with",
            text_input(ui.rep_with)
                .key("replace-with")
                .text_size(t.scaled(13.))
                .placeholder("Replacement (empty deletes)"),
        ))
        .child(label_row(
            "Page range",
            text_input(ui.rep_range)
                .key("replace-range")
                .text_size(t.scaled(12.))
                .placeholder("all, 1-3, 5, even, odd"),
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(checkbox("replace-case", ui.rep_case, "Match case"))
                .child(checkbox("replace-whole", ui.rep_whole, "Whole words"))
                .child(checkbox("replace-all", ui.rep_all, "Replace all")),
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
                    button("replace-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| ui.rep_open.set(false)),
                )
                .child(
                    button("replace-apply", "Replace", Variant::Primary)
                        .on_click(move |_, _, _| apply_replace_dialog(ui)),
                ),
        )
}

fn adv_body(ui: Ui, ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let error = ui.adv_error.get();
    let status = ui.adv_status.get();
    let results = ui.adv_results.get();
    let ui_browse = ui;
    let results_list = if results.is_empty() {
        div()
            .text_size(t.scaled(12.))
            .text_color(t.muted)
            .child(if status.is_empty() {
                "Search a folder for text in its PDF files.".to_string()
            } else {
                status.clone()
            })
            .into_any_element()
    } else {
        div()
            .id("adv-results")
            .max_h(px(260.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .children(results.iter().take(SHOWN).enumerate().map(|(i, hit)| {
                let hit_click = hit.clone();
                let label = format!(
                    "{} · page {}{}",
                    hit.name,
                    hit.page + 1,
                    if hit.label.is_empty() || hit.label == (hit.page + 1).to_string() {
                        String::new()
                    } else {
                        format!(" ({})", hit.label)
                    }
                );
                div()
                    .id(("adv-hit", i))
                    .debug_selector(move || format!("adv-hit-{i}"))
                    .focusable()
                    .tab_stop(true)
                    .role(ripplet::gpui::Role::ListItem)
                    .aria_label(format!("{label}: {} {} {}", hit.before, hit.text, hit.after))
                    .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .hover(move |s| s.bg(t.border.opacity(0.5)))
                    .on_click(move |_, _, _| {
                        if let Err(error) = open_hit(ws, &hit_click) {
                            toast::error(error);
                        }
                    })
                    .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(label))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .text_size(t.scaled(12.))
                            .child(div().text_color(t.muted).child(format!("…{} ", hit.before)))
                            .child(
                                div()
                                    .text_color(t.accent)
                                    .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                                    .child(hit.text.clone()),
                            )
                            .child(div().text_color(t.muted).child(format!(" {}…", hit.after))),
                    )
                    .into_any_element()
            }))
            .into_any_element()
    };
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_2()
        .child(label_row(
            "Search for",
            text_input(ui.adv_query)
                .key("adv-query")
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Word or phrase"),
        ))
        .child(label_row(
            "Folder",
            div()
                .flex()
                .gap_2()
                .child(
                    div().flex_1().child(
                        text_input(ui.adv_folder)
                            .key("adv-folder")
                            .text_size(t.scaled(12.))
                            .placeholder("Folder containing PDF files"),
                    ),
                )
                .child(button("adv-browse", "Browse…", Variant::Ghost).on_click(move |_, _, _| {
                    let ui = ui_browse;
                    spawn_local(async move {
                        if let Some(paths) =
                            dialogs::open(OpenDialog::directories().prompt("Choose folder")).await
                            && let Some(path) = paths.first()
                        {
                            ui.adv_folder.set(path.display().to_string());
                        }
                    })
                    .detach();
                })),
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(checkbox("adv-case", ui.adv_case, "Match case"))
                .child(checkbox("adv-whole", ui.adv_whole, "Whole words"))
                .child(checkbox("adv-recursive", ui.adv_recursive, "Include subfolders")),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_size(t.scaled(12.)).text_color(t.muted).child(status.clone()))
                .child(div().flex_1())
                .child(
                    icon_button("adv-close", Icon::X, "Close", false)
                        .on_click(move |_, _, _| ui.adv_open.set(false)),
                ),
        )
        .child(results_list)
        .when(!error.is_empty(), |d| {
            d.child(div().text_size(t.scaled(12.)).text_color(t.danger).child(error))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("adv-cancel", "Close", Variant::Ghost)
                        .on_click(move |_, _, _| ui.adv_open.set(false)),
                )
                .child(
                    button("adv-search", "Search", Variant::Primary)
                        .on_click(move |_, _, _| apply_adv_dialog(ws)),
                ),
        )
}
