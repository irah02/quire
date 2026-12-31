//! Following the links on a page: a click goes there, and resting the
//! pointer on one shows where it leads without leaving the page.
//!
//! The links and where they lead come from the engine's reading of the
//! document, which resolves named destinations. Making and changing links is
//! in [`crate::content`].

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::time::Duration;

use pdfcraft_engine::DocId;
use pdfcraft_render::{DestView, Link, LinkTarget};
use ripplet::gpui::{Bounds, FontWeight, Pixels, Task, Window, canvas, px};
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use serde_json::json;

use crate::doc::{Doc, PageInfo, Workspace, with_document};
use crate::view::use_theme;
use crate::viewer::{self, Layout};

/// How long the pointer rests on a link before the preview shows.
const REST: Duration = Duration::from_millis(350);
/// The preview's size.
const PREVIEW: (f32, f32) = (420., 240.);
/// How far the pointer may slip between press and release of a click.
const SLIP: f32 = 4.;

/// Where a link leads.
#[derive(Clone, Debug, PartialEq)]
pub enum Leads {
    /// A page of this document and how far down it, in points as displayed.
    Page(usize, Option<f32>),
    /// A web or mail address.
    Web(String),
    /// Somewhere Quire doesn't go; why.
    Nowhere(String),
}

/// The link under the pointer.
#[derive(Clone, PartialEq)]
struct Hover {
    doc: DocId,
    /// The link's page and position among the page's annotations.
    key: (usize, usize),
    /// Where it is, in content coordinates.
    rect: [f32; 4],
    leads: Leads,
}

#[derive(Clone, Copy)]
struct State {
    asking: Signal<bool>,
    /// The document with the link, and the address the question is about.
    asked: Signal<Option<(DocId, String)>>,
    hover: Signal<Option<Hover>>,
    /// Whether the pointer has rested long enough for the preview.
    shown: Signal<bool>,
}

thread_local! {
    static STATE: Cell<Option<State>> = const { Cell::new(None) };
    static TIMER: RefCell<Option<Task<()>>> = const { RefCell::new(None) };
    /// The link pressed, and where.
    static PRESSED: RefCell<Option<(Leads, (f32, f32))>> = const { RefCell::new(None) };
    /// The sites the user already went to, by document.
    static ALLOWED: RefCell<HashSet<(DocId, String)>> = RefCell::new(HashSet::new());
}

/// Call once in the app's root component setup.
pub fn init() {
    STATE.set(Some(State {
        asking: signal(false),
        asked: signal(None),
        hover: signal(None),
        shown: signal(false),
    }));
    on_cleanup(|| {
        STATE.set(None);
        let _ = TIMER.try_with(|t| t.borrow_mut().take());
    });
}

/// Where `link` leads, in a document with these pages.
fn leads(link: &Link, pages: &[PageInfo]) -> Leads {
    leads_to(&link.target, pages)
}

/// Where a bookmark leads, if anywhere.
pub fn bookmark_leads(bookmark: &crate::doc::Bookmark, pages: &[PageInfo]) -> Option<Leads> {
    match (&bookmark.action, bookmark.page) {
        (Some(action), _) => Some(leads_to(action, pages)),
        (None, Some(page)) => {
            Some(Leads::Page(page, pages.get(page).and_then(|info| dest_top(info, &bookmark.view))))
        }
        (None, None) => None,
    }
}

fn leads_to(target: &LinkTarget, pages: &[PageInfo]) -> Leads {
    match target {
        LinkTarget::Page(page, view) => match pages.get(*page) {
            Some(info) => Leads::Page(*page, dest_top(info, view)),
            None => Leads::Nowhere("This link leads to a page that doesn't exist".into()),
        },
        LinkTarget::Uri(address) => match pdfcraft_engine::links::document_url(address) {
            Ok(address) => Leads::Web(address),
            Err(_) => Leads::Nowhere(format!("Quire doesn't open this kind of address: {address}")),
        },
        LinkTarget::RemoteGoTo { file, .. } => {
            Leads::Nowhere(format!("This link leads to another file: {file}"))
        }
        LinkTarget::EmbeddedGoTo { .. } => {
            Leads::Nowhere("This link leads to an attached file: open it from Attachments".into())
        }
        LinkTarget::JavaScript(_) => Leads::Nowhere("This link runs a script, which Quire doesn't do".into()),
        LinkTarget::SetLayers { .. } => {
            Leads::Nowhere("This link switches layers: use the Layers panel instead".into())
        }
        LinkTarget::Other(_) => Leads::Nowhere("Quire can't follow this kind of link".into()),
    }
}

/// How far down the page, as displayed, a destination is.
fn dest_top(info: &PageInfo, view: &DestView) -> Option<f32> {
    let (x, y) = match *view {
        DestView::Xyz { left, top, .. } => (left, top),
        DestView::FitH { top } => (None, top),
        DestView::FitR { rect } => (Some(rect[0]), Some(rect[3])),
        _ => (None, None),
    };
    // On a page turned a quarter, the user x says how far down.
    let (x, y) = if info.rotation % 180 == 90 { (x?, y.unwrap_or(0.)) } else { (x.unwrap_or(0.), y?) };
    Some(info.user_to_view(x, y)[1].clamp(0., info.height))
}

/// A link's page and index, its area in content coordinates, and its target.
type Found = ((usize, usize), [f32; 4], Leads);

/// The link at a content point, topmost first, and its area there.
fn link_at(doc: Doc, layout: &Layout, pages: &[PageInfo], at: (f32, f32)) -> Option<Found> {
    let page = layout.page_at_point(at.0, at.1)?;
    let info = pages.get(page)?;
    let [vx, vy] = crate::annot::content_to_view_point(layout, page, info, at.0, at.1)?;
    let [ux, uy] = info.view_to_user_f64(f64::from(vx), f64::from(vy)).map(|v| v as f32);
    let link = with_document(doc.id, |d| {
        d.info.links.iter().rev().find(|l| l.page == page && l.contains(ux, uy)).cloned()
    })??;
    let (a, b) =
        (info.user_to_view(link.rect[0], link.rect[1]), info.user_to_view(link.rect[2], link.rect[3]));
    let area = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
    let r = viewer::rotate_rect(area, info.width, info.height, layout.rotation);
    let (on, zoom) = (layout.rects.get(page)?, layout.zoom);
    let area = [on[0] + r[0] * zoom, on[1] + r[1] * zoom, on[0] + r[2] * zoom, on[1] + r[3] * zoom];
    Some(((page, link.index), area, leads(&link, pages)))
}

/// Whether a click at a content point follows a link: comments and form
/// fields over it come first.
pub fn clickable(doc: Doc, layout: &Layout, pages: &[PageInfo], at: (f32, f32)) -> bool {
    clickable_link(doc, layout, pages, at).is_some()
}

fn clickable_link(doc: Doc, layout: &Layout, pages: &[PageInfo], at: (f32, f32)) -> Option<Found> {
    link_at(doc, layout, pages, at).filter(|_| {
        crate::annot::annotation_at(doc, layout, pages, at.0, at.1).is_none()
            && crate::forms::widget_at(doc, layout, pages, at.0, at.1).is_none()
    })
}

/// The pointer moved over the pages. `None`: it left them, or they moved.
pub fn pointer_moved(doc: Doc, layout: &Layout, at: Option<(f32, f32)>) {
    let Some(state) = STATE.get() else { return };
    let pages = doc.pages.get_untracked();
    let hover = at.and_then(|at| clickable_link(doc, layout, &pages, at)).map(|(key, rect, leads)| Hover {
        doc: doc.id,
        key,
        rect,
        leads,
    });
    if state.hover.with_untracked(|h| *h == hover) {
        return;
    }
    let some = hover.is_some();
    state.hover.set(hover);
    // From one link to the next, the preview stays.
    if !some {
        state.shown.set(false);
        TIMER.with(|t| t.borrow_mut().take());
    } else if !state.shown.get_untracked() {
        let rest = spawn_local(async move {
            ripplet::sleep(REST).await;
            if state.shown.is_alive() {
                state.shown.set(true);
            }
        });
        TIMER.with(|t| *t.borrow_mut() = Some(rest));
    }
}

/// A press that may turn out to be a click on a link.
pub fn pressed(doc: Doc, layout: &Layout, pages: &[PageInfo], at: (f32, f32)) {
    let leads = clickable_link(doc, layout, pages, at).map(|(_, _, leads)| (leads, at));
    PRESSED.with(|p| *p.borrow_mut() = leads);
}

/// Forgets a press: it wasn't a plain click.
pub fn unpress() {
    PRESSED.with(|p| p.borrow_mut().take());
}

/// The button was released: follows the pressed link, unless this was a drag.
pub fn released(doc: Doc, layout: &Layout, at: (f32, f32)) {
    let Some((leads, from)) = PRESSED.with(|p| p.borrow_mut().take()) else { return };
    if (at.0 - from.0).hypot(at.1 - from.1) > SLIP {
        return;
    }
    pointer_moved(doc, layout, None);
    crate::selection::clear(doc);
    if let Err(e) = follow(doc, &leads) {
        toast::error(e);
    }
}

/// Goes where a link leads. Previous View comes back.
pub fn follow(doc: Doc, leads: &Leads) -> Result<(), String> {
    match leads {
        Leads::Page(page, top) => {
            viewer::show_place(doc, *page, *top);
            Ok(())
        }
        Leads::Web(address) => {
            let known = ALLOWED.with_borrow(|a| a.contains(&(doc.id, site(address))));
            match STATE.get().filter(|_| !known && !command::from_automation()) {
                Some(state) => {
                    state.asked.set(Some((doc.id, address.clone())));
                    state.asking.set(true);
                    Ok(())
                }
                None => crate::files::open_address(address),
            }
        }
        Leads::Nowhere(why) => Err(why.clone()),
    }
}

/// Opens an address a button of `doc` names, as a link to it would.
pub fn follow_address(doc: Doc, address: &str) -> Result<(), String> {
    let address = pdfcraft_engine::links::document_url(address)
        .map_err(|_| format!("Quire doesn't open this kind of address: {address}"))?;
    follow(doc, &Leads::Web(address))
}

/// Where an address really goes: "https://bank.example@evil.example/" to
/// evil.example, which browsers are less clear about.
fn site(address: &str) -> String {
    let Some((_, rest)) = address.split_once("://") else {
        return address.split(['?', '#']).next().unwrap_or_default().to_string();
    };
    let host = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
    host.rsplit('@').next().unwrap_or_default().to_lowercase()
}

/// Stops asking about an address when its document is no longer in front.
pub fn watch_active(ws: Workspace) {
    let Some(state) = STATE.get() else { return };
    crate::doc::close_with_document(
        ws,
        move || state.asked.with_untracked(|a| a.as_ref().map(|a| a.0)),
        move || {
            state.asking.set(false);
            state.asked.set(None);
        },
    );
}

/// A document can cover its pages with links nobody sees, so it doesn't get
/// to open the browser by itself. Asked once for each site.
pub fn dialog() -> AnyElement {
    let Some(state) = STATE.get() else { return div().into_any_element() };
    crate::view::dialog(state.asking, "Open this address?", move || {
        let t = use_theme();
        let (doc, address) = state.asked.get().unwrap_or((DocId(0), String::new()));
        let open = address.clone();
        div()
            .w(px(460.))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(t.scaled(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(crate::trust::short(&site(&address), 120)),
            )
            .child(
                div().text_size(t.scaled(12.)).text_color(t.muted).child(crate::trust::short(&address, 300)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("link-cancel", "Cancel", Variant::Ghost)
                            .on_click(move |_, _, _| state.asking.set(false)),
                    )
                    .child(button("link-open", "Open", Variant::Primary).on_click(move |_, _, _| {
                        state.asking.set(false);
                        ALLOWED.with_borrow_mut(|a| _ = a.insert((doc, site(&open))));
                        if let Err(e) = crate::files::open_address(&open) {
                            toast::error(e);
                        }
                    })),
            )
    })
    .into_any_element()
}

/// The preview of the link under the pointer, over the page view.
pub fn overlay(doc: Doc, layout: &Layout, scroll: (f32, f32)) -> AnyElement {
    let Some(state) = STATE.get() else { return div().into_any_element() };
    let hover = state.shown.get().then(|| state.hover.get()).flatten().filter(|h| h.doc == doc.id);
    let Some(hover) = hover else { return div().into_any_element() };
    let t = use_theme();
    let (vw, vh) = layout.viewport;
    let card = div()
        .debug_selector(|| "link-preview".into())
        .absolute()
        .rounded_lg()
        .border_1()
        .border_color(t.border)
        .bg(t.surface)
        .text_color(t.text)
        .text_xs()
        .shadow_lg()
        .overflow_hidden();
    let (left, top, bottom) = (hover.rect[0] - scroll.0, hover.rect[1] - scroll.1, hover.rect[3] - scroll.1);
    // Below the link if there's room, else above it: never over it.
    let place = |card: Div, w: f32, h: f32| {
        let y = if bottom + 8. + h <= vh || top - 8. < h { bottom + 8. } else { top - 8. - h };
        card.left(px(left.clamp(8., (vw - w - 8.).max(8.)))).top(px(y))
    };
    match hover.leads {
        Leads::Page(page, at) => {
            let pages = doc.pages.get();
            let Some(info) = pages.get(page) else { return div().into_any_element() };
            let (w, h) = PREVIEW;
            let scale = w / info.width.max(1.);
            let height = info.height * scale;
            // The destination near the top, but no empty space below the page.
            let from = (at.unwrap_or(0.) * scale - 12.).clamp(0., (height - h).max(0.));
            let (look, size, edge, id) = (doc.look.get(), (info.width, info.height), t.border, doc.id);
            // A finished page image shows up on the next tick.
            crate::pages::tick();
            let picture = canvas(
                |_, _, _| (),
                move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                    crate::pages::paint_page(window, id, look, page, size, bounds, edge, false);
                },
            );
            let label = crate::doc::page_label(&pages, page);
            place(card, w, h + 26.)
                .w(px(w))
                .child(
                    div()
                        .h(px(26.))
                        .px_2()
                        .flex()
                        .items_center()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("Page {label}")),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(h.min(height)))
                        .overflow_hidden()
                        .child(picture.absolute().left_0().top(px(-from)).w(px(w)).h(px(height))),
                )
                .into_any_element()
        }
        Leads::Web(text) | Leads::Nowhere(text) => {
            // A document's text: it can be megabytes long.
            let text = crate::trust::short(&text, 200);
            place(card, PREVIEW.0, 30.).max_w(px(PREVIEW.0)).px_2().py_1().child(text).into_any_element()
        }
    }
}

pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("view.follow_link", "Follow link")
            .category("View")
            .description("Go where a link on a page leads. Without an index, lists the page's links")
            .param(Param::json("page", "Page number from 1 or label (defaults to the shown page)").optional())
            .param(Param::integer("index", "The link's index from the list").optional())
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let doc = ws.doc().ok_or("No document is open")?;
                let pages = doc.pages.get_untracked();
                let current = doc.current.get_untracked();
                let page = match args.opt::<serde_json::Value>("page")? {
                    Some(spec) => crate::doc::resolve_page(&pages, current, &spec)?,
                    None => current,
                };
                let links: Vec<Link> = with_document(doc.id, |d| {
                    d.info.links.iter().filter(|l| l.page == page).cloned().collect()
                })
                .unwrap_or_default();
                let describe = |l: &Link| match leads(l, &pages) {
                    Leads::Page(to, _) => json!({ "index": l.index, "to_page": to + 1 }),
                    Leads::Web(address) => json!({ "index": l.index, "url": address }),
                    Leads::Nowhere(why) => json!({ "index": l.index, "unavailable": why }),
                };
                let Some(index) = args.opt::<usize>("index")? else {
                    return Ok(json!({ "links": links.iter().map(describe).collect::<Vec<_>>() }));
                };
                let link = links
                    .iter()
                    .find(|l| l.index == index)
                    .ok_or_else(|| format!("Page {} has no link {index}", page + 1))?;
                follow(doc, &leads(link, &pages))?;
                Ok(describe(link))
            }),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_site_is_where_the_browser_goes() {
        for (address, site) in [
            ("https://Example.org/a?b", "example.org"),
            ("https://bank.example@evil.example/", "evil.example"),
            ("https://evil.example\\@bank.example/", "evil.example"),
            ("http://a.example:8080#x", "a.example:8080"),
            ("mailto:a@b.example?subject=x", "mailto:a@b.example"),
        ] {
            assert_eq!(super::site(address), site);
        }
    }
}
