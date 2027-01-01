//! Optional content (layers): the engine's layer visibility mirrored into
//! signals, the Layers sidebar panel and the `layers.*` commands.
//!
//! Layer visibility is a view setting in the engine (`Session::set_layer_visible`),
//! not an undoable document edit. Changing it updates the engine's render config
//! and renderer; [`Doc::sync`] mirrors the new state and a new `look` value makes
//! the page cache request fresh rasters, so the page re-renders at once.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pdfcraft_engine::{DocId, Document, Edit, Session};
use pdfcraft_render::{LayerItem, LayerOp};
use ripplet::command::{self, Command, Param};
use ripplet::prelude::*;
use ripplet::ui::icon_button;
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace, with_document, with_session};
use crate::sidebar::{LAYERS, panel_frame};
use crate::view::use_theme;

thread_local! {
    /// The files of documents with layers, as they were before the first change.
    static UNCHANGED: RefCell<HashMap<DocId, Arc<Vec<u8>>>> = RefCell::new(HashMap::new());
}

pub fn forget(id: DocId) {
    UNCHANGED.with_borrow_mut(|u| u.remove(&id));
}

/// Runs `change` so that every layer stays as shown or hidden as it was.
///
/// Once a page was deleted or a redaction applied, each change writes the file
/// anew, with other object numbers, and the engine looks the layers up by the
/// old ones: a hidden layer appeared and another went. They are found again by
/// name, and those of one name by their order.
pub fn keeping<R>(id: DocId, change: impl FnOnce(&mut Session) -> R) -> R {
    let layers = |s: &Session| s.get(id).map(|d| d.info.layers.clone()).unwrap_or_default();
    with_session(|s| {
        let before = layers(s);
        if let Some(d) = s.get(id).filter(|_| !before.is_empty()) {
            UNCHANGED.with_borrow_mut(|u| {
                u.entry(id).or_insert_with(|| d.bytes.clone());
            });
        }
        let result = change(s);
        let after = layers(s);
        // With the same numbers, a script of the document may have turned them.
        if before.iter().map(|l| l.id).eq(after.iter().map(|l| l.id)) {
            return result;
        }
        for (i, layer) in after.iter().enumerate() {
            let nth = after[..i].iter().filter(|l| l.name == layer.name).count();
            if let Some(was) = before.iter().filter(|l| l.name == layer.name).nth(nth) {
                // Twice: the engine passes the new numbers on only with a change.
                s.set_layer_visible(id, i, !was.visible);
                s.set_layer_visible(id, i, was.visible);
            }
        }
        result
    })
}

/// `edit`, so that the engine reads the layers again after it if the file is
/// written anew. After a small edit it doesn't, and goes on with numbers that
/// are now other objects'. After a batch of different kinds of edits it does,
/// and an empty batch is another kind.
pub fn whole(id: DocId, edit: Edit) -> Edit {
    let rewritten = with_document(id, |d| {
        UNCHANGED.with_borrow(|u| u.get(&id).is_some_and(|first| !d.bytes.starts_with(first)))
    });
    // Of a form's own scripts the engine takes no batch.
    if rewritten != Some(true) || matches!(edit, Edit::XfaEvent { .. }) {
        return edit;
    }
    let nothing = Edit::Batch { label: String::new(), edits: Vec::new() };
    Edit::Batch { label: edit.label().to_string(), edits: vec![edit, nothing] }
}

/// One optional content group as the UI sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerInfo {
    /// Object number and generation of the optional content group.
    pub id: (u32, u16),
    pub name: String,
    /// Whether the layer is currently shown in the view.
    pub visible: bool,
    /// Whether the file opens with the layer shown.
    pub initial: bool,
}

impl LayerInfo {
    /// The layer as automation JSON.
    pub fn json(&self, index: usize) -> Value {
        json!({
            "index": index,
            "name": self.name,
            "visible": self.visible,
            "initial": self.initial,
            "id": [self.id.0, self.id.1],
        })
    }
}

/// One row of the Layers panel: a nested layer or a plain `/Order` heading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRowInfo {
    /// Nesting depth, 0 at the top.
    pub depth: usize,
    /// Index into the document's layers, or `None` for a label heading.
    pub layer: Option<usize>,
    /// The heading text of a label row.
    pub label: Option<String>,
}

/// Copies the engine's layers and their `/Order` rows into UI data. Any
/// layer the document's order does not list is appended flat, so every
/// optional content group can be toggled in the panel.
pub fn snapshot(doc: &Document) -> (Vec<LayerInfo>, Vec<LayerRowInfo>) {
    let layers: Vec<LayerInfo> = doc
        .info
        .layers
        .iter()
        .map(|layer| LayerInfo {
            id: layer.id,
            name: layer.name.clone(),
            visible: layer.visible,
            initial: layer.initial,
        })
        .collect();
    let mut rows: Vec<LayerRowInfo> = doc
        .info
        .layer_order
        .iter()
        .map(|row| match &row.item {
            LayerItem::Layer(index) => LayerRowInfo { depth: row.depth, layer: Some(*index), label: None },
            LayerItem::Label(text) => {
                LayerRowInfo { depth: row.depth, layer: None, label: Some(text.clone()) }
            }
        })
        .collect();
    let listed: HashSet<usize> = rows.iter().filter_map(|row| row.layer).collect();
    for index in 0..layers.len() {
        if !listed.contains(&index) {
            rows.push(LayerRowInfo { depth: 0, layer: Some(index), label: None });
        }
    }
    (layers, rows)
}

/// The layers as automation JSON.
fn layers_json(layers: &[LayerInfo]) -> Vec<Value> {
    layers.iter().enumerate().map(|(i, layer)| layer.json(i)).collect()
}

/// The complete layers result, including the panel order.
fn list_json(doc: Doc) -> Value {
    let layers = doc.layers.get_untracked();
    let rows = doc.layer_order.get_untracked();
    json!({
        "count": layers.len(),
        "layers": layers_json(&layers),
        "order": rows.iter().map(|row| json!({
            "depth": row.depth,
            "layer": row.layer,
            "label": row.label,
            "name": row.layer.and_then(|i| layers.get(i)).map(|l| l.name.clone()).or_else(|| row.label.clone()),
        })).collect::<Vec<_>>(),
    })
}

/// Finds a layer by its name (the first match when names repeat).
fn find_layer(layers: &[LayerInfo], name: &str) -> Result<usize, String> {
    layers
        .iter()
        .position(|layer| layer.name == name)
        .ok_or_else(|| format!("The document has no layer named \"{name}\""))
}

/// Switches layers as a button of the document says.
pub fn set_states(doc: Doc, changes: &[(pdfcraft_engine::form_scripts::LayerOp, (u32, u16))], radio: bool) {
    use pdfcraft_engine::form_scripts::LayerOp as Said;
    let changes: Vec<_> = changes
        .iter()
        .map(|(op, layer)| {
            let op = match op {
                Said::On => LayerOp::On,
                Said::Off => LayerOp::Off,
                Said::Toggle => LayerOp::Toggle,
            };
            (op, *layer)
        })
        .collect();
    with_session(|s| s.set_layer_state(doc.id, &changes, radio));
    doc.sync();
}

/// Shows or hides the layer named `name` for viewing. This updates the
/// engine's render configuration and re-renders the pages.
pub fn set_visible(doc: Doc, name: &str, index: Option<usize>, visible: bool) -> Result<Value, String> {
    let layers = doc.layers.get_untracked();
    let index = match index {
        Some(index) if layers.get(index).is_some_and(|layer| layer.name == name) => index,
        Some(index) => return Err(format!("Layer {index} is not named \"{name}\"")),
        None => find_layer(&layers, name)?,
    };
    let changed = with_session(|s| s.set_layer_visible(doc.id, index, visible));
    doc.sync();
    let layers = doc.layers.get_untracked();
    let updated =
        layers.get(index).cloned().ok_or_else(|| format!("The layer \"{name}\" no longer exists"))?;
    Ok(json!({
        "changed": changed,
        "index": index,
        "name": updated.name,
        "visible": updated.visible,
        "initial": updated.initial,
        "layer": updated.json(index),
        "count": layers.len(),
        "layers": layers_json(&layers),
    }))
}

/// Restores every layer to the visibility the file opens with.
pub fn reset(doc: Doc) -> Result<Value, String> {
    let changed = with_session(|s| s.reset_layers(doc.id));
    doc.sync();
    let layers = doc.layers.get_untracked();
    Ok(json!({
        "changed": changed,
        "count": layers.len(),
        "layers": layers_json(&layers),
    }))
}

/// The Layers sidebar panel: each optional content group with an eye toggle,
/// in the document's `/Order` tree with any unlisted groups appended.
pub fn layers_panel(doc: Doc) -> Component {
    component(move || {
        let rows = derived(move || doc.layer_order.get().as_ref().clone());
        move |_, _| {
            let t = use_theme();
            let layers = doc.layers.get();
            let changed = layers.iter().any(|layer| layer.visible != layer.initial);
            let header = div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().text_size(t.scaled(11.)).text_color(t.muted).child(format!("{}", layers.len())))
                .when(changed, |d| {
                    d.child(
                        icon_button("layers-reset", Icon::RotateCcw, "Reset to initial visibility", false)
                            .on_click(|_, _, _| command::trigger("layers.reset", Args::new())),
                    )
                });
            let body: AnyElement = if layers.is_empty() {
                div()
                    .id("layers-empty")
                    .debug_selector(|| "layers-empty".into())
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
                            .child("This document has no layers"),
                    )
                    .into_any_element()
            } else {
                let row_layers = layers.clone();
                let list = virtual_list(
                    SharedString::from(format!("layers-list-{}", doc.id.0)),
                    rows,
                    move |i, row: &LayerRowInfo| layer_row(i, row, &row_layers),
                );
                div()
                    .id("layers-list")
                    .debug_selector(|| "layers-list".into())
                    .size_full()
                    .child(list.h_full())
                    .into_any_element()
            };
            panel_frame(LAYERS, Some(header.into_any_element()), body)
        }
    })
    .key(("layers", doc.id.0 as usize))
}

/// One `/Order` row: a label heading or a layer with an eye toggle.
fn layer_row(row_index: usize, row: &LayerRowInfo, layers: &[LayerInfo]) -> AnyElement {
    let t = use_theme();
    let depth = row.depth.min(8) as f32;
    let indent = px(depth * 12.);
    if let Some(label) = &row.label {
        return div()
            .id(("layer-label", row_index))
            .debug_selector(move || format!("layer-label-{row_index}"))
            .w_full()
            .h(px(28.))
            .flex()
            .items_center()
            .pl(px(10.) + indent)
            .pr_2()
            .text_size(t.scaled(11.))
            .font_weight(ripplet::gpui::FontWeight::SEMIBOLD)
            .text_color(t.muted)
            .truncate()
            .child(label.clone())
            .into_any_element();
    }
    let Some(index) = row.layer else { return div().into_any_element() };
    let Some(layer) = layers.get(index).cloned() else {
        return div().into_any_element();
    };
    let visible = layer.visible;
    let name = layer.name.clone();
    let toggle_name = layer.name.clone();
    let row_name = layer.name.clone();
    let selector = format!("layer-row-{index}");
    let toggle_selector = format!("layer-toggle-{index}");
    let opacity = if visible { 1.0 } else { 0.55 };
    div()
        .id(("layer-row", row_index))
        .debug_selector(move || selector.clone())
        .w_full()
        .h(px(28.))
        .flex()
        .items_center()
        .gap_1()
        .pl(px(4.) + indent)
        .pr_2()
        .rounded_md()
        .cursor_pointer()
        .hover(move |s| s.bg(t.border.opacity(0.35)))
        .on_click(move |_, _, _| {
            command::trigger(
                "layers.set",
                Args::new().with("name", row_name.clone()).with("index", index).with("visible", !visible),
            );
        })
        .child(
            div().debug_selector(move || toggle_selector.clone()).child(
                icon_button(
                    ("layer-eye", index),
                    if visible { Icon::Eye } else { Icon::EyeOff },
                    if visible { format!("Hide {toggle_name}") } else { format!("Show {toggle_name}") },
                    visible,
                )
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    command::trigger(
                        "layers.set",
                        Args::new()
                            .with("name", toggle_name.clone())
                            .with("index", index)
                            .with("visible", !visible),
                    );
                }),
            ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(t.scaled(12.5))
                .text_color(t.text.opacity(opacity))
                .child(name),
        )
        .into_any_element()
}

/// Registers the `layers.*` commands on the workspace.
pub fn register_commands(ws: Workspace) {
    command::register(
        Command::new("layers.list", "List Layers")
            .category("View")
            .description("List the document's optional content groups (layers) with their visibility")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                Ok(list_json(doc))
            }),
    );
    command::register(
        Command::new("layers.set", "Set Layer Visibility")
            .category("View")
            .description("Show or hide a layer by name; the pages re-render with the new visibility")
            .param(Param::string("name", "The layer's name"))
            .param(Param::boolean("visible", "Whether the layer is shown"))
            .param(Param::integer("index", "Its place in `layers.list`, where names repeat").optional())
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |args| {
                let name: String = args.get("name")?;
                let visible: bool = args.get("visible")?;
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                set_visible(doc, &name, args.opt::<usize>("index")?, visible)
            }),
    );
    command::register(
        Command::new("layers.reset", "Reset Layer Visibility")
            .category("View")
            .description("Reset every layer to the visibility the file opens with")
            .hide_from_palette()
            .enabled_when(move || ws.doc().is_some_and(|d| d.layers.with(|l| !l.is_empty())))
            .run_with(move |_| {
                let doc = ws.doc().ok_or_else(|| "No document is open".to_string())?;
                reset(doc)
            }),
    );
}
