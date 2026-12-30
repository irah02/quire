//! The thread that speaks: it loads the voice, says sentence after sentence,
//! and plays them. Whoever uses it never waits.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::files;
use crate::sound::{Output, Playlist};
use crate::voice::{Speaker, Voice};
use crate::words::Speller;

enum Order {
    Say { id: u64, words: Vec<String> },
    Speaker(String),
    Speed(f32),
    Play(bool),
    Clear,
}

/// What the reader is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    /// The voice is loaded.
    pub ready: bool,
    /// It can't go on, and why.
    pub error: Option<String>,
}

/// Reads sentences aloud, in the order they are given. Stops when dropped.
pub struct Reader {
    orders: Sender<Order>,
    playlist: Playlist,
    state: Arc<Mutex<State>>,
}

impl Reader {
    /// Starts one with the voice in `folder`, speaking as `speaker`.
    pub fn new(folder: &Path, speaker: &str, speed: f32) -> Self {
        let (orders, receiver) = channel();
        let (playlist, state) = (Playlist::default(), Arc::new(Mutex::new(State::default())));
        let worker = Worker {
            folder: folder.to_path_buf(),
            playlist: playlist.clone(),
            state: state.clone(),
            speaker: speaker.to_string(),
            speed,
        };
        let failed = state.clone();
        let started = std::thread::Builder::new().name("reading aloud".into()).spawn(move || {
            if let Err(e) = worker.run(receiver) {
                failed.lock().unwrap_or_else(PoisonError::into_inner).error = Some(e);
            }
        });
        if let Err(e) = started {
            state.lock().unwrap_or_else(PoisonError::into_inner).error = Some(e.to_string());
        }
        Reader { orders, playlist, state }
    }

    /// Adds a sentence. `id` is how [`now`](Self::now) names it.
    pub fn say(&self, id: u64, words: Vec<String>) {
        self.order(Order::Say { id, words });
    }

    /// Forgets every sentence, also the one being heard.
    pub fn clear(&self) {
        self.order(Order::Clear);
        self.playlist.clear();
    }

    pub fn play(&self, on: bool) {
        self.order(Order::Play(on));
    }

    /// Speaks as someone else from the next sentence given.
    pub fn speaker(&self, name: &str) {
        self.order(Order::Speaker(name.to_string()));
    }

    /// Speaks at another speed from the next sentence given; 1 is usual.
    pub fn speed(&self, speed: f32) {
        self.order(Order::Speed(speed));
    }

    /// The sentence being heard and the word of it.
    pub fn now(&self) -> Option<(u64, usize)> {
        self.playlist.now()
    }

    /// The last sentence that was heard to its end.
    pub fn done(&self) -> Option<u64> {
        self.playlist.done()
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn order(&self, order: Order) {
        // The thread is gone only after an error, which `state` tells.
        let _ = self.orders.send(order);
    }
}

struct Worker {
    folder: PathBuf,
    playlist: Playlist,
    state: Arc<Mutex<State>>,
    speaker: String,
    speed: f32,
}

impl Worker {
    fn run(mut self, orders: Receiver<Order>) -> Result<(), String> {
        let read = |name: &str| {
            std::fs::read(self.folder.join(name)).map_err(|e| format!("The voice can't be read: {e}"))
        };
        // Both take a moment, so at the same time.
        let (speller, voice) = std::thread::scope(|s| {
            let voice = s.spawn(|| Voice::open(&self.folder.join(files::MODEL)));
            let speller = Speller::new(&read(files::GOLD)?, &read(files::SILVER)?, &read(files::TAGGER)?);
            let voice = voice.join().map_err(|_| "The voice can't be read".to_string())?;
            Ok::<_, String>((speller?, voice?))
        })?;
        let load = |name: &str| Speaker::new(&read(&format!("{name}.bin"))?);
        let mut speaker = load(&self.speaker)?;
        self.state.lock().unwrap_or_else(PoisonError::into_inner).ready = true;

        let mut output: Option<Output> = None;
        let mut playing = false;
        // Given but not said yet. Orders are looked at between two sentences,
        // so that a change is never behind a queue of old ones.
        let mut waiting: std::collections::VecDeque<(u64, Vec<String>)> = Default::default();
        loop {
            let order = if waiting.is_empty() {
                orders.recv_timeout(Duration::from_millis(500))
            } else {
                orders.try_recv().map_err(|e| match e {
                    std::sync::mpsc::TryRecvError::Empty => RecvTimeoutError::Timeout,
                    std::sync::mpsc::TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                })
            };
            match order {
                Ok(Order::Say { id, words }) => {
                    waiting.push_back((id, words));
                    continue;
                }
                Ok(Order::Clear) => {
                    waiting.clear();
                    self.playlist.clear();
                    continue;
                }
                Ok(Order::Speaker(name)) => {
                    speaker = load(&name)?;
                    continue;
                }
                Ok(Order::Speed(speed)) => {
                    self.speed = speed;
                    continue;
                }
                Ok(Order::Play(on)) => {
                    playing = on;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if output.as_ref().is_some_and(Output::lost) {
                output = None;
            }
            match &mut output {
                Some(output) => output.play(playing)?,
                None if playing => output.insert(Output::open(&self.playlist)?).play(true)?,
                None => {}
            }
            if let Some((id, words)) = waiting.pop_front() {
                let words: Vec<&str> = words.iter().map(String::as_str).collect();
                let speech = voice.say(&speller.sounds(&words), &speaker, self.speed)?;
                // Told to forget it in the meantime? The order comes next and
                // clears it before a noticeable part is heard.
                self.playlist.push(id, speech);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_voice_is_an_error_not_a_crash() {
        let reader = Reader::new(Path::new("/nowhere"), "af_bella", 1.);
        reader.say(1, vec!["Hello".to_string()]);
        reader.play(true);
        for _ in 0..200 {
            if reader.state().error.is_some() {
                assert_eq!((reader.now(), reader.state().ready), (None, false));
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no error");
    }

    /// Plays on the device the system calls the default one: only when asked,
    /// with the voice in the folder `QUIRE_VOICE_PLAY` names.
    #[test]
    fn sentences_are_heard_one_after_the_other() {
        let Some(folder) = std::env::var_os("QUIRE_VOICE_PLAY") else { return };
        let reader = Reader::new(Path::new(&folder), "af_bella", 1.);
        let words = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
        reader.say(9, words("This one is forgotten."));
        reader.clear();
        reader.say(1, words("A pebble falls."));
        reader.say(2, words("A ring sets out."));
        reader.play(true);
        let (mut heard, begun) = (Vec::new(), std::time::Instant::now());
        while reader.done() != Some(2) {
            assert!(reader.state().error.is_none() && begun.elapsed().as_secs() < 60, "{:?}", reader.state());
            if let Some(now) = reader.now()
                && heard.last() != Some(&now)
            {
                println!("{:.2} s: {now:?}", begun.elapsed().as_secs_f32());
                heard.push(now);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(heard, [(1, 0), (1, 1), (1, 2), (2, 0), (2, 1), (2, 2), (2, 3)]);
    }
}
