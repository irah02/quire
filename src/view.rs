//! View preferences: page layout, view rotation, the interface theme, read
//! mode and full screen.
//!
//! Layout, rotation and the theme survive restarts through Ripplet's
//! `persisted`/`persisted_with` signals. Read mode and full screen are
//! transient window states. The view's own layout lives in `viewer.rs`; this
//! module only holds the choices every part of the UI reads.

use std::cell::RefCell;
use std::collections::HashMap;

use ripplet::gpui::{AnyWindowHandle, AsyncApp, Hsla, ScrollHandle, Stateful, Window};
use ripplet::prelude::*;
use ripplet::ui::{Theme, Variant, button};
use ripplet::widgets::{parse_hex, to_hex};
use serde_json::{Value, json};

use crate::doc::{self, Doc};
use crate::viewer;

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
    /// Marquee zoom: drag a rectangle to zoom into it.
    MarqueeZoom,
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
            Tool::MarqueeZoom => "marquee-zoom",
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
    /// Whether pages show gaps between them.
    pub page_gaps: bool,
    /// Whether the floating tool strip is shown: pages keep clear of it.
    pub tool_strip: bool,
}

impl Default for ViewLayout {
    fn default() -> Self {
        ViewLayout {
            mode: ViewMode::Continuous,
            two_up_continuous: true,
            cover: false,
            rotation: 0,
            page_gaps: true,
            tool_strip: false,
        }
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

/// How the interface theme is chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    /// Follow the system's light/dark appearance.
    System,
    /// Always use the light theme.
    Light,
    /// Always use the dark theme.
    #[default]
    Dark,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(ThemeMode::System),
            "light" => Some(ThemeMode::Light),
            "dark" => Some(ThemeMode::Dark),
            _ => None,
        }
    }
}

/// The persisted view signals plus the transient window states.
#[derive(Clone, Copy)]
pub struct ViewState {
    pub mode: Signal<ViewMode>,
    pub two_up_continuous: Signal<bool>,
    pub two_up_cover: Signal<bool>,
    pub rotation: Signal<u16>,
    /// Light theme on (the default is dark).
    pub light: Signal<bool>,
    /// The chosen theme mode (system, light or dark).
    pub theme_mode: Signal<ThemeMode>,
    /// The accent colour as picked; the theme adjusts its shade to stay readable.
    pub accent: Signal<Hsla>,
    /// Whether the system currently reports a light appearance.
    pub system_light: Signal<bool>,
    /// Gap between pages in the continuous and two-up views.
    pub page_gaps: Signal<bool>,
    /// Show horizontal and vertical rulers along the page view edges.
    pub rulers: Signal<bool>,
    /// The active page tool (Select by default; Hand pans).
    pub tool: Signal<Tool>,
    pub read_mode: Signal<bool>,
    /// The requested full-screen state, mirrored for the status/automation.
    pub full_screen: Signal<bool>,
    /// Whether form fields are highlighted on the page.
    pub highlight_fields: Signal<bool>,
    /// Whether documents may run their scripts.
    pub scripts: Signal<bool>,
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
            page_gaps: self.page_gaps.get(),
            tool_strip: !self.read_mode.get(),
        }
    }

    /// The layout choices read without subscribing.
    pub fn layout_untracked(&self) -> ViewLayout {
        ViewLayout {
            mode: self.mode.get_untracked(),
            two_up_continuous: self.two_up_continuous.get_untracked(),
            cover: self.two_up_cover.get_untracked(),
            rotation: self.rotation.get_untracked(),
            page_gaps: self.page_gaps.get_untracked(),
            tool_strip: !self.read_mode.get_untracked(),
        }
    }

    /// The theme currently chosen.
    pub fn theme(&self) -> Theme {
        crate::look::theme(self.light.get(), self.accent.get())
    }
}

/// The Go to Page prompt's signals.
#[derive(Clone, Copy)]
struct GoDialog {
    open: Signal<bool>,
    text: Signal<String>,
    error: Signal<String>,
    doc: Signal<Option<Doc>>,
}

/// Preferences modal signals.
#[derive(Clone, Copy)]
struct PrefsDialog {
    open: Signal<bool>,
}

thread_local! {
    static STATE: RefCell<Option<ViewState>> = const { RefCell::new(None) };
    /// The main window and an app handle, for GPUI full screen.
    static WINDOW: RefCell<Option<(AnyWindowHandle, AsyncApp)>> = const { RefCell::new(None) };
    static GO_DIALOG: RefCell<Option<GoDialog>> = const { RefCell::new(None) };
    static PREFS_DIALOG: RefCell<Option<PrefsDialog>> = const { RefCell::new(None) };
}

/// Creates the persisted view state and records the window for full screen.
/// Call once in the app's root component setup.
pub fn init(ws: crate::doc::Workspace, window: &mut Window, cx: &mut ripplet::gpui::App) {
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
    let theme_mode = persisted_with(
        "view_theme_mode",
        ThemeMode::Dark,
        |m| m.as_str().to_string(),
        |name: String| ThemeMode::parse(&name),
    );
    let accent = persisted_with(
        "view_accent",
        crate::look::default_accent(),
        |c| to_hex(*c),
        |hex: String| parse_hex(&hex),
    );
    let system_light = signal(matches!(
        window.appearance(),
        ripplet::gpui::WindowAppearance::Light | ripplet::gpui::WindowAppearance::VibrantLight
    ));
    window
        .observe_window_appearance(move |window, _| {
            use ripplet::gpui::WindowAppearance::{Light, VibrantLight};
            system_light.set(matches!(window.appearance(), Light | VibrantLight));
        })
        .detach();
    let watcher = cx.new(|cx| {
        // The window manager can leave full screen too.
        cx.observe_window_bounds(window, |_: &mut (), window, _| {
            if let Some(state) = STATE.with(|s| *s.borrow())
                && state.full_screen.is_alive()
                && state.full_screen.get_untracked() != window.is_fullscreen()
            {
                state.full_screen.set(window.is_fullscreen());
            }
        })
        .detach();
        cx.observe_window_activation(window, |_: &mut (), window, _| {
            // The key's release goes to another window.
            if window.is_window_active() {
                crate::shared::window_entered();
            } else {
                crate::viewer::let_go_of_space();
                crate::shared::window_left();
            }
        })
        .detach();
    });
    on_cleanup(move || drop(watcher));
    let page_gaps = persisted("view_page_gaps", true);
    let rulers = persisted("view_rulers", false);
    let mode_now = theme_mode.get_untracked();
    let initial_light = match mode_now {
        ThemeMode::System => system_light.get_untracked(),
        ThemeMode::Light => true,
        ThemeMode::Dark => false,
    };
    untrack(|| {
        if light.get_untracked() != initial_light {
            light.set(initial_light);
        }
    });
    effect(move || {
        let mode = theme_mode.get();
        let on = match mode {
            ThemeMode::System => system_light.get(),
            ThemeMode::Light => true,
            ThemeMode::Dark => false,
        };
        untrack(|| {
            if light.get_untracked() != on {
                light.set(on);
            }
        });
    });
    let state = ViewState {
        mode,
        two_up_continuous,
        two_up_cover,
        rotation,
        light,
        theme_mode,
        accent,
        system_light,
        page_gaps,
        rulers,
        tool: signal(Tool::Select),
        read_mode: signal(false),
        full_screen: signal(false),
        highlight_fields: persisted("highlight_fields", false),
        scripts: persisted("document_scripts", true),
    };
    effect(move || {
        let on = state.scripts.get();
        crate::doc::with_session(|s| s.set_javascript(on));
    });
    STATE.with(|s| *s.borrow_mut() = Some(state));
    GO_DIALOG.with(|d| {
        *d.borrow_mut() = Some(GoDialog {
            open: signal(false),
            text: signal(String::new()),
            error: signal(String::new()),
            doc: signal(None),
        });
    });
    if let Some(go) = GO_DIALOG.with(|d| *d.borrow()) {
        doc::close_with_document(ws, go.open, move || go.doc.get().map(|d| d.id));
    }
    PREFS_DIALOG.with(|d| *d.borrow_mut() = Some(PrefsDialog { open: signal(false) }));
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

/// Changes the accent colour (kept between launches).
pub fn set_accent(color: Hsla) {
    state().accent.set(Hsla { a: 1., ..color });
}

/// The active page tool.
pub fn tool() -> Tool {
    state().tool.get_untracked()
}

/// Sets the page tool, returning the new tool.
pub fn set_tool(tool: Tool) -> Tool {
    if tool != Tool::FillSign && !crate::fillsign::may_leave() {
        return state().tool.get_untracked();
    }
    if tool != Tool::EditText && !crate::edit_text::leave_tool() {
        return state().tool.get_untracked();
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
    let s = state();
    let on = !s.light.get_untracked();
    s.light.set(on);
    s.theme_mode.set(if on { ThemeMode::Light } else { ThemeMode::Dark });
    on
}

/// Sets the theme mode (`system`, `light` or `dark`), returning whether the
/// resulting interface is light.
pub fn set_theme_mode(mode: ThemeMode) -> bool {
    let s = state();
    let on = match mode {
        ThemeMode::System => s.system_light.get_untracked(),
        ThemeMode::Light => true,
        ThemeMode::Dark => false,
    };
    s.light.set(on);
    s.theme_mode.set(mode);
    on
}

/// Toggles gaps between pages, returning whether gaps are now shown.
pub fn toggle_page_gaps() -> bool {
    let gaps = state().page_gaps;
    let on = !gaps.get_untracked();
    gaps.set(on);
    on
}

/// Toggles the page view rulers, returning whether they are now shown.
pub fn toggle_rulers() -> bool {
    let rulers = state().rulers;
    let on = !rulers.get_untracked();
    rulers.set(on);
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
        "page_gaps": layout.page_gaps,
        "rulers": s.rulers.get_untracked(),
        "theme": if light { "light" } else { "dark" },
        "theme_mode": s.theme_mode.get_untracked().as_str(),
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

/// Opens the Go to Page prompt for `doc`.
pub fn open_go_dialog(doc: Doc) {
    let Some(dialog) = GO_DIALOG.with(|d| *d.borrow()) else { return };
    let pages = doc.pages.get_untracked();
    let current = doc.current.get_untracked().min(pages.len().saturating_sub(1));
    let label = doc::page_label(&pages, current);
    untrack(|| {
        dialog.doc.set(Some(doc));
        dialog.text.set(label);
        dialog.error.set(String::new());
        dialog.open.set(true);
    });
}

fn confirm_go(dialog: GoDialog) {
    let Some(doc) = dialog.doc.get_untracked() else {
        dialog.open.set(false);
        return;
    };
    let raw = dialog.text.get_untracked();
    let pages = doc.pages.get_untracked();
    let spec = serde_json::Value::String(raw.trim().to_string());
    match doc::resolve_page(&pages, doc.current.get_untracked(), &spec) {
        Ok(page) => {
            viewer::show_page(doc, page);
            dialog.open.set(false);
            dialog.error.set(String::new());
        }
        Err(error) => dialog.error.set(error),
    }
}

fn go_body(dialog: GoDialog) -> impl IntoElement {
    let t = use_theme();
    let error = dialog.error.get();
    div()
        .w(px(380.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div().text_size(t.scaled(12.)).text_color(t.muted).child("Type a page number or a page label."),
        )
        .child(
            text_input(dialog.text)
                .key("go-page-input")
                .autofocus()
                .text_size(t.scaled(13.))
                .placeholder("Page number or label")
                .on_submit(move |_| confirm_go(dialog)),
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
                    button("view-go-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| dialog.open.set(false)),
                )
                .child(
                    button("view-go-ok", "Go", Variant::Primary).on_click(move |_, _, _| confirm_go(dialog)),
                ),
        )
}

/// Opens the Preferences modal.
pub fn open_preferences() {
    if let Some(prefs) = PREFS_DIALOG.with(|d| *d.borrow()) {
        prefs.open.set(true);
    }
}

fn close_preferences() {
    if let Some(prefs) = PREFS_DIALOG.with(|d| *d.borrow()) {
        prefs.open.set(false);
    }
}

/// The accent colours as swatches, then any other colour.
/// A dialog. Its contents may be 600 pixels wide, which a plain [`modal`]
/// has no room for beside its padding.
#[track_caller]
pub fn dialog<E: IntoElement>(
    open: Signal<bool>,
    title: impl Into<SharedString>,
    body: impl Fn() -> E + 'static,
) -> Component {
    wide_modal(open, title, 644., body)
}

/// The ready colours, and a picker for any other.
#[track_caller]
fn accent_row() -> Component {
    component(|| {
        let custom = signal(false);
        move |_, _| accent_choices(custom)
    })
}

fn accent_choices(custom: Signal<bool>) -> Div {
    let t = use_theme();
    let accent = state().accent;
    let now = to_hex(accent.get());
    let swatches = crate::look::ACCENTS.iter().map(|&(id, name, color)| {
        let color: Hsla = ripplet::gpui::rgb(color).into();
        let on = to_hex(color) == now;
        div()
            .id(SharedString::from(format!("prefs-accent-{id}")))
            .debug_selector(move || format!("prefs-accent-{id}"))
            .role(ripplet::gpui::Role::RadioButton)
            .aria_label(name)
            .aria_selected(on)
            .focusable()
            .tab_stop(true)
            .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
            .tooltip(tooltip(name))
            .size(px(28.))
            .p(px(3.))
            .rounded_full()
            .border_2()
            .border_color(if on { t.text } else { ripplet::gpui::transparent_black() })
            .cursor_pointer()
            .on_click(move |_, _, _| set_accent(color))
            .child(div().size_full().rounded_full().bg(color))
    });
    let row = div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(120.)).text_size(t.scaled(12.)).text_color(t.muted).child("Accent colour"))
        .child(div().flex().items_center().gap_1().children(swatches))
        .child(
            button("prefs-accent-more", "Custom…", ripplet::ui::Variant::Ghost)
                .on_click(move |_, _, _| custom.update(|c| *c = !*c)),
        );
    div().flex().flex_col().gap_3().child(row).when(custom.get(), |d| {
        d.child(
            div()
                .pl(px(132.))
                .debug_selector(|| "prefs-accent-custom".into())
                .child(color_picker("prefs-accent-custom", accent).no_alpha()),
        )
    })
}

fn preferences_body() -> impl IntoElement {
    let t = use_theme();
    let s = state();
    let mode = s.theme_mode.get();
    let gaps = s.page_gaps.get();
    let rulers = s.rulers.get();
    let _highlight = s.highlight_fields.get();
    div()
        .w(px(480.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(t.scaled(13.))
                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                .child("Appearance"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(120.)).text_size(t.scaled(12.)).text_color(t.muted).child("Theme"))
                .child(segmented(
                    "prefs-theme",
                    s.theme_mode,
                    [(ThemeMode::System, "System"), (ThemeMode::Light, "Light"), (ThemeMode::Dark, "Dark")],
                )),
        )
        .child(accent_row())
        .child(
            div()
                .text_size(t.scaled(13.))
                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                .pt_1()
                .child("Page view"),
        )
        .child(checkbox("prefs-page-gaps", s.page_gaps, "Show gaps between pages"))
        .child(checkbox("prefs-rulers", s.rulers, "Show rulers along the page view edges, in points"))
        .child(checkbox("prefs-highlight-fields", s.highlight_fields, "Highlight form fields"))
        .child(checkbox("prefs-read-mode", s.read_mode, "Read mode"))
        .child(
            div()
                .text_size(t.scaled(13.))
                .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
                .pt_1()
                .child("Documents"),
        )
        .child(checkbox("prefs-scripts", s.scripts, "Let documents run their scripts (forms that calculate)"))
        .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(format!(
            "Current: {} pages, {} theme, gaps {} · rulers {}",
            if gaps { "gapped" } else { "touching" },
            mode.as_str(),
            if gaps { "on" } else { "off" },
            if rulers { "on" } else { "off" }
        )))
        .child(
            div().flex().justify_end().gap_2().child(
                button("prefs-close", "Done", Variant::Primary).on_click(|_, _, _| close_preferences()),
            ),
        )
}

/// The app-wide Go to Page and Preferences modals.
pub fn dialogs() -> AnyElement {
    let Some(go) = GO_DIALOG.with(|d| *d.borrow()) else { return div().into_any_element() };
    let prefs_open = PREFS_DIALOG.with(|d| d.borrow().map_or(signal(false), |p| p.open));
    div()
        .child(crate::view::dialog(go.open, "Go to Page", move || go_body(go)))
        .child(crate::view::dialog(prefs_open, "Preferences", preferences_body))
        .into_any_element()
}

/// A long part of a dialog that scrolls by itself, with a bar: `most` pixels high, or as much as
/// the window has room for besides the `rest` of the dialog, its margins, title and buttons.
pub fn scrolling(id: &'static str, most: f32, rest: f32, content: impl IntoElement) -> Stateful<Div> {
    thread_local! {
        static HANDLES: RefCell<HashMap<&'static str, ScrollHandle>> = RefCell::default();
    }
    let scroll = HANDLES.with_borrow_mut(|h| h.entry(id).or_default().clone());
    let height = px(most.min(window_size().1 - rest).max(120.));
    div()
        .id(SharedString::from(format!("{id}-box")))
        .relative()
        .min_w_0()
        .child(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .max_h(height)
                .overflow_y_scroll()
                .track_scroll(&scroll)
                // Room for the ring around what has the focus, and for the bar.
                .pl(px(3.))
                .pr(px(12.))
                .py(px(3.))
                .child(content),
        )
        .child(scrollbar(id, &scroll))
        // Opened again, it starts at the top.
        .child(component(move || {
            on_cleanup(move || HANDLES.with_borrow_mut(|h| drop(h.remove(id))));
            |_, _| div()
        }))
}

/// Restores the persisted two-up choices (used by `--two-paged` before the
/// first frame).
pub fn apply_two_paged() {
    set_mode(ViewMode::TwoUp);
}

/// The height of every tool's options bar, so switching tools never moves
/// the page.
pub const TOOL_ROW_HEIGHT: f32 = 40.;
