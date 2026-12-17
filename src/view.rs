//! View preferences: page layout, view rotation, the interface theme, read
//! mode and full screen.
//!
//! Layout, rotation and the theme survive restarts through Ripplet's
//! `persisted`/`persisted_with` signals. Read mode and full screen are
//! transient window states. The view's own layout lives in `viewer.rs`; this
//! module only holds the choices every part of the UI reads.

use std::cell::RefCell;

use ripplet::gpui::{AnyWindowHandle, AsyncApp, Window};
use ripplet::prelude::*;
use ripplet::ui::Theme;
use serde_json::{Value, json};

use crate::doc::Doc;

/// How the page view places pages across the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    /// One page across, scrolling continuously (Quire's original view).
    #[default]
    Continuous,
    /// One page (or spread) at a time; Page Up/Down flips.
    SinglePage,
    /// Facing pages side by side: `two_up_continuous` controls scrolling and
    /// `two_up_cover` puts the cover page alone on the right.
    TwoUp,
}

impl ViewMode {
    /// The stable name used in persistence and automation results.
    pub fn as_str(self) -> &'static str {
        match self {
            ViewMode::Continuous => "continuous",
            ViewMode::SinglePage => "single-page",
            ViewMode::TwoUp => "two-up",
        }
    }

    /// Parses a stored or supplied view-mode name.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "continuous" => Some(ViewMode::Continuous),
            "single-page" | "single" | "page" => Some(ViewMode::SinglePage),
            "two-up" | "two-up-continuous" | "two-page" => Some(ViewMode::TwoUp),
            _ => None,
        }
    }
}

/// The active pointer tool on the page view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    /// Select text by dragging, double- or triple-clicking, and annotations
    /// by clicking them.
    #[default]
    Select,
    /// Drag the page view to pan.
    Hand,
    /// The commenting tools: the toolbar appears above the page view and
    /// drags/clicks place annotations.
    Comment,
    /// The Redact tool: dragging marks rectangular areas for redaction.
    Redact,
    /// Fill & Sign: clicking places typed text, marks, dates or a saved
    /// signature on the page.
    FillSign,
    /// Edit text & images: click text blocks to edit them in place and select
    /// or drag images to move, resize, replace or delete them.
    EditText,
    /// Add text: click a page to place a text box.
    AddText,
    /// Add a link: drag a rectangle on a page, then set its destination.
    Link,
    /// Snapshot: drag a rectangle to copy that area to the clipboard as an image.
    Snapshot,
    /// Column select: drag a rectangle to select the text inside it.
    ColumnSelect,
    /// Prepare a form: add, select, move, resize and delete form fields on the page.
    PrepareForm,
    /// Measure: click points on the page for a distance, perimeter or area.
    Measure,
    /// Enhance camera image: drag the four corners onto a photographed page.
    Camera,
    /// Sign or certify: drag a signature rectangle or click an empty signature field.
    Sign,
}

impl Tool {
    /// The stable name used in automation results.
    pub fn as_str(self) -> &'static str {
        match self {
            Tool::Select => "select",
            Tool::Hand => "hand",
            Tool::Comment => "comment",
            Tool::Redact => "redact",
            Tool::FillSign => "fill-sign",
            Tool::EditText => "edit-text",
            Tool::AddText => "add-text",
            Tool::Link => "link",
            Tool::Snapshot => "snapshot",
            Tool::ColumnSelect => "column-select",
            Tool::PrepareForm => "prepare-form",
            Tool::Measure => "measure",
            Tool::Camera => "camera",
            Tool::Sign => "sign",
        }
    }
}

/// A snapshot of the layout choices, without reactive reads. `viewer::Layout`
/// takes this so its geometry can be tested independently of the app state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewLayout {
    pub mode: ViewMode,
    /// Whether two-up view scrolls continuously (false: one spread at a time).
    pub two_up_continuous: bool,
    /// Two-up view: show the cover page alone on the right.
    pub cover: bool,
    /// View-only clockwise rotation in degrees: 0, 90, 180 or 270.
    pub rotation: u16,
}

impl Default for ViewLayout {
    fn default() -> Self {
        ViewLayout { mode: ViewMode::Continuous, two_up_continuous: true, cover: false, rotation: 0 }
    }
}

impl ViewLayout {
    /// Whether the view shows only one row at a time and pages flip.
    pub fn paged(&self) -> bool {
        self.mode == ViewMode::SinglePage || (self.mode == ViewMode::TwoUp && !self.two_up_continuous)
    }

    /// Whether the view scrolls continuously.
    pub fn continuous(&self) -> bool {
        !self.paged()
    }
}

/// The persisted view signals plus the transient window states.
#[derive(Clone, Copy)]
pub struct ViewState {
    pub mode: Signal<ViewMode>,
    pub two_up_continuous: Signal<bool>,
    pub two_up_cover: Signal<bool>,
    pub rotation: Signal<u16>,
    /// Light theme on (the default is `Theme::studio()` dark).
    pub light: Signal<bool>,
    /// The active page tool (Select by default; Hand pans).
    pub tool: Signal<Tool>,
    pub read_mode: Signal<bool>,
    /// The requested full-screen state, mirrored for the status/automation.
    pub full_screen: Signal<bool>,
    /// Whether form fields are highlighted on the page.
    pub highlight_fields: Signal<bool>,
}

impl ViewState {
    /// The layout choices read reactively (components that show pages read
    /// this, so changing a layout re-renders them).
    pub fn layout(&self) -> ViewLayout {
        ViewLayout {
            mode: self.mode.get(),
            two_up_continuous: self.two_up_continuous.get(),
            cover: self.two_up_cover.get(),
            rotation: self.rotation.get(),
        }
    }

    /// The layout choices read without subscribing.
    pub fn layout_untracked(&self) -> ViewLayout {
        ViewLayout {
            mode: self.mode.get_untracked(),
            two_up_continuous: self.two_up_continuous.get_untracked(),
            cover: self.two_up_cover.get_untracked(),
            rotation: self.rotation.get_untracked(),
        }
    }

    /// The theme currently chosen.
    pub fn theme(&self) -> Theme {
        if self.light.get() { light_theme() } else { Theme::studio() }
    }
}

thread_local! {
    static STATE: RefCell<Option<ViewState>> = const { RefCell::new(None) };
    /// The main window and an app handle, for GPUI full screen.
    static WINDOW: RefCell<Option<(AnyWindowHandle, AsyncApp)>> = const { RefCell::new(None) };
}

/// Creates the persisted view state and records the window for full screen.
/// Call once in the app's root component setup.
pub fn init(window: &Window, cx: &mut ripplet::gpui::App) {
    let mode = persisted_with(
        "view_mode",
        ViewMode::Continuous,
        |m| m.as_str().to_string(),
        |name: String| ViewMode::parse(&name),
    );
    let two_up_continuous = persisted("view_two_up_continuous", true);
    let two_up_cover = persisted("view_two_up_cover", false);
    let rotation = persisted_with("view_rotation", 0u16, |r| *r, |r: u16| Some(normalize_rotation(r)));
    let light = persisted("view_light", false);
    let state = ViewState {
        mode,
        two_up_continuous,
        two_up_cover,
        rotation,
        light,
        tool: signal(Tool::Select),
        read_mode: signal(false),
        full_screen: signal(false),
        highlight_fields: signal(false),
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    let win = (window.window_handle(), cx.to_async());
    WINDOW.with(|w| *w.borrow_mut() = Some(win));
}

/// The app's view state. Panics only if `init` wasn't called by the root.
pub fn state() -> ViewState {
    STATE.with(|s| s.borrow().expect("view::init was not called"))
}

/// Current layout choices, read reactively.
pub fn layout() -> ViewLayout {
    state().layout()
}

/// Current layout choices without subscribing.
pub fn layout_untracked() -> ViewLayout {
    state().layout_untracked()
}

/// Normalizes any angle to 0, 90, 180 or 270.
pub fn normalize_rotation(degrees: u16) -> u16 {
    (degrees % 360 / 90) * 90
}

/// The current theme, tracking the persisted light/dark choice.
pub fn use_theme() -> Theme {
    state().theme()
}

/// A neutral light counterpart to [`Theme::studio`], keeping its density and
/// blue accent.
fn light_theme() -> Theme {
    let mut t = Theme::light();
    t.background = hsla(0., 0., 0.94, 1.);
    t.surface = hsla(0., 0., 1., 1.);
    t.border = hsla(0., 0., 0.85, 1.);
    t.text = hsla(0., 0., 0.12, 1.);
    t.muted = hsla(0., 0., 0.42, 1.);
    t.accent = hsla(217. / 360., 0.91, 0.5, 1.);
    t.accent_text = hsla(0., 0., 1., 1.);
    t.danger = hsla(4. / 360., 0.75, 0.48, 1.);
    t.focus = hsla(217. / 360., 0.91, 0.5, 1.);
    t.density = Theme::studio().density;
    t
}

/// The active page tool.
pub fn tool() -> Tool {
    state().tool.get_untracked()
}

/// Sets the page tool, returning the new tool.
pub fn set_tool(tool: Tool) -> Tool {
    if tool != Tool::FillSign {
        crate::fillsign::leave_tool();
    }
    if tool != Tool::EditText {
        crate::edit_text::leave_tool();
    }
    if tool != Tool::Link {
        crate::content::leave_tool();
    }
    if tool != Tool::Snapshot && tool != Tool::ColumnSelect {
        crate::snapshot::leave_tool();
    }
    if tool != Tool::PrepareForm {
        crate::forms_author::leave_tool();
    }
    if tool != Tool::Measure {
        crate::measure::leave_tool();
    }
    if tool != Tool::Camera {
        crate::ocr::leave_camera();
    }
    if tool != Tool::Sign {
        crate::sign::leave_tool();
    }
    state().tool.set(tool);
    tool
}

/// Switches between the Select and Hand tools, returning the new tool.
pub fn toggle_hand_tool() -> Tool {
    let next = match state().tool.get_untracked() {
        Tool::Hand => Tool::Select,
        _ => Tool::Hand,
    };
    set_tool(next)
}

/// Writes `text` to the clipboard through the window's app handle.
pub fn write_to_clipboard(text: String) {
    let win = WINDOW.with(|w| w.borrow().clone());
    let Some((_, app)) = win else { return };
    spawn_local(async move {
        app.update(|cx| {
            cx.write_to_clipboard(ripplet::gpui::ClipboardItem::new_string(text));
        });
    })
    .detach();
}

/// Writes a PNG image to the clipboard through the window's app handle.
pub fn write_image_to_clipboard(png: Vec<u8>) {
    let win = WINDOW.with(|w| w.borrow().clone());
    let Some((_, app)) = win else { return };
    spawn_local(async move {
        app.update(|cx| {
            let image = ripplet::gpui::Image::from_bytes(ripplet::gpui::ImageFormat::Png, png);
            cx.write_to_clipboard(ripplet::gpui::ClipboardItem::new_image(&image));
        });
    })
    .detach();
}

/// Reads the system clipboard through the window's app handle, then calls
/// `f` on the UI thread with what it held.
pub fn read_clipboard_then(f: impl FnOnce(Option<ripplet::gpui::ClipboardItem>) + 'static) {
    let win = WINDOW.with(|w| w.borrow().clone());
    let Some((_, app)) = win else {
        f(None);
        return;
    };
    spawn_local(async move {
        let item = app.update(|cx| cx.read_from_clipboard());
        f(item);
    })
    .detach();
}

/// Toggles light and dark themes, returning whether light is now on.
pub fn toggle_theme() -> bool {
    let light = state().light;
    let on = !light.get_untracked();
    light.set(on);
    on
}

/// Sets the page layout mode.
pub fn set_mode(mode: ViewMode) {
    state().mode.set(mode);
}

/// Sets the view-only rotation, normalized to quarter turns.
pub fn set_rotation(degrees: u16) {
    state().rotation.set(normalize_rotation(degrees));
}

/// Rotates the view clockwise (`delta > 0`) or counterclockwise, returning
/// the new rotation in degrees.
pub fn rotate_view(clockwise: bool) -> u16 {
    let rotation = state().rotation.get_untracked();
    let next = if clockwise { (rotation + 90) % 360 } else { (rotation + 270) % 360 };
    set_rotation(next);
    next
}

/// Toggles read mode (hiding the title bar, menus, tabs, status bar and
/// sidebar), returning whether it is now on.
pub fn toggle_read_mode() -> bool {
    let read = state().read_mode;
    let on = !read.get_untracked();
    read.set(on);
    on
}

/// Leaves read mode.
pub fn exit_read_mode() {
    state().read_mode.set(false);
}

/// Whether read mode is on, without subscribing.
pub fn is_read_mode() -> bool {
    state().read_mode.get_untracked()
}

/// Toggles GPUI full screen on the main window, returning the requested state.
pub fn toggle_full_screen() -> bool {
    let on = !state().full_screen.get_untracked();
    set_full_screen(on);
    on
}

/// Sets the window's full-screen state through GPUI.
pub fn set_full_screen(on: bool) {
    state().full_screen.set(on);
    apply_full_screen(on);
}

fn apply_full_screen(on: bool) {
    let win = WINDOW.with(|w| w.borrow().clone());
    let Some((handle, mut app)) = win else { return };
    spawn_local(async move {
        let _ = handle.update(&mut app, |_, window, _| {
            if window.is_fullscreen() != on {
                window.toggle_fullscreen();
            }
        });
    })
    .detach();
}

/// The view state as automation JSON, with the document's position when one
/// is shown.
pub fn json(doc: Option<Doc>) -> Value {
    let s = state();
    let layout = s.layout_untracked();
    let light = s.light.get_untracked();
    let mut value = json!({
        "mode": layout.mode.as_str(),
        "layout": layout.mode.as_str(),
        "two_up": layout.mode == ViewMode::TwoUp,
        "continuous": layout.continuous(),
        "continuous_scroll": layout.continuous(),
        "two_up_continuous": layout.two_up_continuous,
        "two_up_cover": layout.cover,
        "rotation": layout.rotation,
        "theme": if light { "light" } else { "dark" },
        "light": light,
        "tool": s.tool.get_untracked().as_str(),
        "read_mode": s.read_mode.get_untracked(),
        "full_screen": s.full_screen.get_untracked(),
        "highlight_fields": s.highlight_fields.get_untracked(),
    });
    if let Some(doc) = doc
        && let Value::Object(map) = &mut value
    {
        map.insert("current_page".into(), json!(doc.current.get_untracked() + 1));
        map.insert("page_count".into(), json!(doc.page_count()));
        map.insert("zoom_percent".into(), json!((doc.zoom.get_untracked() * 100.).round()));
    }
    value
}

/// Restores the persisted two-up choices (used by `--two-paged` before the
/// first frame).
pub fn apply_two_paged() {
    set_mode(ViewMode::TwoUp);
}
