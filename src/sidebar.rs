//! The left sidebar: an icon rail beside the Thumbnails, Outline, Comments,
//! Layers, Attachments, Form Fields and Properties panels.
//!
//! Thumbnails are a virtual list painted through the shared page cache, so a
//! thousand-page document only renders the rows in view. The open panel and
//! the sidebar width survive restarts.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};

use crate::view::use_theme;
use ripplet::gpui::{Bounds, ClickEvent, FontWeight, Pixels, Stateful, Window, canvas, fill, px};
use ripplet::prelude::*;
use ripplet::ui::icon_button;

use crate::doc::{Bookmark, Doc, PageInfo};
use crate::pages;
use crate::viewer;

pub const THUMBNAILS: &str = "thumbnails";
pub const OUTLINE: &str = "outline";
pub const COMMENTS: &str = "comments";
pub const LAYERS: &str = "layers";
pub const ATTACHMENTS: &str = "attachments";
pub const PROPERTIES: &str = "properties";
pub const FIELDS: &str = "fields";
pub const A11Y: &str = "accessibility";
pub const TAGS: &str = "tags";
pub const SIGNATURES: &str = "signatures";

/// How wide a thumbnail is drawn, in logical pixels.
const THUMB_W: f32 = 150.;
/// The panel's width at first, for which that is meant.
const PANEL_W: f32 = 240.;
/// Tallest a thumbnail may be; very tall pages shrink their width to fit.
const THUMB_MAX_H: f32 = 210.;
/// Space reserved for the page label under each thumbnail.
const LABEL_H: f32 = 18.;

/// Sidebar state: which panel is open (`None` hides the sidebar) and how wide
/// the open panel is.
#[derive(Clone, Copy)]
pub struct Sidebar {
    pub panel: Signal<Option<&'static str>>,
    pub width: Signal<f32>,
    /// The last panel shown, so `view.sidebar` reopens it.
    last: Signal<Option<&'static str>>,
}

impl Sidebar {
    /// Creates the persisted sidebar state. Call once in the app's setup.
    pub fn new() -> Self {
        let panel = persisted_panel();
        let width = persisted("sidebar_width", PANEL_W);
        let last = signal(panel.get_untracked().or(Some(THUMBNAILS)));
        effect(move || {
            if let Some(name) = panel.get() {
                untrack(|| {
                    if last.get_untracked() != Some(name) {
                        last.set(Some(name));
                    }
                });
            }
        });
        Sidebar { panel, width, last }
    }

    /// Shows `name`, or hides the panel when it is already the open one.
    pub fn toggle(&self, name: &'static str) {
        let show = self.panel.get_untracked() != Some(name);
        self.panel.set(show.then_some(name));
        if show {
            self.last.set(Some(name));
        }
    }

    /// Hides the sidebar, or reopens the last panel shown.
    pub fn toggle_sidebar(&self) {
        if self.panel.get_untracked().is_some() {
            self.panel.set(None);
        } else {
            self.panel.set(Some(self.last.get_untracked().unwrap_or(THUMBNAILS)));
        }
    }

    /// Resets the side panels to their defaults: thumbnails open at the
    /// default width.
    pub fn reset(&self) {
        self.panel.set(Some(THUMBNAILS));
        self.last.set(Some(THUMBNAILS));
        self.width.set(PANEL_W);
    }
}

impl Sidebar {
    /// How big the page pictures are, in percent of their first size. They
    /// follow the panel's width.
    pub fn picture_percent(&self) -> f32 {
        self.width.get_untracked() / PANEL_W * 100.
    }

    /// Makes the panel as wide as pictures of this size need.
    pub fn set_picture_percent(&self, percent: f32) {
        self.width.set((percent / 100. * PANEL_W).clamp(crate::panes::SIDE.0, crate::panes::side_most()));
    }
}

impl Default for Sidebar {
    fn default() -> Self {
        Self::new()
    }
}

/// The open panel, stored by name; a name that's no longer a panel opens
/// none.
fn persisted_panel() -> Signal<Option<&'static str>> {
    persisted_with(
        "sidebar_panel",
        Some(THUMBNAILS),
        |panel| panel.map(str::to_string),
        |name: Option<String>| Some(panel_from_name(name.as_deref())),
    )
}

fn panel_from_name(name: Option<&str>) -> Option<&'static str> {
    match name? {
        THUMBNAILS => Some(THUMBNAILS),
        OUTLINE => Some(OUTLINE),
        COMMENTS => Some(COMMENTS),
        LAYERS => Some(LAYERS),
        ATTACHMENTS => Some(ATTACHMENTS),
        PROPERTIES => Some(PROPERTIES),
        FIELDS => Some(FIELDS),
        A11Y => Some(A11Y),
        TAGS => Some(TAGS),
        SIGNATURES => Some(SIGNATURES),
        _ => None,
    }
}

/// The rail, the open panel and the page view laid out side by side.
pub fn sidebar(doc: Doc, side: Sidebar, page_view: impl IntoElement) -> impl IntoElement {
    let viewer: AnyElement = div().size_full().child(page_view).into_any_element();
    let main: AnyElement = match side.panel.get() {
        // The panel floats as a card, clear of the rail and the window's edge.
        Some(name) => split(
            "sidebar",
            side.width,
            div().size_full().pt(px(2.)).pb(px(12.)).child(panel(doc, side, name)),
            viewer,
        )
        .quiet()
        .min(crate::panes::SIDE.0)
        .max(crate::panes::side_most())
        .reset_to(240.)
        .into_any_element(),
        None => viewer,
    };
    div()
        .id("sidebar-layout")
        .debug_selector(|| "sidebar".into())
        .size_full()
        .flex()
        .min_h_0()
        .child(rail(side))
        .child(div().flex().flex_1().min_w_0().min_h_0().child(main))
}

/// The narrow strip of panel buttons on the far left.
fn rail(side: Sidebar) -> impl IntoElement {
    let current = side.panel.get();
    let button = |name: &'static str, label: &'static str, ic: Icon| {
        let on = current == Some(name);
        icon_button(SharedString::from(format!("rail-{name}")), ic, label, on)
            .size(px(36.))
            .on_click(move |_, _, _| side.toggle(name))
    };
    div()
        .id("sidebar-rail")
        .debug_selector(|| "sidebar-rail".into())
        .w(px(56.))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .pt(px(2.))
        .overflow_y_scroll()
        .child(button(THUMBNAILS, "Thumbnails", Icon::Images))
        .child(button(OUTLINE, "Outline", Icon::Bookmark))
        .child(button(COMMENTS, "Comments", Icon::MessageSquare))
        .child(button(LAYERS, "Layers", Icon::Layers))
        .child(button(ATTACHMENTS, "Attachments", Icon::Files))
        .child(button(FIELDS, "Form Fields", Icon::Clipboard))
        .child(button(A11Y, "Accessibility Checker", Icon::ShieldCheck))
        .child(button(TAGS, "Tags", Icon::FileText))
        .child(button(SIGNATURES, "Signatures", Icon::Signature))
        .child(button(PROPERTIES, "Properties", Icon::Info))
}

fn panel(doc: Doc, side: Sidebar, name: &'static str) -> AnyElement {
    match name {
        OUTLINE => outline_panel(doc).into_any_element(),
        COMMENTS => crate::annot::comments_panel(doc).into_any_element(),
        LAYERS => crate::layers::layers_panel(doc).into_any_element(),
        ATTACHMENTS => crate::attachments::attachments_panel(doc).into_any_element(),
        FIELDS => crate::forms::fields_panel(doc).into_any_element(),
        A11Y => crate::a11y::panel(doc).into_any_element(),
        TAGS => crate::a11y::tags_panel(doc).into_any_element(),
        SIGNATURES => crate::sign::panel(doc).into_any_element(),
        PROPERTIES => properties_panel(doc).into_any_element(),
        _ => thumbnails_panel(doc, side).into_any_element(),
    }
}

/// A panel's frame: a rounded card with its name over its content, and an
/// optional control at the right of the header.
pub(crate) fn panel_frame(
    name: &'static str,
    extra: Option<AnyElement>,
    body: impl IntoElement,
) -> Stateful<Div> {
    let t = use_theme();
    let title = match name {
        OUTLINE => "Outline",
        COMMENTS => "Comments",
        LAYERS => "Layers",
        ATTACHMENTS => "Attachments",
        FIELDS => "Form fields",
        A11Y => "Accessibility",
        TAGS => "Tags",
        SIGNATURES => "Signatures",
        PROPERTIES => "Properties",
        _ => "Pages",
    };
    let panel_id = SharedString::from(format!("panel-{name}"));
    let selector = panel_id.clone();
    div()
        .id(panel_id)
        .debug_selector(move || selector.to_string())
        .size_full()
        .flex()
        .flex_col()
        .min_h_0()
        .overflow_hidden()
        .rounded(px(18.))
        .border_1()
        .border_color(t.border)
        .bg(t.surface)
        .text_color(t.text)
        .child(
            div()
                .h(px(46.))
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_4()
                .child(div().text_size(t.scaled(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
                .children(extra),
        )
        .child(div().flex_1().min_h_0().child(body))
}

// ===========================================================================
// Thumbnails
// ===========================================================================

fn thumbnails_panel(doc: Doc, side: Sidebar) -> Component {
    component(move || {
        let list_state = ListHandle::new();
        let shown_current = RefCell::new(None::<usize>);
        let last_size = RefCell::new(0f32);
        let rows = derived(move || doc.pages.get().as_ref().clone());
        move |_, _| {
            let t = use_theme();
            let _ = pages::tick();
            let pages_info = doc.pages.get();
            let look = doc.look.get();
            let current = doc.current.get();
            let selected = doc.selected.get();
            let count = pages_info.len();
            // The pictures are as big as the panel lets them.
            let scale = side.width.get() / PANEL_W;
            if (*last_size.borrow() - scale).abs() > 0.001 {
                if *last_size.borrow() > 0. {
                    list_state.remeasure();
                    *shown_current.borrow_mut() = None;
                }
                *last_size.borrow_mut() = scale;
            }
            if count == 0 {
                return panel_frame(
                    THUMBNAILS,
                    None,
                    div()
                        .id("thumbnails-empty")
                        .debug_selector(|| "thumbnails-empty".into())
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(
                            div()
                                .text_size(t.scaled(13.))
                                .text_color(t.muted)
                                .text_center()
                                .child("This document has no pages"),
                        ),
                );
            }
            let thumb_w = THUMB_W * scale;
            let thumb_max_h = THUMB_MAX_H * scale;

            if *shown_current.borrow() != Some(current) {
                list_state.scroll_to_reveal(current.min(count - 1));
                *shown_current.borrow_mut() = Some(current);
            }

            let doc_id = doc.id;
            let edge = t.border;
            let accent = t.accent;
            // Rows are as tall as their page: a landscape page among portrait
            // ones gets a short row, not a portrait-sized gap.
            let list = variable_list(rows, &list_state, move |i, info: &PageInfo| {
                let (w_pt, h_pt) = (info.width, info.height);
                let label = if info.label.is_empty() { (i + 1).to_string() } else { info.label.clone() };
                let is_current = i == current;
                let is_selected = selected.contains(&i);
                let aspect = (h_pt / w_pt.max(1.)).max(0.05);
                let mut draw_w = thumb_w;
                let mut draw_h = draw_w * aspect;
                if draw_h > thumb_max_h {
                    draw_h = thumb_max_h;
                    draw_w = draw_h / aspect;
                }
                let selector = format!("thumb-{i}");
                let spoken = format!("Page {label}");
                let label_color = if is_current { t.text } else { t.muted };
                div()
                    .id(("thumb-row", i))
                    .debug_selector(move || selector.clone())
                    .role(ripplet::gpui::Role::ListItem)
                    .aria_label(spoken)
                    .aria_selected(is_current)
                    .w_full()
                    .px_1()
                    .pt(px(8.))
                    .pb_1()
                    .gap(px(7.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .rounded(px(12.))
                    .cursor_pointer()
                    .when(is_selected, |d| d.bg(t.accent.opacity(0.18)))
                    .when(!is_selected, |d| d.hover(move |s| s.bg(t.border.opacity(0.35))))
                    .on_click(move |event: &ClickEvent, _, _| {
                        let modifiers = event.modifiers();
                        if modifiers.shift {
                            let anchor = doc.select_anchor.get_untracked().unwrap_or(i);
                            let (a, b) = if anchor <= i { (anchor, i) } else { (i, anchor) };
                            doc.selected.set((a..=b).collect::<BTreeSet<_>>());
                            doc.select_anchor.set(Some(anchor));
                        } else if modifiers.control || modifiers.platform {
                            doc.selected.update(|s| {
                                if !s.remove(&i) {
                                    s.insert(i);
                                }
                            });
                            doc.select_anchor.set(Some(i));
                        } else {
                            doc.selected.set(BTreeSet::from([i]));
                            doc.select_anchor.set(Some(i));
                            viewer::show_page(doc, i);
                        }
                    })
                    .child(
                        div().h(px(draw_h)).w_full().flex().items_end().justify_center().child(
                            canvas(
                                |_, _, _| (),
                                move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                                    let bounds = pages::paint_page(
                                        window,
                                        doc_id,
                                        look,
                                        i,
                                        (w_pt, h_pt),
                                        bounds,
                                        edge,
                                        false,
                                    );
                                    if is_current {
                                        // A ring just outside the page.
                                        let ring = bounds.extend(ripplet::gpui::Edges::all(px(4.)));
                                        window.paint_quad(
                                            fill(ring, ripplet::gpui::transparent_black())
                                                .corner_radii(px(6.))
                                                .border_widths(px(2.))
                                                .border_color(accent),
                                        );
                                    }
                                },
                            )
                            .w(px(draw_w))
                            .h(px(draw_h)),
                        ),
                    )
                    .child(
                        div()
                            .h(px(LABEL_H))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(t.scaled(12.))
                            .text_color(label_color)
                            .child(label),
                    )
            });
            let pages = div()
                .id("thumbnails-list")
                .debug_selector(|| "thumbnails-list".into())
                .role(ripplet::gpui::Role::List)
                .aria_label("Pages")
                .focusable()
                .tab_stop(true)
                .focus_visible(move |s| ripplet::focus::focus_ring(s, &t))
                .on_key_down(move |e: &ripplet::gpui::KeyDownEvent, window, cx| {
                    if e.keystroke.modifiers.modified() {
                        return;
                    }
                    let (now, last) = (doc.current.get_untracked(), count - 1);
                    let to = match e.keystroke.key.as_str() {
                        "up" | "left" => now.saturating_sub(1),
                        "down" | "right" => (now + 1).min(last),
                        "home" => 0,
                        "end" => last,
                        _ => return,
                    };
                    doc.selected.set(BTreeSet::from([to]));
                    doc.select_anchor.set(Some(to));
                    viewer::show_page(doc, to);
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .size_full()
                .child(list.size_full());
            panel_frame(THUMBNAILS, None, pages)
        }
    })
    .key(("thumbnails", doc.id.0 as usize))
}

// ===========================================================================
// Outline
// ===========================================================================

fn outline_panel(doc: Doc) -> Component {
    component(move || {
        let selected = signal(None::<Vec<usize>>);
        let mut open = HashSet::new();
        doc.outline.with_untracked(|items| open_paths(items, &mut Vec::new(), &mut open));
        let expanded = signal(open);
        let search = signal(String::new());
        // Selecting a bookmark (with the mouse or the keyboard) follows its page.
        effect(move || {
            if let Some(path) = selected.get() {
                untrack(|| {
                    // An address opens with Enter or a double click, not while
                    // going through the list.
                    if let Some(crate::links::Leads::Page(page, top)) = leads_at(doc, &path) {
                        viewer::show_place(doc, page, top);
                    }
                });
            }
        });
        // While searching, expand the ancestors of matching entries so
        // every match is visible.
        effect(move || {
            let outline = doc.outline.get();
            let needle = search.get().trim().to_lowercase();
            if needle.is_empty() {
                return;
            }
            let mut paths = HashSet::new();
            expand_for_matches(&outline, &mut Vec::new(), &needle, &mut paths);
            let missing: Vec<Vec<usize>> =
                paths.into_iter().filter(|path| !expanded.with_untracked(|e| e.contains(path))).collect();
            if !missing.is_empty() {
                expanded.update(|e| e.extend(missing));
            }
        });
        move |_, _| {
            let t = use_theme();
            let outline = doc.outline.get();
            let chosen = selected.get().filter(|path| bookmark_at(&outline, path).is_some());
            let tools = doc.read_only.get().is_none().then(|| {
                let add = icon_button("outline-add", Icon::Plus, "New bookmark for this page", false)
                    .on_click(move |_, _, _| crate::bookmarks::ask_title(doc, None));
                let one = |id: &'static str, icon, label: &'static str| icon_button(id, icon, label, false);
                div()
                    .flex()
                    .gap_1()
                    .child(add)
                    .when_some(chosen, |d, path| {
                        let gone = path.clone();
                        d.child(
                            one("outline-rename", Icon::Pencil, "Rename bookmark").on_click(
                                move |_, _, _| crate::bookmarks::ask_title(doc, Some(path.clone())),
                            ),
                        )
                        .child(
                            one("outline-delete", Icon::Trash2, "Delete bookmark").on_click(
                                move |_, _, _| {
                                    command::trigger(
                                        "bookmark.delete",
                                        Args::new().with("path", gone.clone()),
                                    );
                                },
                            ),
                        )
                    })
                    .into_any_element()
            });
            if outline.is_empty() {
                return panel_frame(
                    OUTLINE,
                    tools,
                    div()
                        .id("outline-empty")
                        .debug_selector(|| "outline-empty".into())
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(
                            div()
                                .text_size(t.scaled(13.))
                                .text_color(t.muted)
                                .text_center()
                                .child("This document has no bookmarks"),
                        ),
                );
            }
            let needle = search.get().trim().to_lowercase();
            let no_matches = !needle.is_empty() && filtered_bookmark_items(&outline, &needle).is_empty();
            let tree = tree_view(
                "outline",
                move || {
                    let outline = doc.outline.get();
                    let needle = search.get().trim().to_lowercase();
                    if needle.is_empty() {
                        bookmark_items(&outline)
                    } else {
                        filtered_bookmark_items(&outline, &needle)
                    }
                },
                selected,
                expanded,
            )
            .on_activate(move |path: Vec<usize>| {
                if let Some(leads) = leads_at(doc, &path)
                    && let Err(why) = crate::links::follow(doc, &leads)
                {
                    toast::error(why);
                }
            });
            let content: AnyElement = if no_matches {
                div()
                    .id("outline-no-matches")
                    .debug_selector(|| "outline-no-matches".into())
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .text_size(t.scaled(12.))
                    .text_color(t.muted)
                    .child("No matching bookmarks")
                    .into_any_element()
            } else {
                tree.into_any_element()
            };
            let body = div()
                .size_full()
                .flex()
                .flex_col()
                .min_h_0()
                .child(
                    div().p_2().flex_none().border_b_1().border_color(t.border).child(
                        div().id("outline-search").debug_selector(|| "outline-search".into()).child(
                            text_input(search)
                                .key("outline-search-input")
                                .text_size(t.scaled(12.))
                                .placeholder("Search bookmarks"),
                        ),
                    ),
                )
                .child(div().flex_1().min_h_0().p_1().child(content));
            panel_frame(OUTLINE, tools, body)
        }
    })
    .key(("outline", doc.id.0 as usize))
}

/// Bookmark entries matching `needle` (case-insensitive), keeping their
/// ancestors for nesting and their original path keys.
fn filtered_bookmark_items(items: &[Bookmark], needle: &str) -> Vec<TreeItem<Vec<usize>>> {
    let mut out = Vec::new();
    filter_bookmark_items(items, &mut Vec::new(), needle, &mut out);
    out
}

fn filter_bookmark_items(
    items: &[Bookmark],
    path: &mut Vec<usize>,
    needle: &str,
    out: &mut Vec<TreeItem<Vec<usize>>>,
) -> bool {
    let mut matched = false;
    for (i, bookmark) in items.iter().enumerate() {
        path.push(i);
        let key = path.clone();
        let mut children = Vec::new();
        let child_matched = filter_bookmark_items(&bookmark.children, path, needle, &mut children);
        path.pop();
        let self_matched = bookmark.title.to_lowercase().contains(needle);
        if self_matched || child_matched {
            out.push(TreeItem::new(key, bookmark.title.clone()).children(children));
            matched = true;
        }
    }
    matched
}

/// Expands the paths of entries that have matching descendants.
fn expand_for_matches(
    items: &[Bookmark],
    path: &mut Vec<usize>,
    needle: &str,
    out: &mut HashSet<Vec<usize>>,
) -> bool {
    let mut matched = false;
    for (i, bookmark) in items.iter().enumerate() {
        path.push(i);
        let child_matched = expand_for_matches(&bookmark.children, path, needle, out);
        let self_matched = bookmark.title.to_lowercase().contains(needle);
        if child_matched {
            out.insert(path.clone());
        }
        path.pop();
        matched |= self_matched || child_matched;
    }
    matched
}

fn bookmark_items(items: &[Bookmark]) -> Vec<TreeItem<Vec<usize>>> {
    let mut out = Vec::new();
    bookmark_items_at(items, &mut Vec::new(), &mut out);
    out
}

fn bookmark_items_at(items: &[Bookmark], path: &mut Vec<usize>, out: &mut Vec<TreeItem<Vec<usize>>>) {
    for (i, bookmark) in items.iter().enumerate() {
        path.push(i);
        let key = path.clone();
        let mut children = Vec::new();
        bookmark_items_at(&bookmark.children, path, &mut children);
        path.pop();
        out.push(TreeItem::new(key, bookmark.title.clone()).children(children));
    }
}

pub(crate) fn bookmark_at<'a>(items: &'a [Bookmark], path: &[usize]) -> Option<&'a Bookmark> {
    let (first, rest) = path.split_first()?;
    let bookmark = items.get(*first)?;
    if rest.is_empty() { Some(bookmark) } else { bookmark_at(&bookmark.children, rest) }
}

/// Where the bookmark at `path` leads.
fn leads_at(doc: Doc, path: &[usize]) -> Option<crate::links::Leads> {
    doc.outline.with_untracked(|items| {
        crate::links::bookmark_leads(bookmark_at(items, path)?, &doc.pages.get_untracked())
    })
}

/// The bookmarks that start open, as the file says.
fn open_paths(items: &[Bookmark], at: &mut Vec<usize>, out: &mut HashSet<Vec<usize>>) {
    for (i, bookmark) in items.iter().enumerate() {
        at.push(i);
        if bookmark.open && !bookmark.children.is_empty() {
            out.insert(at.clone());
        }
        open_paths(&bookmark.children, at, out);
        at.pop();
    }
}

// ===========================================================================
// Properties
// ===========================================================================

fn properties_panel(doc: Doc) -> Component {
    component(move || {
        move |_, _| {
            let t = use_theme();
            let info = doc.info.get();
            let pages = doc.pages.get();
            let current = doc.current.get();
            let page_count = doc.page_count();
            let page_size = pages
                .get(current)
                .map(|p| format!("{:.0} × {:.0} pt", p.width, p.height))
                .unwrap_or_else(|| "—".to_string());
            let mut rows: Vec<AnyElement> = Vec::new();
            rows.push(property_row(("prop", 0), "Pages", page_count.to_string()).into_any_element());
            rows.push(property_row(("prop", 1), "Page size", page_size).into_any_element());
            if !info.is_empty() {
                rows.push(div().h(px(1.)).w_full().flex_none().bg(t.border).into_any_element());
            }
            for (i, (label, value)) in info.iter().enumerate() {
                rows.push(property_row(("prop", i + 2), label.clone(), value.clone()).into_any_element());
            }
            panel_frame(
                PROPERTIES,
                None,
                div()
                    .id("properties-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(rows),
            )
        }
    })
    .key(("properties", doc.id.0 as usize))
}

fn property_row(
    key: (&'static str, usize),
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> Div {
    let t = use_theme();
    div()
        .flex()
        .items_start()
        .gap_3()
        .child(div().w(px(88.)).flex_none().text_size(t.scaled(12.)).text_color(t.muted).child(label.into()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(t.scaled(13.))
                .text_color(t.text)
                .child(selectable_text(value).key(key)),
        )
}
