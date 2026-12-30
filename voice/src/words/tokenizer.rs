//! Tokenizer for English G2P.
//!
//! Splits text into [`MToken`]s using whitespace-based word boundaries, then
//! assigns POS tags via an averaged perceptron tagger.

use std::sync::OnceLock;

use fancy_regex::Regex;

use super::stress::{PUNCT_TAGS, PUNCTS, SUBTOKEN_JUNKS, punct_tag_phoneme};
use super::tagger::PerceptronTagger;
use super::token::MToken;

/// Characters that should be split off the **end** of a word token.
const TRAILING_PUNCT: &str = ".!?…,;:)—\"\u{201D}\u{201E}\u{2019}";

/// Characters that should be split off the **start** of a word token.
const LEADING_PUNCT: &str = "($£€¥\"\u{201C}\u{2018}";

/// Returns true if every character in `s` is a punctuation character from PUNCTS.
fn is_all_puncts(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| PUNCTS.contains(c))
}

/// Returns true if `s` looks like a number (digits with optional commas/dots).
///
/// A trailing dot with no digit after it is NOT number-like — that's a
/// sentence-ending period (e.g. `"3."` → `["3", "."]`), matching spaCy's
/// behaviour. Internal dots with digits on both sides are fine (`"3.14"`).
fn is_number_like(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    if !s.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '.') {
        return false;
    }
    // Must contain at least one digit
    if !s.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    // Trailing dot/comma without a following digit → not a number
    // (e.g. "3." is sentence-ending, "3," is a list)
    !s.ends_with('.') && !s.ends_with(',')
}

/// Returns true if every character in `s` is a currency symbol.
fn is_currency(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| matches!(c, '$' | '£' | '€'))
}

/// Assign a simple POS tag based on the token text.
fn simple_tag(text: &str) -> &'static str {
    if is_currency(text) {
        "$"
    } else if text == "(" {
        "-LRB-"
    } else if text == ")" {
        "-RRB-"
    } else if is_all_puncts(text) {
        // Classify punctuation
        let first = text.chars().next().unwrap();
        if matches!(first, '.' | '!' | '?' | '…') {
            "."
        } else if first == ',' {
            ","
        } else if matches!(first, ':' | ';' | '—' | '-') {
            ":"
        } else {
            "."
        }
    } else if is_number_like(text) {
        "CD"
    } else {
        "DEFAULT"
    }
}

/// Assign a POS tag for a leading (opening) punctuation character.
///
/// Matches spaCy's tagging: `(` → `-LRB-`, `"` → ` `` `, etc.
fn leading_punct_tag(text: &str) -> &'static str {
    match text {
        "(" => "-LRB-",
        "\"" | "\u{201C}" | "\u{2018}" => "``",
        _ => simple_tag(text),
    }
}

/// Assign a POS tag for a trailing (closing) punctuation character.
///
/// Matches spaCy's tagging: `)` → `-RRB-`, `"` → `''`, etc.
fn trailing_punct_tag(text: &str) -> &'static str {
    match text {
        ")" => "-RRB-",
        "\"" | "\u{201D}" | "\u{201E}" | "\u{2019}" => "''",
        _ => simple_tag(text),
    }
}

/// Split leading and trailing punctuation from a word token into separate tokens.
///
/// For example, `"Hello,"` (with whitespace `" "`) becomes:
///   - `MToken { text: "Hello", whitespace: "", tag: "DEFAULT" }`
///   - `MToken { text: ",",     whitespace: " ", tag: "," }`
///
/// Pure-punctuation tokens like `"!?!?"` or `"..."` are split into individual
/// characters so each one maps to its own model pause token.
///
/// Number-like and currency tokens are returned as-is.
fn split_punct(word: &str, whitespace: &str) -> Vec<MToken> {
    if word.is_empty() || is_number_like(word) || is_currency(word) {
        let tag = simple_tag(word);
        let mut tok = MToken::new(word, tag, whitespace);
        tok.underscore.is_head = true;
        return vec![tok];
    }

    // Pure-punctuation tokens: split into individual characters so each maps
    // to its own model vocab entry (e.g. "!?!?" → ["!", "?", "!", "?"],
    // "..." → [".", ".", "."]). Single-char punct passes through as-is.
    if is_all_puncts(word) {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() == 1 {
            let tag = simple_tag(word);
            let mut tok = MToken::new(word, tag, whitespace);
            tok.underscore.is_head = true;
            return vec![tok];
        }
        let mut result = Vec::new();
        for (i, ch) in chars.iter().enumerate() {
            let s: String = std::iter::once(*ch).collect();
            let is_last = i == chars.len() - 1;
            let tok_ws = if is_last { whitespace } else { "" };
            let tag = simple_tag(&s);
            let mut tok = MToken::new(&s, tag, tok_ws);
            tok.underscore.is_head = true;
            result.push(tok);
        }
        return result;
    }

    let chars: Vec<char> = word.chars().collect();
    let len = chars.len();

    // Find how many leading chars are in LEADING_PUNCT
    let leading = chars.iter().take_while(|c| LEADING_PUNCT.contains(**c)).count();

    // Find how many trailing chars are in TRAILING_PUNCT
    let trailing = chars.iter().rev().take_while(|c| TRAILING_PUNCT.contains(**c)).count();

    // If leading + trailing consume the entire token (e.g. "()", "\"\""),
    // emit each character individually with positional tags rather than
    // returning the whole thing as one opaque token.
    if leading + trailing >= len {
        let mut result = Vec::new();
        for (i, ch) in chars.iter().enumerate() {
            let s: String = std::iter::once(*ch).collect();
            let is_last = i == chars.len() - 1;
            let tok_ws = if is_last { whitespace } else { "" };
            let tag =
                if LEADING_PUNCT.contains(*ch) { leading_punct_tag(&s) } else { trailing_punct_tag(&s) };
            let mut tok = MToken::new(&s, tag, tok_ws);
            tok.underscore.is_head = true;
            result.push(tok);
        }
        return result;
    }

    let mut result = Vec::new();

    // Emit leading punct tokens (one per character, like spaCy)
    for i in 0..leading {
        let ch: String = chars[i..=i].iter().collect();
        let tag = leading_punct_tag(&ch);
        let mut tok = MToken::new(&ch, tag, "");
        tok.underscore.is_head = true;
        result.push(tok);
    }

    // Emit the core word (no whitespace — trailing punct gets it)
    let core: String = chars[leading..len - trailing].iter().collect();
    let core_ws = if trailing > 0 { "" } else { whitespace };
    let tag = simple_tag(&core);
    let mut tok = MToken::new(&core, tag, core_ws);
    tok.underscore.is_head = true;
    result.push(tok);

    // Emit trailing punct tokens (one per character, like spaCy)
    for i in 0..trailing {
        let ch: String = chars[len - trailing + i..=len - trailing + i].iter().collect();
        let is_last = i == trailing - 1;
        let tok_ws = if is_last { whitespace } else { "" };
        let tag = trailing_punct_tag(&ch);
        let mut tok = MToken::new(&ch, tag, tok_ws);
        tok.underscore.is_head = true;
        result.push(tok);
    }

    result
}

/// Tokenize text using simple whitespace splitting with heuristic POS tags.
///
/// After splitting on whitespace, leading and trailing punctuation is detached
/// from word tokens so that `.` `,` `!` `?` etc. become their own tokens with
/// proper POS tags. This matches spaCy's behaviour and ensures punctuation
/// flows through the G2P pipeline as pause tokens for the Kokoro model.
pub fn tokenize_simple(text: &str) -> Vec<MToken> {
    let mut raw_tokens: Vec<(&str, &str)> = Vec::new(); // (word, whitespace)
    let mut chars = text.char_indices().peekable();
    let mut current_word_start: Option<usize> = None;

    while let Some(&(i, c)) = chars.peek() {
        if c.is_whitespace() {
            // If we had a word being accumulated, finalize it
            if let Some(start) = current_word_start.take() {
                let word = &text[start..i];
                // Gather the whitespace
                let ws_start = i;
                while let Some(&(_, wc)) = chars.peek() {
                    if wc.is_whitespace() {
                        chars.next();
                    } else {
                        break;
                    }
                }
                let ws_end = chars.peek().map(|&(idx, _)| idx).unwrap_or(text.len());
                let ws = &text[ws_start..ws_end];
                raw_tokens.push((word, ws));
            } else {
                // Leading whitespace — skip
                chars.next();
            }
        } else {
            if current_word_start.is_none() {
                current_word_start = Some(i);
            }
            chars.next();
        }
    }

    // Handle the last word (no trailing whitespace)
    if let Some(start) = current_word_start {
        let word = &text[start..];
        raw_tokens.push((word, ""));
    }

    // Split leading/trailing punctuation from each token
    let mut tokens = Vec::new();
    for (word, ws) in raw_tokens {
        tokens.extend(split_punct(word, ws));
    }

    tokens
}

// ---------------------------------------------------------------------------
// Combined entry point
// ---------------------------------------------------------------------------

/// Tokenize text using the simple word splitter, then apply POS tags from
/// the embedded perceptron tagger.
///
/// Heuristic tags for punctuation, numbers, and currency are kept as-is
/// (the perceptron wasn't trained on those token shapes). All other tokens
/// get their tag overwritten by the perceptron's prediction.
pub fn tokenize(text: &str, tagger: &PerceptronTagger) -> Vec<MToken> {
    let mut tokens = tokenize_simple(text);

    // Collect words for the perceptron tagger. Owned strings break the
    // borrow on `tokens` so we can mutate them afterwards.
    let words_owned: Vec<String> = tokens.iter().map(|t| t.text.clone()).collect();
    let words: Vec<&str> = words_owned.iter().map(|s| s.as_str()).collect();
    let tags = tagger.tag(&words);

    for (tok, tag) in tokens.iter_mut().zip(tags.iter()) {
        // Keep heuristic tags for punctuation/numbers/currency — the perceptron
        // doesn't handle those well. Override everything tagged "DEFAULT" by
        // the simple tagger.
        if tok.tag == "DEFAULT" {
            tok.tag = tag.tag.clone();
        }
    }

    tokens
}

// ---------------------------------------------------------------------------
// Subtokenize
// ---------------------------------------------------------------------------

/// Lazily compiled regex for subtokenization.
/// Ported from misaki en.py:57-58.
fn subtokenize_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?x)
            ^[''']+ |
            \p{Lu}(?=\p{Lu}\p{Ll}) |
            (?:^-)?(?:\d?[,.]?\d)+ |
            [-_]+ |
            [''']{2,} |
            \p{L}*?(?:[''']\p{L})*?\p{Ll}(?=\p{Lu}) |
            \p{L}+(?:[''']\p{L})* |
            [^-_\p{L}'''\d] |
            [''']+$
            ",
        )
        .expect("subtokenize regex should compile")
    })
}

/// Split a word into subtokens using the English subtokenization pattern.
pub fn subtokenize(word: &str) -> Vec<String> {
    let re = subtokenize_regex();
    let mut results = Vec::new();
    let mut pos = 0;
    while pos < word.len() {
        if let Ok(Some(m)) = re.find(&word[pos..]) {
            let start = m.start();
            let end = m.end();
            if start == end {
                // Zero-length match — advance by one character to avoid infinite loop
                pos += word[pos..].chars().next().map_or(1, |c| c.len_utf8());
                continue;
            }
            results.push(word[pos + start..pos + end].to_string());
            pos += end;
        } else {
            break;
        }
    }

    if results.is_empty() { vec![word.to_string()] } else { results }
}

// ---------------------------------------------------------------------------
// fold_left
// ---------------------------------------------------------------------------

/// Merge adjacent tokens where the second token is not a head.
///
/// Ported from misaki en.py:594-599.
pub fn fold_left(tokens: Vec<MToken>) -> Vec<MToken> {
    let mut result: Vec<MToken> = Vec::new();

    for tok in tokens {
        if !tok.underscore.is_head && !result.is_empty() {
            // Merge into the previous token
            let prev = result.last_mut().unwrap();
            prev.text.push_str(&prev.whitespace);
            prev.text.push_str(&tok.text);
            prev.whitespace = tok.whitespace;
            // Merge phonemes: if both have phonemes, concatenate
            if let Some(ref tp) = tok.phonemes {
                if let Some(ref mut pp) = prev.phonemes {
                    pp.push_str(tp);
                } else {
                    prev.phonemes = tok.phonemes.clone();
                }
            }
        } else {
            result.push(tok);
        }
    }

    result
}

// ---------------------------------------------------------------------------
// Retokenize
// ---------------------------------------------------------------------------

/// A retokenized element: either a single token or a group of adjacent
/// subtokens that had no whitespace between them.
#[derive(Clone, Debug)]
pub enum TokenOrGroup {
    Single(MToken),
    Group(Vec<MToken>),
}

/// Retokenize: process tokens after subtokenization, handling punctuation,
/// currency, and grouping adjacent subtokens.
///
/// Ported from misaki en.py:601-643.
pub fn retokenize(tokens: Vec<MToken>) -> Vec<TokenOrGroup> {
    let mut output: Vec<TokenOrGroup> = Vec::new();
    let mut pending_currency: Option<char> = None;

    for tok in tokens {
        // If alias or phonemes are already set, pass through
        if tok.underscore.alias.is_some() || tok.phonemes.is_some() {
            output.push(TokenOrGroup::Single(tok));
            continue;
        }

        let subtokens = subtokenize(&tok.text);

        if subtokens.len() <= 1 {
            // Single token — apply classification
            let mut tok = tok;

            if tok.tag == "$" && is_currency(&tok.text) {
                // Currency symbol: set empty phonemes, rating 4
                tok.phonemes = Some(String::new());
                tok.underscore.rating = Some(4);
                pending_currency = tok.text.chars().next();
                output.push(TokenOrGroup::Single(tok));
            } else if tok.tag == ":" && tok.text.chars().all(|c| c == '-' || c == '—') {
                // Dash: set phoneme to em-dash
                tok.phonemes = Some("\u{2014}".to_string());
                tok.underscore.rating = Some(3);
                output.push(TokenOrGroup::Single(tok));
            } else if PUNCT_TAGS.contains(&tok.tag.as_str()) && !tok.text.chars().all(|c| c.is_alphabetic()) {
                // Punctuation token
                if let Some(ph) = punct_tag_phoneme(&tok.tag) {
                    tok.phonemes = Some(ph.to_string());
                } else {
                    // Filter through PUNCTS or NON_QUOTE_PUNCTS
                    let filtered: String = tok.text.chars().filter(|c| PUNCTS.contains(*c)).collect();
                    if !filtered.is_empty() {
                        tok.phonemes = Some(filtered);
                    } else {
                        tok.phonemes = Some(String::new());
                    }
                }
                tok.underscore.rating = Some(3);
                output.push(TokenOrGroup::Single(tok));
            } else {
                // Apply pending currency
                if let Some(cur) = pending_currency {
                    if tok.tag == "CD" {
                        tok.underscore.currency = Some(cur);
                    } else {
                        pending_currency = None;
                    }
                }
                output.push(TokenOrGroup::Single(tok));
            }

            continue;
        }

        // Multiple subtokens: create MToken for each and group them
        let mut group: Vec<MToken> = Vec::new();

        for (i, sub_text) in subtokens.iter().enumerate() {
            let is_last = i == subtokens.len() - 1;
            let is_junk = sub_text.chars().all(|c| SUBTOKEN_JUNKS.contains(c));

            let mut sub_tok = MToken::new(
                sub_text.as_str(),
                if is_junk { ":".to_string() } else { tok.tag.clone() },
                if is_last { tok.whitespace.clone() } else { String::new() },
            );
            sub_tok.underscore.is_head = i == 0;

            if is_junk {
                sub_tok.phonemes = Some(String::new());
                sub_tok.underscore.rating = Some(3);
            }

            // Apply pending currency to CD-tagged subtokens
            if let Some(cur) = pending_currency {
                if sub_tok.tag == "CD" {
                    sub_tok.underscore.currency = Some(cur);
                }
            }

            if !group.is_empty() && !is_last {
                // Continue building the group
                group.push(sub_tok);
            } else if !group.is_empty() && is_last {
                group.push(sub_tok);
                output.push(TokenOrGroup::Group(std::mem::take(&mut group)));
            } else if !is_last {
                group.push(sub_tok);
            } else {
                // Single subtoken that is also the last
                output.push(TokenOrGroup::Single(sub_tok));
            }
        }

        // Flush any remaining group
        if !group.is_empty() {
            output.push(TokenOrGroup::Group(group));
        }

        // Clear currency after non-CD token
        if tok.tag != "$" && tok.tag != "CD" {
            pending_currency = None;
        }
    }

    output
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
