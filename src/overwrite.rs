//! Asking before Save undoes what another program did to the file: a document
//! can be open elsewhere too, or in a folder that is kept in sync.

use std::cell::{Cell, RefCell};
use std::task::{Poll, Waker};

use ripplet::dialogs;
use ripplet::prelude::*;
use ripplet::ui::{Variant, button};
use ripplet::unsaved::Saved;

use crate::doc::Doc;
use crate::view::use_theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Overwrite,
    Copy,
    Cancel,
}

#[derive(Clone, Copy)]
struct State {
    open: Signal<bool>,
    name: Signal<String>,
    answer: Signal<Option<Answer>>,
}

thread_local! {
    static STATE: Cell<Option<State>> = const { Cell::new(None) };
    /// The save waiting for the answer.
    static WAITING: RefCell<Option<Waker>> = const { RefCell::new(None) };
}

/// Call once in the app's root component.
pub fn init() {
    let state = State { open: signal(false), name: signal(String::new()), answer: signal(None) };
    STATE.set(Some(state));
    // Answered, or closed with Escape.
    effect(move || {
        if !state.open.get()
            && let Some(waiting) = WAITING.take()
        {
            waiting.wake();
        }
    });
}

/// What an agent is told instead of being asked.
pub fn refusal(doc: Doc) -> String {
    format!(
        "Another program changed {} since it was opened. Use file.save-as, or pass overwrite: true",
        doc.name.get_untracked()
    )
}

/// Asks what to do about `doc`'s changed file, and saves accordingly.
pub async fn ask_and_save(doc: Doc) -> Saved {
    let Some(state) = STATE.get().filter(|s| !s.open.get_untracked()) else { return Saved::Cancelled };
    batch(|| {
        state.name.set(doc.name.get_untracked());
        state.answer.set(None);
        state.open.set(true);
    });
    std::future::poll_fn(|cx| {
        if !state.open.get_untracked() {
            return Poll::Ready(());
        }
        WAITING.set(Some(cx.waker().clone()));
        Poll::Pending
    })
    .await;
    let answer = state.answer.get_untracked().unwrap_or(Answer::Cancel);
    // It may have been closed meanwhile.
    if crate::doc::working_source(doc.id).is_none() {
        return Saved::Cancelled;
    }
    let path = match answer {
        Answer::Cancel => return Saved::Cancelled,
        Answer::Overwrite => None,
        Answer::Copy => {
            let path = doc.path.get_untracked().unwrap_or_default();
            let folder = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            match dialogs::save(folder, Some(&format!("{stem} (my changes).pdf"))).await {
                Some(path) => Some(path),
                None => return Saved::Cancelled,
            }
        }
    };
    match doc.save(path.as_deref()) {
        Ok(path) => {
            toast::success(format!("Saved {}", path.display()));
            Saved::Yes
        }
        Err(e) => Saved::Failed(e),
    }
}

/// The question. Mounted once, above the one about unsaved changes.
pub fn dialog() -> AnyElement {
    let Some(state) = STATE.get() else { return div().into_any_element() };
    crate::view::dialog(state.open, "The file has changed", move || body(state)).into_any_element()
}

fn body(state: State) -> impl IntoElement {
    let t = use_theme();
    let choose = move |answer| {
        batch(|| {
            state.answer.set(Some(answer));
            state.open.set(false);
        });
    };
    div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(format!(
            "Another program changed “{}” since you opened it. Overwriting replaces those changes with yours.",
            state.name.get()
        )))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                // First, so that it has the focus: Enter must not lose anything.
                .child(
                    button("overwrite-cancel", "Cancel", Variant::Ghost)
                        .on_click(move |_, _, _| choose(Answer::Cancel)),
                )
                .child(
                    button("overwrite-yes", "Overwrite", Variant::Danger)
                        .on_click(move |_, _, _| choose(Answer::Overwrite)),
                )
                .child(
                    button("overwrite-copy", "Save a Copy…", Variant::Primary)
                        .on_click(move |_, _, _| choose(Answer::Copy)),
                ),
        )
}
