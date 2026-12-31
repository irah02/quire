//! How English text is said: the sounds of every word, and which word each
//! sound belongs to.
//!
//! The rules in this folder are those of [Misaki](https://github.com/hexgrad/misaki)
//! (Apache-2.0), in the Rust version by Kyle Kelley,
//! [voice-g2p](https://github.com/rgbkrk/voicers) (MIT). Changed here: the
//! dictionaries are read from files instead of being part of the program,
//! sounds know their word, and a word no dictionary has is worked out from its
//! spelling ([`guess`]) instead of by another program.

mod guess;
#[allow(clippy::all, dead_code)]
mod lexicon;
#[allow(clippy::all, dead_code)]
mod number;
#[allow(clippy::all, dead_code)]
mod stress;
#[allow(clippy::all, dead_code)]
mod tagger;
#[allow(clippy::all, dead_code)]
mod token;
#[allow(clippy::all, dead_code)]
mod tokenizer;

use std::borrow::Cow;
use std::io::{Cursor, Read};

use lexicon::Lexicon;
use stress::{CONSONANTS, NON_QUOTE_PUNCTS, PRIMARY_STRESS, SUBTOKEN_JUNKS, VOWELS, apply_stress};
use tagger::PerceptronTagger;
use token::{MToken, TokenContext, merge_tokens};
use tokenizer::TokenOrGroup;

/// One sound, and the word it is part of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sound {
    pub sound: char,
    pub word: usize,
}

pub struct Speller {
    lexicon: Lexicon,
    tagger: PerceptronTagger,
}

impl Speller {
    /// From the contents of Misaki's `us_gold.json` and `us_silver.json`, and
    /// of NLTK's `averaged_perceptron_tagger_eng.zip`.
    pub fn new(gold: &[u8], silver: &[u8], tagger: &[u8]) -> Result<Self, String> {
        let bad = |e: &dyn std::fmt::Display| format!("The dictionary can't be read: {e}");
        let mut zip = zip::ZipArchive::new(Cursor::new(tagger)).map_err(|e| bad(&e))?;
        let mut part = |name: &str| -> Result<Vec<u8>, String> {
            let path = format!("averaged_perceptron_tagger_eng/averaged_perceptron_tagger_eng.{name}.json");
            let mut out = Vec::new();
            zip.by_name(&path).map_err(|e| bad(&e))?.read_to_end(&mut out).map_err(|e| bad(&e))?;
            Ok(out)
        };
        let (weights, classes, tags) = (part("weights")?, part("classes")?, part("tagdict")?);
        Ok(Speller {
            lexicon: Lexicon::new(gold, silver).map_err(|e| bad(&e))?,
            tagger: PerceptronTagger::new(&weights, &classes, &tags).map_err(|e| bad(&e))?,
        })
    }

    /// The sounds of a sentence, given as its words with their punctuation.
    pub fn sounds(&self, words: &[&str]) -> Vec<Sound> {
        // Which word each piece of `text` comes from: some are said as several.
        let (mut text, mut from) = (String::new(), Vec::new());
        for i in 0..words.len() {
            let said = spoken(words, i);
            // A short form or initial doesn't end the sentence.
            let said = if i + 1 < words.len() { said.trim_end_matches('.') } else { &said };
            for piece in said.split_whitespace() {
                text.push_str(piece);
                text.push(' ');
                from.push(i);
            }
        }
        let mut out: Vec<Sound> = Vec::new();
        let mut piece = 0;
        for token in self.tokens(&text) {
            let Some(&word) = from.get(piece) else { break };
            for c in token.phonemes.as_deref().unwrap_or_default().chars() {
                let sound = match c {
                    'ɾ' => 'T',
                    'ʔ' => 't',
                    c => c,
                };
                out.push(Sound { sound, word });
            }
            if !token.whitespace.is_empty() {
                if out.last().is_some_and(|s| s.sound != ' ') {
                    out.push(Sound { sound: ' ', word });
                }
                piece += 1;
            }
        }
        while out.last().is_some_and(|s| s.sound == ' ') {
            out.pop();
        }
        out
    }

    fn tokens(&self, text: &str) -> Vec<MToken> {
        let tokens = tokenizer::tokenize(text, &self.tagger);
        let mut items = tokenizer::retokenize(tokenizer::fold_left(tokens));
        // From the end, as how a word is said depends on the one after it.
        let mut ctx = TokenContext::default();
        for item in items.iter_mut().rev() {
            let first = match item {
                TokenOrGroup::Single(token) => {
                    self.resolve(token, &ctx);
                    Some(&*token)
                }
                TokenOrGroup::Group(group) => {
                    self.resolve_group(group, &ctx);
                    group.first()
                }
            };
            if let Some(first) = first {
                ctx = Self::token_context(&ctx, first.phonemes.as_deref(), first);
            }
        }
        items
            .into_iter()
            .map(|item| match item {
                TokenOrGroup::Single(token) => token,
                TokenOrGroup::Group(group) => merge_tokens(&group, Some("")),
            })
            .collect()
    }

    fn resolve(&self, w: &mut MToken, ctx: &TokenContext) {
        if w.phonemes.is_some() {
            return;
        }
        let u = &w.underscore;
        let (sounds, rating) = self.lexicon.call(
            &w.text,
            u.alias.as_deref(),
            &w.tag,
            u.stress,
            u.currency,
            u.is_head,
            &u.num_flags,
            ctx,
        );
        w.phonemes = Some(sounds.unwrap_or_else(|| self.guess(&w.text)));
        w.underscore.rating = rating;
    }

    /// A word no dictionary has: two known ones written together, or else what
    /// its spelling suggests.
    fn guess(&self, word: &str) -> String {
        if let Some((before, name)) = word.split_once(['\'', '’'])
            && matches!(before, "O" | "D" | "L")
        {
            let start = if before == "O" { "O" } else { &before.to_lowercase() };
            return format!("{start}{}", self.guess(name));
        }
        let plain = guess::plain(word);
        if word.starts_with(char::is_uppercase) {
            return guess::from_spelling(&plain);
        }
        let known = |part: &str| -> Option<String> {
            (part.len() >= 3 && self.lexicon.is_known(part, "NN"))
                .then(|| self.lexicon.lookup(part, Some("NN"), None, &TokenContext::default()).0)
                .flatten()
        };
        for at in (3..plain.len().saturating_sub(2)).rev() {
            if let (Some(a), Some(b)) = (known(&plain[..at]), known(&plain[at..])) {
                return a + &apply_stress(&b, Some(-0.5));
            }
        }
        guess::from_spelling(&plain)
    }

    /// Resolve a group of subtokens using the left-expand/right-shrink algorithm.
    ///
    /// Ported from en.py:694-731.
    fn resolve_group(&self, group: &mut [MToken], ctx: &TokenContext) {
        let n = group.len();
        let mut left = 0;
        let mut right = n;
        let mut should_fallback = false;

        while left < right {
            let has_existing =
                group[left..right].iter().any(|tk| tk.underscore.alias.is_some() || tk.phonemes.is_some());

            let (ps, rating) = if has_existing {
                (None, None)
            } else {
                let merged = merge_tokens(&group[left..right], None);
                self.lexicon.call(
                    &merged.text,
                    merged.underscore.alias.as_deref(),
                    &merged.tag,
                    merged.underscore.stress,
                    merged.underscore.currency,
                    merged.underscore.is_head,
                    &merged.underscore.num_flags,
                    ctx,
                )
            };

            if let Some(ps) = ps {
                group[left].phonemes = Some(ps);
                group[left].underscore.rating = rating;
                for x in &mut group[left + 1..right] {
                    x.phonemes = Some(String::new());
                    x.underscore.rating = rating;
                }
                right = left;
                left = 0;
            } else if left + 1 < right {
                left += 1;
            } else {
                right -= 1;
                let tk = &mut group[right];
                if tk.phonemes.is_none() {
                    if tk.text.chars().all(|c| SUBTOKEN_JUNKS.contains(c)) {
                        tk.phonemes = Some(String::new());
                        tk.underscore.rating = Some(3);
                    } else {
                        should_fallback = true;
                        break;
                    }
                }
                left = 0;
            }
        }

        if should_fallback {
            let merged = merge_tokens(group, None);
            group[0].phonemes = Some(self.guess(&merged.text));
            for tk in &mut group[1..] {
                tk.phonemes = Some(String::new());
            }
        } else {
            Self::resolve_tokens(group);
        }
    }

    /// Update TokenContext based on resolved phonemes and token.
    ///
    /// Ported from en.py:646-650.
    fn token_context(ctx: &TokenContext, ps: Option<&str>, token: &MToken) -> TokenContext {
        let mut vowel = ctx.future_vowel;

        if let Some(ps) = ps {
            for c in ps.chars() {
                let is_vowel = VOWELS.contains(c);
                let is_consonant = CONSONANTS.contains(c);
                let is_punct = NON_QUOTE_PUNCTS.contains(c);

                if is_vowel || is_consonant || is_punct {
                    vowel = if is_punct { None } else { Some(is_vowel) };
                    break;
                }
            }
        }

        let future_to = matches!(token.text.as_str(), "to" | "To")
            || (token.text == "TO" && matches!(token.tag.as_str(), "TO" | "IN"));

        TokenContext { future_vowel: vowel, future_to }
    }

    /// Normalize stress across a group of resolved subtokens.
    ///
    /// Ported from en.py:652-677.
    fn resolve_tokens(tokens: &mut [MToken]) {
        if tokens.is_empty() {
            return;
        }

        let text: String =
            tokens
                .iter()
                .enumerate()
                .map(|(i, tk)| {
                    if i < tokens.len() - 1 {
                        format!("{}{}", tk.text, tk.whitespace)
                    } else {
                        tk.text.clone()
                    }
                })
                .collect();

        let has_space = text.contains(' ') || text.contains('/');
        let char_classes: std::collections::HashSet<u8> = text
            .chars()
            .filter(|c| !SUBTOKEN_JUNKS.contains(*c))
            .map(|c| {
                if c.is_alphabetic() {
                    0
                } else if c.is_ascii_digit() {
                    1
                } else {
                    2
                }
            })
            .collect();
        let prespace = has_space || char_classes.len() > 1;

        let n = tokens.len();
        for (i, tk) in tokens.iter_mut().enumerate() {
            if tk.phonemes.is_none() {
                let last = i == n - 1;
                if last
                    && tk.text.len() == 1
                    && NON_QUOTE_PUNCTS.contains(tk.text.chars().next().unwrap_or(' '))
                {
                    tk.phonemes = Some(tk.text.clone());
                    tk.underscore.rating = Some(3);
                } else if tk.text.chars().all(|c| SUBTOKEN_JUNKS.contains(c)) {
                    tk.phonemes = Some(String::new());
                    tk.underscore.rating = Some(3);
                }
            } else if i > 0 {
                tk.underscore.prespace = prespace;
            }
        }

        if prespace {
            return;
        }

        let indices: Vec<(bool, usize, usize)> = tokens
            .iter()
            .enumerate()
            .filter_map(|(i, tk)| {
                tk.phonemes.as_ref().filter(|p| !p.is_empty()).map(|p| {
                    let has_primary = p.contains(PRIMARY_STRESS);
                    let weight = token::stress_weight(Some(p));
                    (has_primary, weight, i)
                })
            })
            .collect();

        if indices.len() == 2 && tokens[indices[0].2].text.len() == 1 {
            let i = indices[1].2;
            if let Some(ref ps) = tokens[i].phonemes {
                tokens[i].phonemes = Some(apply_stress(ps, Some(-0.5)));
            }
            return;
        }

        if indices.len() < 2 {
            return;
        }
        let primary_count: usize = indices.iter().filter(|(b, _, _)| *b).count();
        if primary_count <= indices.len().div_ceil(2) {
            return;
        }

        let mut sorted = indices;
        sorted.sort();
        let half = sorted.len() / 2;
        for &(_, _, i) in &sorted[..half] {
            if let Some(ref ps) = tokens[i].phonemes {
                tokens[i].phonemes = Some(apply_stress(ps, Some(-0.5)));
            }
        }
    }
}

/// What is read out for `words[i]`, when it isn't the word itself.
fn spoken<'a>(words: &[&'a str], i: usize) -> Cow<'a, str> {
    let word = words[i];
    let bare = word.trim_matches(|c: char| !c.is_alphanumeric());
    // Between the punctuation around it, which says where to pause.
    let within = |said: &str| Cow::Owned(word.replacen(bare, said, 1));
    let closing = |said: &str| {
        let after = &word[word.find(bare).unwrap_or(0) + bare.len()..];
        let after = after.trim_start_matches('.');
        Cow::Owned(format!("{said}{after}"))
    };
    if bare.is_empty() {
        let said = match word {
            "=" => "equals",
            "<" => "is less than",
            ">" => "is more than",
            "≤" => "is at most",
            "≥" => "is at least",
            "≈" => "is about",
            "×" => "times",
            "±" => "plus or minus",
            "−" => "minus",
            "&" | "+" | "%" | "@" => return Cow::Borrowed(word),
            _ if word.chars().any(|c| NON_QUOTE_PUNCTS.contains(c)) || word == "-" || word == "–" => "—",
            _ => "",
        };
        return Cow::Borrowed(said);
    }
    // A reference like [12] or [3,4].
    if word.starts_with('[') && bare.chars().all(|c| c.is_ascii_digit() || ",-–".contains(c)) {
        return Cow::Owned(word.chars().filter(|c| NON_QUOTE_PUNCTS.contains(*c)).take(1).collect());
    }
    // "A" is the article, not the letter, when a word follows.
    if bare == "A" || bare == "a" {
        let next = words.get(i + 1).map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()));
        let article = word == bare
            && next.is_some_and(|n| {
                // "Vitamin A helps", but "What A Ripple Is".
                n.chars().count() > 1
                    && (bare == "a" || i == 0 || n.chars().next().is_some_and(char::is_uppercase))
            });
        return if article { Cow::Borrowed("a") } else { within("A") };
    }
    let lower = bare.to_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or(lower.strip_prefix("http://"))
        .or_else(|| lower.starts_with("www.").then_some(lower.as_str()))
    {
        let host = rest.split('/').next().unwrap_or(rest).trim_start_matches("www.");
        return closing(&format!("the page at {}", host.replace('.', " dot ")));
    }
    if let Some((a, b)) = bare.split_once(':')
        && let (Ok(first), Ok(second)) = (a.parse::<u32>(), b.parse::<u32>())
    {
        let time = first < 25 && second < 60 && b.len() == 2;
        let half = words.get(i + 1).is_some_and(|n| {
            let n = n.to_lowercase().replace('.', "");
            matches!(n.trim_end_matches(|c: char| !c.is_alphanumeric()), "am" | "pm")
        });
        return within(&match second {
            _ if !time => format!("{first} to {second}"),
            0 if half => format!("{first}"),
            0 if first <= 12 => format!("{first} o'clock"),
            0 => format!("{first} hundred"),
            1..10 => format!("{first} oh {second}"),
            _ => format!("{first} {second}"),
        });
    }
    let numbered = words
        .get(i + 1)
        .is_some_and(|n| n.trim_start_matches(['(', '[']).starts_with(|c: char| c.is_ascii_digit()));
    let said = match lower.as_str() {
        "a.m" | "am" if bare != "am" && after_number(words, i) => "A M",
        "p.m" | "pm" => "P M",
        "e.g" => "for example",
        "i.e" => "that is",
        "etc" => "et cetera",
        "vs" => "versus",
        "cf" => "compare",
        "approx" => "approximately",
        "dr" if word.contains('.') => "doctor",
        "mr" => "mister",
        "mrs" => "missus",
        "ms" if bare == "Ms" => "miz",
        "prof" if word.contains('.') => "professor",
        "fig" if word.contains('.') => "figure",
        "figs" => "figures",
        "eq" if word.contains('.') => "equation",
        "eqs" => "equations",
        "sec" if numbered => "section",
        "ch" if numbered => "chapter",
        "vol" if numbered => "volume",
        "no" if numbered && word.contains('.') => "number",
        "pp" if numbered => "pages",
        "p" if numbered && word.contains('.') => "page",
        _ => return symbols(word),
    };
    closing(said)
}

/// Whether the word before is a number, as in "9:30 AM".
fn after_number(words: &[&str], i: usize) -> bool {
    i > 0 && words[i - 1].ends_with(|c: char| c.is_ascii_digit())
}

/// Signs written together with a number or word.
fn symbols(word: &str) -> Cow<'_, str> {
    const SIGNS: &[(&str, &str)] = &[
        ("°C", " degrees Celsius"),
        ("°F", " degrees Fahrenheit"),
        ("°", " degrees"),
        ("§", "section "),
        ("±", " plus or minus "),
        ("×", " times "),
        ("≈", " about "),
        ("=", " equals "),
        ("−", " minus "),
        ("ﬁ", "fi"),
        ("ﬂ", "fl"),
    ];
    if !SIGNS.iter().any(|(sign, _)| word.contains(sign)) {
        return Cow::Borrowed(word);
    }
    Cow::Owned(SIGNS.iter().fold(word.to_string(), |w, (sign, said)| w.replace(sign, said)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dictionaries are too large to keep here: `QUIRE_VOICE` names the
    /// folder that has them, and without it these tests have nothing to do.
    fn speller() -> Option<Speller> {
        let folder = std::path::PathBuf::from(std::env::var_os("QUIRE_VOICE")?);
        let file = |name: &str| std::fs::read(folder.join(name)).expect(name);
        Some(Speller::new(&file("us_gold.json"), &file("us_silver.json"), &file("tagger.zip")).unwrap())
    }

    fn said(speller: &Speller, text: &str) -> Vec<String> {
        let words: Vec<&str> = text.split(' ').collect();
        let mut out = vec![String::new(); words.len()];
        for s in speller.sounds(&words) {
            out[s.word].push(s.sound);
        }
        out.iter().map(|w| w.trim().to_string()).collect()
    }

    #[test]
    fn every_word_on_the_page_has_its_own_sounds() {
        let Some(s) = speller() else { return };
        for text in [
            "A ripple in 1845 cost $3.50, or 12% more; it's Chen's well-known idea.",
            "Dr. J. Kowalski (see Fig. 2) met Mrs. O'Neill at 9:30 a.m. on 12/30/2026, e.g. in Paris.",
            "At 20 °C the 3.5-metre wave = 2× the PDF's height, visit https://example.org/a today!",
        ] {
            let words = said(&s, text);
            println!(
                "{}",
                text.split(' ').zip(&words).map(|(a, b)| format!("{a}[{b}]")).collect::<Vec<_>>().join(" ")
            );
            for (word, sounds) in text.split(' ').zip(&words) {
                assert!(!sounds.is_empty(), "nothing is said for {word} in {text}");
            }
        }
    }

    #[test]
    fn a_is_the_article_when_a_word_follows() {
        let Some(s) = speller() else { return };
        assert_eq!(said(&s, "A ripple")[0], "ɐ");
        assert_eq!(said(&s, "A Study of Ripples")[0], "ɐ");
        assert_eq!(said(&s, "It is a ring")[2], "ɐ");
        assert_eq!(said(&s, "What A Ripple Is")[1], "ɐ");
        assert_eq!(said(&s, "Vitamin A helps")[1], "ˈA");
        assert_eq!(said(&s, "Plan A.")[1], "ˈA.");
    }

    #[test]
    fn numbers_are_read_as_written() {
        let Some(s) = speller() else { return };
        let same = |a: &str, b: &str| assert_eq!(said(&s, a).join(" "), said(&s, b).join(" "), "{a} as {b}");
        same("the 1,000th time", "the 1000th time");
        let price = said(&s, "about 3.50 of").join(" ");
        assert!(price.contains("fˈIv zˈɪɹO"), "{price}");
        same("at 9:00 among friends", "at 9 o'clock among friends");
        assert_ne!(said(&s, "at 9:00 am, or"), said(&s, "at 9 o'clock am, or"));
        let long = said(&s, "code 99999999999999999999 is").join(" ");
        assert_eq!(long.matches("nˈIn").count(), 20, "{long}");
    }

    #[test]
    fn times_and_names() {
        let Some(s) = speller() else { return };
        for (text, sounds) in [
            ("at 9:30 a.m. or", "æt nˈIn θˈɜɹTi ˈA ˈɛm ɔɹ"),
            ("ratio 3:2 is", "ɹˈAʃiO θɹˈi tə tˈu ɪz"),
            ("by J. O'Neill now", "bI ʤˈA Onˈil nˈW"),
        ] {
            assert_eq!(said(&s, text).join(" "), sounds, "{text}");
        }
    }

    #[test]
    fn references_and_bullets_are_not_read() {
        let Some(s) = speller() else { return };
        assert_eq!(said(&s, "waves [12], • Next")[1..3], [",", ""]);
    }
}
