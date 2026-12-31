//! Carry comments over: finds where the comments of an earlier version of a
//! document belong in the new one, by the words they are on.
//!
//! [`align`] pairs the words of the two versions; [`place`] uses the pairs to
//! find a comment's new position, and says when it isn't sure. An unsure
//! comment is never put down by itself: the reader is shown where it might go.

use std::collections::HashMap;

use pdfcraft_compare::Word;

/// How much two shifts may differ and still be the same, in points.
const SAME: f64 = 1.5;
/// How many words around a comment that isn't on words (a note, a drawing)
/// say where it belongs.
const AROUND: usize = 6;
/// How far such a word may be, in points.
const REACH: f64 = 200.;

/// How a comment gets to its new position.
#[derive(Clone, Debug, PartialEq)]
pub enum Put {
    /// Moved by this much.
    Shift([f64; 2]),
    /// On these areas instead: the text's lines now break elsewhere.
    Quads(Vec<[f64; 8]>),
}

/// Where a comment belongs in the new version.
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub page: usize,
    pub put: Put,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// The same words, in the same surroundings.
    Sure(Spot),
    /// Perhaps here; why it isn't certain.
    Unsure(Option<Spot>, &'static str),
}

/// A comment of the old version, as far as placing it goes.
pub struct Mark<'a> {
    pub page: usize,
    /// In user space, like everything here.
    pub rect: [f64; 4],
    /// What it marks, for a highlight and its like; else empty.
    pub quads: &'a [[f32; 8]],
}

// ---- Pairing words --------------------------------------------------------

/// For each old word, the new word it is, keeping their order.
pub fn align(old: &[Word], new: &[Word]) -> Vec<Option<usize>> {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut numbers = Vec::with_capacity(old.len() + new.len());
    for word in old.iter().chain(new) {
        let next = ids.len() as u32;
        numbers.push(*ids.entry(word.text.as_str()).or_insert(next));
    }
    let (a, b) = numbers.split_at(old.len());
    let mut pairs = vec![None; a.len()];
    pair(a, b, 0, 0, &mut pairs);
    pairs
}

/// Pairs `a` with `b`, which start at these positions in the whole.
fn pair(a: &[u32], b: &[u32], a_at: usize, b_at: usize, out: &mut [Option<usize>]) {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    for i in 0..head {
        out[a_at + i] = Some(b_at + i);
    }
    let (a, b, a_at, b_at) = (&a[head..], &b[head..], a_at + head, b_at + head);
    let tail = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    for i in 1..=tail {
        out[a_at + a.len() - i] = Some(b_at + b.len() - i);
    }
    let (a, b) = (&a[..a.len() - tail], &b[..b.len() - tail]);
    if a.is_empty() || b.is_empty() {
        return;
    }
    // Words that occur once on both sides are the same word; between those,
    // the same again.
    let anchors = anchors(a, b);
    if anchors.is_empty() {
        if a.len().saturating_mul(b.len()) <= 1 << 20 {
            longest(a, b, a_at, b_at, out);
        }
        return;
    }
    let (mut i, mut j) = (0, 0);
    for (x, y) in anchors.into_iter().chain([(a.len(), b.len())]) {
        pair(&a[i..x], &b[j..y], a_at + i, b_at + j, out);
        if x < a.len() {
            out[a_at + x] = Some(b_at + y);
        }
        (i, j) = (x + 1, y + 1);
    }
}

/// The most words that occur exactly once in both and come in the same order.
fn anchors(a: &[u32], b: &[u32]) -> Vec<(usize, usize)> {
    /// Where a word is, if it is there once.
    fn once(words: &[u32]) -> HashMap<u32, Option<usize>> {
        let mut at = HashMap::new();
        for (i, w) in words.iter().enumerate() {
            at.entry(*w).and_modify(|p| *p = None).or_insert(Some(i));
        }
        at
    }
    let (in_a, in_b) = (once(a), once(b));
    let mut both: Vec<(usize, usize)> =
        in_a.iter().filter_map(|(w, i)| Some(((*i)?, (*in_b.get(w)?)?))).collect();
    both.sort_unstable();
    // The longest increasing run of new positions.
    let mut ends: Vec<usize> = Vec::new();
    let mut before = vec![usize::MAX; both.len()];
    for (k, (_, y)) in both.iter().enumerate() {
        let at = ends.partition_point(|e| both[*e].1 < *y);
        if at > 0 {
            before[k] = ends[at - 1];
        }
        if at == ends.len() { ends.push(k) } else { ends[at] = k }
    }
    let mut run = Vec::with_capacity(ends.len());
    let mut k = ends.last().copied().unwrap_or(usize::MAX);
    while k != usize::MAX {
        run.push(both[k]);
        k = before[k];
    }
    run.reverse();
    run
}

/// The longest common subsequence, for short stretches without anchors.
fn longest(a: &[u32], b: &[u32], a_at: usize, b_at: usize, out: &mut [Option<usize>]) {
    let width = b.len() + 1;
    let mut best = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            best[i * width + j] = if a[i] == b[j] {
                best[(i + 1) * width + j + 1] + 1
            } else {
                best[(i + 1) * width + j].max(best[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            out[a_at + i] = Some(b_at + j);
            (i, j) = (i + 1, j + 1);
        } else if best[(i + 1) * width + j] >= best[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
}

// ---- Placing a comment ----------------------------------------------------

fn centre(r: &[f64; 4]) -> [f64; 2] {
    [(r[0] + r[2]) / 2., (r[1] + r[3]) / 2.]
}

/// Finds where `mark` belongs. `pairs` is [`align`] of `old` and `new`.
pub fn place(mark: &Mark, old: &[Word], new: &[Word], pairs: &[Option<usize>]) -> Found {
    if mark.quads.is_empty() { place_near(mark, old, new, pairs) } else { place_on(mark, old, new, pairs) }
}

/// The words a highlight or its like is on, to show what it was about.
pub fn marked_words(mark: &Mark, old: &[Word]) -> String {
    let words: Vec<&str> = words_on(mark, old).into_iter().map(|i| old[i].text.as_str()).collect();
    words.join(" ")
}

/// The box a comment at `rect` covers once it is at `spot`.
pub fn box_at(spot: &Spot, rect: [f64; 4]) -> [f64; 4] {
    match &spot.put {
        Put::Shift([x, y]) => [rect[0] + x, rect[1] + y, rect[2] + x, rect[3] + y],
        Put::Quads(quads) => quads
            .iter()
            .map(|q| bounds(&q.map(|v| v as f32)))
            .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
            .unwrap_or(rect),
    }
}

fn words_on(mark: &Mark, old: &[Word]) -> Vec<usize> {
    let boxes: Vec<[f64; 4]> = mark.quads.iter().map(bounds).collect();
    let on = |w: &Word| {
        let [x, y] = centre(&w.rect);
        w.page == mark.page && boxes.iter().any(|b| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3])
    };
    (0..old.len()).filter(|i| on(&old[*i])).collect()
}

/// A highlight and its like: it belongs on the same words.
fn place_on(mark: &Mark, old: &[Word], new: &[Word], pairs: &[Option<usize>]) -> Found {
    let marked = words_on(mark, old);
    let (Some(&first), Some(&last)) = (marked.first(), marked.last()) else {
        return match place_near(mark, old, new, pairs) {
            Found::Sure(spot) | Found::Unsure(Some(spot), _) => {
                Found::Unsure(Some(spot), "it isn't on any words")
            }
            none => none,
        };
    };
    let words = &old[first..=last];
    let same = |at: usize| {
        at + words.len() <= new.len() && words.iter().zip(&new[at..]).all(|(a, b)| a.text == b.text)
    };
    let spot = |at: usize, count: usize| spot_on(words, &new[at..at + count]);

    // Paired in one piece, with a paired word next to it (or long enough to
    // speak for itself).
    if let Some(at) = pairs[first]
        && (first..=last).enumerate().all(|(k, i)| pairs[i] == Some(at + k))
    {
        let before = first > 0 && at > 0 && pairs[first - 1] == Some(at - 1);
        let after = last + 1 < old.len() && pairs[last + 1] == Some(at + words.len());
        let whole = first == 0 && last + 1 == old.len();
        return match spot(at, words.len()) {
            Some(spot) if before || after || whole || words.len() >= 4 => Found::Sure(spot),
            Some(spot) => Found::Unsure(Some(spot), "the text around it changed"),
            None => Found::Unsure(None, "its words are now on two pages"),
        };
    }
    // Moved elsewhere: there word for word, and only there.
    let found: Vec<usize> = (0..new.len()).filter(|at| same(*at)).take(2).collect();
    if let [at] = found[..]
        && let Some(spot) = spot(at, words.len())
    {
        return match words.len() {
            4.. => Found::Sure(spot),
            _ => Found::Unsure(Some(spot), "its words moved"),
        };
    }
    // Reworded: between the first and last word that are still there.
    let kept: Vec<usize> = (first..=last).filter_map(|i| pairs[i]).collect();
    if let (Some(&from), Some(&to)) = (kept.first(), kept.last())
        && kept.len() * 2 >= words.len()
        && to - from < words.len() * 2
        && let Some(spot) = spot(from, to - from + 1)
    {
        return Found::Unsure(Some(spot), "its words changed");
    }
    match place_near(mark, old, new, pairs) {
        Found::Sure(spot) | Found::Unsure(Some(spot), _) => Found::Unsure(Some(spot), "its words are gone"),
        Found::Unsure(None, _) => Found::Unsure(None, "its words are gone"),
    }
}

fn bounds(q: &[f32; 8]) -> [f64; 4] {
    let (mut r, points) = ([f64::MAX, f64::MAX, f64::MIN, f64::MIN], q.map(f64::from));
    for p in points.chunks(2) {
        r = [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])];
    }
    r
}

/// The spot that marks `to` as `from` was marked; `None` if `to` is on two
/// pages, which one comment can't be.
fn spot_on(from: &[Word], to: &[Word]) -> Option<Spot> {
    let page = to.first()?.page;
    if to.iter().any(|w| w.page != page) {
        return None;
    }
    // The same lines, moved: the mark keeps its exact shape.
    let by = shift(&from[0], &to[0]);
    if from.len() == to.len() && from.iter().zip(to).all(|(a, b)| near(shift(a, b), by)) {
        return Some(Spot { page, put: Put::Shift(by) });
    }
    let mut lines: Vec<[f64; 4]> = Vec::new();
    for w in to {
        let [_, y] = centre(&w.rect);
        match lines.last_mut() {
            Some(l) if y >= l[1] && y <= l[3] && w.rect[2] > l[0] => {
                *l = [l[0].min(w.rect[0]), l[1].min(w.rect[1]), l[2].max(w.rect[2]), l[3].max(w.rect[3])];
            }
            _ => lines.push(w.rect),
        }
    }
    // Upper left, upper right, lower left, lower right.
    let quad = |r: [f64; 4]| [r[0], r[3], r[2], r[3], r[0], r[1], r[2], r[1]];
    Some(Spot { page, put: Put::Quads(lines.into_iter().map(quad).collect()) })
}

/// How far a word moved: by its lower left corner.
fn shift(a: &Word, b: &Word) -> [f64; 2] {
    [b.rect[0] - a.rect[0], b.rect[1] - a.rect[1]]
}

fn near(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).abs() <= SAME && (a[1] - b[1]).abs() <= SAME
}

/// A note, drawing or box: it moves with the words around it.
fn place_near(mark: &Mark, old: &[Word], new: &[Word], pairs: &[Option<usize>]) -> Found {
    let away = |w: &Word| {
        let gap = |lo: f64, hi: f64, a: f64, b: f64| (a - hi).max(lo - b).max(0.);
        let (r, m) = (&w.rect, &mark.rect);
        gap(m[0], m[2], r[0], r[2]).hypot(gap(m[1], m[3], r[1], r[3]))
    };
    let mut around: Vec<(f64, usize)> = old
        .iter()
        .enumerate()
        .filter(|(_, w)| w.page == mark.page)
        .map(|(i, w)| (away(w), i))
        .filter(|(d, _)| *d <= REACH)
        .collect();
    around.sort_by(|a, b| a.0.total_cmp(&b.0));
    around.truncate(AROUND);
    if around.is_empty() {
        return Found::Unsure(None, "there are no words near it");
    }
    let moves: Vec<(usize, [f64; 2])> = around
        .iter()
        .filter_map(|(_, i)| pairs[*i].map(|j| (new[j].page, shift(&old[*i], &new[j]))))
        .collect();
    // The move most of them agree on.
    let agree = |m: &(usize, [f64; 2])| moves.iter().filter(|n| n.0 == m.0 && near(n.1, m.1)).count();
    let Some(best) = moves.iter().rev().max_by_key(|m| agree(m)) else {
        return Found::Unsure(None, "the words around it are gone");
    };
    let spot = Spot { page: best.0, put: Put::Shift(best.1) };
    if around.len() >= 2 && agree(best) * 3 >= around.len() * 2 {
        Found::Sure(spot)
    } else {
        Found::Unsure(Some(spot), "the words around it changed")
    }
}

// ---- Moving the copied comment --------------------------------------------

/// Puts a comment copied as XFDF, with its replies, at `spot`: changes the
/// page and every position in it.
pub fn moved(xfdf: &str, spot: &Spot) -> String {
    let mut out = String::with_capacity(xfdf.len());
    let mut rest = xfdf;
    // The element whose text is being read, if that is positions.
    let mut points = false;
    let mut first = true;
    while let Some(open) = rest.find('<') {
        let (text, tag_on) = rest.split_at(open);
        match (&spot.put, points) {
            (Put::Shift(by), true) => out.push_str(&shifted(text, *by)),
            _ => out.push_str(text),
        }
        let tag = start_tag(tag_on);
        let after = &tag_on[tag.len()..];
        let name = tag[1..].split(|c: char| c.is_whitespace() || c == '>' || c == '/').next().unwrap_or("");
        points = matches!(name, "vertices" | "gesture");
        let comment = attribute(tag, "page").is_some();
        out.push_str(&moved_tag(tag, spot, comment && first));
        first &= !comment;
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The copied comment under this name, if it has none of its own.
pub fn named(xfdf: &str, name: &str) -> String {
    let Some(at) = xfdf.find("<annots>").map(|i| i + "<annots>".len()) else { return xfdf.to_owned() };
    let Some(tag) = xfdf[at..].find('<').map(|i| at + i) else { return xfdf.to_owned() };
    let whole = start_tag(&xfdf[tag..]);
    match attribute(whole, "page") {
        Some(page) if attribute(whole, "name").is_none() => {
            // Before ` page="`.
            let at = tag + page.start - " page=\"".len();
            format!("{} name=\"{name}\"{}", &xfdf[..at], &xfdf[at..])
        }
        _ => xfdf.to_owned(),
    }
}

/// The start tag `text` begins with. An attribute's value may hold a '>'.
fn start_tag(text: &str) -> &str {
    let mut quote = None;
    let end = text
        .char_indices()
        .find(|(_, c)| match (quote, *c) {
            (Some(q), c) if c == q => {
                quote = None;
                false
            }
            (None, '"' | '\'') => {
                quote = Some(*c);
                false
            }
            (None, '>') => true,
            _ => false,
        })
        .map_or(text.len(), |(i, _)| i + 1);
    &text[..end]
}

/// Where the value of `name` is in a start tag.
fn attribute(tag: &str, name: &str) -> Option<std::ops::Range<usize>> {
    let start = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    Some(start..start + tag[start..].find('"')?)
}

/// `main`: the comment itself, not a reply to it.
fn moved_tag(tag: &str, spot: &Spot, main: bool) -> String {
    let mut tag = tag.to_owned();
    if let Some(at) = attribute(&tag, "page") {
        tag.replace_range(at, &spot.page.to_string());
    }
    let list = |v: &[f64]| v.iter().map(f64::to_string).collect::<Vec<_>>().join(",");
    match &spot.put {
        Put::Shift(by) => {
            for name in ["rect", "coords", "start", "end", "callout"] {
                if let Some(at) = attribute(&tag, name) {
                    let value = shifted(&tag[at.clone()], *by);
                    tag.replace_range(at, &value);
                }
            }
        }
        Put::Quads(quads) if main => {
            if let Some(at) = attribute(&tag, "coords") {
                tag.replace_range(at, &list(&quads.concat()));
            }
            let all = quads.iter().map(|q| bounds(&q.map(|v| v as f32)));
            let all = all.reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
            if let (Some(at), Some(all)) = (attribute(&tag, "rect"), all) {
                tag.replace_range(at, &list(&all));
            }
        }
        // A reply or its window: beside the words, wherever those went.
        Put::Quads(quads) => {
            let to = quads.iter().map(|q| bounds(&q.map(|v| v as f32)));
            let to = to.reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
            if let (Some(at), Some(to)) = (attribute(&tag, "rect"), to) {
                let old: Vec<f64> =
                    tag[at.clone()].split(',').filter_map(|v| v.trim().parse().ok()).collect();
                if let [x0, y0, x1, y1] = old[..] {
                    let (w, h) = ((x1 - x0).abs(), (y1 - y0).abs());
                    let (x, top) = (to[2], to[3]);
                    tag.replace_range(at, &list(&[x, top - h, x + w, top]));
                }
            }
        }
    }
    tag
}

/// Positions as XFDF writes them (`x,y,x,y` or `x,y;x,y`), moved. Anything
/// else is left alone.
fn shifted(text: &str, by: [f64; 2]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut n = 0;
    for part in text.split_inclusive([',', ';']) {
        let number = part.trim_end_matches([',', ';']);
        match number.trim().parse::<f64>() {
            Ok(v) => {
                out.push_str(&(v + by[n % 2]).to_string());
                out.push_str(&part[number.len()..]);
                n += 1;
            }
            Err(_) => out.push_str(part),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words set like a page would: ten to a line, lines 14 points apart.
    fn page(page: usize, text: &str) -> Vec<Word> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, w)| {
                let (x, y) = (50. + (i % 10) as f64 * 40., 700. - (i / 10) as f64 * 14.);
                Word { text: w.into(), page, rect: [x, y, x + 35., y + 10.] }
            })
            .collect()
    }

    /// A highlight over these words of `words`.
    fn highlight(words: &[Word]) -> Vec<[f32; 8]> {
        words
            .iter()
            .map(|w| w.rect.map(|v| v as f32))
            .map(|r| [r[0], r[3], r[2], r[3], r[0], r[1], r[2], r[1]])
            .collect()
    }

    fn find(old: &[Word], new: &[Word], on: std::ops::Range<usize>) -> Found {
        let quads = highlight(&old[on.clone()]);
        let mark = Mark { page: old[on.start].page, rect: old[on.start].rect, quads: &quads };
        place(&mark, old, new, &align(old, new))
    }

    fn sure(found: Found) -> Spot {
        match found {
            Found::Sure(spot) => spot,
            other => panic!("{other:?}"),
        }
    }

    const TEXT: &str = "The quick brown fox jumps over the lazy dog while seven grey wolves watch from \
        the old stone bridge and a tired farmer counts his sheep before the storm arrives";

    #[test]
    fn only_a_nameless_comment_gets_a_name() {
        let file = |tag: &str| format!("<xfdf><annots>\n{tag}</text>\n</annots></xfdf>");
        assert_eq!(
            named(&file("<text title=\"a > b\" page=\"0\">"), "n"),
            file("<text title=\"a > b\" name=\"n\" page=\"0\">")
        );
        let has = file("<text page=\"0\" name=\"own\">");
        assert_eq!(named(&has, "n"), has);
    }

    #[test]
    fn words_added_before_push_a_highlight_along() {
        let old = page(0, TEXT);
        let new = page(0, &format!("One more opening sentence. {TEXT}"));
        let spot = sure(find(&old, &new, 3..6));
        assert_eq!(spot, Spot { page: 0, put: Put::Shift([160., 0.]) });
        // Where the lines now break differently, it is drawn anew.
        let Put::Quads(quads) = sure(find(&old, &new, 4..8)).put else { panic!() };
        assert_eq!(quads.len(), 2, "on two lines: {quads:?}");
        assert_eq!(quads[0], [370., 710., 445., 710., 370., 700., 445., 700.]);
    }

    #[test]
    fn a_repeated_word_stays_the_one_it_was() {
        // The second "the" is marked, and a sentence with another goes before it.
        let old = page(0, TEXT);
        let new = page(1, &format!("the end of the start {TEXT}"));
        let spot = sure(find(&old, &new, 6..7));
        assert_eq!((spot.page, spot.put), (1, Put::Shift([-200., -14.])));
    }

    #[test]
    fn reworded_removed_and_moved_text_is_told_apart() {
        let old = page(0, TEXT);
        let reworded = page(0, &TEXT.replace("lazy dog", "sleepy dog"));
        let found = find(&old, &reworded, 6..9);
        assert!(matches!(found, Found::Unsure(Some(_), "its words changed")), "{found:?}");
        let removed = page(0, &TEXT.replace("seven grey wolves ", ""));
        let found = find(&old, &removed, 10..13);
        assert!(matches!(found, Found::Unsure(Some(_), "its words are gone")), "{found:?}");
        // The start now comes last, word for word.
        let (start, end) = TEXT.split_at(TEXT.find("while").unwrap());
        let moved = page(0, &format!("{end} {start}"));
        sure(find(&old, &moved, 1..6));
        let found = find(&old, &moved, 7..8);
        assert!(matches!(found, Found::Unsure(Some(_), _)), "one word isn't enough: {found:?}");
        // Another document altogether.
        let other = page(0, "nothing in here is like that at all");
        assert_eq!(find(&old, &other, 1..6), Found::Unsure(None, "its words are gone"));
    }

    #[test]
    fn a_note_moves_with_the_words_around_it() {
        let old = page(0, TEXT);
        let new = page(2, &format!("a b c d e f g h i j {TEXT}"));
        let mark = Mark { page: 0, rect: [140., 690., 160., 710.], quads: &[] };
        let spot = sure(place(&mark, &old, &new, &align(&old, &new)));
        assert_eq!((spot.page, spot.put), (2, Put::Shift([0., -14.])));
        let bare = Mark { page: 5, ..mark };
        assert!(matches!(place(&bare, &old, &new, &align(&old, &new)), Found::Unsure(None, _)));
    }

    #[test]
    fn pairs_are_equal_words_in_order() {
        // Many shuffles, edits and repeats of a small vocabulary.
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..500 {
            let words: Vec<String> = (0..next(60)).map(|_| format!("w{}", next(25))).collect();
            let mut changed = words.clone();
            for _ in 0..next(8) {
                if !changed.is_empty() {
                    let at = next(changed.len());
                    if next(2) == 0 {
                        drop(changed.remove(at))
                    } else {
                        changed.insert(at, format!("w{}", next(25)))
                    }
                }
            }
            let (old, new) = (page(0, &words.join(" ")), page(0, &changed.join(" ")));
            let pairs = align(&old, &new);
            let kept: Vec<(usize, usize)> =
                pairs.iter().enumerate().filter_map(|(i, j)| Some((i, (*j)?))).collect();
            assert!(kept.iter().all(|(i, j)| old[*i].text == new[*j].text));
            assert!(kept.windows(2).all(|w| w[0].1 < w[1].1), "in order");
            if words == changed {
                assert_eq!(kept.len(), words.len());
            }
        }
    }

    #[test]
    fn everything_with_a_position_moves_and_nothing_else() {
        let xfdf = concat!(
            "<annots><ink page=\"3\" rect=\"10,20,30,40\" title=\"a page=&quot;9&quot; > b\">",
            "<inklist><gesture>1,2;3,4</gesture></inklist><contents>at 5,6 page=\"3\"</contents></ink>",
            "<text page=\"3\" rect=\"0,0,5,5\" inreplyto=\"x\"/></annots>"
        );
        let out = moved(xfdf, &Spot { page: 7, put: Put::Shift([100., -1.]) });
        assert_eq!(
            out,
            concat!(
                "<annots><ink page=\"7\" rect=\"110,19,130,39\" title=\"a page=&quot;9&quot; > b\">",
                "<inklist><gesture>101,1;103,3</gesture></inklist><contents>at 5,6 page=\"3\"</contents></ink>",
                "<text page=\"7\" rect=\"100,-1,105,4\" inreplyto=\"x\"/></annots>"
            )
        );
        let mark = "<highlight page=\"0\" coords=\"1,1,1,1,1,1,1,1\" rect=\"1,1,1,1\"/>";
        let out = moved(mark, &Spot { page: 1, put: Put::Quads(vec![[0., 9., 5., 9., 0., 0., 5., 0.]]) });
        assert_eq!(out, "<highlight page=\"1\" coords=\"0,9,5,9,0,0,5,0\" rect=\"0,0,5,9\"/>");
        // A reply goes along, at its own size.
        let two = mark.to_string() + "<text page=\"0\" rect=\"1,1,3,4\" inreplyto=\"x\"/>";
        let out = moved(&two, &Spot { page: 1, put: Put::Quads(vec![[0., 9., 5., 9., 0., 0., 5., 0.]]) });
        assert!(out.ends_with("<text page=\"1\" rect=\"5,6,7,9\" inreplyto=\"x\"/>"), "{out}");
    }
}
