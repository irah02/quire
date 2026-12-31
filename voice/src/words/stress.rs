//! Phoneme stress constants and the `apply_stress` function,
//! ported from misaki's `en.py`.

// ---------------------------------------------------------------------------
// Character-set constants (small sets — plain &str + .contains() is fine)
// ---------------------------------------------------------------------------

pub const DIPHTHONGS: &str = "AIOQWYʤʧ";

pub const CONSONANTS: &str = "bdfhjklmnpstvwzðŋɡɹɾʃʒʤʧθ";

pub const US_TAUS: &str = "AIOWYiuæɑəɛɪɹʊʌ";

pub const US_VOCAB: &str = "AIOWYbdfhijklmnpstuvwzæðŋɑɔəɛɜɡɪɹɾʃʊʌʒʤʧˈˌθᵊᵻʔ";
pub const GB_VOCAB: &str = "AIQWYabdfhijklmnpstuvwzðŋɑɒɔəɛɜɡɪɹʃʊʌʒʤʧˈˌːθᵊ";

pub const STRESSES: &str = "ˌˈ";
pub const PRIMARY_STRESS: char = 'ˈ';
pub const SECONDARY_STRESS: char = 'ˌ';

pub const VOWELS: &str = "AIOQWYaiuæɑɒɔəɛɜɪʊʌᵻ";

pub const SUBTOKEN_JUNKS: &str = "',-._''/";
pub const PUNCTS: &str = ";:,.!?—…\u{201C}\u{201D}\u{201E}";
pub const NON_QUOTE_PUNCTS: &str = ";:,.!?—…";

pub const PUNCT_TAGS: &[&str] = &[".", ",", "-LRB-", "-RRB-", "``", "\"\"", "''", ":", "$", "#", "NFP"];

/// Mapping from punct tags to their phoneme representations.
pub fn punct_tag_phoneme(tag: &str) -> Option<&'static str> {
    match tag {
        "-LRB-" => Some("("),
        "-RRB-" => Some(")"),
        "``" => Some("\u{201C}"),   // left double quotation mark
        "\"\"" => Some("\u{201D}"), // right double quotation mark
        "''" => Some("\u{201D}"),   // right double quotation mark
        _ => None,
    }
}

/// Currency symbol -> (unit_name, subunit_name)
pub fn currency_names(symbol: char) -> Option<(&'static str, &'static str)> {
    match symbol {
        '$' => Some(("dollar", "cent")),
        '£' => Some(("pound", "pence")),
        '€' => Some(("euro", "cent")),
        _ => None,
    }
}

pub const ORDINALS: &[&str] = &["st", "nd", "rd", "th"];

pub fn add_symbol_name(c: char) -> Option<&'static str> {
    match c {
        '.' => Some("dot"),
        '/' => Some("slash"),
        _ => None,
    }
}

pub fn symbol_name(c: char) -> Option<&'static str> {
    match c {
        '%' => Some("percent"),
        '&' => Some("and"),
        '+' => Some("plus"),
        '@' => Some("at"),
        _ => None,
    }
}

/// Ordinals recognized in the LEXICON_ORDS set: `'`, `-`, `A-Z`, `a-z`.
pub fn is_lexicon_ord(c: char) -> bool {
    matches!(c, '\'' | '-' | 'A'..='Z' | 'a'..='z')
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Weight of a phoneme string: diphthongs count as 2, everything else as 1.
pub fn stress_weight(ps: &str) -> usize {
    if ps.is_empty() {
        return 0;
    }
    ps.chars().map(|c| if DIPHTHONGS.contains(c) { 2 } else { 1 }).sum()
}

fn contains_vowel(ps: &str) -> bool {
    ps.chars().any(|c| VOWELS.contains(c))
}

/// Move each stress mark so that it immediately precedes its nearest
/// following vowel (sorted by position).
fn restress(ps: &str) -> String {
    let chars: Vec<char> = ps.chars().collect();
    // (sort_key, char)  — we use f64 keys so we can insert at i - 0.5
    let mut ips: Vec<(f64, char)> = chars.iter().enumerate().map(|(i, &c)| (i as f64, c)).collect();

    // For every stress mark, find the next vowel index.
    let stress_moves: Vec<(usize, usize)> = chars
        .iter()
        .enumerate()
        .filter(|(_, c)| STRESSES.contains(**c))
        .filter_map(|(i, _)| {
            chars[i..]
                .iter()
                .enumerate()
                .find(|(_, c)| VOWELS.contains(**c))
                .map(|(offset, _)| (i, i + offset))
        })
        .collect();

    for (i, vowel_idx) in stress_moves {
        ips[i].0 = vowel_idx as f64 - 0.5;
    }

    ips.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    ips.iter().map(|(_, c)| c).collect()
}

// ---------------------------------------------------------------------------
// apply_stress
// ---------------------------------------------------------------------------

/// Apply a stress level to a phoneme string.
///
/// * `None`      — return `ps` unchanged
/// * `< -1.0`    — strip all stress marks
/// * `-1.0`      — demote primary to secondary (strip secondary)
/// * `0.0 / -0.5` when primary already present — same as -1
/// * `0.0 / 0.5 / 1.0` when no stress present — prepend secondary + restress
/// * `>= 1.0` when secondary present but no primary — promote to primary
/// * `> 1.0` when no stress present — prepend primary + restress
pub fn apply_stress(ps: &str, stress: Option<f32>) -> String {
    let stress = match stress {
        Some(s) => s,
        None => return ps.to_string(),
    };

    let has_primary = ps.contains(PRIMARY_STRESS);
    let has_secondary = ps.contains(SECONDARY_STRESS);
    let has_any_stress = has_primary || has_secondary;

    if stress < -1.0 {
        // Strip all stress marks.
        ps.replace([PRIMARY_STRESS, SECONDARY_STRESS], "")
    } else if (stress - (-1.0)).abs() < f32::EPSILON || ((stress == 0.0 || stress == -0.5) && has_primary) {
        // Demote: remove secondary, then replace primary with secondary.
        ps.replace(SECONDARY_STRESS, "").replace(PRIMARY_STRESS, &SECONDARY_STRESS.to_string())
    } else if [0.0_f32, 0.5, 1.0].iter().any(|v| (stress - v).abs() < f32::EPSILON) && !has_any_stress {
        if !contains_vowel(ps) {
            return ps.to_string();
        }
        let mut s = String::new();
        s.push(SECONDARY_STRESS);
        s.push_str(ps);
        restress(&s)
    } else if stress >= 1.0 && !has_primary && has_secondary {
        ps.replace(SECONDARY_STRESS, &PRIMARY_STRESS.to_string())
    } else if stress > 1.0 && !has_any_stress {
        if !contains_vowel(ps) {
            return ps.to_string();
        }
        let mut s = String::new();
        s.push(PRIMARY_STRESS);
        s.push_str(ps);
        restress(&s)
    } else {
        ps.to_string()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
