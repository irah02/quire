//! The sounds of a word no dictionary has, such as a surname, worked out from
//! its spelling. Not always how its owner says it, but never skipped.

use unicode_normalization::UnicodeNormalization;

/// The word's letters without accents, small.
pub fn plain(word: &str) -> String {
    let mut out = String::new();
    for c in word.nfkd() {
        match c {
            'ß' => out.push_str("ss"),
            'ø' | 'Ø' => out.push('o'),
            'ł' | 'Ł' => out.push('l'),
            'đ' | 'Đ' | 'ð' | 'Ð' => out.push('d'),
            'æ' | 'Æ' => out.push('e'),
            'œ' | 'Œ' => out.push('e'),
            'þ' | 'Þ' => out.push_str("th"),
            'ı' => out.push('i'),
            c if c.is_ascii_alphabetic() => out.push(c.to_ascii_lowercase()),
            _ => {}
        }
    }
    out
}

/// Letters that are said together, the longest first, and their sounds. `^`
/// and `$` are the start and end of the word.
const TOGETHER: &[(&str, &str)] = &[
    ("^sch", "ʃ"),
    ("^kn", "n"),
    ("^gn", "n"),
    ("^wr", "ɹ"),
    ("^ps", "s"),
    ("^x", "z"),
    ("^rh", "ɹ"),
    ("^ng", "n"),
    ("^zh", "ʤ"),
    ("^mc", "mək"),
    ("^y", "j"),
    ("ough$", "O"),
    ("eaux$", "O"),
    ("eau$", "O"),
    ("eux$", "u"),
    ("ture$", "ʧəɹ"),
    ("tion", "ʃən"),
    ("sion", "ʒən"),
    ("cious", "ʃəs"),
    ("tious", "ʃəs"),
    ("ous$", "əs"),
    ("tcz", "ʧ"),
    ("cz", "ʧ"),
    ("sz", "ʃ"),
    ("tsch", "ʧ"),
    ("sch", "ʃ"),
    ("tch", "ʧ"),
    ("igh", "I"),
    ("ing$", "ɪŋ"),
    ("ey$", "i"),
    ("ay", "A"),
    ("ai", "A"),
    ("eill$", "il"),
    ("ei", "I"),
    ("ey", "A"),
    ("ee", "i"),
    ("ea", "i"),
    ("ie$", "i"),
    ("ie", "i"),
    ("oo", "u"),
    ("ou", "u"),
    ("ow$", "O"),
    ("ow", "W"),
    ("oi", "Y"),
    ("oy", "Y"),
    ("oa", "O"),
    ("oe", "O"),
    ("au", "ɔ"),
    ("aw", "ɔ"),
    ("ue", "u"),
    ("ui", "wi"),
    ("eu", "Y"),
    ("ew", "u"),
    ("er$", "əɹ"),
    ("or$", "əɹ"),
    ("ers$", "əɹz"),
    ("ar", "ɑɹ"),
    ("er", "ɜɹ"),
    ("ir", "ɪɹ"),
    ("ur", "ɜɹ"),
    ("or", "ɔɹ"),
    ("le$", "əl"),
    ("es$", "ɪz"),
    ("ch", "ʧ"),
    ("sh", "ʃ"),
    ("th", "θ"),
    ("ph", "f"),
    ("ck", "k"),
    ("ng$", "ŋ"),
    ("ng", "ŋɡ"),
    ("nk", "ŋk"),
    ("kh", "k"),
    ("gh", "ɡ"),
    ("wh", "w"),
    ("qu", "kw"),
    ("zh", "ʒ"),
    ("dge", "ʤ"),
    ("dj", "ʤ"),
    ("ce", "sɛ"),
    ("ci", "sɪ"),
    ("cy", "si"),
    ("ge$", "ʤ"),
    ("ski$", "ski"),
    ("sky$", "ski"),
    ("x", "ks"),
];

const VOWELS: &str = "aeiouy";

fn is_vowel(c: char) -> bool {
    VOWELS.contains(c)
}

/// The names of the letters, for what can't be said as a word.
fn letter(c: char) -> &'static str {
    match c {
        'a' => "ˈA",
        'b' => "bˈi",
        'c' => "sˈi",
        'd' => "dˈi",
        'e' => "ˈi",
        'f' => "ˈɛf",
        'g' => "ʤˈi",
        'h' => "ˈAʧ",
        'i' => "ˈI",
        'j' => "ʤˈA",
        'k' => "kˈA",
        'l' => "ˈɛl",
        'm' => "ˈɛm",
        'n' => "ˈɛn",
        'o' => "ˈO",
        'p' => "pˈi",
        'q' => "kjˈu",
        'r' => "ˈɑɹ",
        's' => "ˈɛs",
        't' => "tˈi",
        'u' => "jˈu",
        'v' => "vˈi",
        'w' => "dˈʌbᵊlju",
        'x' => "ˈɛks",
        'y' => "wˈI",
        'z' => "zˈi",
        _ => "",
    }
}

/// The sounds of a word given in [`plain`] letters.
pub fn from_spelling(word: &str) -> String {
    let letters: Vec<char> = word.chars().collect();
    if !letters.iter().any(|&c| is_vowel(c)) {
        return letters.iter().map(|&c| letter(c)).collect();
    }
    let mut sounds = String::new();
    let mut i = 0;
    while i < letters.len() {
        let rest: String = letters[i..].iter().collect();
        let together = TOGETHER.iter().find(|(pattern, _)| {
            // The "w" of "Kowalski" and "r" of "Nakamura" start a syllable.
            let own = pattern.len() == 2
                && pattern.ends_with(['w', 'r'])
                && letters.get(i + pattern.len()).is_some_and(|&c| is_vowel(c));
            if own {
                return false;
            }
            let start = pattern.strip_prefix('^');
            if start.is_some() && i != 0 {
                return false;
            }
            let pattern = start.unwrap_or(pattern);
            match pattern.strip_suffix('$') {
                Some(end) => rest == end,
                None => rest.starts_with(pattern),
            }
        });
        if let Some((pattern, sound)) = together {
            sounds.push_str(sound);
            i += pattern.trim_matches(['^', '$']).len();
            continue;
        }
        let c = letters[i];
        let next = letters.get(i + 1).copied();
        // Doubled consonants are said once.
        if next == Some(c) && !is_vowel(c) {
            i += 1;
            continue;
        }
        sounds.push_str(if is_vowel(c) { vowel(&letters, i) } else { consonant(&letters, i) });
        i += 1;
    }
    stressed(&sounds)
}

fn vowel(letters: &[char], i: usize) -> &'static str {
    let at = |n: usize| letters.get(i + n).copied();
    let earlier = letters[..i].iter().any(|&c| is_vowel(c));
    if i + 1 == letters.len() {
        return match letters[i] {
            'a' => "ə",
            'e' if earlier => "",
            'o' => "O",
            'u' => "u",
            _ => "i",
        };
    }
    let single = at(1).is_some_and(|c| !is_vowel(c)) && at(2).is_none_or(is_vowel) && at(2).is_some();
    // As in "bake": the last "e" isn't said and makes the vowel long.
    let long = single && at(2) == Some('e') && i + 3 == letters.len();
    match (letters[i], long, single) {
        ('a', true, _) => "A",
        ('e', true, _) => "i",
        ('i' | 'y', true, _) => "I",
        ('o', _, true) => "O",
        ('u', _, true) => "u",
        ('a', _, true) => "ɑ",
        ('i' | 'y', _, true) => "i",
        ('a', ..) => "æ",
        ('e', ..) => "ɛ",
        ('i' | 'y', ..) => "ɪ",
        ('o', ..) => "ɑ",
        _ => "ʌ",
    }
}

fn consonant(letters: &[char], i: usize) -> &'static str {
    let last = i + 1 == letters.len();
    let before = i.checked_sub(1).map(|i| letters[i]);
    match letters[i] {
        'b' => "b",
        'c' | 'k' | 'q' => "k",
        'd' => "d",
        'f' => "f",
        'g' => "ɡ",
        // Lengthens the vowel before it, as in "Mahler".
        'h' if before.is_some_and(is_vowel) && letters.get(i + 1).is_none_or(|&c| !is_vowel(c)) => "",
        'h' => "h",
        'j' => "ʤ",
        'l' => "l",
        'm' => "m",
        'n' => "n",
        'p' => "p",
        'r' => "ɹ",
        's' if last && before.is_some_and(|c| "bdglmnrvw".contains(c)) => "z",
        's' => "s",
        't' => "t",
        'v' => "v",
        'w' => "w",
        'z' => "z",
        _ => "",
    }
}

/// With the stress where most names have it: the first of two syllables, or
/// the last but one.
fn stressed(sounds: &str) -> String {
    let chars: Vec<char> = sounds.chars().collect();
    let syllables: Vec<usize> = (0..chars.len()).filter(|&i| "AIOWYiuæɑɔəɛɜɪʊʌ".contains(chars[i])).collect();
    let strong = |&&i: &&usize| chars[i] != 'ə';
    let Some(&at) = syllables[..syllables.len().saturating_sub(1)]
        .iter()
        .rev()
        .find(strong)
        .or_else(|| syllables.iter().find(strong))
    else {
        return sounds.to_string();
    };
    let mut out: String = chars[..at].iter().collect();
    out.push('ˈ');
    out.extend(&chars[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_said_as_they_are_spelled() {
        for (name, sounds) in [
            ("Chen", "ʧˈɛn"),
            ("Kowalski", "kOwˈælski"),
            ("Schmidt", "ʃmˈɪdt"),
            ("Nakamura", "nɑkɑmˈuɹə"),
            ("Zoë", "zˈO"),
            ("Blake", "blˈAk"),
            ("Quire", "kwˈIɹ"),
        ] {
            assert_eq!(from_spelling(&plain(name)), sounds, "{name}");
        }
        assert_eq!(from_spelling(&plain("GTK")), "ʤˈitˈikˈA");
        assert_eq!(from_spelling(&plain("漢字")), "");
    }
}
