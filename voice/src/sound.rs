//! Plays what the voice says, and knows which word is being heard.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use crate::voice::{RATE, Speech};

/// A sentence waiting to be heard, or being heard.
struct Item {
    id: u64,
    speech: Speech,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Item>,
    /// Samples of the first item that have been given to the device, in
    /// [`RATE`] and with a fraction.
    at: f64,
    /// The device plays what it is given this many seconds later.
    behind: f32,
    /// The last sentence that was played to its end.
    done: Option<u64>,
    failed: bool,
    /// Not every device can pause: those are given silence.
    paused: bool,
}

/// What is to be heard, shared with the thread that feeds the device.
#[derive(Clone, Default)]
pub struct Playlist(Arc<Mutex<Queue>>);

impl Playlist {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn push(&self, id: u64, speech: Speech) {
        self.lock().items.push_back(Item { id, speech });
    }

    pub fn clear(&self) {
        let mut queue = self.lock();
        (queue.at, queue.done) = (0., None);
        queue.items.clear();
    }

    /// The sentence being heard and the word it is at.
    pub fn now(&self) -> Option<(u64, usize)> {
        let queue = self.lock();
        let item = queue.items.front()?;
        let seconds = (queue.at / RATE as f64) as f32 - queue.behind;
        let word = item.speech.starts.iter().rev().find(|(_, at)| *at <= seconds.max(0.));
        let word = word.or(item.speech.starts.first())?;
        Some((item.id, word.0))
    }

    /// The last sentence that was heard to its end.
    pub fn done(&self) -> Option<u64> {
        self.lock().done
    }

    /// Whether the device went away, such as headphones that were unplugged.
    /// Asking forgets it.
    fn take_failed(&self) -> bool {
        std::mem::take(&mut self.lock().failed)
    }

    /// The next samples at `rate`, the same for every channel.
    fn fill<T: SizedSample + FromSample<f32>>(
        &self,
        out: &mut [T],
        channels: usize,
        rate: u32,
        table: &Table,
    ) {
        let mut queue = self.lock();
        let step = RATE as f64 / rate as f64;
        for frame in out.chunks_mut(channels) {
            let mut value = 0.;
            let paused = queue.paused;
            if let Some(item) = queue.items.front().filter(|_| !paused) {
                value = table.at(&item.speech.samples, queue.at);
                let end = item.speech.samples.len() as f64;
                queue.at += step;
                if queue.at >= end {
                    queue.at = 0.;
                    queue.done = queue.items.pop_front().map(|i| i.id);
                }
            }
            frame.fill(T::from_sample(value));
        }
    }
}

/// Reads between samples, as devices rarely play at the voice's own rate:
/// every value is worked out from the ones around it (a windowed sinc).
struct Table(Vec<[f32; Table::WIDTH]>);

impl Table {
    const WIDTH: usize = 16;
    const PARTS: usize = 128;

    fn new() -> Self {
        let half = Self::WIDTH as f32 / 2.;
        let row = |part: usize| {
            let shift = part as f32 / Self::PARTS as f32;
            let mut row = [0.; Self::WIDTH];
            for (i, w) in row.iter_mut().enumerate() {
                let x = i as f32 - (half - 1.) - shift;
                let angle = std::f32::consts::PI * x;
                let sinc = if x.abs() < 1e-6 { 1. } else { angle.sin() / angle };
                *w = sinc * (0.5 + 0.5 * (angle / half).cos());
            }
            let sum: f32 = row.iter().sum();
            row.map(|w| w / sum)
        };
        Table((0..=Self::PARTS).map(row).collect())
    }

    fn at(&self, samples: &[f32], at: f64) -> f32 {
        let whole = at.floor();
        let row = &self.0[((at - whole) * Self::PARTS as f64).round() as usize];
        let first = whole as isize - (Self::WIDTH as isize / 2 - 1);
        let sample = |i: usize| samples.get(usize::try_from(first + i as isize).ok()?).copied();
        row.iter().enumerate().map(|(i, w)| w * sample(i).unwrap_or(0.)).sum()
    }
}

/// The open sound device. Lives on the thread that made it.
pub struct Output {
    stream: cpal::Stream,
    playlist: Playlist,
    playing: bool,
}

impl Output {
    pub fn open(playlist: &Playlist) -> Result<Self, String> {
        let none = || "There is nothing to play sound on".to_string();
        let device = cpal::default_host().default_output_device().ok_or_else(none)?;
        let config = device.default_output_config().map_err(|e| format!("{}: {e}", none()))?;
        playlist.take_failed();
        let stream = match config.sample_format() {
            SampleFormat::I8 => stream::<i8>(&device, config.into(), playlist),
            SampleFormat::I16 => stream::<i16>(&device, config.into(), playlist),
            SampleFormat::I24 => stream::<cpal::I24>(&device, config.into(), playlist),
            SampleFormat::I32 => stream::<i32>(&device, config.into(), playlist),
            SampleFormat::U8 => stream::<u8>(&device, config.into(), playlist),
            SampleFormat::U16 => stream::<u16>(&device, config.into(), playlist),
            SampleFormat::F64 => stream::<f64>(&device, config.into(), playlist),
            _ => stream::<f32>(&device, config.into(), playlist),
        }
        .map_err(|e| format!("Sound can't be played: {e}"))?;
        Ok(Output { stream, playlist: playlist.clone(), playing: false })
    }

    pub fn play(&mut self, on: bool) -> Result<(), String> {
        if on != self.playing {
            self.playlist.lock().paused = !on;
            let done = if on { self.stream.play() } else { self.stream.pause() };
            if on {
                done.map_err(|e| format!("Sound can't be played: {e}"))?;
            }
            self.playing = on;
        }
        Ok(())
    }

    /// Whether it stopped working and has to be opened again.
    pub fn lost(&self) -> bool {
        self.playlist.take_failed()
    }
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    playlist: &Playlist,
) -> Result<cpal::Stream, cpal::Error> {
    let (channels, rate, table) = (config.channels.max(1) as usize, config.sample_rate, Table::new());
    let (feed, failed) = (playlist.clone(), playlist.clone());
    device.build_output_stream::<T, _, _>(
        config,
        move |out, info| {
            let times = info.timestamp();
            let behind = times.playback.duration_since(times.callback).as_secs_f32();
            feed.lock().behind = behind.min(1.);
            feed.fill(out, channels, rate, &table);
        },
        move |e| {
            use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
            if !matches!(e.kind(), DeviceChanged | RealtimeDenied | Xrun) {
                failed.lock().failed = true;
            }
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f32) -> Vec<f32> {
        let n = (seconds * RATE as f32) as usize;
        (0..n).map(|i| (i as f32 / RATE as f32 * 440. * std::f32::consts::TAU).sin() * 0.5).collect()
    }

    #[test]
    fn a_tone_stays_the_same_tone_at_another_rate() {
        let list = Playlist::default();
        list.push(1, Speech { samples: tone(0.5), starts: vec![(0, 0.)] });
        for rate in [44_100u32, 48_000, 24_000] {
            list.clear();
            list.push(1, Speech { samples: tone(0.5), starts: vec![(0, 0.)] });
            let mut out = vec![0f32; rate as usize / 4 * 2];
            list.fill(&mut out, 2, rate, &Table::new());
            for (i, frame) in out.chunks(2).enumerate().skip(100) {
                let want = (i as f32 / rate as f32 * 440. * std::f32::consts::TAU).sin() * 0.5;
                assert!(
                    (frame[0] - want).abs() < 0.01 && frame[0] == frame[1],
                    "{rate} {i}: {frame:?} {want}"
                );
            }
        }
    }

    #[test]
    fn the_word_being_heard_is_known() {
        let list = Playlist::default();
        assert_eq!(list.now(), None);
        list.push(7, Speech { samples: tone(1.), starts: vec![(0, 0.05), (2, 0.5)] });
        list.push(8, Speech { samples: tone(1.), starts: vec![(0, 0.05)] });
        assert_eq!(list.now(), Some((7, 0)), "from the start, not only once it is heard");
        let mut quarter = vec![0f32; RATE as usize / 4];
        let table = Table::new();
        let mut words = Vec::new();
        for _ in 0..5 {
            list.fill(&mut quarter, 1, RATE, &table);
            words.push(list.now().unwrap());
        }
        assert_eq!(words, [(7, 0), (7, 2), (7, 2), (8, 0), (8, 0)]);
        assert_eq!(list.done(), Some(7));
        // Paused on a device that can't: silence, and nothing is missed.
        list.lock().paused = true;
        let at = list.lock().at;
        list.fill(&mut quarter, 1, RATE, &table);
        assert!(quarter.iter().all(|x| *x == 0.) && list.lock().at == at);
        list.lock().paused = false;
        list.lock().behind = 0.2;
        list.clear();
        assert_eq!((list.now(), list.done()), (None, None));
    }
}
