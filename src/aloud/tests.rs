//! A voice that makes no sound: tests tell it what has been heard.

use std::cell::RefCell;
use std::rc::Rc;

use super::Speaks;

#[derive(Default)]
struct Told {
    said: Vec<(u64, String)>,
    now: Option<(u64, usize)>,
    done: Option<u64>,
    error: Option<String>,
    settings: String,
    playing: bool,
}

#[derive(Clone, Default)]
pub struct StandIn(Rc<RefCell<Told>>);

thread_local! {
    static STAND_IN: RefCell<Option<StandIn>> = const { RefCell::new(None) };
}

pub fn stand_in() -> Option<Rc<dyn Speaks>> {
    STAND_IN.with(|s| s.borrow().clone().map(|s| Rc::new(s) as Rc<dyn Speaks>))
}

impl StandIn {
    /// Speaks in place of the real voice for the rest of this test.
    pub fn install() -> Self {
        let new = StandIn::default();
        STAND_IN.with(|s| *s.borrow_mut() = Some(new.clone()));
        new
    }

    /// What it has been given since it last had to forget everything.
    pub fn said(&self) -> Vec<String> {
        self.0.borrow().said.iter().map(|s| s.1.clone()).collect()
    }

    pub fn playing(&self) -> bool {
        self.0.borrow().playing
    }

    pub fn settings(&self) -> String {
        self.0.borrow().settings.clone()
    }

    /// The `n`th sentence it was given is at this word.
    pub fn hears(&self, n: usize, word: usize) {
        {
            let mut told = self.0.borrow_mut();
            let id = told.said[n].0;
            told.now = Some((id, word));
            told.done = n.checked_sub(1).map(|n| told.said[n].0);
        }
        super::tick();
    }

    /// Everything it was given has been heard.
    pub fn finishes(&self) {
        {
            let mut told = self.0.borrow_mut();
            told.now = None;
            told.done = told.said.last().map(|s| s.0);
        }
        super::tick();
    }

    pub fn fails(&self, error: &str) {
        self.0.borrow_mut().error = Some(error.to_string());
        super::tick();
    }
}

impl Speaks for StandIn {
    fn say(&self, id: u64, words: Vec<String>) {
        self.0.borrow_mut().said.push((id, words.join(" ")));
    }
    fn clear(&self) {
        let mut told = self.0.borrow_mut();
        told.said.clear();
        (told.now, told.done) = (None, None);
    }
    fn play(&self, on: bool) {
        self.0.borrow_mut().playing = on;
    }
    fn speaker(&self, id: &str) {
        self.0.borrow_mut().settings = id.to_string();
    }
    fn speed(&self, speed: f32) {
        self.0.borrow_mut().settings.push_str(&format!(" {speed}"));
    }
    fn now(&self) -> Option<(u64, usize)> {
        self.0.borrow().now
    }
    fn done(&self) -> Option<u64> {
        self.0.borrow().done
    }
    fn error(&self) -> Option<String> {
        self.0.borrow().error.clone()
    }
}

/// The words marked on the page: the sentence and the word.
pub fn marked(doc: crate::doc::Doc) -> Option<(usize, String, String)> {
    let spot = super::ui().at.get_untracked()?;
    let text = crate::text::cached_page(doc, spot.page)?;
    Some((
        spot.page,
        text.text_of(spot.sentence).replace('\n', " "),
        text.text_of(spot.word).replace('\n', ""),
    ))
}
