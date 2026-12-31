//! Page text extraction and the per-document text cache shared by find,
//! selection and the `text.get` command.
//!
//! Text extraction runs on the engine's single-threaded page renderer, off
//! the UI thread for searches, and on demand for interactive selection. The
//! cache is bounded: only a few recently used pages are kept in memory, so
//! opening a long document does not extract or retain its every page. Bulk
//! work ([`visit_pages`]) streams pages with one parser and keeps none of
//! their text. The cache is keyed by the document's `look` (the identity of
//! its displayed bytes) and page count.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use pdfcraft_engine::DocId;
use pdfcraft_render::{PageRenderer, PageText, RenderConfig, RenderRequest, RequestKind};
use ripplet::prelude::{sleep, spawn_background, spawn_local};

use crate::doc::{Doc, with_session};

/// Pages whose extracted text is kept in memory per document (least
/// recently used pages are dropped when a new one is added).
const CACHE_PAGES: usize = 32;

struct TextCache {
    look: usize,
    pages: Vec<Option<Arc<PageText>>>,
    /// Recently used pages, oldest first, without duplicates.
    recent: VecDeque<usize>,
}

thread_local! {
    static CACHES: RefCell<HashMap<DocId, TextCache>> = RefCell::new(HashMap::new());
    /// Documents whose pages in view are being read ([`warm`]).
    static WARMING: RefCell<HashSet<DocId>> = RefCell::new(HashSet::new());
}

fn ensure_cache_entry(
    map: &mut HashMap<DocId, TextCache>,
    doc: DocId,
    look: usize,
    total: usize,
) -> &mut TextCache {
    let reset = map.get(&doc).is_none_or(|c| c.look != look || c.pages.len() != total);
    if reset {
        map.insert(doc, TextCache { look, pages: vec![None; total], recent: VecDeque::new() });
    }
    map.get_mut(&doc).expect("just inserted")
}

/// Marks `page` as most recently used, dropping the least recently used
/// pages beyond the cache's bound.
fn touch(entry: &mut TextCache, page: usize) {
    if let Some(pos) = entry.recent.iter().position(|&p| p == page) {
        entry.recent.remove(pos);
    }
    entry.recent.push_back(page);
    while entry.recent.len() > CACHE_PAGES {
        if let Some(old) = entry.recent.pop_front()
            && let Some(slot) = entry.pages.get_mut(old)
        {
            *slot = None;
        }
    }
}

fn put(entry: &mut TextCache, page: usize, text: Arc<PageText>) {
    if let Some(slot) = entry.pages.get_mut(page) {
        *slot = Some(text);
        touch(entry, page);
    }
}

pub(crate) fn doc_source(id: DocId) -> Option<(Arc<Vec<u8>>, RenderConfig)> {
    with_session(|s| {
        let bytes = s.get(id)?.bytes.clone();
        let config = s.render_config(id)?;
        Some((bytes, config))
    })
}

/// Extracts one page's text with an already constructed renderer.
pub(crate) fn extract_page(renderer: &mut PageRenderer, page: usize) -> Arc<PageText> {
    let rendered =
        renderer.render(RenderRequest { page, kind: RequestKind::Text, scale: 1.0, ..Default::default() });
    rendered.text.unwrap_or_else(|| Arc::new(PageText::default()))
}

/// One cached page's text, if it has been extracted for the current look.
pub fn cached_page(doc: Doc, page: usize) -> Option<Arc<PageText>> {
    let look = doc.look.get_untracked();
    let total = doc.pages.with_untracked(|p| p.len());
    CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let entry = ensure_cache_entry(&mut map, doc.id, look, total);
        let text = entry.pages.get(page).and_then(Option::as_ref).cloned()?;
        touch(entry, page);
        Some(text)
    })
}

/// The text of `pages`, extracting any missing pages synchronously when
/// needed (automation, selection copy and page selection).
pub fn ensure_pages_sync(doc: Doc, pages: &[usize]) -> Result<Vec<Arc<PageText>>, String> {
    let look = doc.look.get_untracked();
    let total = doc.pages.with_untracked(|p| p.len());
    for &page in pages {
        if page >= total {
            return Err(format!("The document has pages 1 to {total}"));
        }
    }
    let mut results: Vec<Option<Arc<PageText>>> = vec![None; pages.len()];
    let mut missing: Vec<usize> = Vec::new();
    CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let entry = ensure_cache_entry(&mut map, doc.id, look, total);
        for (i, &page) in pages.iter().enumerate() {
            if let Some(text) = entry.pages.get(page).and_then(Option::as_ref).cloned() {
                touch(entry, page);
                results[i] = Some(text);
            } else {
                missing.push(page);
            }
        }
    });
    if !missing.is_empty() {
        missing.sort_unstable();
        missing.dedup();
        let Some((bytes, config)) = doc_source(doc.id) else {
            return Err("The document is no longer open".to_string());
        };
        let mut renderer = PageRenderer::new(bytes, config);
        let mut extracted: HashMap<usize, Arc<PageText>> = HashMap::with_capacity(missing.len());
        for &page in &missing {
            extracted.insert(page, extract_page(&mut renderer, page));
        }
        CACHES.with(|c| {
            let mut map = c.borrow_mut();
            let Some(entry) = map.get_mut(&doc.id) else { return };
            if entry.look != look || entry.pages.len() != total {
                return;
            }
            for (&page, text) in &extracted {
                put(entry, page, text.clone());
            }
        });
        for (i, &page) in pages.iter().enumerate() {
            if results[i].is_none() {
                results[i] = extracted.get(&page).cloned();
            }
        }
    }
    results
        .into_iter()
        .map(|text| text.ok_or_else(|| "The document changed while reading its text".to_string()))
        .collect()
}

/// Extracts `pages` in order with one parser, handing each page's text to
/// `visit` and keeping none of it in memory. Used for whole-document searches
/// and bulk text extraction so long documents stay small.
pub fn visit_pages(doc: Doc, pages: &[usize], mut visit: impl FnMut(usize, &PageText)) -> Result<(), String> {
    let total = doc.pages.with_untracked(|p| p.len());
    for &page in pages {
        if page >= total {
            return Err(format!("The document has pages 1 to {total}"));
        }
    }
    if pages.is_empty() {
        return Ok(());
    }
    let Some((bytes, config)) = doc_source(doc.id) else {
        return Err("The document is no longer open".to_string());
    };
    let mut renderer = PageRenderer::new(bytes, config);
    for &page in pages {
        let text = extract_page(&mut renderer, page);
        visit(page, &text);
    }
    Ok(())
}

/// Reads the text of `pages`, those in view, in the background: the pointer
/// knows where text is, a selection shows on all of them, and the first press
/// doesn't have to wait. Call in render.
pub fn warm(doc: Doc, pages: &[usize]) {
    // Of a wall of tiny pages, not all: they would push each other out.
    let missing: Vec<usize> =
        pages.iter().copied().take(CACHE_PAGES / 2).filter(|p| cached_page(doc, *p).is_none()).collect();
    if missing.is_empty() || !WARMING.with(|w| w.borrow_mut().insert(doc.id)) {
        return;
    }
    let look = doc.look.get_untracked();
    spawn_local(async move {
        // Not for each page that is only scrolled past.
        sleep(Duration::from_millis(150)).await;
        let source = doc.look.is_alive().then(|| doc_source(doc.id)).flatten();
        if let Some((bytes, config)) = source.filter(|_| doc.look.get_untracked() == look) {
            let texts = spawn_background(async move {
                let mut renderer = PageRenderer::new(bytes, config);
                missing.into_iter().map(|p| (p, extract_page(&mut renderer, p))).collect::<Vec<_>>()
            })
            .await;
            CACHES.with(|c| {
                if let Some(entry) = c.borrow_mut().get_mut(&doc.id).filter(|e| e.look == look) {
                    texts.into_iter().for_each(|(page, text)| put(entry, page, text));
                }
            });
        }
        WARMING.with(|w| w.borrow_mut().remove(&doc.id));
        // Draws what is selected there, and looks at the pages in view now.
        crate::pages::redraw();
    })
    .detach();
}

/// Drops a closed document's text cache.
pub fn forget(doc: DocId) {
    CACHES.with(|c| {
        c.borrow_mut().remove(&doc);
    });
}
