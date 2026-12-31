//! The voice itself: Kokoro, an open model that turns sounds into speech.

use std::path::Path;

use rten::{Model, NodeId, ValueOrView};
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, Tensor};

use crate::words::Sound;

/// Samples per second of what the voice says.
pub const RATE: u32 = 24_000;
/// The most sounds the model takes at once.
const MOST: usize = 500;
/// Samples for each step the model counts a sound's length in.
const STEP: usize = 600;
/// How many numbers describe a speaker for one length of sentence.
const STYLE: usize = 256;

/// What is heard before the first word, and after the last.
const LEAD: f32 = 0.05;
const TAIL: f32 = 0.35;

/// The model's number for each sound it knows.
const SOUNDS: &[(char, i32)] = &[
    (';', 1),
    (':', 2),
    (',', 3),
    ('.', 4),
    ('!', 5),
    ('?', 6),
    ('—', 9),
    ('…', 10),
    ('"', 11),
    ('(', 12),
    (')', 13),
    ('“', 14),
    ('”', 15),
    (' ', 16),
    ('ʣ', 18),
    ('ʥ', 19),
    ('ʦ', 20),
    ('ʨ', 21),
    ('A', 24),
    ('I', 25),
    ('O', 31),
    ('Q', 33),
    ('S', 35),
    ('T', 36),
    ('W', 39),
    ('Y', 41),
    ('ᵊ', 42),
    ('a', 43),
    ('b', 44),
    ('c', 45),
    ('d', 46),
    ('e', 47),
    ('f', 48),
    ('h', 50),
    ('i', 51),
    ('j', 52),
    ('k', 53),
    ('l', 54),
    ('m', 55),
    ('n', 56),
    ('o', 57),
    ('p', 58),
    ('q', 59),
    ('r', 60),
    ('s', 61),
    ('t', 62),
    ('u', 63),
    ('v', 64),
    ('w', 65),
    ('x', 66),
    ('y', 67),
    ('z', 68),
    ('ɑ', 69),
    ('ɐ', 70),
    ('ɒ', 71),
    ('æ', 72),
    ('ɔ', 76),
    ('ð', 81),
    ('ʤ', 82),
    ('ə', 83),
    ('ɚ', 85),
    ('ɛ', 86),
    ('ɜ', 87),
    ('ɡ', 92),
    ('ɪ', 102),
    ('ŋ', 112),
    ('θ', 119),
    ('ɹ', 123),
    ('ɾ', 125),
    ('ʃ', 131),
    ('ʧ', 133),
    ('ʊ', 135),
    ('ʌ', 138),
    ('ʒ', 147),
    ('ʔ', 148),
    ('ˈ', 156),
    ('ˌ', 157),
    ('ː', 158),
    ('ᵻ', 177),
];

/// Someone the model can speak as.
pub struct Speaker(Vec<f32>);

impl Speaker {
    /// From the contents of one of Kokoro's voice files.
    pub fn new(file: &[u8]) -> Result<Self, String> {
        if file.is_empty() || !file.len().is_multiple_of(STYLE * 4) {
            return Err("The voice can't be read".to_string());
        }
        let numbers = file.as_chunks().0.iter().map(|b| f32::from_le_bytes(*b));
        Ok(Speaker(numbers.collect()))
    }

    fn style(&self, sounds: usize) -> Vec<f32> {
        let row = sounds.min(self.0.len() / STYLE - 1);
        self.0[row * STYLE..(row + 1) * STYLE].to_vec()
    }
}

/// A sentence as it is heard.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Speech {
    /// One channel, [`RATE`] samples a second.
    pub samples: Vec<f32>,
    /// Words in the order they are said, and the second each one starts.
    pub starts: Vec<(usize, f32)>,
}

pub struct Voice {
    model: Model,
    /// The three steps' results, by their names in the model.
    phase: NodeId,
    lengths: NodeId,
    wave: NodeId,
    real: NodeId,
    imaginary: NodeId,
    spectrum: NodeId,
    shared: Vec<NodeId>,
}

impl Voice {
    pub fn open(model: &Path) -> Result<Self, String> {
        let model = Model::load_file(model).map_err(|e| format!("The voice can't be read: {e}"))?;
        let node = |name: &str| {
            model.find_node(name).ok_or_else(|| "This isn't the voice Quire knows how to use".to_string())
        };
        let maker = |name: &str| node(&format!("/decoder/decoder/generator/{name}"));
        let shared = [
            "/encoder/Cast_4_output_0",
            "/encoder/Transpose_2_output_0",
            "/encoder/F0.0/norm1/Div_1_output_0",
            "/encoder/Slice_output_0",
            "/decoder/decoder/Unsqueeze_output_0",
        ]
        .into_iter()
        .map(node)
        .collect::<Result<_, _>>()?;
        Ok(Voice {
            phase: maker("m_source/l_sin_gen/Transpose_3_output_0")?,
            wave: maker("m_source/l_sin_gen/Sin_output_0")?,
            real: maker("Gather_4_output_0")?,
            imaginary: maker("Gather_5_output_0")?,
            spectrum: maker("Transpose_output_0")?,
            lengths: node("/encoder/Clip_output_0")?,
            shared,
            model,
        })
    }

    /// Says `sounds` as `speaker`; `speed` 1 is how people read aloud.
    pub fn say(&self, sounds: &[Sound], speaker: &Speaker, speed: f32) -> Result<Speech, String> {
        let known: Vec<(Sound, i32)> =
            sounds.iter().filter_map(|s| Some((*s, SOUNDS.iter().find(|(c, _)| *c == s.sound)?.1))).collect();
        let mut out = Speech::default();
        let mut rest = &known[..];
        while !rest.is_empty() {
            let mut at = rest.len();
            if at > MOST {
                let space = rest[..MOST].iter().rposition(|(s, _)| s.sound == ' ');
                at = space.map_or(MOST, |i| i + 1);
            }
            let (part, later) = rest.split_at(at);
            rest = later;
            if part.iter().any(|(s, _)| s.sound.is_alphabetic()) {
                let said =
                    self.say_part(part, speaker, speed).map_err(|e| format!("Speaking failed: {e}"))?;
                let offset = out.samples.len() as f32 / RATE as f32;
                out.starts.extend(said.starts.iter().map(|&(word, at)| (word, at + offset)));
                out.samples.extend(said.samples);
            }
        }
        Ok(out)
    }

    /// The model runs in three steps, so that two sums can be done by hand
    /// that this engine does too roughly for it: without the first the voice
    /// is off, without the second it is silent (0 ÷ 0). Each step is given
    /// what the ones before worked out.
    fn say_part(&self, part: &[(Sound, i32)], speaker: &Speaker, speed: f32) -> Result<Speech, Error> {
        let mut ids = vec![0];
        ids.extend(part.iter().map(|&(_, id)| id));
        ids.push(0);
        let ids = NdTensor::from_data([1, ids.len()], ids);
        let style = NdTensor::from_data([1, STYLE], speaker.style(part.len()));
        let speed = NdTensor::from_data([1], vec![speed]);
        let inputs = self.model.input_ids();
        let start: Vec<(NodeId, ValueOrView)> = vec![
            (inputs[0], ids.view().into()),
            (inputs[1], style.view().into()),
            (inputs[2], speed.view().into()),
        ];

        let mut wanted = vec![self.phase, self.lengths, self.spectrum];
        wanted.extend(&self.shared);
        let mut first = self.model.run(start.clone(), &wanted, None)?.into_iter();
        let mut next = || first.next().ok_or("a step gave no result");
        let mut wave: Tensor<f32> = next()?.try_into()?;
        wave.apply(|x| (*x as f64).sin() as f32);
        let lengths: Tensor<f32> = next()?.try_into()?;
        let lengths = lengths.to_vec();
        let spectrum = next()?;
        let shared: Vec<rten::Value> = first.collect();

        let second = vec![(self.wave, wave.view().into()), (self.spectrum, spectrum.as_view().into())];
        let mut second = self.model.run(second, &[self.real, self.imaginary], None)?.into_iter();
        let mut next = || second.next().ok_or("a step gave no result");
        let mut real: Tensor<f32> = next()?.try_into()?;
        real.apply(|x| if *x == 0. { 1e-12 } else { *x });
        let mut imaginary: Tensor<f32> = next()?.try_into()?;
        imaginary.apply(|x| if *x == 0. { 1e-20 } else { *x });

        let mut third = start;
        third.push((self.wave, wave.view().into()));
        third.push((self.real, real.view().into()));
        third.push((self.imaginary, imaginary.view().into()));
        third.extend(self.shared.iter().zip(&shared).map(|(&id, value)| (id, value.as_view().into())));
        let heard = self.model.run(third, &self.model.output_ids()[..1], None)?.into_iter().next();
        let heard: Tensor<f32> = heard.ok_or("a step gave no result")?.try_into()?;
        let samples = heard.to_vec();
        if samples.iter().any(|x| !x.is_finite()) {
            return Err("the voice came out silent".into());
        }
        Ok(trimmed(samples, starts(part, &lengths)))
    }
}

type Error = Box<dyn std::error::Error + Send + Sync>;

/// When each word starts. `lengths` has the steps of every sound, with one
/// before the first and one after the last.
fn starts(part: &[(Sound, i32)], lengths: &[f32]) -> Vec<(usize, f32)> {
    let mut out: Vec<(usize, f32)> = Vec::new();
    let mut at = lengths.first().copied().unwrap_or(0.);
    for (i, (s, _)) in part.iter().enumerate() {
        let spoken = s.sound.is_alphabetic() || matches!(s.sound, 'ˈ' | 'ˌ');
        if spoken && out.last().is_none_or(|(word, _)| *word != s.word) {
            out.push((s.word, at * STEP as f32 / RATE as f32));
        }
        at += lengths.get(i + 1).copied().unwrap_or(0.);
    }
    out
}

/// Without the silence around the words, which would add up between sentences.
fn trimmed(samples: Vec<f32>, mut starts: Vec<(usize, f32)>) -> Speech {
    let index = |seconds: f32| (seconds * RATE as f32) as usize;
    let from = starts.first().map_or(0, |(_, at)| index((at - LEAD).max(0.))).min(samples.len());
    let last = samples.iter().rposition(|x| x.abs() > 0.01).unwrap_or(0);
    let to = (last + index(TAIL)).clamp(from, samples.len());
    let mut samples = samples[from..to].to_vec();
    // To silence, not with a click.
    let fade = index(0.03).min(samples.len());
    let end = samples.len();
    for (i, x) in samples[end - fade..].iter_mut().enumerate() {
        *x *= 1. - i as f32 / fade as f32;
    }
    for (_, at) in &mut starts {
        *at = (*at - from as f32 / RATE as f32).max(0.);
    }
    Speech { samples, starts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::words::Speller;
    use std::time::Instant;

    #[test]
    fn silence_is_cut_and_words_keep_their_time() {
        let mut samples = vec![0.; 48_000];
        samples[12_000..24_000].fill(0.5);
        let speech = trimmed(samples, vec![(0, 0.5), (1, 0.75)]);
        assert_eq!(speech.samples.len(), 12_000 + 1_200 + 8_400 - 1);
        assert!((speech.starts[0].1 - 0.05).abs() < 1e-3 && (speech.starts[1].1 - 0.3).abs() < 1e-3);
        assert_eq!(trimmed(vec![0.; 10], vec![]).starts, []);
    }

    /// Needs the voice in the folder `QUIRE_VOICE` names; writes what it says
    /// to `QUIRE_VOICE_OUT` if that is set.
    #[test]
    fn a_sentence_is_heard_word_by_word() {
        let Some(folder) = std::env::var_os("QUIRE_VOICE") else { return };
        let folder = std::path::PathBuf::from(folder);
        let file = |name: &str| std::fs::read(folder.join(name)).expect(name);
        let speller =
            Speller::new(&file("us_gold.json"), &file("us_silver.json"), &file("tagger.zip")).unwrap();
        let voice = Voice::open(&folder.join("kokoro.onnx")).unwrap();
        let speaker = Speaker::new(&file("af_bella.bin")).unwrap();
        let text = "Dr. Chen drops a pebble into still water at 9:30, and a ring sets out.";
        let words: Vec<&str> = text.split(' ').collect();
        for speed in [1., 1.5] {
            let begun = Instant::now();
            let speech = voice.say(&speller.sounds(&words), &speaker, speed).unwrap();
            let took = begun.elapsed().as_secs_f32();
            let long = speech.samples.len() as f32 / RATE as f32;
            println!("speed {speed}: {long:.2} s of speech in {took:.2} s; {:?}", speech.starts);
            assert!((2.0..7.0).contains(&(long * speed)), "{long}");
            assert_eq!(
                speech.starts.iter().map(|s| s.0).collect::<Vec<_>>(),
                (0..words.len()).collect::<Vec<_>>()
            );
            assert!(speech.starts.is_sorted_by(|a, b| a.1 < b.1));
            let loud =
                (speech.samples.iter().map(|x| x * x).sum::<f32>() / speech.samples.len() as f32).sqrt();
            assert!((0.02..0.3).contains(&loud), "as loud as speech: {loud}");
            if let Some(out) = std::env::var_os("QUIRE_VOICE_OUT") {
                let bytes: Vec<u8> = speech.samples.iter().flat_map(|x| x.to_le_bytes()).collect();
                std::fs::write(std::path::PathBuf::from(out).join(format!("said-{speed}.f32")), bytes)
                    .unwrap();
            }
        }
    }
}
