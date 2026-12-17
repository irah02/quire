//! The floating tool strip: a vertical pill at the left of the page view
//! that switches what the pointer does (select, pan, comment, fill & sign,
//! edit text, redact).

use ripplet::prelude::*;
use ripplet::ui::icon_button;

use crate::view::{self, Tool, use_theme};

/// The tools on the strip: element id, icon, tooltip, tool, command.
const TOOLS: &[(&str, Icon, &str, Tool, &str)] = &[
    ("strip-select", Icon::MousePointer2, "Select (V)", Tool::Select, "view.select-tool"),
    ("strip-hand", Icon::Hand, "Hand (H)", Tool::Hand, "view.hand-tool"),
    ("strip-comment", Icon::Highlighter, "Comment", Tool::Comment, "tool.comment"),
    ("strip-sign", Icon::Signature, "Fill & Sign", Tool::FillSign, "sign.fill.text"),
    ("strip-edit-text", Icon::Type, "Edit Text & Images (E)", Tool::EditText, "edit.edit_text"),
    ("strip-redact", Icon::Eraser, "Redact", Tool::Redact, "tool.redact"),
];

/// The strip, placed over the page view (which must be `relative`): along
/// its left edge, centred vertically. Only the pill takes the pointer; the
/// page around it stays usable. Re-renders only when the tool changes.
pub fn strip() -> impl IntoElement {
    div().absolute().left_3().top_0().bottom_0().flex().items_center().child(pill())
}

fn pill() -> Component {
    component(|| {
        move |_, _| {
            let t = use_theme();
            let active = view::state().tool.get();
            let mut pill = div()
                .id("tool-strip")
                .debug_selector(|| "tool-strip".into())
                .occlude()
                .flex()
                .flex_col()
                .items_center()
                .gap_0p5()
                .p_1()
                .rounded_lg()
                .bg(t.surface)
                .border_1()
                .border_color(t.border)
                .shadow_lg();
            for (i, &(id, ic, tip, tool, cmd)) in TOOLS.iter().enumerate() {
                if i == 2 {
                    // Pointer modes above, editing tools below.
                    pill = pill.child(div().w(px(20.)).h(px(1.)).my_1().bg(t.muted.opacity(0.45)));
                }
                pill = pill.child(
                    icon_button(id, ic, tip, active == tool)
                        .on_click(move |_, _, _| command::trigger(cmd, Args::new())),
                );
            }
            // Undo and redo, apart from the tools.
            pill = pill.child(div().w(px(20.)).h(px(1.)).my_1().bg(t.muted.opacity(0.45)));
            for (id, ic, tip, cmd) in [
                ("strip-undo", Icon::Undo2, "Undo (Ctrl+Z)", "edit.undo"),
                ("strip-redo", Icon::Redo2, "Redo (Ctrl+Shift+Z)", "edit.redo"),
            ] {
                let enabled = command::is_enabled(cmd);
                pill = pill.child(div().when(!enabled, |d| d.opacity(0.4)).child(
                    icon_button(id, ic, tip, false).on_click(move |_, _, _| {
                        if command::is_enabled(cmd) {
                            command::trigger(cmd, Args::new());
                        }
                    }),
                ));
            }
            pill
        }
    })
}
