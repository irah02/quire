//! Read Aloud: the document is spoken by a natural voice that runs on this
//! computer, while the sentence and word being said are marked on the page.
//!
//! [`script`] makes sentences of a page's text and `quire_voice` speaks them.
//! This module gives it the next ones in time, follows along on the page, and
//! has the controls.

pub mod script;
#[cfg(test)]
pub mod tests;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use ripplet::command::{self, Command, CommandResult, Param};
use ripplet::gpui::{Bounds, Hsla, Pixels, Window};
use ripplet::prelude::*;
use ripplet::toast;
use ripplet::ui::{Variant, button, icon_button};
use serde_json::{Value, json};

use crate::doc::{Doc, Workspace};
use crate::jobs::{self, Outcome};
use crate::selection::{self, GlyphPos};
use crate::view::use_theme;
use script::Sentence;

/// Sentences given to the voice before they are needed, so that it never
/// falls silent between two.
const AHEAD: usize = 3;
/// How often the page is brought up to date with what is heard.
const TICK: Duration = Duration::from_millis(30);
/// The first sentence is cut at a comma after this many letters: the voice
/// works on a whole sentence at a time, and nobody should wait for a long one.
const FIRST: usize = 60;

/// How many pages without text a step to another sentence looks past.
const FAR: usize = 50;

const SPEEDS: &[f32] = &[0.75, 0.9, 1., 1.15, 1.3, 1.5, 1.75, 2.];

/// What speaks: the real voice, or a stand-in in tests.
pub trait Speaks {
    fn say(&self, id: u64, words: Vec<String>);
    fn clear(&self);
    fn play(&self, on: bool);
    fn speaker(&self, id: &str);
    fn speed(&self, speed: f32);
    fn now(&self) -> Option<(u64, usize)>;
    fn done(&self) -> Option<u64>;
    fn error(&self) -> Option<String>;
}

impl Speaks for quire_voice::Reader {
    fn say(&self, id: u64, words: Vec<String>) {
        self.say(id, words);
    }
    fn clear(&self) {
        self.clear();
    }
    fn play(&self, on: bool) {
        self.play(on);
    }
    fn speaker(&self, id: &str) {
        self.speaker(id);
    }
    fn speed(&self, speed: f32) {
        self.speed(speed);
    }
    fn now(&self) -> Option<(u64, usize)> {
        self.now()
    }
    fn done(&self) -> Option<u64> {
        self.done()
    }
    fn error(&self) -> Option<String> {
        self.state().error
    }
}

/// What is being said, by its glyphs on the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    page: usize,
    sentence: Range<usize>,
    word: Range<usize>,
}

/// Something the voice was told to say.
struct Given {
    id: u64,
    page: usize,
    /// Which sentence of the page.
    index: usize,
    sentence: Sentence,
}

struct Session {
    doc: Doc,
    look: usize,
    voice: Rc<dyn Speaks>,
    given: VecDeque<Given>,
    /// The page whose sentences are at hand.
    script: Option<(usize, Rc<Vec<Sentence>>)>,
    /// The next one to give: the page and which of its sentences.
    next: (usize, usize),
    /// The words of that one to leave out, when reading starts within it.
    skip: usize,
    /// Nothing was heard yet since the last jump.
    fresh: bool,
    last_id: u64,
    ended: bool,
}

#[derive(Clone, Copy)]
struct Ui {
    ws: Workspace,
    /// The document being read.
    doc: Signal<Option<Doc>>,
    playing: Signal<bool>,
    /// Playing, but the voice isn't there yet.
    waiting: Signal<bool>,
    at: Signal<Option<Spot>>,
    speaker: Signal<String>,
    speed: Signal<f32>,
    /// Asks whether to fetch the voice.
    offer: Signal<bool>,
}

thread_local! {
    /// Counts how often reading was started or paused.
    static TURN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    /// Where to start once the voice is there.
    static WANTED: RefCell<Option<(Doc, Option<GlyphPos>)>> = const { RefCell::new(None) };
}

fn ui() -> Ui {
    UI.with(|u| u.borrow().expect("aloud::init was not called"))
}

/// Creates the state. Call once, in the app's root component.
pub fn init(ws: Workspace) {
    let speaker = persisted("aloud_voice", quire_voice::PEOPLE[0].id.to_string());
    if !quire_voice::PEOPLE.iter().any(|p| p.id == speaker.get_untracked()) {
        speaker.set(quire_voice::PEOPLE[0].id.to_string());
    }
    let speed = persisted("aloud_speed", 1f32);
    if !SPEEDS.contains(&speed.get_untracked()) {
        speed.set(1.);
    }
    let ui = Ui {
        ws,
        doc: signal(None),
        playing: signal(false),
        waiting: signal(false),
        at: signal(None),
        speaker,
        speed,
        offer: signal(false),
    };
    UI.with(|u| *u.borrow_mut() = Some(ui));
    SESSION.with(|s| *s.borrow_mut() = None);
    // Another voice or speed goes on from the word being said.
    effect(move || {
        let (speaker, speed) = (ui.speaker.get(), ui.speed.get());
        untrack(|| {
            let changed = SESSION.with(|s| {
                s.borrow().as_ref().map(|s| {
                    s.voice.speaker(&speaker);
                    s.voice.speed(speed);
                })
            });
            if changed.is_some() {
                go_on_here();
            }
        });
    });
    // Paused, nothing else sees that the pages changed.
    effect(move || {
        let Some(doc) = ui.doc.get().filter(|d| d.name.is_alive()) else { return };
        doc.look.get();
        untrack(|| {
            if !ui.playing.get() {
                tick();
            }
        });
    });
    // Out of sight, it pauses.
    effect(move || {
        let active = ws.active.get();
        untrack(|| {
            if ui.doc.get().is_some_and(|d| Some(d.id) != active) {
                set_playing(false);
            }
        });
    });
}

fn folder() -> Result<PathBuf, String> {
    crate::data_dir()
        .map(|d| d.join("voice"))
        .ok_or_else(|| "There is no place to keep the voice".to_string())
}

/// Whether `doc` is being read, or paused.
pub fn is_open(doc: Doc) -> bool {
    ui().doc.get_untracked().is_some_and(|d| d.id == doc.id)
}

/// Stops if `id` was being read. Called when a document closes.
pub fn forget(id: pdfcraft_engine::DocId) {
    let Some(ui) = UI.with(|u| *u.borrow()) else { return };
    if ui.doc.get_untracked().is_some_and(|d| d.id == id) {
        stop();
    }
}

pub fn stop() {
    let ui = ui();
    // The voice goes with it, and the memory it takes.
    SESSION.with(|s| s.borrow_mut().take());
    batch(|| {
        ui.playing.set(false);
        ui.waiting.set(false);
        ui.at.set(None);
        ui.doc.set(None);
    });
}

/// Reads `doc` aloud: from `from`, or the selection, or what is on screen.
fn start(doc: Doc, from: Option<GlyphPos>) -> Result<(), String> {
    let from = from
        .or_else(|| {
            let (a, b) = doc.selection.get_untracked()?.ordered();
            (a != b).then_some(a)
        })
        .or_else(|| on_screen(doc));
    let voice = SESSION.with(|s| s.borrow().as_ref().map(|s| s.voice.clone()));
    let voice = match voice {
        Some(voice) => voice,
        None => open_voice()?,
    };
    let from = from.unwrap_or(GlyphPos { page: doc.current.get_untracked(), glyph: 0 });
    let session = Session {
        doc,
        look: doc.look.get_untracked(),
        voice,
        given: VecDeque::new(),
        script: None,
        next: (from.page, 0),
        skip: 0,
        fresh: true,
        last_id: 0,
        ended: false,
    };
    SESSION.with(|s| *s.borrow_mut() = Some(session));
    selection::clear(doc);
    ui().doc.set(Some(doc));
    jump(from);
    set_playing(true);
    Ok(())
}

fn open_voice() -> Result<Rc<dyn Speaks>, String> {
    #[cfg(test)]
    if let Some(fake) = tests::stand_in() {
        return Ok(fake);
    }
    crate::outside_the_app()?;
    let ui = ui();
    let reader = quire_voice::Reader::new(&folder()?, &ui.speaker.get_untracked(), ui.speed.get_untracked());
    Ok(Rc::new(reader))
}

/// Whether everything the voice needs is here.
fn have_voice() -> Result<bool, String> {
    #[cfg(test)]
    if tests::stand_in().is_some() {
        return Ok(true);
    }
    Ok(quire_voice::missing(&folder()?).is_empty())
}

/// The first glyph in view, if the page has text.
fn on_screen(doc: Doc) -> Option<GlyphPos> {
    let layout = crate::viewer::layout(doc)?;
    let (x, y) = doc.scroll.get_untracked();
    let page = doc.current.get_untracked();
    let r = layout.rects.get(page)?;
    if r[1] >= y {
        return Some(GlyphPos { page, glyph: 0 });
    }
    doc.pages.with_untracked(|pages| selection::hit_test(doc, &layout, pages, x.max(r[0]) + 1., y + 1., true))
}

/// Goes on reading at the sentence and word around `to`.
pub fn jump(mut to: GlyphPos) {
    SESSION.with(|s| {
        let mut slot = s.borrow_mut();
        let Some(s) = slot.as_mut() else { return };
        // The page may have been deleted.
        let last = s.doc.page_count().saturating_sub(1);
        if to.page > last {
            to = GlyphPos { page: last, glyph: 0 };
        }
        let script = s.script(to.page);
        let index = script.iter().position(|x| x.glyphs().end > to.glyph).unwrap_or(script.len());
        s.restart(to.page, index);
        if let Some(sentence) = script.get(index) {
            let before = sentence.words.iter().filter(|w| w.glyphs.end <= to.glyph).count();
            s.skip = before;
        }
    });
    let ui = ui();
    ui.at.set(None);
    if ui.playing.get_untracked() {
        ui.waiting.set(true);
    }
    tick();
}

/// Starts again at the word being said, with what has changed since.
fn go_on_here() {
    let Some(at) = ui().at.get_untracked() else {
        let next = SESSION.with(|s| {
            let s = s.borrow();
            let s = s.as_ref()?;
            let first = s.given.front()?;
            Some(GlyphPos { page: first.page, glyph: first.sentence.glyphs().start })
        });
        if let Some(next) = next {
            jump(next);
        }
        return;
    };
    jump(GlyphPos { page: at.page, glyph: at.word.start });
}

/// The sentence before or after the one being said.
fn step(forward: bool) {
    let to = SESSION.with(|s| {
        let mut slot = s.borrow_mut();
        let s = slot.as_mut()?;
        let (page, index) = s.given.front().map_or(s.next, |g| (g.page, g.index));
        let start = |page: usize, x: &Sentence| GlyphPos { page, glyph: x.glyphs().start };
        let script = s.script(page);
        if forward {
            if let Some(x) = script.get(index + 1) {
                return Some(start(page, x));
            }
            let total = s.doc.pages.with_untracked(|p| p.len());
            return (page + 1..total).take(FAR).find_map(|p| s.script(p).first().map(|x| start(p, x)));
        }
        if index > 0 {
            return script.get(index - 1).map(|x| start(page, x));
        }
        (0..page).rev().take(FAR).find_map(|p| s.script(p).last().map(|x| start(p, x)))
    });
    if let Some(to) = to {
        jump(to);
    }
}

fn set_playing(on: bool) {
    let ui = ui();
    let known = SESSION.with(|s| s.borrow().as_ref().map(|s| s.voice.play(on)).is_some());
    let on = on && known;
    if ui.playing.get_untracked() == on {
        return;
    }
    ui.playing.set(on);
    let turn = TURN.get() + 1;
    TURN.set(turn);
    ui.waiting.set(on && ui.at.get_untracked().is_none());
    if on {
        // Only as long as the window: it can be closed in mid-sentence.
        spawn_for(ui.playing, async move {
            loop {
                sleep(TICK).await;
                // Paused, or paused and started again in the meantime.
                if !ui.playing.get_untracked() || TURN.get() != turn {
                    break;
                }
                tick();
            }
        })
        .detach();
    }
}

impl Session {
    fn script(&mut self, page: usize) -> Rc<Vec<Sentence>> {
        if let Some((at, script)) = &self.script
            && *at == page
        {
            return script.clone();
        }
        let text = crate::text::ensure_pages_sync(self.doc, &[page]).ok().and_then(|t| t.into_iter().next());
        let script = Rc::new(text.map(|t| script::sentences(&t)).unwrap_or_default());
        self.script = Some((page, script.clone()));
        script
    }

    fn restart(&mut self, page: usize, index: usize) {
        self.voice.clear();
        self.given.clear();
        (self.next, self.skip, self.fresh, self.ended) = ((page, index), 0, true, false);
    }

    /// Gives the voice the next sentence. Looks at one page at most, as a
    /// document of scans has many without text.
    fn give(&mut self) {
        let (page, index) = self.next;
        let script = self.script(page);
        let Some(sentence) = script.get(index) else {
            self.next = (page + 1, 0);
            self.skip = 0;
            self.ended = page + 1 >= self.doc.pages.with_untracked(|p| p.len());
            return;
        };
        let mut words = sentence.words[self.skip.min(sentence.words.len() - 1)..].to_vec();
        let mut rest = 0;
        if std::mem::take(&mut self.fresh) {
            let mut letters = 0;
            let cut = words.iter().position(|w| {
                letters += w.text.chars().count() + 1;
                letters > FIRST && w.text.ends_with([',', ';', ':', '—'])
            });
            if let Some(cut) = cut
                && cut + 1 < words.len()
            {
                rest = words.len() - cut - 1;
                words.truncate(cut + 1);
            }
        }
        if rest > 0 {
            self.skip = sentence.words.len() - rest;
        } else {
            self.skip = 0;
            self.next = (page, index + 1);
        }
        self.last_id += 1;
        self.voice.say(self.last_id, words.iter().map(|w| w.text.clone()).collect());
        self.given.push_back(Given { id: self.last_id, page, index, sentence: Sentence { words } });
    }
}

/// Brings the page up to date with what is heard, and keeps the voice busy.
fn tick() {
    enum News {
        Nothing,
        At(Spot),
        Ended,
        Failed(String),
        Edited,
    }
    let ui = ui();
    let (news, doc) = SESSION.with(|s| {
        let mut slot = s.borrow_mut();
        let Some(s) = slot.as_mut() else { return (News::Nothing, None) };
        let doc = Some(s.doc);
        if let Some(error) = s.voice.error() {
            return (News::Failed(error), doc);
        }
        let look = s.doc.look.get_untracked();
        if look != s.look {
            s.look = look;
            s.script = None;
            return (News::Edited, doc);
        }
        let done = s.voice.done().unwrap_or(0);
        while s.given.front().is_some_and(|g| g.id <= done) {
            s.given.pop_front();
        }
        if s.given.len() < AHEAD && !s.ended {
            s.give();
        }
        if s.ended && s.given.is_empty() {
            return (News::Ended, doc);
        }
        let heard = s.voice.now().and_then(|(id, word)| {
            let g = s.given.iter().find(|g| g.id == id)?;
            Some(Spot {
                page: g.page,
                sentence: g.sentence.glyphs(),
                word: g.sentence.words.get(word)?.glyphs.clone(),
            })
        });
        (heard.map_or(News::Nothing, News::At), doc)
    });
    match news {
        News::Nothing => {}
        News::At(spot) => {
            let before = ui.at.get_untracked();
            if before.as_ref() == Some(&spot) {
                return;
            }
            ui.waiting.set(false);
            if let Some(doc) = doc {
                follow(doc, before.as_ref(), &spot);
            }
            ui.at.set(Some(spot));
        }
        News::Ended => {
            let nothing = ui.at.get_untracked().is_none();
            stop();
            if nothing {
                toast::info(
                    "There is no text to read from here on. Scan & OCR can recognise text in scanned pages",
                );
            }
        }
        News::Failed(error) => {
            stop();
            toast::error(error);
        }
        News::Edited => go_on_here(),
    }
}

/// Where glyphs are on their page, in its points.
fn place(doc: Doc, page: usize, range: &Range<usize>) -> Option<[f32; 4]> {
    crate::text::cached_page(doc, page)?.line_rects(range.clone()).first().copied()
}

/// Scrolls to the word being said, unless the reader has scrolled away from
/// the one before to look at something else.
fn follow(doc: Doc, before: Option<&Spot>, now: &Spot) {
    let seen = |spot: &Spot| {
        place(doc, spot.page, &spot.word).is_some_and(|r| crate::viewer::in_view(doc, spot.page, r))
    };
    if before.is_none_or(seen)
        && let Some(rect) = place(doc, now.page, &now.word)
    {
        crate::viewer::reveal(doc, now.page, rect);
    }
}

/// What to mark on the pages of `doc`. Read while drawing them, so that they
/// are drawn again when it changes.
pub fn spot(doc: Doc) -> Option<Spot> {
    let ui = ui();
    ui.doc.get().filter(|d| d.id == doc.id)?;
    ui.at.get()
}

/// Marks the sentence and word being said on `page`.
#[allow(clippy::too_many_arguments)]
pub fn paint(
    window: &mut Window,
    doc: Doc,
    spot: &Spot,
    page: usize,
    bounds: Bounds<Pixels>,
    zoom: f32,
    rotation: u16,
    size: (f32, f32),
    accent: Hsla,
) {
    if spot.page != page {
        return;
    }
    let Some(text) = crate::text::cached_page(doc, page) else { return };
    for (range, strength) in [(&spot.sentence, 0.14), (&spot.word, 0.4)] {
        let color = accent.opacity(strength);
        selection::paint_on_page(window, &text, range.clone(), bounds, zoom, rotation, size, color);
    }
}

/// The controls, at the top of the page view while something is read.
pub fn bar(doc: Doc) -> AnyElement {
    let ui = ui();
    if ui.doc.get().is_none_or(|d| d.id != doc.id) {
        return div().into_any_element();
    }
    let t = use_theme();
    let playing = ui.playing.get();
    let (icon, tip) = if playing { (Icon::Pause, "Pause") } else { (Icon::Play, "Go on reading") };
    let voices = quire_voice::PEOPLE
        .iter()
        .map(|p| (p.id.to_string(), SharedString::from(format!("{} · {}", p.name, p.about))))
        .collect();
    let speeds = SPEEDS.iter().map(|s| (*s, SharedString::from(format!("{s}×")))).collect();
    div()
        .absolute()
        .top(px(10.))
        .left(px(16.))
        .child(
            div()
                .id("aloud-bar")
                .debug_selector(|| "aloud-bar".into())
                .role(ripplet::gpui::Role::Toolbar)
                .aria_label("Read Aloud")
                .occlude()
                .flex()
                .items_center()
                .gap_1()
                .p(px(6.))
                .rounded(px(16.))
                .bg(t.surface)
                .border_1()
                .border_color(t.border)
                .shadow_lg()
                .child(
                    icon_button("aloud-previous", Icon::SkipBack, "Sentence before", false)
                        .on_click(|_, _, _| step(false)),
                )
                .child(
                    icon_button("aloud-play", icon, tip, playing)
                        .on_click(move |_, _, _| set_playing(!ui.playing.get_untracked())),
                )
                .child(
                    icon_button("aloud-next", Icon::SkipForward, "Next sentence", false)
                        .on_click(|_, _, _| step(true)),
                )
                .child(
                    div().flex_none().child(
                        ripplet::controls::select("aloud-voice", ui.speaker, voices).aria_label("Voice"),
                    ),
                )
                .child(
                    div().flex_none().child(
                        ripplet::controls::select("aloud-speed", ui.speed, speeds).aria_label("Speed"),
                    ),
                )
                .when(ui.waiting.get(), |d| {
                    d.child(
                        div()
                            .px_1()
                            .text_size(t.scaled(12.))
                            .text_color(t.muted)
                            .whitespace_nowrap()
                            .child("One moment…"),
                    )
                })
                .child(icon_button("aloud-stop", Icon::X, "Stop reading", false).on_click(|_, _, _| stop())),
        )
        .into_any_element()
}

fn megabytes(files: &[quire_voice::File]) -> u64 {
    files.iter().map(|f| f.size).sum::<u64>().div_ceil(1_000_000)
}

/// Asks before the voice is fetched.
pub fn dialog() -> AnyElement {
    crate::view::dialog(ui().offer, "Read Aloud", offer).into_any_element()
}

fn offer() -> impl IntoElement {
    let t = use_theme();
    let open = ui().offer;
    let size = folder().map(|f| megabytes(&quire_voice::missing(&f))).unwrap_or_default();
    div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).child(format!(
            "Quire reads to you with a natural voice. It has to be downloaded once, {size} MB, from Hugging \
             Face and GitHub."
        )))
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(
            "After that it works offline: what you read never leaves this computer. English only, for now.",
        ))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    button("aloud-offer-no", "Not Now", Variant::Ghost)
                        .on_click(move |_, _, _| open.set(false)),
                )
                .child(button("aloud-offer-yes", "Download", Variant::Primary).on_click(move |_, _, _| {
                    open.set(false);
                    if let Err(e) = download() {
                        toast::error(e);
                    }
                })),
        )
}

/// Fetches what is missing, then reads what was to be read.
fn download() -> CommandResult {
    crate::outside_the_app()?;
    let folder = folder()?;
    let missing = quire_voice::missing(&folder);
    let bytes = missing.iter().map(|f| f.size).sum::<u64>();
    jobs::run(
        "Downloading the voice",
        move |ctx| {
            fetch(&folder, &missing, |done| {
                ctx.progress(done);
                !ctx.cancelled()
            })
            .map_err(|e| if ctx.cancelled() { jobs::CANCELLED.to_string() } else { e })?;
            Ok(Outcome { value: json!({ "downloaded": bytes }), open: None, toast: None })
        },
        |result| {
            let wanted = WANTED.with(|w| w.borrow_mut().take());
            let value = result?.value;
            if let Some((doc, from)) = wanted
                && ui().ws.doc().is_some_and(|d| d.id == doc.id)
            {
                start(doc, from)?;
            }
            Ok(value)
        },
    )
}

fn fetch(
    folder: &Path,
    files: &[quire_voice::File],
    mut progress: impl FnMut(f32) -> bool,
) -> Result<(), String> {
    let all = files.iter().map(|f| f.size).sum::<u64>().max(1) as f32;
    let mut before = 0;
    for f in files {
        let file = ripplet_update::Download::new(f.address, f.size, f.sha256);
        file.fetch(concat!("Quire/", env!("CARGO_PKG_VERSION")), &folder.join(f.name), |done| {
            progress((before as f32 + done * f.size as f32) / all)
        })?;
        before += f.size;
    }
    Ok(())
}

fn active(ws: Workspace) -> Result<Doc, String> {
    ws.doc().ok_or_else(|| "No document is open".to_string())
}

fn status() -> Value {
    let ui = ui();
    json!({
        "reading": ui.doc.get_untracked().is_some(),
        "playing": ui.playing.get_untracked(),
        "voice": ui.speaker.get_untracked(),
        "speed": ui.speed.get_untracked(),
        "page": ui.at.get_untracked().map(|s| s.page + 1),
    })
}

/// Starts reading, or first asks for the voice.
fn begin(ws: Workspace, from: Option<GlyphPos>) -> CommandResult {
    let doc = active(ws)?;
    if have_voice()? {
        start(doc, from)?;
        return Ok(status());
    }
    if command::from_automation() {
        return Err("The voice isn't here yet: run aloud.download first".to_string());
    }
    WANTED.with(|w| *w.borrow_mut() = Some((doc, from)));
    ui().offer.set(true);
    Ok(json!({ "asking": true }))
}

pub fn register_commands(ws: Workspace) {
    let reading = || ui().doc.get().is_some();
    let command = |id, title, description| Command::new(id, title).category("View").description(description);
    command::register(
        command("aloud.toggle", "Read Aloud", "Read the document aloud from here, or pause and go on")
            .keys("mod-shift-u")
            .enabled_when(move || ws.doc().is_some())
            .run_with(move |_| {
                let doc = active(ws)?;
                if !is_open(doc) {
                    return begin(ws, None);
                }
                set_playing(!ui().playing.get_untracked());
                Ok(status())
            }),
    );
    command::register(
        command("aloud.selection", "Read Aloud From Here", "Read aloud from the start of the selected text")
            .enabled_when(move || {
                ws.doc().is_some_and(|d| d.selection.get().is_some_and(|s| s.anchor != s.head))
            })
            .run_with(move |_| {
                let selected = active(ws)?.selection.get_untracked();
                begin(ws, Some(selected.ok_or("No text is selected")?.ordered().0))
            }),
    );
    for (id, title, forward) in
        [("aloud.next", "Next Sentence", true), ("aloud.previous", "Previous Sentence", false)]
    {
        command::register(command(id, title, "While reading aloud").enabled_when(reading).run_with(
            move |_| {
                step(forward);
                Ok(status())
            },
        ));
    }
    command::register(
        command("aloud.stop", "Stop Reading Aloud", "Stop and put the voice away")
            .enabled_when(reading)
            .run_with(|_| {
                stop();
                Ok(status())
            }),
    );
    command::register(
        command("aloud.settings", "Read Aloud: Voice and Speed", "Choose who reads, and how fast")
            .hide_from_palette()
            .param(Param::string("voice", "af_bella, af_heart, bf_emma, am_michael or am_fenrir").optional())
            .param(Param::number("speed", "0.75, 0.9, 1, 1.15, 1.3, 1.5, 1.75 or 2").optional())
            .run_with(|args| {
                let (voice, speed) = (args.opt::<String>("voice")?, args.opt::<f32>("speed")?);
                if voice.as_ref().is_some_and(|v| !quire_voice::PEOPLE.iter().any(|p| p.id == v)) {
                    return Err("There is no such voice".to_string());
                }
                if speed.is_some_and(|s| !SPEEDS.contains(&s)) {
                    return Err(format!("The speed is one of {SPEEDS:?}"));
                }
                batch(|| {
                    voice.into_iter().for_each(|v| ui().speaker.set(v));
                    speed.into_iter().for_each(|s| ui().speed.set(s));
                });
                Ok(status())
            }),
    );
    command::register(
        command(
            "aloud.download",
            "Download the Read Aloud Voice",
            "Fetch the voice, so that it works offline",
        )
        .run_with(|_| {
            if have_voice()? {
                toast::info("The voice is already here");
                return Ok(json!({ "downloaded": 0 }));
            }
            // Only the offer goes on to read what was asked for before it.
            WANTED.with(|w| w.borrow_mut().take());
            download()
        }),
    );
    command::register(
        command(
            "aloud.remove",
            "Remove the Read Aloud Voice",
            "Delete the downloaded voice from this computer",
        )
        .run_with(|_| {
            stop();
            let folder = folder()?;
            for file in quire_voice::FILES {
                let path = folder.join(file.name);
                if path.exists() {
                    std::fs::remove_file(&path)
                        .map_err(|e| format!("Couldn't delete {}: {e}", path.display()))?;
                }
            }
            toast::success("The voice was removed");
            Ok(json!({ "removed": true }))
        }),
    );
}
