//! Application menus: the File/Edit/View/... menus, including the Open Recent
//! submenu, as native menus where the platform has them and as an in-window
//! menu bar on Linux and Windows.
//!
//! Menu entries name commands by id; labels, shortcut hints and enabled
//! states come from the command registry, so menus, shortcuts and the
//! palette can never drift apart. Ripplet draws the menus; the recent list
//! comes from [`crate::home`].

use std::time::Duration;

use ripplet::command::Args;
use ripplet::gpui::{App, Role};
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
                Submenu(
                    "New",
                    &[
                        Cmd("create.blank"),
                        Sep,
                        Cmd("create.file"),
                        Cmd("create.images"),
                        Cmd("create.clipboard"),
                        Sep,
                        Cmd("create.multiple"),
                        Cmd("create.multiple_separate"),
                    ],
                ),
                Sep,
                Cmd("file.save"),
                Cmd("file.save-as"),
                Cmd("file.revert"),
                Submenu(
                    "Export",
                    &[
                        Cmd("export.image"),
                        Cmd("export.text"),
                        Cmd("export.all_images"),
                        Sep,
                        Cmd("export.docx"),
                        Cmd("export.pptx"),
                        Cmd("export.html"),
                        Cmd("export.rtf"),
                    ],
                ),
                Sep,
                Cmd("file.print"),
                Sep,
                Cmd("document.properties"),
                Cmd("file.reveal"),
                Sep,
                Cmd("file.close"),
                Cmd("file.close-others"),
                Cmd("file.close-all"),
                Cmd("file.reopen-closed"),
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
                Cmd("find.selection"),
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
                Cmd("view.select-tool"),
                Cmd("view.hand-tool"),
                Sep,
                Submenu(
                    "Page Layout",
                    &[
                        Cmd("view.continuous"),
                        Cmd("view.single-page"),
                        Sep,
                        Cmd("view.two-up-continuous"),
                        Cmd("view.two-up"),
                        Cmd("view.two-up-cover"),
                    ],
                ),
                Submenu("Rotate View", &[Cmd("view.rotate-cw"), Cmd("view.rotate-ccw")]),
                Sep,
                Cmd("view.zoom-in"),
                Cmd("view.zoom-out"),
                Cmd("view.fit-width"),
                Cmd("view.fit-page"),
                Cmd("view.fit_visible"),
                Cmd("view.actual-size"),
                Sep,
                Cmd("view.sidebar"),
                Submenu(
                    "Research Board",
                    &[
                        Cmd("view.board"),
                        Sep,
                        Cmd("board.add"),
                        Cmd("board.add-area"),
                        Cmd("board.note"),
                        Sep,
                        Cmd("board.tidy"),
                        Cmd("board.copy"),
                        Cmd("board.new"),
                    ],
                ),
                Submenu(
                    "Panels",
                    &[
                        Cmd("view.thumbnails"),
                        Cmd("view.outline"),
                        Cmd("view.comments"),
                        Cmd("view.fields"),
                        Cmd("view.properties"),
                    ],
                ),
                Submenu(
                    "Go To",
                    &[
                        Cmd("go.previous-page"),
                        Cmd("go.next-page"),
                        Sep,
                        Cmd("go.first-page"),
                        Cmd("go.last-page"),
                    ],
                ),
                Sep,
                Cmd("aloud.toggle"),
                Cmd("view.read-mode"),
                Cmd("view.full-screen"),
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
                Submenu(
                    "Accent Colour",
                    &[
                        Cmd("view.accent.red"),
                        Cmd("view.accent.orange"),
                        Cmd("view.accent.yellow"),
                        Cmd("view.accent.green"),
                        Cmd("view.accent.teal"),
                        Cmd("view.accent.blue"),
                        Cmd("view.accent.violet"),
                        Cmd("view.accent.grey"),
                        Sep,
                        Cmd("app.preferences"),
                    ],
                ),
            ],
        ),
        (
            "Tools",
            vec![
                Cmd("view.all-tools"),
                Sep,
                Submenu(
                    "Edit PDF",
                    &[
                        Cmd("edit.edit_text"),
                        Cmd("edit.text"),
                        Cmd("edit.image"),
                        Cmd("edit.link"),
                        Cmd("fonts.download"),
                        Sep,
                        Cmd("edit.watermark"),
                        Cmd("edit.header_footer"),
                        Cmd("edit.background"),
                        Cmd("edit.bates"),
                        Sep,
                        Cmd("edit.attach"),
                    ],
                ),
                Submenu(
                    "Comment",
                    &[
                        Cmd("tool.comment"),
                        Cmd("view.comments"),
                        Sep,
                        Cmd("annot.note"),
                        Cmd("annot.highlight"),
                        Cmd("annot.underline"),
                        Cmd("annot.strikeout"),
                        Sep,
                        Cmd("annot.freetext"),
                        Cmd("annot.ink"),
                        Cmd("annot.rectangle"),
                        Cmd("annot.ellipse"),
                        Cmd("annot.line"),
                        Cmd("annot.arrow"),
                        Sep,
                        Cmd("annot.edit"),
                        Cmd("annot.delete"),
                    ],
                ),
                Submenu(
                    "Fill & Sign",
                    &[
                        Cmd("sign.fill.signature"),
                        Cmd("sign.fill.initials"),
                        Sep,
                        Cmd("sign.fill.text"),
                        Cmd("sign.fill.date"),
                        Cmd("sign.fill.check"),
                        Cmd("sign.fill.cross"),
                        Cmd("sign.fill.dot"),
                        Cmd("sign.fill.line"),
                        Sep,
                        Cmd("sign.fill.signature.change"),
                        Cmd("sign.fill.initials.change"),
                        Cmd("sign.fill.signature.remove"),
                        Cmd("sign.fill.initials.remove"),
                        Sep,
                        Cmd("sign.digital"),
                        Cmd("sign.certify"),
                        Cmd("sign.validate"),
                        Cmd("sign.panel"),
                    ],
                ),
                Submenu(
                    "Forms",
                    &[
                        Cmd("form.prepare"),
                        Cmd("form.detect"),
                        Sep,
                        Cmd("view.fields"),
                        Cmd("view.highlight-fields"),
                        Sep,
                        Cmd("form.import_data"),
                        Cmd("form.export_data"),
                        Cmd("form.flatten"),
                        Cmd("form.reset"),
                    ],
                ),
                Submenu(
                    "Redact",
                    &[
                        Cmd("tool.redact"),
                        Sep,
                        Cmd("redact.mark-selection"),
                        Cmd("redact.mark-matches"),
                        Cmd("redact.search"),
                        Cmd("redact.pages"),
                        Sep,
                        Cmd("redact.apply"),
                        Cmd("redact.clear"),
                    ],
                ),
                Submenu(
                    "Scan & OCR",
                    &[
                        Cmd("ocr.recognize"),
                        Cmd("ocr.correct"),
                        Sep,
                        Cmd("ocr.enhance"),
                        Cmd("ocr.recognize_batch"),
                    ],
                ),
                Submenu(
                    "Measure",
                    &[
                        Cmd("measure.distance"),
                        Cmd("measure.perimeter"),
                        Cmd("measure.area"),
                        Sep,
                        Cmd("measure.scale"),
                        Cmd("measure.snap"),
                        Cmd("measure.export"),
                    ],
                ),
                Submenu(
                    "Accessibility",
                    &[
                        Cmd("a11y.check"),
                        Cmd("a11y.autotag"),
                        Cmd("a11y.alt_text"),
                        Sep,
                        Cmd("a11y.reading_options"),
                        Cmd("a11y.tags"),
                    ],
                ),
                Submenu(
                    "Print Production",
                    &[
                        Cmd("prepress.marks"),
                        Cmd("prepress.convert_colors"),
                        Cmd("prepress.hairlines"),
                        Sep,
                        Cmd("standards.pdfa"),
                        Sep,
                        Cmd("actions.wizard"),
                        Cmd("tools.js_console"),
                    ],
                ),
                Cmd("doc.compare"),
                Cmd("comment.carry_over"),
                Sep,
                Cmd("view.organize"),
                Cmd("file.combine"),
                Cmd("file.split"),
                Sep,
                Submenu(
                    "Protect",
                    &[
                        Cmd("protect.password"),
                        Cmd("protect.unlock"),
                        Cmd("protect.remove"),
                        Sep,
                        Cmd("protect.properties"),
                    ],
                ),
                Cmd("document.optimize"),
                Cmd("document.sanitize"),
            ],
        ),
        (
            "Pages",
            vec![
                Cmd("view.organize"),
                Sep,
                Cmd("pages.insert-blank"),
                Cmd("pages.insert-from-file"),
                Cmd("pages.duplicate"),
                Cmd("pages.extract"),
                Sep,
                Cmd("pages.rotate-left"),
                Cmd("pages.rotate-right"),
                Cmd("page.rotate_dialog"),
                Sep,
                Cmd("pages.move-earlier"),
                Cmd("pages.move-later"),
                Cmd("pages.move-to"),
                Cmd("pages.reverse"),
                Sep,
                Cmd("pages.select-all"),
                Cmd("pages.delete"),
            ],
        ),
        (
            "Help",
            vec![
                Cmd("help.shortcuts"),
                Cmd("help.whats-new"),
                Sep,
                Cmd("help.check-updates"),
                Cmd("help.auto-updates"),
                Sep,
                Cmd("help.about"),
            ],
        ),
    ]
}

/// `entries` as menu items. Reactive: labels, shortcuts and what is enabled
/// follow the commands, the document and the recent files.
fn items(ws: Workspace, entries: &[Entry]) -> Vec<MenuItem> {
    // Which step it would be: "Undo Highlight".
    let step = |id: &str, base: &str, step: Option<String>| {
        let label = step.map_or_else(|| base.to_string(), |step| format!("{base} {step}"));
        command::menu_item(id).label(label)
    };
    entries
        .iter()
        .map(|entry| match entry {
            Entry::Sep => MenuItem::separator(),
            Entry::Cmd(id) => command::menu_item(id),
            Entry::Undo => step("edit.undo", "Undo", ws.doc().and_then(|d| d.undo.get())),
            Entry::Redo => step("edit.redo", "Redo", ws.doc().and_then(|d| d.redo.get())),
            Entry::Recent => MenuItem::submenu("Open Recent", recent()),
            Entry::Submenu(label, children) => MenuItem::submenu(*label, items(ws, children)),
        })
        .collect()
}

fn recent() -> Vec<MenuItem> {
    let recent = home::recent_entries();
    if recent.is_empty() {
        return vec![MenuItem::new("No recent files", || {}).disabled(true)];
    }
    let file = |(i, entry): (usize, home::RecentEntry)| {
        let path = std::path::Path::new(&entry.path);
        let missing = !path.is_file();
        let folder = path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        let hint = if missing { "Missing".into() } else { folder.unwrap_or_default() };
        let open = move || command::trigger("file.recent", Args::new().with("index", i as i64));
        MenuItem::new(entry.name, open).hint(hint).disabled(missing)
    };
    let mut items: Vec<MenuItem> = recent.into_iter().enumerate().map(file).collect();
    items.extend([MenuItem::separator(), command::menu_item("file.clear-recent")]);
    items
}

/// Keeps the platform's own menu bar in step. Call once in the app's setup.
pub fn install(cx: &mut App, ws: Workspace) {
    app_menus(cx, move || {
        layout().into_iter().map(|(name, entries)| AppMenu::new(name, items(ws, &entries))).collect()
    });
}

/// How long the bar stays unfolded after its last menu closed.
const FOLD: Duration = Duration::from_millis(300);

/// The in-window menu bar, rendered in the title bar where the platform has
/// no native menu bar (Linux and Windows). In a narrow window it is one
/// button; the menus take its place while one is open.
pub fn bar(ws: Workspace) -> Component {
    component(move || {
        let menus: Vec<(&'static str, Vec<Entry>, Signal<bool>)> =
            layout().into_iter().map(|(name, entries)| (name, entries, signal(false))).collect();
        // The bar folds a moment after the last menu closed: the press that
        // closes one may be on its way to the name of another.
        let unfolded = signal(false);
        let opens: Vec<Signal<bool>> = menus.iter().map(|m| m.2).collect();
        // F10, and Left and Right from menu to menu. A Mac has its own.
        if !cfg!(target_os = "macos") {
            let menus = opens.clone();
            ripplet::menu_bar_keys(move || menus.clone());
        }
        let any_open = memo(move |_| opens.iter().filter(|o| o.get()).count() > 0);
        watch(
            move || any_open.get(),
            move |&open, _| {
                if open {
                    unfolded.set(true);
                    return;
                }
                spawn_local(async move {
                    sleep(FOLD).await;
                    if unfolded.is_alive() && !any_open.get_untracked() {
                        unfolded.set(false);
                    }
                })
                .detach();
            },
            false,
        );
        move |_, _| {
            // macOS draws the app's menus in the platform menu bar (`install`).
            if cfg!(target_os = "macos") {
                return div().into_any_element();
            }
            let t = use_theme();
            let row = div()
                .id("quire-menubar")
                .debug_selector(|| "quire-menubar".into())
                .flex()
                .items_center()
                .gap_1();
            let opens: Vec<Signal<bool>> = menus.iter().map(|m| m.2).collect();
            if !unfolded.get() && window_size().0 < crate::NARROW {
                let first = opens[0];
                return row
                    .child(
                        ripplet::ui::icon_button("menubar-menus", Icon::Menu, "Menus", false)
                            .size(px(34.))
                            .on_click(move |_, _, _| first.set(true)),
                    )
                    .into_any_element();
            }
            row.children(menus.iter().enumerate().map(|(i, (name, entries, open))| {
                let (name, open, others, entries) = (*name, *open, opens.clone(), entries.clone());
                let trigger = div()
                    .id(("quire-menubar-btn", i))
                    .debug_selector(move || format!("menubar-{name}"))
                    .role(Role::Button)
                    .aria_label(name)
                    .px_2()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .rounded(t.corner(5.))
                    .cursor_pointer()
                    .text_color(if open.get() { t.text } else { t.muted })
                    .text_size(t.scaled(14.))
                    .when(open.get(), |d| d.bg(t.border))
                    .hover(move |s| s.bg(t.border.opacity(0.7)).text_color(t.text))
                    // With a menu open, pointing at another name goes to it.
                    .on_hover(move |on, _, _| {
                        if *on && !open.get_untracked() && others.iter().any(|o| o.get_untracked()) {
                            open.set(true);
                            others
                                .iter()
                                .filter(|o| **o != open && o.get_untracked())
                                .for_each(|o| o.set(false));
                        }
                    })
                    .on_click(move |_, _, _| open.update(|o| *o = !*o))
                    .child(name);
                menu(("quire-menu", i), open, trigger, move || items(ws, &entries)).key(("quire-menu", i))
            }))
            .into_any_element()
        }
    })
}
