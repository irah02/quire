//! Application menus: the File/Edit/View/... menus, including the Open Recent
//! submenu, as native menus where the platform has them and as an in-window
//! menu bar on Linux and Windows.
//!
//! Menu entries name commands by id; labels, shortcut hints and enabled
//! states come from the command registry, so menus, shortcuts and the
//! palette can never drift apart. The in-window menus are drawn with Ripplet
//! and GPUI's anchored and deferred elements, and the recent list comes from
//! [`crate::home`].

use std::cell::RefCell;

use ripplet::command::{Args, CommandInfo};
use ripplet::gpui::{
    App, Menu as NativeMenu, MenuItem as NativeMenuItem, MouseButton, Role, Window, anchored, deferred,
    point, px,
};
use ripplet::prelude::*;

use crate::doc::Workspace;
use crate::home;
use crate::view::use_theme;

/// One entry of a top-level menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A registered command, shown with its label, shortcut and enabled state.
    Cmd(&'static str),
    /// The Undo item, with the next undo step's label.
    Undo,
    /// The Redo item, with the next redo step's label.
    Redo,
    /// The Open Recent submenu: recent files, then Clear Recent Files.
    Recent,
    /// A named submenu with its entries.
    Submenu(&'static str, &'static [Entry]),
    /// A divider.
    Sep,
}

/// The application's menus in order.
pub fn layout() -> Vec<(&'static str, Vec<Entry>)> {
    use Entry::*;
    vec![
        (
            "File",
            vec![
                Cmd("file.open"),
                Recent,
                Cmd("file.pin_folder"),
                Sep,
                Submenu(
                    "Create",
                    &[
                        Cmd("create.file"),
                        Cmd("create.images"),
                        Cmd("create.clipboard"),
                        Sep,
                        Cmd("create.multiple"),
                        Cmd("create.multiple_separate"),
                        Sep,
                        Cmd("create.blank"),
                    ],
                ),
                Submenu(
                    "Export",
                    &[
                        Cmd("export.docx"),
                        Cmd("export.pptx"),
                        Cmd("export.image"),
                        Cmd("export.html"),
                        Sep,
                        Cmd("export.rtf"),
                        Cmd("export.text"),
                        Sep,
                        Cmd("export.all_images"),
                    ],
                ),
                Sep,
                Cmd("file.combine"),
                Cmd("doc.compare"),
                Sep,
                Cmd("file.save"),
                Cmd("file.save-as"),
                Cmd("file.revert"),
                Sep,
                Cmd("file.print"),
                Sep,
                Cmd("document.properties"),
                Cmd("document.sanitize"),
                Cmd("document.optimize"),
                Cmd("optimize.advanced"),
                Cmd("optimize.audit"),
                Cmd("file.word_count"),
                Sep,
                Cmd("file.split"),
                Sep,
                Cmd("file.close"),
                Cmd("file.close-others"),
                Cmd("file.close-all"),
                Cmd("file.reopen-closed"),
                Cmd("file.reveal"),
                Sep,
                Cmd("file.quit"),
            ],
        ),
        (
            "Edit",
            vec![
                Undo,
                Redo,
                Sep,
                Cmd("edit.copy"),
                Cmd("edit.select-all"),
                Cmd("find.selection"),
                Sep,
                Cmd("edit.text"),
                Cmd("edit.image"),
                Cmd("edit.edit_text"),
                Cmd("edit.link"),
                Sep,
                Cmd("edit.attach"),
                Cmd("edit.links_from_urls"),
                Cmd("edit.remove_links"),
                Sep,
                Cmd("edit.column_select"),
                Cmd("edit.snapshot"),
                Sep,
                Submenu(
                    "Page Decoration",
                    &[
                        Cmd("edit.header_footer"),
                        Cmd("edit.header_footer.update"),
                        Cmd("edit.header_footer.remove"),
                        Sep,
                        Cmd("edit.watermark"),
                        Cmd("edit.watermark.update"),
                        Cmd("edit.watermark.remove"),
                        Sep,
                        Cmd("edit.background"),
                        Cmd("edit.background.update"),
                        Cmd("edit.background.remove"),
                        Sep,
                        Cmd("edit.bates"),
                        Cmd("edit.bates_files"),
                    ],
                ),
                Sep,
                Cmd("find.show"),
                Cmd("find.next"),
                Cmd("find.previous"),
                Cmd("edit.replace"),
                Cmd("edit.advanced_search"),
                Sep,
                Cmd("palette.open"),
                Sep,
                Cmd("app.preferences"),
            ],
        ),
        (
            "View",
            vec![
                Cmd("view.continuous"),
                Cmd("view.single-page"),
                Cmd("view.two-up"),
                Cmd("view.two-up-continuous"),
                Cmd("view.two-up-cover"),
                Cmd("view.fit_width_scrolling"),
                Cmd("view.fit_one_page"),
                Sep,
                Cmd("view.page_gaps"),
                Cmd("view.rulers"),
                Sep,
                Cmd("view.select-tool"),
                Cmd("view.hand-tool"),
                Cmd("tool.comment"),
                Cmd("tool.redact"),
                Cmd("edit.edit_text"),
                Cmd("form.prepare"),
                Cmd("view.marquee_zoom"),
                Sep,
                Cmd("view.rotate-cw"),
                Cmd("view.rotate-ccw"),
                Sep,
                Cmd("view.zoom-in"),
                Cmd("view.zoom-out"),
                Sep,
                Cmd("view.fit-width"),
                Cmd("view.fit-page"),
                Cmd("view.fit_visible"),
                Cmd("view.actual-size"),
                Sep,
                Submenu(
                    "Theme",
                    &[
                        Cmd("view.toggle-theme"),
                        Sep,
                        Cmd("view.theme.system"),
                        Cmd("view.theme.light"),
                        Cmd("view.theme.dark"),
                    ],
                ),
                Sep,
                Cmd("view.full-screen"),
                Cmd("view.read-mode"),
                Sep,
                Cmd("view.focus_page_input"),
                Cmd("view.previous_view"),
                Cmd("view.next_view"),
                Cmd("view.next_tab"),
                Cmd("view.previous_tab"),
                Sep,
                Cmd("view.organize"),
                Cmd("view.all-tools"),
                Sep,
                Cmd("view.sidebar"),
                Cmd("ui.dock.reset"),
                Sep,
                Cmd("view.thumbnails"),
                Cmd("view.outline"),
                Cmd("view.comments"),
                Cmd("view.layers"),
                Cmd("view.attachments"),
                Cmd("view.fields"),
                Cmd("view.signatures"),
                Cmd("view.properties"),
                Sep,
                Cmd("view.highlight-fields"),
                Cmd("layers.reset"),
            ],
        ),
        (
            "Forms",
            vec![
                Cmd("view.fields"),
                Cmd("view.highlight-fields"),
                Sep,
                Cmd("form.prepare"),
                Cmd("form.detect"),
                Cmd("form.field.properties"),
                Cmd("form.delete"),
                Sep,
                Submenu(
                    "Add Field",
                    &[
                        Cmd("form.add.text"),
                        Cmd("form.add.text_table"),
                        Cmd("form.add.checkbox"),
                        Cmd("form.add.radio"),
                        Cmd("form.add.combo"),
                        Cmd("form.add.list"),
                        Cmd("form.add.button"),
                        Cmd("form.add.image"),
                        Cmd("form.add.date"),
                        Cmd("form.add.signature"),
                    ],
                ),
                Sep,
                Cmd("form.tab_order.row"),
                Cmd("form.tab_order.column"),
                Cmd("form.tab_order.structure"),
                Cmd("form.calculation_order"),
                Sep,
                Cmd("form.clear"),
                Cmd("form.flatten"),
                Sep,
                Cmd("form.import_data"),
                Cmd("form.export_data"),
                Cmd("form.merge_data"),
                Sep,
                Cmd("form.reset"),
            ],
        ),
        (
            "Sign",
            vec![
                Cmd("sign.digital"),
                Cmd("sign.certify"),
                Cmd("sign.certify_invisible"),
                Sep,
                Cmd("sign.validate"),
                Cmd("sign.panel"),
                Sep,
                Cmd("sign.fill.text"),
                Cmd("sign.fill.check"),
                Cmd("sign.fill.cross"),
                Cmd("sign.fill.dot"),
                Cmd("sign.fill.line"),
                Cmd("sign.fill.date"),
                Cmd("sign.fill.signature"),
                Cmd("sign.fill.initials"),
                Sep,
                Cmd("sign.fill.signature.change"),
                Cmd("sign.fill.initials.change"),
                Cmd("sign.fill.signature.remove"),
                Cmd("sign.fill.initials.remove"),
            ],
        ),
        (
            "Protect",
            vec![
                Cmd("protect.password"),
                Cmd("protect.unlock"),
                Cmd("protect.remove"),
                Sep,
                Cmd("protect.properties"),
            ],
        ),
        (
            "Comment",
            vec![
                Cmd("tool.comment"),
                Cmd("view.comments"),
                Sep,
                Cmd("annot.note"),
                Cmd("annot.freetext"),
                Cmd("annot.callout"),
                Cmd("annot.caret"),
                Cmd("annot.attach"),
                Sep,
                Cmd("annot.highlight"),
                Cmd("annot.underline"),
                Cmd("annot.strikeout"),
                Cmd("annot.squiggly"),
                Cmd("annot.freehand_highlight"),
                Cmd("annot.replace"),
                Sep,
                Cmd("annot.rectangle"),
                Cmd("annot.ellipse"),
                Cmd("annot.line"),
                Cmd("annot.arrow"),
                Cmd("annot.polygon"),
                Cmd("annot.polyline"),
                Cmd("annot.cloud"),
                Cmd("annot.ink"),
                Cmd("annot.eraser"),
                Sep,
                Cmd("comment.copy"),
                Cmd("comment.paste"),
                Cmd("comment.flatten"),
                Cmd("comment.hide_all"),
                Cmd("comment.stamp"),
                Sep,
                Cmd("comment.import"),
                Cmd("comment.export"),
                Cmd("comment.summarize"),
                Sep,
                Cmd("annot.edit"),
                Cmd("annot.delete"),
            ],
        ),
        (
            "Redact",
            vec![
                Cmd("tool.redact"),
                Cmd("redact.pages"),
                Cmd("redact.search"),
                Cmd("redact.properties"),
                Sep,
                Cmd("redact.mark-selection"),
                Cmd("redact.mark-matches"),
                Sep,
                Cmd("redact.apply"),
                Cmd("redact.clear"),
            ],
        ),
        (
            "Pages",
            vec![
                Cmd("view.organize"),
                Sep,
                Cmd("pages.rotate-left"),
                Cmd("pages.rotate-right"),
                Cmd("page.rotate_dialog"),
                Sep,
                Cmd("pages.move-earlier"),
                Cmd("pages.move-later"),
                Cmd("pages.move-to"),
                Sep,
                Cmd("pages.insert-blank"),
                Cmd("pages.insert-from-file"),
                Cmd("page.replace"),
                Cmd("pages.duplicate"),
                Cmd("page.duplicate_before"),
                Cmd("pages.reverse"),
                Sep,
                Cmd("pages.delete"),
                Cmd("page.crop"),
                Cmd("page.boxes"),
                Cmd("page.number"),
                Cmd("page.properties"),
                Sep,
                Cmd("page.copy"),
                Cmd("page.cut"),
                Cmd("page.paste"),
                Sep,
                Cmd("pages.select-all"),
                Sep,
                Cmd("bookmark.add"),
                Cmd("bookmark.from_structure"),
                Cmd("bookmark.from_text_styles"),
                Sep,
                Cmd("pages.extract"),
                Cmd("file.split"),
            ],
        ),
        (
            "Go",
            vec![
                Cmd("go.previous-page"),
                Cmd("go.next-page"),
                Sep,
                Cmd("go.first-page"),
                Cmd("go.last-page"),
            ],
        ),
        (
            "Measure",
            vec![
                Cmd("measure.distance"),
                Cmd("measure.perimeter"),
                Cmd("measure.area"),
                Sep,
                Cmd("measure.scale"),
                Cmd("measure.info"),
                Cmd("measure.snap"),
                Cmd("measure.export"),
            ],
        ),
        (
            "Scan & OCR",
            vec![
                Cmd("ocr.recognize"),
                Cmd("ocr.correct"),
                Sep,
                Cmd("ocr.enhance"),
                Cmd("ocr.enhance_camera"),
                Sep,
                Cmd("ocr.recognize_batch"),
            ],
        ),
        (
            "Accessibility",
            vec![
                Cmd("a11y.check"),
                Cmd("a11y.find_untagged"),
                Cmd("a11y.report"),
                Sep,
                Cmd("a11y.autotag"),
                Cmd("a11y.autotag_fields"),
                Cmd("a11y.alt_text"),
                Sep,
                Cmd("a11y.reading_options"),
                Cmd("a11y.tags"),
            ],
        ),
        (
            "Prepress",
            vec![
                Cmd("prepress.marks"),
                Cmd("prepress.marks.remove"),
                Sep,
                Cmd("prepress.convert_colors"),
                Cmd("prepress.hairlines"),
            ],
        ),
        ("Standards", vec![Cmd("standards.pdfa")]),
        (
            "Actions",
            vec![Cmd("actions.wizard"), Sep, Cmd("actions.distribution"), Cmd("actions.optimize_scans")],
        ),
        ("JavaScript", vec![Cmd("tools.js_console"), Cmd("tools.document_js")]),
        ("Help", vec![Cmd("help.shortcuts"), Sep, Cmd("help.about")]),
    ]
}

fn lookup<'a>(all: &'a [CommandInfo], id: &str) -> Option<&'a CommandInfo> {
    all.iter().find(|c| c.id.as_ref() == id)
}

// ===========================================================================
// Native menus
// ===========================================================================

/// A menu action run from the platform's native menu bar.
#[derive(Clone, PartialEq, Debug)]
struct RunMenu {
    slot: usize,
}

impl ripplet::gpui::Action for RunMenu {
    fn boxed_clone(&self) -> Box<dyn ripplet::gpui::Action> {
        Box::new(self.clone())
    }

    fn partial_eq(&self, action: &dyn ripplet::gpui::Action) -> bool {
        action.as_any().downcast_ref::<Self>().is_some_and(|other| other == self)
    }

    fn name(&self) -> &'static str {
        "quire_menubar::RunMenu"
    }

    fn name_for_type() -> &'static str
    where
        Self: Sized,
    {
        "quire_menubar::RunMenu"
    }

    fn build(_value: serde_json::Value) -> ripplet::gpui::Result<Box<dyn ripplet::gpui::Action>> {
        Ok(Box::new(Self { slot: 0 }))
    }
}

thread_local! {
    /// Actions for the native menus, by slot (`id`, recent index).
    static ACTIONS: RefCell<Vec<(String, Option<i64>)>> = const { RefCell::new(Vec::new()) };
}

fn push_action(id: &str, index: Option<i64>) -> usize {
    ACTIONS.with(|actions| {
        let mut actions = actions.borrow_mut();
        actions.push((id.to_string(), index));
        actions.len() - 1
    })
}

/// What people see of a native menu, for only replacing the menus when it
/// changed.
#[derive(Clone, PartialEq, Eq)]
enum Shape {
    Sep,
    Item(String),
    Sub(String, Vec<Shape>, bool),
}

/// Installs the native menu action handler and keeps the platform's menu bar
/// in step with the commands and recent files. Call once in app setup.
pub fn install(cx: &mut App, ws: Workspace) {
    cx.on_action(|action: &RunMenu, cx: &mut App| {
        let entry = ACTIONS.with(|actions| actions.borrow().get(action.slot).cloned());
        if let Some((id, index)) = entry {
            cx.defer(move |_| {
                let args = match index {
                    Some(index) => Args::new().with("index", index),
                    None => Args::new(),
                };
                command::trigger(&id, args);
            });
        }
    });
    let app = cx.to_async();
    let mut last: Option<Vec<(String, Vec<Shape>)>> = None;
    effect(move || {
        let all = command::commands();
        let (menus, shape) = build_native(ws, &all);
        if last.as_ref() == Some(&shape) {
            return;
        }
        last = Some(shape);
        let app = app.clone();
        spawn_local(async move {
            app.update(|cx| cx.set_menus(menus));
        })
        .detach();
    });
}

fn build_native(ws: Workspace, all: &[CommandInfo]) -> (Vec<NativeMenu>, Vec<(String, Vec<Shape>)>) {
    ACTIONS.with(|actions| actions.borrow_mut().clear());
    let undo_label = ws.doc().and_then(|d| d.undo.get());
    let redo_label = ws.doc().and_then(|d| d.redo.get());
    let mut menus = Vec::new();
    let mut shapes = Vec::new();
    for (name, entries) in layout() {
        let mut items = Vec::new();
        let mut shape = Vec::new();
        for entry in entries {
            push_native_entry(
                entry,
                all,
                undo_label.as_deref(),
                redo_label.as_deref(),
                &mut items,
                &mut shape,
            );
        }
        menus.push(NativeMenu::new(name).items(items));
        shapes.push((name.to_string(), shape));
    }
    (menus, shapes)
}

/// Whether any command inside `entries` is enabled.
fn entries_enabled(entries: &[Entry], all: &[CommandInfo]) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Cmd(id) => lookup(all, id).is_some_and(|c| c.enabled),
        Entry::Submenu(_, children) => entries_enabled(children, all),
        Entry::Undo | Entry::Redo => true,
        Entry::Recent | Entry::Sep => false,
    })
}

/// Adds one menu entry (and any submenu entries) to a native menu.
fn push_native_entry(
    entry: Entry,
    all: &[CommandInfo],
    undo_label: Option<&str>,
    redo_label: Option<&str>,
    items: &mut Vec<NativeMenuItem>,
    shape: &mut Vec<Shape>,
) {
    match entry {
        Entry::Sep => {
            items.push(NativeMenuItem::separator());
            shape.push(Shape::Sep);
        }
        Entry::Cmd(id) => {
            let info = lookup(all, id);
            let label = info.map_or_else(|| id.to_string(), |c| c.label.to_string());
            let enabled = info.is_some_and(|c| c.enabled);
            let slot = push_action(id, None);
            items.push(NativeMenuItem::action(label.clone(), RunMenu { slot }).disabled(!enabled));
            shape.push(Shape::Item(format!("{id}|{label}|{enabled}")));
        }
        Entry::Undo | Entry::Redo => {
            let redo = matches!(entry, Entry::Redo);
            let (id, step, base) =
                if redo { ("edit.redo", redo_label, "Redo") } else { ("edit.undo", undo_label, "Undo") };
            let label = step.map_or_else(|| base.to_string(), |step| format!("{base} {step}"));
            let enabled = step.is_some();
            let slot = push_action(id, None);
            items.push(NativeMenuItem::action(label.clone(), RunMenu { slot }).disabled(!enabled));
            shape.push(Shape::Item(format!("{id}|{label}|{enabled}")));
        }
        Entry::Recent => {
            let recents = home::recent_entries();
            let mut sub = Vec::new();
            let mut sub_shape = Vec::new();
            if recents.is_empty() {
                sub.push(
                    NativeMenuItem::action("No recent files", RunMenu { slot: usize::MAX }).disabled(true),
                );
                sub_shape.push(Shape::Item("none".to_string()));
            } else {
                for (i, recent) in recents.iter().enumerate() {
                    let slot = push_action("file.recent", Some(i as i64));
                    sub.push(NativeMenuItem::action(recent.name.clone(), RunMenu { slot }));
                    sub_shape.push(Shape::Item(format!("{i}|{}", recent.path)));
                }
                sub.push(NativeMenuItem::separator());
                sub_shape.push(Shape::Sep);
                let info = lookup(all, "file.clear-recent");
                let label = info.map_or_else(|| "Clear Recent Files".to_string(), |c| c.label.to_string());
                let enabled = info.is_some_and(|c| c.enabled);
                let slot = push_action("file.clear-recent", None);
                sub.push(NativeMenuItem::action(label, RunMenu { slot }).disabled(!enabled));
                sub_shape.push(Shape::Item(format!("clear|{enabled}")));
            }
            let disabled = recents.is_empty();
            let menu = NativeMenu::new("Open Recent").items(sub).disabled(disabled);
            items.push(NativeMenuItem::submenu(menu));
            let key = recents.iter().map(|r| r.path.clone()).collect::<Vec<_>>().join("|");
            shape.push(Shape::Sub(format!("recent|{disabled}|{key}"), sub_shape, disabled));
        }
        Entry::Submenu(label, children) => {
            let mut sub = Vec::new();
            let mut sub_shape = Vec::new();
            for child in children {
                push_native_entry(*child, all, undo_label, redo_label, &mut sub, &mut sub_shape);
            }
            let disabled = !entries_enabled(children, all);
            items.push(NativeMenuItem::submenu(NativeMenu::new(label).items(sub).disabled(disabled)));
            shape.push(Shape::Sub(format!("sub|{label}|{disabled}"), sub_shape, disabled));
        }
    }
}

// ===========================================================================
// In-window menu bar
// ===========================================================================

/// The in-window menu bar, rendered in the title bar where the platform has
/// no native menu bar (Linux and Windows).
pub fn bar(ws: Workspace) -> Component {
    component(move || {
        let active: Signal<Option<usize>> = signal(None);
        let recent_open = signal(false);
        let sub_open: Signal<Option<usize>> = signal(None);
        shortcut_when(
            "escape",
            move || active.get().is_some(),
            move |_, _| {
                active.set(None);
                recent_open.set(false);
                sub_open.set(None);
            },
        );
        move |window: &mut Window, _| render(ws, active, recent_open, sub_open, window)
    })
}

fn render(
    ws: Workspace,
    active: Signal<Option<usize>>,
    recent_open: Signal<bool>,
    sub_open: Signal<Option<usize>>,
    window: &mut Window,
) -> AnyElement {
    // macOS draws the app's menus in the platform menu bar (`install`), not in
    // the window.
    if cfg!(target_os = "macos") {
        return div().into_any_element();
    }
    let t = use_theme();
    let all = command::commands();
    let recents = home::recent_entries();
    let undo_label = ws.doc().and_then(|d| d.undo.get());
    let redo_label = ws.doc().and_then(|d| d.redo.get());
    let active_now = active.get();
    let recent_now = recent_open.get();
    let sub_now = sub_open.get();
    let viewport = window.viewport_size();
    let defs = layout();
    let mut row =
        div().id("quire-menubar").debug_selector(|| "quire-menubar".into()).flex().items_center().gap_1();

    for (menu_index, (name, entries)) in defs.iter().enumerate() {
        let is_open = active_now == Some(menu_index);
        let menu_name = *name;
        let trigger = div()
            .id(("quire-menubar-btn", menu_index))
            .debug_selector(move || format!("menubar-{menu_name}"))
            .role(Role::Button)
            .aria_label(menu_name)
            .px_2()
            .h(t.scaled(24.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .cursor_pointer()
            .text_color(t.text)
            .text_size(t.scaled(14.))
            .when(is_open, |d| d.bg(t.border))
            .hover(move |s| s.bg(t.border.opacity(0.7)))
            .on_click(move |_, _, _| {
                if active.get_untracked() == Some(menu_index) {
                    active.set(None);
                } else {
                    active.set(Some(menu_index));
                }
                recent_open.set(false);
                sub_open.set(None);
            })
            .child(menu_name);
        let mut wrapper = div().flex().flex_col().child(trigger);
        if is_open {
            let ctx = MenuContext {
                all: &all,
                recents: &recents,
                undo_label: undo_label.as_deref(),
                redo_label: redo_label.as_deref(),
                active,
                recent_open,
                recent_now,
                sub_open,
                sub_now,
            };
            let panel = div()
                .id(("quire-menubar-menu", menu_index))
                .occlude()
                .min_w(px(240.))
                .p_1()
                .flex()
                .flex_col()
                .rounded_md()
                .border_1()
                .border_color(t.border)
                .bg(t.surface)
                .text_color(t.text)
                .text_size(t.scaled(14.))
                .shadow_lg()
                .children(build_rows(&ctx, entries, "quire-menu"));
            wrapper = wrapper
                .child(deferred(anchored().snap_to_window_with_margin(px(8.)).child(panel)).with_priority(1));
        }
        row = row.child(wrapper);
    }

    if active_now.is_some() {
        let backdrop = div()
            .id("quire-menubar-backdrop")
            .occlude()
            .w(viewport.width)
            .h(viewport.height - px(36.))
            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                active.set(None);
                recent_open.set(false);
                sub_open.set(None);
            });
        row =
            row.child(deferred(anchored().position(point(px(0.), px(36.))).child(backdrop)).with_priority(0));
    }
    row.into_any_element()
}

struct MenuContext<'a> {
    all: &'a [CommandInfo],
    recents: &'a [home::RecentEntry],
    undo_label: Option<&'a str>,
    redo_label: Option<&'a str>,
    active: Signal<Option<usize>>,
    recent_open: Signal<bool>,
    recent_now: bool,
    sub_open: Signal<Option<usize>>,
    sub_now: Option<usize>,
}

fn build_rows(ctx: &MenuContext<'_>, entries: &[Entry], prefix: &str) -> Vec<AnyElement> {
    let t = use_theme();
    let active = ctx.active;
    let recent_open = ctx.recent_open;
    let sub_open = ctx.sub_open;
    let mut rows = Vec::new();
    for (row_index, entry) in entries.iter().enumerate() {
        match entry {
            Entry::Sep => {
                rows.push(div().my_1().h(px(1.)).bg(t.border).into_any_element());
            }
            Entry::Cmd(id) => {
                let info = lookup(ctx.all, id);
                let label = info.map_or_else(|| id.to_string(), |c| c.label.to_string());
                let hint = info.and_then(|c| c.keys.as_ref().map(|k| k.to_string()));
                let enabled = info.is_some_and(|c| c.enabled);
                let action_id = info.map_or_else(|| id.to_string(), |c| c.id.to_string());
                rows.push(menu_item_row(
                    format!("{prefix}-row-{row_index}"),
                    format!("menu-item-{label}"),
                    label,
                    hint,
                    enabled,
                    false,
                    move || {
                        active.set(None);
                        recent_open.set(false);
                        sub_open.set(None);
                        command::trigger(&action_id, Args::new());
                    },
                ));
            }
            Entry::Undo | Entry::Redo => {
                let redo = matches!(entry, Entry::Redo);
                let (id, step, base, fallback) = if redo {
                    ("edit.redo", ctx.redo_label, "Redo", "mod-shift-z")
                } else {
                    ("edit.undo", ctx.undo_label, "Undo", "mod-z")
                };
                let label = step.map_or_else(|| base.to_string(), |step| format!("{base} {step}"));
                let hint = lookup(ctx.all, id)
                    .and_then(|c| c.keys.as_ref().map(|k| k.to_string()))
                    .unwrap_or_else(|| command::format_keys(fallback));
                let enabled = step.is_some();
                let action_id = id.to_string();
                rows.push(menu_item_row(
                    format!("{prefix}-row-{row_index}"),
                    format!("menu-item-{label}"),
                    label,
                    Some(hint),
                    enabled,
                    false,
                    move || {
                        active.set(None);
                        recent_open.set(false);
                        sub_open.set(None);
                        command::trigger(&action_id, Args::new());
                    },
                ));
            }
            Entry::Recent => {
                rows.push(recent_submenu(ctx, row_index));
            }
            Entry::Submenu(label, children) => {
                rows.push(submenu_row(ctx, row_index, label, children, prefix));
            }
        }
    }
    rows
}

fn submenu_row(
    ctx: &MenuContext<'_>,
    row_index: usize,
    label: &'static str,
    children: &'static [Entry],
    prefix: &str,
) -> AnyElement {
    let t = use_theme();
    let sub_open = ctx.sub_open;
    let open = ctx.sub_now == Some(row_index);
    let enabled = entries_enabled(children, ctx.all);
    let fg = if enabled { t.text } else { t.muted.opacity(0.6) };
    let trigger = div()
        .id(format!("{prefix}-sub-trigger-{row_index}"))
        .debug_selector(move || format!("menu-item-{label}"))
        .role(Role::MenuItem)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .px_2()
        .h(t.scaled(28.))
        .rounded(px(4.))
        .text_color(fg)
        .when(enabled, |d| d.cursor_pointer())
        .when(open, |d| d.bg(t.border.opacity(0.7)))
        .when(enabled, |d| {
            d.hover(move |s| s.bg(t.border.opacity(0.7))).on_hover(move |hovered, _, _| {
                if *hovered && sub_open.get_untracked() != Some(row_index) {
                    sub_open.set(Some(row_index));
                }
            })
        })
        .on_click(move |_, _, _| {
            if enabled {
                sub_open.update(|current| {
                    *current = if *current == Some(row_index) { None } else { Some(row_index) };
                });
            }
        })
        .child(label)
        .child(icon(Icon::ChevronRight).size(px(14.)).text_color(t.muted));
    let mut wrapper = div().flex().flex_col().w_full().child(trigger);
    if open && enabled {
        let sub_prefix = format!("{prefix}-sub-{row_index}");
        let mut sub = div()
            .id(format!("{sub_prefix}-panel"))
            .occlude()
            .min_w(px(240.))
            .p_1()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_color(t.text)
            .text_size(t.scaled(14.))
            .shadow_lg();
        for row in build_rows(ctx, children, &sub_prefix) {
            sub = sub.child(row);
        }
        wrapper = wrapper
            .child(deferred(anchored().snap_to_window_with_margin(px(8.)).child(sub)).with_priority(2));
    }
    wrapper.into_any_element()
}

fn recent_submenu(ctx: &MenuContext<'_>, row_index: usize) -> AnyElement {
    let t = use_theme();
    let active = ctx.active;
    let recent_open = ctx.recent_open;
    let sub_open = ctx.sub_open;
    let trigger = div()
        .id(("quire-recent-trigger", row_index))
        .debug_selector(|| "menu-item-Open Recent".into())
        .role(Role::MenuItem)
        .aria_label("Open Recent")
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .px_2()
        .h(t.scaled(28.))
        .rounded(px(4.))
        .cursor_pointer()
        .text_color(t.text)
        .when(ctx.recent_now, |d| d.bg(t.border.opacity(0.7)))
        .hover(move |s| s.bg(t.border.opacity(0.7)))
        .on_hover(move |hovered, _, _| {
            if *hovered && !recent_open.get_untracked() {
                recent_open.set(true);
            }
        })
        .on_click(move |_, _, _| recent_open.update(|open| *open = !*open))
        .child("Open Recent")
        .child(icon(Icon::ChevronRight).size(px(14.)).text_color(t.muted));
    let mut wrapper = div().flex().flex_col().w_full().child(trigger);
    if ctx.recent_now {
        let mut sub = div()
            .id("quire-recent-submenu")
            .occlude()
            .min_w(px(240.))
            .p_1()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_color(t.text)
            .text_size(t.scaled(14.))
            .shadow_lg();
        if ctx.recents.is_empty() {
            sub = sub.child(
                div()
                    .px_2()
                    .h(t.scaled(28.))
                    .flex()
                    .items_center()
                    .text_color(t.muted.opacity(0.7))
                    .child("No recent files"),
            );
        } else {
            for (i, entry) in ctx.recents.iter().enumerate() {
                let missing = !std::path::Path::new(&entry.path).is_file();
                let hint = if missing {
                    Some("Missing".to_string())
                } else {
                    std::path::Path::new(&entry.path)
                        .parent()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                };
                let action_id = "file.recent";
                let index = i as i64;
                sub = sub.child(menu_item_row(
                    ("quire-recent-item", i),
                    format!("recent-item-{i}"),
                    entry.name.clone(),
                    hint,
                    !missing,
                    false,
                    move || {
                        active.set(None);
                        recent_open.set(false);
                        sub_open.set(None);
                        command::trigger(action_id, Args::new().with("index", index));
                    },
                ));
            }
            sub = sub.child(div().my_1().h(px(1.)).bg(t.border));
            let info = lookup(ctx.all, "file.clear-recent");
            let label = info.map_or_else(|| "Clear Recent Files".to_string(), |c| c.label.to_string());
            let enabled = info.is_some_and(|c| c.enabled);
            sub = sub.child(menu_item_row(
                ("quire-recent-clear", 0usize),
                "menu-item-Clear Recent Files".to_string(),
                label,
                None,
                enabled,
                false,
                move || {
                    active.set(None);
                    recent_open.set(false);
                    sub_open.set(None);
                    command::trigger("file.clear-recent", Args::new());
                },
            ));
        }
        wrapper = wrapper
            .child(deferred(anchored().snap_to_window_with_margin(px(8.)).child(sub)).with_priority(2));
    }
    wrapper.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn menu_item_row(
    id: impl Into<ElementId>,
    selector: String,
    label: String,
    hint: Option<String>,
    enabled: bool,
    danger: bool,
    action: impl Fn() + 'static,
) -> AnyElement {
    let t = use_theme();
    let fg = if !enabled {
        t.muted.opacity(0.6)
    } else if danger {
        t.danger
    } else {
        t.text
    };
    let mut row = div()
        .id(id)
        .debug_selector(move || selector.clone())
        .role(Role::MenuItem)
        .aria_label(label.clone())
        .px_2()
        .h(t.scaled(28.))
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .rounded(px(4.))
        .text_color(fg)
        .child(label);
    if enabled {
        row = row
            .cursor_pointer()
            .hover(move |s| s.bg(t.border.opacity(0.7)))
            .on_click(move |_, _, _| action());
    }
    if let Some(hint) = hint {
        row = row.child(div().text_xs().text_color(t.muted).child(hint));
    }
    row.into_any_element()
}
