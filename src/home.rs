//! The home screen, recent files and the All Tools catalogue.
//!
//! With no document open, Quire shows a home screen with its mark, a big
//! Open button, the files opened most recently (persisted with their
//! last-opened time) and an All Tools panel listing every registered command
//! grouped by category. The same catalogue can be opened over a document with
//! `view.all-tools`. Files dropped onto the window or page view open through
//! the normal open path, so passwords and failures behave the same way.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ripplet::command::{self, Args, CommandInfo, CommandResult};
use ripplet::dialogs::{self, OpenDialog};
use ripplet::gpui::{FontWeight, Role, Stateful, img};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button, icon_button};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::covers;
use crate::doc::{OpenFailure, Workspace, file_size};
use crate::security;
use crate::view::use_theme;

/// How many recent files are kept, newest first.
pub const MAX_RECENT: usize = 12;

/// One recently opened file, as persisted in the app's state file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    /// The file's display name.
    #[serde(default)]
    pub name: String,
    /// The file's absolute path.
    pub path: String,
    /// When it was last opened, as Unix seconds.
    #[serde(default)]
    pub opened: u64,
    /// Page count when it was last opened.
    #[serde(default)]
    pub pages: usize,
    /// File size in bytes when it was last opened.
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Copy)]
struct State {
    recent: Signal<Vec<RecentEntry>>,
    /// Folders pinned to the home screen, as absolute paths.
    pinned: Signal<Vec<String>>,
    /// Which of both are gone, looked up in the background: a folder on the
    /// network may take long to answer.
    missing: Signal<HashSet<String>>,
    catalogue_open: Signal<bool>,
    /// The home screen's size.
    room: ripplet::Measured,
    query: Signal<String>,
    ask_open: Signal<bool>,
    ask_label: Signal<String>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn state() -> State {
    STATE.with(|s| s.borrow().expect("home::init was not called"))
}

fn try_state() -> Option<State> {
    STATE.with(|s| *s.borrow())
}

/// Creates the home screen's persisted state. Call once in the app's root
/// component setup, before opening any files.
pub fn init() {
    let recent = persisted("recent_files", Vec::<RecentEntry>::new());
    // Quire 0.5 wrote paths on Windows in a longer form.
    if recent.with_untracked(|all| all.iter().any(|e| crate::files::plain_path(&e.path) != e.path)) {
        recent.update(|all| all.iter_mut().for_each(|e| e.path = crate::files::plain_path(&e.path)));
    }
    let pinned = persisted("pinned_folders", Vec::<String>::new());
    let state = State {
        recent,
        pinned,
        missing: signal(HashSet::new()),
        catalogue_open: signal(false),
        room: measure(),
        query: signal(String::new()),
        ask_open: signal(false),
        ask_label: signal(String::new()),
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    covers::init(recent_paths());
    // Search finds a command by what its card says.
    for &(id, _, name, _) in TOOL_GROUPS.iter().flat_map(|(_, tools)| *tools).chain(EVERYDAY) {
        command::also_called(id, name);
    }
}

/// Writes the paths and pictures as Quire 0.5 did on Windows.
#[cfg(test)]
pub fn age_paths() {
    covers::age_names(&recent_paths());
    state().recent.update(|all| all.iter_mut().for_each(|e| e.path = format!(r"\\?\{}", e.path)));
}

/// The persisted recent files, newest first (tracked).
pub fn recent_entries() -> Vec<RecentEntry> {
    state().recent.get()
}

fn recent_untracked() -> Vec<RecentEntry> {
    state().recent.get_untracked()
}

/// The recent files' paths, newest first.
pub fn recent_paths() -> Vec<String> {
    recent_untracked().into_iter().map(|e| e.path).collect()
}

/// Whether the file at `path` is among the recent ones.
pub fn is_recent(path: &str) -> bool {
    state().recent.with_untracked(|r| r.iter().any(|e| e.path == path))
}

/// Whether any recent file is listed (tracked).
pub fn has_recent() -> bool {
    !recent_entries().is_empty()
}

/// Records that `path` was opened, moving it to the top of the list.
pub fn record_opened(path: &Path, pages: usize, size: u64) {
    let Some(state) = try_state() else { return };
    let path = crate::files::real_path(path);
    let display = path.display().to_string();
    let name = path.file_name().map_or_else(|| display.clone(), |n| n.to_string_lossy().into_owned());
    let entry = RecentEntry { name, path: display, opened: now_secs(), pages, size };
    state.recent.update(|list| {
        list.retain(|e| crate::files::plain_path(&e.path) != entry.path);
        list.insert(0, entry);
        list.truncate(MAX_RECENT);
    });
    covers::keep_only(&recent_paths());
}

/// Maps a 0-based recent-file index to a valid position.
fn parse_index(index: i64, len: usize) -> Result<usize, String> {
    if index < 0 {
        return Err("index must be 0 or greater".to_string());
    }
    let index = index as usize;
    if index >= len {
        return Err(if len == 0 {
            "There are no recent files".to_string()
        } else {
            format!("There is no recent file at position {index} (the list has {len})")
        });
    }
    Ok(index)
}

/// Opens the recent file at `index` (0 is the newest).
pub fn open_recent(ws: Workspace, index: i64) -> CommandResult {
    let entries = recent_untracked();
    let index = parse_index(index, entries.len())?;
    let entry = entries[index].clone();
    let path = PathBuf::from(&entry.path);
    if !path.is_file() {
        return Err(format!("Couldn't open {}: the file is missing", entry.name));
    }
    if !command::from_automation() && security::is_large(&path) {
        security::open_path(ws, &path);
        return Ok(json!({ "opening": true, "path": entry.path }));
    }
    match ws.open_path_with_password(&path, None) {
        Ok(doc) => Ok(json!({
            "name": doc.name.get_untracked(),
            "path": entry.path,
            "pages": doc.pages.get_untracked().len(),
            "password_required": false,
        })),
        Err(OpenFailure::NeedsPassword | OpenFailure::WrongPassword) => {
            security::prompt_open(ws, path);
            Ok(json!({ "password_required": true, "path": entry.path }))
        }
        Err(OpenFailure::Other(e)) => Err(e),
    }
}

/// Removes the recent file at `index` without touching the file.
pub fn remove_recent(index: i64) -> CommandResult {
    let entries = recent_untracked();
    let index = parse_index(index, entries.len())?;
    let removed = entries[index].clone();
    state().recent.update(|list| {
        if index < list.len() {
            list.remove(index);
        }
    });
    crate::reading::forget(&removed.path);
    covers::keep_only(&recent_paths());
    Ok(json!({
        "removed": removed.name,
        "path": removed.path,
        "remaining": recent_untracked().len(),
    }))
}

/// Clears the recent files list.
pub fn clear_recent() -> CommandResult {
    let cleared = recent_untracked().len();
    state().recent.set(Vec::new());
    crate::reading::clear();
    covers::keep_only(&[]);
    Ok(json!({ "cleared": cleared }))
}

// ===========================================================================
// Pinned folders
// ===========================================================================

/// The folders pinned to the home screen.
pub fn pinned_folders() -> Vec<String> {
    state().pinned.get()
}

fn pinned_untracked() -> Vec<String> {
    state().pinned.get_untracked()
}

/// Adds a folder to the home screen's pinned folders.
pub fn pin_folder(path: PathBuf) -> CommandResult {
    let canonical = crate::files::real_path(&path);
    if !canonical.is_dir() {
        return Err(format!("{} is not a folder", canonical.display()));
    }
    let display = canonical.display().to_string();
    let name = canonical.file_name().map_or_else(|| display.clone(), |n| n.to_string_lossy().into_owned());
    state().pinned.update(|list| {
        if !list.contains(&display) {
            list.push(display.clone());
        }
    });
    Ok(json!({
        "pinned": true,
        "path": display,
        "name": name,
        "count": pinned_untracked().len(),
    }))
}

/// The `file.pin_folder` command: pins `path`, asks for a folder, or adds
/// the shown document's folder when called without arguments.
pub fn pin_folder_command(ws: Workspace, args: &Args) -> CommandResult {
    if let Some(path) = args.opt::<String>("path")? {
        return pin_folder(PathBuf::from(path));
    }
    if let Some(path) = args.opt::<String>("folder")? {
        return pin_folder(PathBuf::from(path));
    }
    if let Some(doc) = ws.doc()
        && let Some(parent) = doc.path.get_untracked().and_then(|p| p.parent().map(Path::to_path_buf))
    {
        return pin_folder(parent);
    }
    if command::from_automation() {
        return Err("Pass path to pin a folder from automation".to_string());
    }
    spawn_local(async move {
        if let Some(paths) = dialogs::open(OpenDialog::directories().prompt("Pin Folder")).await
            && let Some(path) = paths.first()
            && let Err(error) = pin_folder(path.clone())
        {
            toast::error(error);
        }
    })
    .detach();
    Ok(json!({ "prompted": true }))
}

/// Removes a folder from the pinned folders by its path or 0-based position.
pub fn unpin_folder_command(args: &Args) -> CommandResult {
    let list = pinned_untracked();
    if let Some(path) = args.opt::<String>("path")? {
        let before = list.len();
        state().pinned.update(|l| l.retain(|p| p != &path));
        if pinned_untracked().len() == before {
            return Err(format!("{path} is not pinned"));
        }
        return Ok(json!({ "unpinned": true, "path": path, "count": pinned_untracked().len() }));
    }
    let index: i64 = args.get("index")?;
    let index = parse_index(index, list.len())?;
    let removed = list[index].clone();
    state().pinned.update(|l| {
        if index < l.len() {
            l.remove(index);
        }
    });
    Ok(json!({ "unpinned": true, "path": removed, "remaining": pinned_untracked().len() }))
}

/// Opens the All Tools catalogue panel.
pub fn open_catalogue() {
    let state = state();
    state.query.set(String::new());
    state.catalogue_open.set(true);
}

fn ask_open_first(label: String) {
    let state = state();
    state.ask_label.set(label);
    state.ask_open.set(true);
}

fn close_ask() {
    state().ask_open.set(false);
}

/// Opens PDF files dropped onto the window or page view.
pub fn open_dropped(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let files: Vec<PathBuf> = paths.iter().filter(|p| p.is_file() && is_pdf(p)).cloned().collect();
    if files.is_empty() {
        toast::info("Only PDF files can be opened here");
        return;
    }
    for path in files {
        command::trigger("file.open", Args::new().with("path", path.display().to_string()));
    }
}

fn is_pdf(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// "just now", "5 min ago", "2 hr ago", "3 days ago", or a date.
fn opened_label(opened: u64) -> String {
    if opened == 0 {
        return "Opened earlier".to_string();
    }
    let diff = now_secs().saturating_sub(opened);
    match diff {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", diff / 60),
        3600..=86_399 => format!("{} hr ago", diff / 3600),
        86_400..=604_799 => {
            let days = diff / 86_400;
            format!("{days} day{} ago", if days == 1 { "" } else { "s" })
        }
        _ => format_date(opened),
    }
}

/// Formats a Unix timestamp as YYYY-MM-DD (UTC).
fn format_date(secs: u64) -> String {
    let (year, month, day) = civil_from_days((secs / 86_400) as i64);
    format!("{year}-{month:02}-{day:02}")
}

/// Days since 1970-01-01 to a civil (year, month, day), after Howard Hinnant.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// The folder shown beside a recent file, with the home folder shortened to `~`.
fn folder_label(path: &str) -> String {
    let parent = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
    let text = parent.display().to_string();
    if let Some(home) = crate::files::home_dir()
        && let Ok(rest) = parent.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() { "~".to_string() } else { format!("~/{}", rest.display()) };
    }
    text
}

// ===========================================================================
// Home screen
// ===========================================================================

/// The home screen shown when no document is open.
pub fn screen(ws: Workspace) -> Component {
    component(move || {
        effect(move || {
            let files: Vec<String> = state().recent.get().into_iter().map(|e| e.path).collect();
            let folders = state().pinned.get();
            spawn_local(async move {
                let missing = spawn_background(async move {
                    let files = files.into_iter().filter(|p| !Path::new(p).is_file());
                    files.chain(folders.into_iter().filter(|p| !Path::new(p).is_dir())).collect()
                })
                .await;
                state().missing.set(missing);
            })
            .detach();
        });
        move |_, _| {
            let t = use_theme();
            let room = state().room;
            div()
                .id("home-scroll")
                .debug_selector(|| "home".into())
                .size_full()
                .overflow_y_scroll()
                .text_color(t.text)
                .child(room.probe())
                .child(
                    div()
                        .w_full()
                        .max_w(px(1304.))
                        .mx_auto()
                        .px_8()
                        .pt(px(28.))
                        .pb(px(56.))
                        .flex()
                        .flex_col()
                        .gap(px(38.))
                        .child(hero())
                        .when(has_recent(), |d| d.child(recent_section()))
                        .child(everyday_section(ws))
                        .when(!pinned_folders().is_empty(), |d| d.child(pinned_section()))
                        .child(catalogue_section(ws)),
                )
        }
    })
}

/// Quire's app icon, for the title bar and the home screen.
pub fn logo() -> std::sync::Arc<ripplet::gpui::Image> {
    static LOGO: std::sync::LazyLock<std::sync::Arc<ripplet::gpui::Image>> = std::sync::LazyLock::new(|| {
        std::sync::Arc::new(ripplet::gpui::Image::from_bytes(
            ripplet::gpui::ImageFormat::Png,
            include_bytes!("../assets/quire-128.png").to_vec(),
        ))
    });
    LOGO.clone()
}

/// Room for the fan beside the title and its buttons.
const WITH_FAN: f32 = 780.;

/// What to do first, beside a fan of the pages read last.
fn hero() -> impl IntoElement {
    let t = use_theme();
    let width = content_width();
    let title = if width < 420. { 40. } else { 56. };
    div()
        .flex()
        .items_center()
        .gap_8()
        .when(width >= WITH_FAN, |d| d.min_h(px(250.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .debug_selector(|| "home-title".into())
                        .text_size(t.scaled(title))
                        .line_height(t.scaled(title + 6.))
                        .child("Open a PDF"),
                )
                .child(
                    div()
                        .text_size(t.scaled(17.))
                        .text_color(t.muted)
                        .child("Drop files anywhere in this window, or pick one."),
                )
                .child(
                    div()
                        .pt(px(12.))
                        .flex()
                        .flex_wrap()
                        .gap(px(10.))
                        .child(
                            button("home-open", "Choose a file", Variant::Primary)
                                .h(px(46.))
                                .px(px(22.))
                                .rounded_full()
                                .text_size(t.scaled(16.))
                                .tooltip(tooltip(format!("Open a PDF ({})", command::format_keys("mod-o"))))
                                .on_click(|_, _, _| command::trigger("file.open", Args::new())),
                        )
                        .child(
                            button("home-pictures", "New from pictures", Variant::Ghost)
                                .bg(t.surface)
                                .border_1()
                                .border_color(t.border)
                                .h(px(46.))
                                .px(px(22.))
                                .rounded_full()
                                .text_size(t.scaled(16.))
                                .on_click(|_, _, _| command::trigger("create.images", Args::new())),
                        ),
                ),
        )
        .when(width >= WITH_FAN, |d| d.child(fan()))
}

/// The newest recent files as a fan of pages; Quire's icon before there are any.
fn fan() -> AnyElement {
    const W: f32 = 150.;
    let t = use_theme();
    let found: Vec<covers::Cover> =
        recent_entries().iter().filter_map(|e| covers::of(&e.path)).take(3).collect();
    let Some(front) = found.first() else {
        return div()
            .w(px(420.))
            .flex_none()
            .flex()
            .justify_center()
            .child(img(logo()).size(px(150.)))
            .into_any_element();
    };
    let ratio = |i: &std::sync::Arc<ripplet::gpui::Image>| covers::png_ratio(i.bytes());
    let height = W * ratio(&front.straight);
    let side = |cover: &covers::Cover, left: bool| {
        let picture = if left { &cover.left } else { &cover.right };
        let own = W * ratio(&cover.straight);
        let (w, h) = covers::lean_size(W, own);
        let middle = 210. + if left { -86. } else { 86. };
        img(picture.clone())
            .absolute()
            .left(px(middle - w / 2.))
            .top(px(126. - h / 2. + 10.))
            .w(px(w))
            .h(px(h))
    };
    div()
        .relative()
        .w(px(420.))
        .h(px(252.))
        .flex_none()
        .children(found.get(1).map(|c| side(c, true)))
        .children(found.get(2).map(|c| side(c, false)))
        .child(
            div()
                .absolute()
                .left(px(210. - W / 2.))
                .top(px(126. - height / 2.))
                .rounded(px(6.))
                .shadow_xl()
                .child(img(front.straight.clone()).w(px(W)).h(px(height)).rounded(px(6.)))
                .border_1()
                .border_color(t.border),
        )
        .into_any_element()
}

fn section_heading(title: &'static str, right: Option<AnyElement>) -> Div {
    let t = use_theme();
    div()
        .flex()
        .items_center()
        .gap_2()
        .w_full()
        .h(t.scaled(28.))
        .child(
            div().flex_1().min_w_0().text_size(t.scaled(18.)).font_weight(FontWeight::SEMIBOLD).child(title),
        )
        .children(right)
}

fn empty_state(
    ic: Icon,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
) -> impl IntoElement {
    let t = use_theme();
    let (title, detail) = (title.into(), detail.into());
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .p_8()
        .rounded(px(14.))
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .child(div().text_color(t.muted).child(icon(ic).size(px(28.))))
        .child(div().font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
        .child(div().text_size(t.scaled(12.)).text_color(t.muted).text_center().child(detail))
}

fn pinned_section() -> impl IntoElement {
    let t = use_theme();
    let folders = pinned_folders();
    let pin = button("home-pin-folder", "Pin folder…", Variant::Ghost)
        .h(t.scaled(26.))
        .px_2()
        .text_size(t.scaled(12.))
        .tooltip(tooltip("Pin a folder to the home screen"))
        .on_click(|_, _, _| command::trigger("file.pin_folder", Args::new()))
        .into_any_element();
    let mut section = div()
        .id("home-pinned")
        .debug_selector(|| "home-pinned".into())
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading("Pinned folders", Some(pin)));
    if folders.is_empty() {
        section = section.child(empty_state(
            Icon::FolderPlus,
            "No pinned folders yet",
            "Pin a folder to open it in your file manager from here.",
        ));
    } else {
        section = section.child(
            div()
                .id("home-pinned-list")
                .debug_selector(|| "home-pinned-list".into())
                .flex()
                .flex_col()
                .gap_1()
                .children(folders.into_iter().enumerate().map(|(i, path)| pinned_row(path, i))),
        );
    }
    section
}

fn pinned_row(path: String, index: usize) -> impl IntoElement {
    let t = use_theme();
    let missing = state().missing.with(|m| m.contains(&path));
    let label =
        Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
    let selector = format!("pinned-{index}");
    let remove_selector = format!("pinned-remove-{index}");
    let reveal_path = path.clone();
    div()
        .id(("home-pinned-row", index))
        .debug_selector(move || selector.clone())
        .flex()
        .items_center()
        .gap_3()
        .px_3()
        .py_2()
        .rounded(px(14.))
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .when(!missing, |d| {
            d.cursor_pointer().hover(move |s| s.border_color(t.accent.opacity(0.6))).on_click(
                move |_, _, _| {
                    let args = Args::new().with("path", reveal_path.clone());
                    command::trigger("file.reveal", args);
                },
            )
        })
        .when(missing, |d| d.opacity(0.6))
        .child(div().text_color(t.accent).child(icon(Icon::Folder).size(px(18.))))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(format!("{label}{}", if missing { " (missing)" } else { "" })),
                )
                .child(div().text_size(t.scaled(11.)).text_color(t.muted).truncate().child(path.clone())),
        )
        .child(
            icon_button(
                SharedString::from(format!("home-pinned-remove-{index}")),
                Icon::X,
                "Unpin folder",
                false,
            )
            .debug_selector(move || remove_selector.clone())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let args = Args::new().with("path", path.clone());
                command::trigger("file.unpin_folder", args);
            }),
        )
}

/// How wide the home screen's content is. The board can take some of the
/// window, so this is measured.
fn content_width() -> f32 {
    state().room.width().min(1304.) - 64.
}

fn recent_section() -> impl IntoElement {
    let t = use_theme();
    let clear = button("home-recent-clear", "Clear", Variant::Ghost)
        .h(t.scaled(28.))
        .px_2()
        .text_size(t.scaled(14.))
        .text_color(t.muted)
        .tooltip(tooltip("Clear the recent files and their pictures"))
        .on_click(|_, _, _| command::trigger("file.clear-recent", Args::new()))
        .into_any_element();
    let columns =
        (content_width() / 196.).floor().clamp(if content_width() < 300. { 1. } else { 2. }, 6.) as u16;
    div()
        .id("home-recent")
        .debug_selector(|| "home-recent".into())
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading("Recent", Some(clear)))
        .child(
            div()
                .id("home-recent-list")
                .debug_selector(|| "home-recent-list".into())
                .grid()
                .grid_cols(columns)
                .gap_x(px(16.))
                .gap_y(px(20.))
                .children(recent_entries().into_iter().enumerate().map(|(i, entry)| recent_card(entry, i))),
        )
}

/// A recent file: the top of its first page, its name and when it was read.
fn recent_card(entry: RecentEntry, index: usize) -> impl IntoElement {
    let t = use_theme();
    let missing = state().missing.with(|m| m.contains(&entry.path));
    let mut parts = Vec::new();
    if missing {
        parts.push("Missing".to_string());
    } else if entry.pages > 0 {
        parts.push(format!("{} page{}", entry.pages, if entry.pages == 1 { "" } else { "s" }));
    }
    parts.push(opened_label(entry.opened));
    let mut tip = format!("{}/{}", folder_label(&entry.path), entry.name);
    if entry.size > 0 {
        tip = format!("{tip} · {}", file_size(entry.size as usize));
    }
    let (selector, remove_selector) = (format!("recent-{index}"), format!("recent-remove-{index}"));
    let name = entry.name.clone();
    let group = SharedString::from(format!("recent-card-{index}"));
    let page = match covers::of(&entry.path) {
        Some(cover) => {
            let ratio = covers::png_ratio(cover.straight.bytes());
            img(cover.straight).w(px(140.)).h(px(140. * ratio)).flex_none().rounded(px(4.)).into_any_element()
        }
        None => div()
            .w(px(140.))
            .h(px(198.))
            .flex_none()
            .flex()
            .justify_center()
            .pt(px(50.))
            .rounded(px(4.))
            .bg(t.border.opacity(0.7))
            .text_color(t.muted)
            .child(icon(Icon::FileText).size(px(34.)))
            .into_any_element(),
    };
    div()
        .id(("home-recent-row", index))
        .debug_selector(move || selector.clone())
        .group(group.clone())
        .relative()
        .role(Role::Button)
        .aria_label(name.clone())
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
        .rounded(px(16.))
        .min_w_0()
        .flex()
        .flex_col()
        .cursor_pointer()
        .when(missing, |d| d.opacity(0.55))
        .tooltip(tooltip(tip))
        .on_click(move |_, _, _| {
            // It says so itself if the file is still missing.
            command::trigger("file.recent", Args::new().with("index", index as i64));
        })
        .child(
            div()
                .h(px(168.))
                .w_full()
                .overflow_hidden()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(18.))
                .rounded(px(16.))
                // White pages must stand out from it in the light theme too.
                .bg(if t.background.l < 0.5 { t.surface } else { t.border.opacity(0.75) })
                .border_1()
                .border_color(t.border)
                .group_hover(group.clone(), move |s| s.border_color(t.accent.opacity(0.7)))
                .child(page),
        )
        .child(
            div()
                .pt(px(9.))
                .px_1()
                .truncate()
                .text_size(t.scaled(15.))
                .when(missing, |d| d.line_through())
                .child(name),
        )
        .child(
            div()
                .px_1()
                .pb_1()
                .truncate()
                .text_size(t.scaled(13.5))
                .text_color(t.muted)
                .child(parts.join(", ")),
        )
        .child(
            div()
                .absolute()
                .top(px(8.))
                .right(px(8.))
                .opacity(0.)
                .group_hover(group, |s| s.opacity(1.))
                .child(
                    icon_button(
                        SharedString::from(format!("home-recent-remove-{index}")),
                        Icon::X,
                        "Remove from recent files",
                        false,
                    )
                    .debug_selector(move || remove_selector.clone())
                    .rounded_full()
                    .bg(t.surface)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        command::trigger("file.remove-recent", Args::new().with("index", index as i64));
                    }),
                ),
        )
}

/// The tools most people come for.
const EVERYDAY: &[ToolCard] = &[
    ("file.combine", Icon::Merge, "Combine files", "PDFs into one"),
    ("sign.fill.signature", Icon::Signature, "Fill and sign", "Type, tick, add your name"),
    ("ocr.recognize", Icon::Scan, "Read a scan", "Make its text searchable"),
    ("protect.password", Icon::Lock, "Protect", "Passwords and permissions"),
    ("edit.edit_text", Icon::Type, "Edit text", "Fix a word in place"),
    ("view.board", Icon::Grid2x2, "Research board", "Quotes from many PDFs"),
    ("tool.redact", Icon::Eraser, "Redact", "Remove it for good"),
    ("document.optimize", Icon::Gauge, "Compress", "Make a file smaller"),
];

fn everyday_section(ws: Workspace) -> impl IntoElement {
    let all = command::commands();
    let columns = match content_width() {
        960.0.. => 4,
        440.0.. => 2,
        _ => 1,
    };
    div()
        .id("home-everyday")
        .debug_selector(|| "home-everyday".into())
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading("Tools", None))
        .child(div().grid().grid_cols(columns).gap(px(11.)).children(EVERYDAY.iter().filter_map(
            |&(id, ic, name, blurb)| {
                all.iter().find(|c| c.id.as_ref() == id).map(|info| tool_card(ws, info, ic, name, blurb))
            },
        )))
}

fn catalogue_section(ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let query = state().query;
    let filled = !query.get().trim().is_empty();
    div()
        .id("home-tools")
        .debug_selector(|| "home-tools".into())
        .flex()
        .flex_col()
        .gap_3()
        .child(section_heading("All tools", None))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().debug_selector(|| "home-tools-search".into()).child(
                        text_input(query)
                            .key("home-tools-filter")
                            .text_size(t.scaled(13.))
                            .placeholder("Filter tools…"),
                    ),
                )
                .when(filled, |d| {
                    d.child(
                        button("home-tools-clear-filter", "Clear filter", Variant::Ghost)
                            .h(t.scaled(28.))
                            .px_2()
                            .text_size(t.scaled(12.))
                            .on_click(move |_, _, _| query.set(String::new())),
                    )
                }),
        )
        .child(catalogue(ws, Some(494.), None))
}

// ===========================================================================
// All Tools catalogue
// ===========================================================================

/// The catalogue: every registered command grouped by category. `row_width`
/// lays rows out in wrapped columns; `max_height` makes the body scroll.
/// The tools shown on the home screen and in All Tools, by task. Everything
/// else is a menu item or in the command palette.
/// A tool card: command id, icon, card name and what it is for.
type ToolCard = (&'static str, Icon, &'static str, &'static str);

/// The order of command categories where commands are listed by category
/// (the shortcuts help).
const CATEGORY_ORDER: &[&str] = &[
    "File",
    "Edit",
    "View",
    "Go",
    "Pages",
    "Document",
    "Comment",
    "Sign",
    "Protect",
    "Find",
    "Forms",
    "Redact",
    "Scan & OCR",
    "Measure",
    "Text",
    "Recovery",
    "Accessibility",
    "Prepress",
    "Standards",
    "Actions",
    "JavaScript",
    "Help",
];

/// The preferred position of a category, if it has one.
pub fn category_order(category: &str) -> Option<usize> {
    CATEGORY_ORDER.iter().position(|c| *c == category)
}

const TOOL_GROUPS: &[(&str, &[ToolCard])] = &[
    (
        "Edit",
        &[
            ("edit.edit_text", Icon::Type, "Edit Text & Images", "Change text and images in place"),
            ("edit.text", Icon::Pen, "Add Text", "Type new text anywhere on a page"),
            ("edit.image", Icon::Image, "Add Image", "Place a picture or logo on a page"),
            ("edit.watermark", Icon::Stamp, "Watermark", "Stamp text or an image across pages"),
            (
                "edit.header_footer",
                Icon::LayoutPanelLeft,
                "Header & Footer",
                "Page numbers, dates and titles",
            ),
            ("edit.link", Icon::Link, "Links", "Add, edit or remove links"),
        ],
    ),
    (
        "Organize",
        &[
            ("view.organize", Icon::Images, "Organize Pages", "Reorder, rotate, insert and delete pages"),
            ("file.combine", Icon::Merge, "Combine Files", "Merge several PDFs into one"),
            ("file.split", Icon::Split, "Split PDF", "Split into smaller files"),
            ("pages.extract", Icon::FileOutput, "Extract Pages", "Save chosen pages as a new PDF"),
            ("doc.compare", Icon::ArrowLeftRight, "Compare Files", "See what changed between two versions"),
        ],
    ),
    (
        "Review",
        &[
            ("tool.comment", Icon::Highlighter, "Comment", "Highlight, draw shapes and add notes"),
            ("find.show", Icon::Search, "Find Text", "Find text anywhere in the document"),
            ("tool.redact", Icon::Eraser, "Redact", "Permanently black out sensitive content"),
            ("measure.scale", Icon::Ruler, "Measure", "Distances, perimeters and areas to scale"),
        ],
    ),
    (
        "Sign & Protect",
        &[
            ("sign.fill.signature", Icon::Signature, "Fill & Sign", "Sign, initial, date and tick any PDF"),
            (
                "sign.digital",
                Icon::ShieldCheck,
                "Digital Signature",
                "Sign with a certificate, validate others",
            ),
            ("protect.password", Icon::Lock, "Protect", "Require a password to open or change"),
            ("document.sanitize", Icon::Sparkles, "Sanitize", "Remove hidden data and metadata"),
        ],
    ),
    (
        "Forms",
        &[
            ("view.fields", Icon::Clipboard, "Fill Form", "Fill in the document's form fields"),
            ("form.prepare", Icon::SquareDashed, "Prepare Form", "Add or detect fields to make a form"),
        ],
    ),
    (
        "Scan & Accessibility",
        &[
            ("ocr.recognize", Icon::Scan, "Recognize Text", "Make scanned pages searchable (OCR)"),
            ("a11y.check", Icon::Eye, "Accessibility", "Check and fix for screen readers"),
        ],
    ),
    (
        "Create & Export",
        &[
            ("create.images", Icon::FileImage, "Images to PDF", "Turn images into a PDF"),
            ("create.blank", Icon::FilePlus, "Blank PDF", "Start from a blank page"),
            ("export.docx", Icon::FileText, "PDF to Word", "Editable Word document"),
            ("export.image", Icon::FileDown, "PDF to Images", "Save pages as PNG or JPEG"),
        ],
    ),
    (
        "Optimize & Print",
        &[
            ("document.optimize", Icon::Gauge, "Compress", "Make the file smaller"),
            ("file.print", Icon::Printer, "Print", "Print with page range and scaling"),
            ("standards.pdfa", Icon::BookOpen, "PDF/A", "Convert for long-term archiving"),
        ],
    ),
];

/// The tools grid: cards grouped by task, filtered by the search query.
/// `max_height` makes the body scroll.
fn catalogue(ws: Workspace, _row_width: Option<f32>, max_height: Option<f32>) -> AnyElement {
    let t = use_theme();
    let query = state().query.get();
    let needle = query.trim().to_lowercase();
    let all = command::commands();

    let mut body = div()
        .id("all-tools-catalogue")
        .debug_selector(|| "all-tools-catalogue".into())
        .flex()
        .flex_col()
        .gap(px(22.));
    // Columns follow the room there is: the home screen's column, or the
    // All Tools sheet (at most 920 px wide).
    let width = window_size().0;
    let room = if max_height.is_some() { width.min(920.) } else { content_width() };
    let columns = if room >= 960. {
        4
    } else if room >= 700. {
        3
    } else if room >= 440. {
        2
    } else {
        1
    };
    let mut shown = 0usize;
    for (group, tools) in TOOL_GROUPS {
        let mut cards = div().grid().grid_cols(columns).gap_3();
        let mut count = 0;
        for &(id, ic, name, blurb) in tools.iter() {
            let Some(info) = all.iter().find(|c| c.id.as_ref() == id) else { continue };
            let haystack = format!("{} {} {} {}", name, info.label, blurb, group).to_lowercase();
            if !needle.is_empty() && !haystack.contains(&needle) {
                continue;
            }
            cards = cards.child(tool_card(ws, info, ic, name, blurb));
            count += 1;
        }
        if count == 0 {
            continue;
        }
        shown += count;
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_size(t.scaled(14.)).text_color(t.muted).child(*group))
                .child(cards),
        );
    }
    if shown == 0 {
        body = body.child(empty_state(
            Icon::Search,
            "No tools match your search",
            format!("Every command is in the command palette: {}.", command::format_keys("mod-shift-p")),
        ));
    }
    body = body.child(
        div()
            .id("all-tools-palette")
            .flex()
            .items_center()
            .gap_2()
            .text_size(t.scaled(12.))
            .text_color(t.muted)
            .cursor_pointer()
            .hover(move |s| s.text_color(t.text))
            .on_click(move |_, _, _| {
                let state = state();
                if state.catalogue_open.get_untracked() {
                    state.catalogue_open.set(false);
                }
                command::trigger("palette.open", Args::new());
            })
            .child(icon(Icon::Search).size(px(13.)))
            .child("Looking for something else? Search every command")
            .child(command::format_keys("mod-shift-p")),
    );

    let mut scroll = div().id("all-tools-scroll").flex().flex_col();
    if let Some(height) = max_height {
        scroll = scroll.max_h(px(height)).overflow_y_scroll();
    }
    scroll.child(body).into_any_element()
}

/// One tool: an icon tile, the command's label and what it is for.
fn tool_card(
    ws: Workspace,
    info: &CommandInfo,
    ic: Icon,
    name: &'static str,
    blurb: &'static str,
) -> Stateful<Div> {
    let t = use_theme();
    let label = info.label.clone();
    let enabled = info.enabled || (ws.doc().is_none() && needs_document(&info.id));
    let needs_args = info.params.iter().any(|p| p.required);
    let selector = format!("tool-{}", info.id);
    let (click_id, click_label, click_enabled) = (info.id.clone(), label.clone(), info.enabled);
    div()
        .id(SharedString::from(format!("tool-card-{}", info.id)))
        .debug_selector(move || selector.clone())
        .role(Role::Button)
        .aria_label(label.clone())
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(14.))
        .px(px(16.))
        .py(px(12.))
        .rounded(px(16.))
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .cursor_pointer()
        .when(!enabled, |d| d.opacity(0.5))
        .hover(move |s| s.border_color(t.accent.opacity(0.7)).bg(t.accent.opacity(0.06)))
        .on_click(move |_, _, _| {
            run_tool(ws, click_id.clone(), click_label.clone(), click_enabled, needs_args);
        })
        .child(div().flex_none().text_color(t.accent).child(icon(ic).size(px(20.))))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .truncate()
                        .text_size(t.scaled(15.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(name),
                )
                .child(div().text_size(t.scaled(13.5)).text_color(t.muted).child(blurb)),
        )
}

/// Whether this command needs an open document to run.
fn needs_document(id: &str) -> bool {
    !matches!(
        id,
        "file.open"
            | "file.combine"
            | "doc.compare"
            | "ocr.recognize_batch"
            | "file.recent"
            | "file.remove-recent"
            | "file.clear-recent"
            | "file.quit"
            | "file.reopen-closed"
            | "file.reveal"
            | "view.toggle-theme"
            | "view.full-screen"
            | "view.read-mode"
            | "view.exit-read-mode"
            | "view.all-tools"
            | "view.sidebar"
            | "view.thumbnail-size"
            | "palette.open"
            | "create.blank"
            | "create.file"
            | "create.images"
            | "create.clipboard"
            | "create.multiple"
            | "create.multiple_separate"
            | "recovery.snapshot"
            | "recovery.list"
            | "recovery.restore"
            | "recovery.discard"
            | "view.board"
            | "help.shortcuts"
            | "help.about"
            | "help.whats-new"
            | "help.check-updates"
            | "help.auto-updates"
    )
}

/// Runs a catalogue entry, asking to open a document first when it needs one
/// and none is open.
fn run_tool(ws: Workspace, id: SharedString, label: SharedString, enabled: bool, needs_args: bool) {
    let state = state();
    if state.catalogue_open.get_untracked() {
        state.catalogue_open.set(false);
    }
    let id = id.to_string();
    if ws.doc().is_none() && needs_document(&id) && !enabled {
        ask_open_first(label.to_string());
        return;
    }
    if needs_args {
        toast::info(format!("{label} needs arguments — run it from automation with --run {id}"));
        return;
    }
    command::trigger(&id, Args::new());
}

// ===========================================================================
// Modals
// ===========================================================================

/// The home screen's modals: the "open a document first" prompt and the All
/// Tools catalogue shown over a document.
pub fn dialogs(ws: Workspace) -> Vec<AnyElement> {
    let state = state();
    let ask = crate::view::dialog(state.ask_open, "Open a Document First", ask_body).into_any_element();
    let catalogue_modal = wide_modal(state.catalogue_open, "All Tools", 920., move || catalogue_dialog(ws));
    vec![ask, catalogue_modal.into_any_element()]
}

fn ask_body() -> impl IntoElement {
    let t = use_theme();
    let label = state().ask_label.get();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .text_color(t.muted)
                .child(format!("“{label}” needs an open document. Open a PDF to continue.")),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(button("ask-open-cancel", "Cancel", Variant::Ghost).on_click(|_, _, _| close_ask()))
                .child(button("ask-open-document", "Open a PDF…", Variant::Primary).on_click(|_, _, _| {
                    close_ask();
                    command::trigger("file.open", Args::new());
                })),
        )
}

fn catalogue_dialog(ws: Workspace) -> impl IntoElement {
    let t = use_theme();
    let query = state().query;
    div()
        .flex()
        .flex_col()
        .gap_3()
        .w(px(872.))
        .max_w_full()
        .child(
            div()
                .text_size(t.scaled(12.5))
                .text_color(t.muted)
                .child("What do you want to do with this PDF?"),
        )
        .child(
            div().debug_selector(|| "all-tools-search".into()).child(
                text_input(query)
                    .key("all-tools-filter")
                    .autofocus()
                    .text_size(t.scaled(13.))
                    .placeholder("Filter tools…"),
            ),
        )
        .child(catalogue(ws, None, Some(520.)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
    }

    #[test]
    fn recent_folder_shortens_home() {
        if let Some(home) = crate::files::home_dir() {
            let path = home.join("Documents/a.pdf");
            assert_eq!(folder_label(&path.display().to_string()), "~/Documents");
        }
    }

    #[test]
    fn recent_index_bounds_are_checked() {
        assert_eq!(parse_index(0, 2).unwrap(), 0);
        assert!(parse_index(-1, 2).is_err());
        assert!(parse_index(2, 2).is_err());
        assert!(parse_index(0, 0).is_err());
    }
}
