//! What to read: a page's text as sentences of words, each word knowing
//! which glyphs of the page it is.

use std::ops::Range;

use pdfcraft_render::PageText;

/// One word, and the glyphs that show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub glyphs: Range<usize>,
}

/// What is spoken in one breath.
#[derive(Clone, Debug, PartialEq)]
pub struct Sentence {
    pub words: Vec<Word>,
}

impl Sentence {
    pub fn glyphs(&self) -> Range<usize> {
        match (self.words.first(), self.words.last()) {
            (Some(a), Some(b)) => a.glyphs.start..b.glyphs.end,
            _ => 0..0,
        }
    }

    pub fn text(&self) -> String {
        self.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    }
}

/// Longer sentences are split at a comma or, failing that, a space: the
/// voice can't take more at once, and the first word would come too late.
const LONGEST: usize = 220;

/// Ends a sentence only when what follows starts like one.
const SHORT_FORMS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "prof", "st", "jr", "sr", "vs", "etc", "e.g", "i.e", "fig", "figs", "eq", "eqs",
    "no", "vol", "pp", "p", "ch", "sec", "al", "cf", "approx", "inc", "ltd", "co", "corp", "dept", "est",
    "jan", "feb", "mar", "apr", "jun", "jul", "aug", "sep", "sept", "oct", "nov", "dec",
];

/// A glyph as this module needs it.
struct Mark<'a> {
    text: &'a str,
    line: u32,
    space: bool,
    /// Left, top, right, bottom on the page.
    at: [f32; 4],
}

pub fn sentences(page: &PageText) -> Vec<Sentence> {
    split(&marks(page))
}

/// The page's paragraphs and headings, each whole.
pub fn paragraphs(page: &PageText) -> Vec<Sentence> {
    let (words, breaks) = words(&marks(page));
    let mut out = Vec::new();
    let mut now = Vec::new();
    for (word, starts) in words.into_iter().zip(breaks) {
        if starts {
            finish(&mut out, &mut now);
        }
        now.push(word);
    }
    finish(&mut out, &mut now);
    out
}

/// These glyphs as they are read.
pub fn text(page: &PageText, glyphs: &Range<usize>) -> String {
    Sentence { words: words(&marks(page)[glyphs.clone()]).0 }.text()
}

fn marks(page: &PageText) -> Vec<Mark<'_>> {
    page.glyphs
        .iter()
        .enumerate()
        .map(|(i, g)| Mark {
            text: g.text.as_str(),
            line: page.line_of.get(i).copied().unwrap_or(0),
            space: page.space_before.get(i).copied().unwrap_or(false),
            at: g.rect,
        })
        .collect()
}

fn split(marks: &[Mark]) -> Vec<Sentence> {
    let (words, breaks) = words(marks);
    let mut out = Vec::new();
    let mut now: Vec<Word> = Vec::new();
    let mut length = 0;
    let count = words.len();
    let mut words = words.into_iter().enumerate().peekable();
    while let Some((i, word)) = words.next() {
        length += word.text.chars().count() + 1;
        let next = words.peek().map(|(_, w)| w.text.as_str());
        let ends = i + 1 == count || breaks[i + 1] || ends_sentence(&word.text, next);
        now.push(word);
        if ends {
            finish(&mut out, &mut now);
            length = 0;
        } else if length > LONGEST {
            let at =
                now.iter().rposition(|w| w.text.ends_with([',', ';', ':', '—'])).map_or(now.len(), |i| i + 1);
            let rest = now.split_off(at);
            finish(&mut out, &mut now);
            length = rest.iter().map(|w| w.text.chars().count() + 1).sum();
            now = rest;
        }
    }
    out
}

fn finish(out: &mut Vec<Sentence>, now: &mut Vec<Word>) {
    let words = std::mem::take(now);
    if words.iter().any(|w| w.text.chars().any(char::is_alphanumeric)) {
        out.push(Sentence { words });
    }
}

/// The words, and for each whether something new (a paragraph, a heading)
/// starts with it.
fn words(marks: &[Mark]) -> (Vec<Word>, Vec<bool>) {
    let mut words: Vec<Word> = Vec::new();
    let mut breaks: Vec<bool> = Vec::new();
    let mut open = false;
    let mut new_block = true;
    for (i, m) in marks.iter().enumerate() {
        let blank = m.text.trim().is_empty();
        if open && large_first_letter(marks, i) {
            // Goes on: "D", as tall as three lines, and "rop a pebble".
        } else if i > 0 && marks[i - 1].line != m.line {
            let block = starts_block(marks, i);
            // A word cut at the end of a line is said as one.
            let cut = !block && open && !blank && words.last().is_some_and(|w| hyphenated(&w.text));
            if cut && m.text.chars().next().is_some_and(char::is_lowercase) {
                let word = words.last_mut().expect("just seen");
                word.text.pop();
            } else {
                open = false;
            }
            new_block |= block;
        } else if m.space {
            open = false;
        }
        if blank {
            open = false;
            continue;
        }
        if open && let Some(word) = words.last_mut() {
            word.text.push_str(m.text);
            word.glyphs.end = i + 1;
        } else {
            words.push(Word { text: m.text.to_string(), glyphs: i..i + 1 });
            breaks.push(std::mem::take(&mut new_block));
            open = true;
        }
    }
    (words, breaks)
}

/// Whether the word that `i` goes on with began with a letter as tall as
/// several lines, standing before it.
fn large_first_letter(marks: &[Mark], i: usize) -> bool {
    let Some(first) = i.checked_sub(1).map(|i| &marks[i]) else { return false };
    let next = &marks[i];
    let height = |m: &Mark| m.at[3] - m.at[1];
    let alone = i < 2 || marks[i - 2].line != first.line;
    let beside = next.at[0] >= first.at[0] && next.at[0] - first.at[2] < height(next);
    let level = next.at[1] < first.at[3] && next.at[3] > first.at[1];
    if first.line == next.line
        || !(alone && beside && level)
        || height(first) < height(next) * 1.5
        || !first.text.chars().all(char::is_uppercase)
        || !next.text.starts_with(char::is_lowercase)
    {
        return false;
    }
    // "A" and "I" are words too, so only before what is none.
    let rest: String = marks[i..]
        .iter()
        .enumerate()
        .take_while(|(n, m)| m.line == next.line && (*n == 0 || !m.space) && !m.text.trim().is_empty())
        .map(|(_, m)| m.text)
        .collect();
    const AFTER_A: &[&str] = &[
        "n", "nd", "s", "t", "ll", "ny", "re", "fter", "gain", "lso", "lthough", "lways", "mong", "bout",
        "cross",
    ];
    const AFTER_I: &[&str] = &["n", "t", "ts", "f", "s", "nside", "nstead", "magine", "nto", "t’s", "t's"];
    match first.text {
        "A" => AFTER_A.contains(&rest.as_str()),
        "I" => AFTER_I.contains(&rest.as_str()),
        _ => true,
    }
}

fn hyphenated(word: &str) -> bool {
    let mut chars = word.chars().rev();
    matches!(chars.next(), Some('-' | '\u{2010}' | '\u{ad}')) && chars.next().is_some_and(char::is_alphabetic)
}

/// Whether the line starting at `i` begins a paragraph or heading: there is
/// more room above it than between lines, or its letters are another size.
fn starts_block(marks: &[Mark], i: usize) -> bool {
    let line = |mut range: Box<dyn Iterator<Item = &Mark>>| -> Option<[f32; 4]> {
        let first = range.next()?;
        let mut at = first.at;
        for m in range.take_while(|m| m.line == first.line) {
            at = [at[0].min(m.at[0]), at[1].min(m.at[1]), at[2].max(m.at[2]), at[3].max(m.at[3])];
        }
        Some(at)
    };
    let (Some(above), Some(here)) =
        (line(Box::new(marks[..i].iter().rev())), line(Box::new(marks[i..].iter())))
    else {
        return true;
    };
    let (tall, high) = (above[3] - above[1], here[3] - here[1]);
    let gap = here[1] - above[3];
    // Back at the top: the next column, where a sentence may go on.
    if here[3] < above[1] {
        return (tall - high).abs() > tall.max(high) * 0.25;
    }
    gap > tall.min(high) * 0.9 || (tall - high).abs() > tall.max(high) * 0.25
}

fn ends_sentence(word: &str, next: Option<&str>) -> bool {
    let bare = word.trim_end_matches(['"', '\'', ')', ']', '”', '’', '»']);
    let Some(end) = bare.chars().last() else { return false };
    if matches!(end, '!' | '?' | '…') {
        return true;
    }
    if end != '.' {
        return false;
    }
    let Some(next) = next else { return true };
    let stem = bare.trim_end_matches('.').trim_start_matches(['(', '[', '"', '“', '‘']);
    let lower = stem.to_lowercase();
    // An initial, as in "J. Smith".
    let initial = stem.chars().count() == 1 && stem.chars().all(|c| c.is_uppercase() && c != 'I');
    if initial || SHORT_FORMS.contains(&lower.as_str()) {
        return false;
    }
    next.trim_start_matches(['(', '[', '"', '“', '‘', '«']).chars().next().is_none_or(|c| !c.is_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of these lines, each letter a glyph 5 wide and 10 high.
    /// An empty line leaves room, as between paragraphs.
    fn read(lines: &[&str]) -> Vec<String> {
        let chars: Vec<Vec<String>> =
            lines.iter().map(|l| l.chars().map(|c| c.to_string()).collect()).collect();
        let mut marks = Vec::new();
        for (n, line) in chars.iter().enumerate() {
            let mut space = false;
            for (x, c) in line.iter().enumerate() {
                if c == " " {
                    space = true;
                    continue;
                }
                let (x, y) = (x as f32 * 5., n as f32 * 12.);
                marks.push(Mark { text: c, line: n as u32, space, at: [x, y, x + 5., y + 10.] });
                space = false;
            }
        }
        let out = split(&marks);
        for s in &out {
            for w in &s.words {
                let shown: String = marks[w.glyphs.clone()].iter().map(|m| m.text).collect();
                assert!(shown == w.text || shown.replace('-', "") == w.text, "{shown} {}", w.text);
            }
        }
        out.iter().map(|s| s.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")).collect()
    }

    #[test]
    fn sentences_go_on_over_lines_and_end_at_full_stops() {
        assert_eq!(
            read(&["Drop a pebble into still", "water. A ring sets out!", "Why? Nobody knows"]),
            ["Drop a pebble into still water.", "A ring sets out!", "Why?", "Nobody knows"]
        );
    }

    #[test]
    fn short_forms_numbers_and_initials_dont_end_a_sentence() {
        let one = "Dr. J. Chen et al. measured 3.5 metres (see Fig. 2) at 9 a.m. on the lake.";
        assert_eq!(read(&[one]), [one]);
    }

    #[test]
    fn a_word_cut_at_the_end_of_a_line_is_one_word() {
        assert_eq!(
            read(&["The distur-", "bance is well-", "Known here"]),
            ["The disturbance is well- Known here"]
        );
    }

    #[test]
    fn a_large_first_letter_belongs_to_its_word() {
        let page = |first: &'static str, rest: &'static str| {
            let mut marks = vec![Mark { text: first, line: 0, space: false, at: [0., 0., 20., 30.] }];
            for (i, _) in rest.char_indices().filter(|(_, c)| *c != ' ') {
                let x = 22. + i as f32 * 5.;
                let space = i > 0 && rest.as_bytes()[i - 1] == b' ';
                marks.push(Mark { text: &rest[i..i + 1], line: 1, space, at: [x, 2., x + 5., 12.] });
            }
            split(&marks).iter().map(Sentence::text).collect::<Vec<_>>().join(" | ")
        };
        assert_eq!(page("D", "rop a pebble"), "Drop a pebble");
        assert_eq!(page("A", "nd then"), "And then");
        assert_eq!(page("A", "ripple carries"), "A | ripple carries");
    }

    #[test]
    fn a_heading_or_paragraph_is_read_on_its_own() {
        assert_eq!(read(&["What a ripple is", "", "Drop a pebble"]), ["What a ripple is", "Drop a pebble"]);
    }

    #[test]
    fn a_very_long_sentence_is_read_in_parts() {
        let long = "one two three four, ".repeat(40);
        let parts = read(&[long.trim()]);
        assert!(
            parts.len() > 2 && parts.iter().all(|p| p.len() < LONGEST + 20 && p.ends_with(',')),
            "{parts:?}"
        );
        assert_eq!(parts.join(" "), long.trim());
    }

    #[test]
    fn lines_without_letters_are_not_read() {
        assert!(read(&["• — ***"]).is_empty());
    }
}
