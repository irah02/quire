//! What a screen reader is told about the pages in view: their text in
//! reading order, with the headings, lists and picture descriptions of a
//! tagged document. Without tags, paragraphs as they stand on the page.
//!
//! Only worked out while a screen reader is on, and in the background.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use pdfcraft_engine::DocId;
use pdfcraft_engine::a11y::{TagInfo, tag_content, tag_listing};
use pdfcraft_render::{PageRenderer, PageText, RenderConfig};
use ripplet::gpui::accesskit::{Node, Rect, Role};
use ripplet::gpui::{A11ySubtreeBuilder, Window};
use ripplet::prelude::*;

use crate::aloud::script;
use crate::doc::{Doc, Workspace, page_label};
use crate::text::{doc_source, extract_page};
use crate::viewer::{self, Layout};

/// Pages kept per run: the ones in view, and some to scroll back to.
const KEPT: usize = 24;
/// Reading a page's tags takes time for each of them.
const MOST_TAGS: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// With its level, if the document gives one.
    Heading(Option<usize>),
    Paragraph,
    ListItem,
    Cell,
    HeaderCell,
    /// A picture; the text is its description.
    Picture,
}

/// A piece of a page, as it is read out.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub kind: Kind,
    pub text: String,
    /// Where it is on the page, in points, if that is known.
    pub area: Option<[f32; 4]>,
}

type Key = (DocId, usize, usize);

thread_local! {
    /// By document, look and page; `None` while it is being read.
    static PAGES: RefCell<HashMap<Key, Option<Rc<Vec<Part>>>>> = RefCell::new(HashMap::new());
    static ARRIVED: std::cell::Cell<Option<Signal<u64>>> = const { std::cell::Cell::new(None) };
}

/// Call once in the app's root component setup.
pub fn init(ws: Workspace) {
    let arrived = signal(0);
    ARRIVED.set(Some(arrived));
    on_cleanup(|| {
        ARRIVED.set(None);
        PAGES.with(|p| p.borrow_mut().clear());
    });
    // Says where one is, as the eye would see it.
    let mut before = None;
    effect(move || {
        let Some(doc) = ws.doc() else {
            before = None;
            return;
        };
        let now = Some((doc.id, doc.current.get()));
        if std::mem::replace(&mut before, now) != now {
            untrack(|| ripplet::announce(place(doc)));
        }
    });
}

/// "Page 3 of 12".
fn place(doc: Doc) -> String {
    let current = doc.current.get_untracked();
    doc.pages.with_untracked(|pages| format!("Page {} of {}", page_label(pages, current), pages.len()))
}

/// What is on `page`, one of those `shown`, once it has been read; asks for it otherwise.
fn parts(doc: Doc, page: usize, shown: &[usize]) -> Option<Rc<Vec<Part>>> {
    let arrived = ARRIVED.get()?;
    arrived.get();
    let look = doc.look.get();
    let key = (doc.id, look, page);
    if let Some(known) = PAGES.with(|p| p.borrow().get(&key).cloned()) {
        return known;
    }
    let (bytes, config) = doc_source(doc.id)?;
    PAGES.with(|p| {
        let mut p = p.borrow_mut();
        p.retain(|(id, l, _), _| *id != doc.id || *l == look);
        if p.len() >= KEPT {
            // Never one in view: it would be read again at once, and push out another.
            p.retain(|(id, _, other), _| {
                *id == doc.id && (other.abs_diff(page) < KEPT / 2 || shown.contains(other))
            });
        }
        p.insert(key, None);
    });
    spawn_for(arrived, async move {
        let read = spawn_background(async move { read(look, bytes, config, page) }).await;
        PAGES.with(|p| {
            if let Some(slot) = p.borrow_mut().get_mut(&key) {
                *slot = Some(Rc::new(read));
            } else {
                // Closed or changed meanwhile: its file isn't kept.
                drop_file();
            }
        });
        arrived.update(|n| *n += 1);
    })
    .detach();
    None
}

/// The pages in view as a screen reader is told of them, to be added to the
/// element that shows them. Nothing while no screen reader is on.
pub fn describe(
    doc: Doc,
    layout: &Layout,
    scroll: (f32, f32),
    window: &Window,
) -> impl FnOnce(&mut A11ySubtreeBuilder) + 'static {
    let mut nodes: Vec<((usize, usize), Node)> = Vec::new();
    if window.is_a11y_active() {
        let (origin, scale) = (viewer::origin(), window.scale_factor());
        let pages = doc.pages.get();
        let shown = viewer::pages_in_view(layout, scroll);
        for &page in &shown {
            let (Some(info), Some(at)) = (pages.get(page), layout.rects.get(page)) else { continue };
            let rect = |area: [f32; 4]| {
                let r = viewer::rotate_rect(area, info.width, info.height, layout.rotation);
                let x = |x: f32| f64::from((at[0] + x * layout.zoom - scroll.0 + origin.0) * scale);
                let y = |y: f32| f64::from((at[1] + y * layout.zoom - scroll.1 + origin.1) * scale);
                Rect { x0: x(r[0]), y0: y(r[1]), x1: x(r[2]), y1: y(r[3]) }
            };
            let whole = [0., 0., info.width, info.height];
            let mut says = |i: usize, role: Role, text: String, area: Option<[f32; 4]>| {
                let mut node = Node::new(role);
                match role {
                    Role::Label => node.set_value(text),
                    _ => node.set_label(text),
                }
                node.set_bounds(rect(area.unwrap_or(whole)));
                nodes.push(((page, i), node));
                nodes.len() - 1
            };
            says(0, Role::Label, format!("Page {} of {}", page_label(&pages, page), pages.len()), None);
            let Some(parts) = parts(doc, page, &shown) else {
                says(1, Role::Label, "Reading the page…".into(), None);
                continue;
            };
            if parts.is_empty() {
                says(
                    1,
                    Role::Label,
                    "This page has no text. If it is a scan, Recognize Text in the Tools menu makes it readable."
                        .into(),
                    None,
                );
            }
            let mut levels = Vec::new();
            for (i, part) in parts.iter().enumerate() {
                let role = match part.kind {
                    Kind::Heading(_) => Role::Heading,
                    Kind::Paragraph => Role::Label,
                    Kind::ListItem => Role::ListItem,
                    Kind::Cell => Role::Cell,
                    Kind::HeaderCell => Role::ColumnHeader,
                    Kind::Picture => Role::Image,
                };
                let at = says(i + 1, role, part.text.clone(), part.area);
                if let Kind::Heading(Some(level)) = part.kind {
                    levels.push((at, level));
                }
            }
            for (at, level) in levels {
                nodes[at].1.set_level(level);
            }
        }
    }
    let name = doc.name.get_untracked();
    move |tree| {
        tree.parent_node().set_label(name);
        for (key, node) in nodes {
            let id = tree.synthetic_node_id(key);
            tree.push_child(id, node);
        }
    }
}

// ---- In the background -----------------------------------------------------

/// The last document read, which the next page is most likely from too.
struct Open {
    look: usize,
    bytes: Arc<Vec<u8>>,
    cos: pdfcraft_cos::Document,
    tags: Vec<TagInfo>,
}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);

fn read(look: usize, bytes: Arc<Vec<u8>>, config: RenderConfig, page: usize) -> Vec<Part> {
    let password = config.password.clone();
    let text = extract_page(&mut PageRenderer::new(bytes.clone(), config), page);
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    if !open.as_ref().is_some_and(|o| o.look == look && Arc::ptr_eq(&o.bytes, &bytes)) {
        // A file only the renderer can read is read without its tags.
        *open = pdfcraft_cos::Document::open_with_password(bytes.clone(), password.as_deref())
            .ok()
            .map(|cos| Open { look, bytes, tags: tag_listing(&cos).items, cos });
    }
    let tagged = open.as_ref().and_then(|o| {
        let own = |tag: &TagInfo| {
            let items = tag_content(&o.cos, tag.object).unwrap_or_default();
            items.into_iter().filter(|c| c.page.is_none_or(|p| p == page)).map(|c| c.text).collect()
        };
        tagged(&o.tags, page, &text, own)
    });
    tagged.unwrap_or_else(|| untagged(&text))
}

/// How many pages have been asked for.
#[cfg(test)]
pub fn kept() -> usize {
    PAGES.with(|p| p.borrow().len())
}

/// Forgets the file kept for the next page.
pub fn forget(id: DocId) {
    PAGES.with(|p| p.borrow_mut().retain(|(doc, ..), _| *doc != id));
    drop_file();
}

/// If a page is being read just now, that does it when it is done.
fn drop_file() {
    if let Ok(mut open) = OPEN.try_lock() {
        *open = None;
    }
}

/// Paragraphs in reading order; larger letters make a heading.
fn untagged(page: &PageText) -> Vec<Part> {
    let height = |r: &Range<usize>| {
        let mut all: Vec<f32> = page.glyphs[r.clone()].iter().map(|g| g.rect[3] - g.rect[1]).collect();
        all.sort_by(f32::total_cmp);
        all.get(all.len() / 2).copied().unwrap_or(0.)
    };
    let usual = height(&(0..page.glyphs.len()));
    script::paragraphs(page)
        .into_iter()
        .map(|p| {
            let glyphs = p.glyphs();
            let heading = height(&glyphs) > usual * 1.25 && p.words.len() <= 20;
            Part {
                kind: if heading { Kind::Heading(None) } else { Kind::Paragraph },
                text: p.text(),
                area: area(page, &glyphs),
            }
        })
        .collect()
}

/// The page as its tags have it, or `None` if they leave out much of it.
/// `own` gives the text a tag holds itself.
fn tagged(
    tags: &[TagInfo],
    page: usize,
    text: &PageText,
    own: impl Fn(&TagInfo) -> Vec<String>,
) -> Option<Vec<Part>> {
    let by_object: HashMap<_, usize> = tags.iter().enumerate().map(|(i, t)| (t.object, i)).collect();
    let here: Vec<usize> = (0..tags.len()).filter(|i| tags[*i].page == Some(page)).collect();
    if here.is_empty() || here.len() > MOST_TAGS {
        return None;
    }
    let letters = Letters::new(text);
    let mut parts: Vec<(usize, Part, Vec<Range<usize>>)> = Vec::new();
    let (mut from, mut covered) = (0, 0);
    for i in here {
        let (block, kind) = block(tags, &by_object, i);
        let spoken = tags[block].alt.clone().or_else(|| tags[block].actual_text.clone());
        let known = parts.iter().position(|(b, ..)| *b == block);
        let at = known.unwrap_or_else(|| {
            let text = match (&spoken, kind) {
                (Some(text), _) => text.trim().to_string(),
                (None, Kind::Picture) => "Picture without a description".to_string(),
                _ => String::new(),
            };
            parts.push((block, Part { kind, text, area: None }, Vec::new()));
            parts.len() - 1
        });
        let fixed = spoken.is_some() || kind == Kind::Picture;
        for piece in own(&tags[i]) {
            let piece = plain(&piece);
            covered += piece.chars().filter(|c| !c.is_whitespace()).count();
            if let Some(glyphs) = letters.find(&piece, from) {
                from = glyphs.end;
                parts[at].2.push(glyphs);
            } else if !fixed && !piece.trim().is_empty() {
                // Drawn in a way the page's text doesn't show.
                let words = &mut parts[at].1.text;
                if !words.is_empty() {
                    words.push(' ');
                }
                words.push_str(piece.trim());
            }
        }
        if !fixed {
            // A link in a sentence is a tag of its own: back to its place.
            parts[at].2.sort_by_key(|r| r.start);
        }
    }
    if covered * 10 < letters.count() * 7 {
        return None;
    }
    let parts = parts.into_iter().filter_map(|(block, mut part, glyphs)| {
        let fixed =
            part.kind == Kind::Picture || tags[block].alt.is_some() || tags[block].actual_text.is_some();
        if !fixed && !glyphs.is_empty() {
            // Pieces that follow each other are read as one: a word may go on.
            let mut runs: Vec<Range<usize>> = Vec::new();
            for r in &glyphs {
                match runs.last_mut() {
                    Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                    _ => runs.push(r.clone()),
                }
            }
            let words = runs.iter().map(|r| script::text(text, r)).collect::<Vec<_>>().join(" ");
            let rest = std::mem::take(&mut part.text);
            part.text = if rest.is_empty() { words } else { format!("{words} {rest}") };
        }
        part.area = glyphs.iter().filter_map(|r| area(text, r)).reduce(union);
        (!part.text.trim().is_empty()).then_some(part)
    });
    Some(parts.collect())
}

/// The tag that `i` is a part of when read out, and what it is.
fn block(tags: &[TagInfo], by_object: &HashMap<pdfcraft_cos::ObjRef, usize>, i: usize) -> (usize, Kind) {
    let mut found = None;
    let mut at = Some(i);
    // As deep as real documents go; a tree that loops ends here too.
    for _ in 0..64 {
        let Some(now) = at else { break };
        let kind = tags[now].kind.as_str();
        let (kind, last) = match kind {
            "Figure" | "Formula" => (Some(Kind::Picture), true),
            "LI" => (Some(Kind::ListItem), true),
            "TD" => (Some(Kind::Cell), true),
            "TH" => (Some(Kind::HeaderCell), true),
            "H" | "Title" => (Some(Kind::Heading(None)), true),
            "P" | "Caption" | "Note" | "BlockQuote" | "Code" | "TOCI" | "BibEntry" => {
                (Some(Kind::Paragraph), false)
            }
            _ => match kind.strip_prefix('H').and_then(|n| n.parse().ok()) {
                Some(level @ 1..=9) => (Some(Kind::Heading(Some(level))), true),
                _ => (None, false),
            },
        };
        // The paragraph in a list item is the list item, and code in the
        // middle of a paragraph is the paragraph's.
        let inside = found.is_none_or(|(f, _): (usize, Kind)| tags[f].kind == "Code");
        if let Some(kind) = kind
            && (last || inside)
        {
            found = Some((now, kind));
        }
        if last {
            break;
        }
        at = tags[now].parent.and_then(|p| by_object.get(&p).copied());
    }
    found.unwrap_or((i, Kind::Paragraph))
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn area(page: &PageText, glyphs: &Range<usize>) -> Option<[f32; 4]> {
    page.glyphs.get(glyphs.clone())?.iter().map(|g| g.rect).reduce(union)
}

/// Letters joined into one character, apart.
fn plain(text: &str) -> String {
    const JOINED: [(char, &str); 7] = [
        ('\u{fb00}', "ff"),
        ('\u{fb01}', "fi"),
        ('\u{fb02}', "fl"),
        ('\u{fb03}', "ffi"),
        ('\u{fb04}', "ffl"),
        ('\u{fb05}', "st"),
        ('\u{fb06}', "st"),
    ];
    if !text.contains(|c| ('\u{fb00}'..='\u{fb06}').contains(&c)) {
        return text.to_string();
    }
    JOINED.iter().fold(text.to_string(), |text, (joined, apart)| text.replace(*joined, apart))
}

/// A page's text without its spaces, to find a tag's text in: the two are
/// spaced differently.
struct Letters {
    text: String,
    /// For each byte, the glyph it is from.
    glyph: Vec<usize>,
}

impl Letters {
    fn new(page: &PageText) -> Self {
        let (mut text, mut glyph) = (String::new(), Vec::new());
        for (i, g) in page.glyphs.iter().enumerate() {
            text.extend(plain(&g.text).chars().filter(|c| !c.is_whitespace()));
            glyph.resize(text.len(), i);
        }
        Letters { text, glyph }
    }

    fn count(&self) -> usize {
        self.text.chars().count()
    }

    /// The glyphs of `piece`, looked for from glyph `from` on and then from
    /// the start.
    fn find(&self, piece: &str, from: usize) -> Option<Range<usize>> {
        let piece: String = piece.chars().filter(|c| !c.is_whitespace()).collect();
        if piece.is_empty() {
            return None;
        }
        let start = self.glyph.partition_point(|g| *g < from);
        let later = self.text.get(start..).and_then(|rest| rest.find(&piece)).map(|at| at + start);
        let at = later.or_else(|| self.text.find(&piece))?;
        Some(self.glyph[at]..self.glyph[at + piece.len() - 1] + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(file: &str, page: usize) -> Vec<Part> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("samples").join(file);
        let bytes = Arc::new(std::fs::read(path).unwrap());
        read(1, bytes, RenderConfig::default(), page)
    }

    #[test]
    fn a_tagged_page_is_read_as_its_tags_have_it() {
        let parts = page("field-guide.pdf", 1);
        let headings: Vec<_> = parts
            .iter()
            .filter_map(|p| match p.kind {
                Kind::Heading(level) => Some((level, p.text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            headings,
            [(Some(2), "1. What a ripple is"), (Some(3), "Wavelength and speed"), (Some(3), "Interference")]
        );
        let text = |start: &str| parts.iter().find(|p| p.text.starts_with(start)).unwrap();
        // The large first letter and its word are one, and so are a
        // paragraph and the code in it.
        assert!(text("Drop a pebble into still water").area.is_some());
        assert!(
            text("Searching this page for crossover should find exactly one match").text.contains("ripple")
        );
    }

    #[test]
    fn a_page_without_tags_is_read_in_paragraphs() {
        let parts = page("form.pdf", 0);
        assert!(parts.iter().any(|p| p.text == "Full name" && p.area.is_some()), "{parts:#?}");
    }

    #[test]
    fn tags_that_leave_out_most_of_the_page_are_not_trusted() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/field-guide.pdf");
        let bytes = Arc::new(std::fs::read(path).unwrap());
        let text = extract_page(&mut PageRenderer::new(bytes.clone(), RenderConfig::default()), 1);
        let cos = pdfcraft_cos::Document::open_with_password(bytes, None).unwrap();
        let tags = tag_listing(&cos).items;
        assert!(tagged(&tags, 1, &text, |_| vec!["1. What a ripple is".into()]).is_none());
        assert!(tagged(&[], 1, &text, |_| Vec::new()).is_none());
    }

    /// `QUIRE_READ=file.pdf` prints how long its pages take.
    #[test]
    fn timing() {
        let Some(path) = std::env::var_os("QUIRE_READ") else { return };
        let bytes = Arc::new(std::fs::read(path).unwrap());
        for page in [0, 1, 600, 601] {
            let started = std::time::Instant::now();
            let parts = read(1, bytes.clone(), RenderConfig::default(), page);
            let levels = parts.iter().filter(|p| matches!(p.kind, Kind::Heading(Some(_)))).count();
            println!("page {page}: {:?}, {} parts, {levels} with a level", started.elapsed(), parts.len());
        }
    }
}
