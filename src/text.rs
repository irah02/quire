//! Page text extraction and the per-document text cache shared by find,
//! selection and the `text.get` command.
//!
//! Text extraction runs on the engine's single-threaded page renderer, off
//! the UI thread, in batches so a long document becomes available for
//! searching and selection as it goes. The cache is keyed by the document's
//! `look` (the identity of its displayed bytes) and page count. The
//! synchronous path ([`ensure_pages_sync`]) serves automation and copying a
//! selection before background extraction has caught up.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use pdfcraft_engine::DocId;
use pdfcraft_render::{PageRenderer, PageText, RenderRequest, RequestKind};
use ripplet::prelude::*;

use crate::doc::{Doc, with_session};

/// Pages extracted per background task, so text shows quickly.
const BATCH_PAGES: usize = 8;

struct TextCache {
    look: usize,
    pages: Vec<Option<Arc<PageText>>>,
    complete: bool,
    extracting: bool,
}

thread_local! {
    static CACHES: RefCell<HashMap<DocId, TextCache>> = RefCell::new(HashMap::new());
    static TICK: Cell<Option<Signal<u64>>> = const { Cell::new(None) };
}

/// Creates the signal views read to hear about newly extracted text. Call
/// once, in the app's root component.
pub fn init() {
    TICK.with(|t| t.set(Some(signal(0))));
}

/// A monotonic counter the page view and find bar read to react to newly
/// extracted pages.
pub fn tick() -> u64 {
    TICK.with(|t| t.get()).map_or(0, |s| s.get())
}

fn bump() {
    if let Some(tick) = TICK.with(|t| t.get()) {
        tick.update(|n| *n = n.wrapping_add(1));
    }
}

fn ensure_cache_entry(
    map: &mut HashMap<DocId, TextCache>,
    doc: DocId,
    look: usize,
    total: usize,
) -> &mut TextCache {
    let reset = map.get(&doc).is_none_or(|c| c.look != look || c.pages.len() != total);
    if reset {
        map.insert(
            doc,
            TextCache { look, pages: vec![None; total], complete: total == 0, extracting: false },
        );
    }
    map.get_mut(&doc).expect("just inserted")
}

fn doc_source(id: DocId) -> Option<(Arc<Vec<u8>>, pdfcraft_render::RenderConfig)> {
    with_session(|s| {
        let bytes = s.get(id)?.bytes.clone();
        let config = s.render_config(id)?;
        Some((bytes, config))
    })
}

/// Starts background extraction of `doc`'s pages when it isn't complete or
/// already running.
pub fn request(doc: Doc) {
    let look = doc.look.get_untracked();
    let total = doc.pages.with_untracked(|p| p.len());
    let start = CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let entry = ensure_cache_entry(&mut map, doc.id, look, total);
        if entry.complete || entry.extracting || total == 0 {
            false
        } else {
            entry.extracting = true;
            true
        }
    });
    if !start {
        return;
    }
    let Some((bytes, config)) = doc_source(doc.id) else {
        CACHES.with(|c| {
            if let Some(entry) = c.borrow_mut().get_mut(&doc.id) {
                entry.extracting = false;
                entry.complete = true;
            }
        });
        return;
    };
    start_extraction(doc.id, look, total, bytes, config);
}

fn start_extraction(
    doc: DocId,
    look: usize,
    total: usize,
    bytes: Arc<Vec<u8>>,
    config: pdfcraft_render::RenderConfig,
) {
    spawn_local(async move {
        let mut page = 0;
        // Parsed once and handed from batch to batch.
        let mut renderer = Some(PageRenderer::new(bytes, config));
        while page < total {
            let still_wanted = CACHES
                .with(|c| c.borrow().get(&doc).is_some_and(|entry| entry.look == look && !entry.complete));
            if !still_wanted {
                break;
            }
            let end = (page + BATCH_PAGES).min(total);
            let Some(mut r) = renderer.take() else { break };
            let (r, batch) = spawn_background(async move {
                let renderer = &mut r;
                let mut out = Vec::with_capacity(end - page);
                for p in page..end {
                    let rendered = renderer.render(RenderRequest {
                        page: p,
                        kind: RequestKind::Text,
                        scale: 1.0,
                        ..Default::default()
                    });
                    let text = rendered.text.unwrap_or_else(|| Arc::new(PageText::default()));
                    out.push((p, text));
                }
                (r, out)
            })
            .await;
            renderer = Some(r);
            if !deliver_batch(doc, look, total, batch) {
                break;
            }
            page = end;
        }
        finish_extraction(doc, look);
    })
    .detach();
}

/// Stores one batch of extracted pages, returning false when the cache is
/// stale (the document changed or closed).
fn deliver_batch(doc: DocId, look: usize, total: usize, batch: Vec<(usize, Arc<PageText>)>) -> bool {
    let inserted = CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let entry = map.get_mut(&doc)?;
        if entry.look != look || entry.pages.len() != total {
            return None;
        }
        let mut inserted = false;
        for (page, text) in batch {
            if let Some(slot) = entry.pages.get_mut(page)
                && slot.is_none()
            {
                *slot = Some(text);
                inserted = true;
            }
        }
        Some(inserted)
    });
    match inserted {
        Some(true) => {
            bump();
            true
        }
        Some(false) => true,
        None => false,
    }
}

fn finish_extraction(doc: DocId, look: usize) {
    let changed = CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let Some(entry) = map.get_mut(&doc) else { return false };
        if entry.look != look {
            return false;
        }
        let was = entry.complete;
        entry.extracting = false;
        entry.complete = entry.pages.iter().all(|p| p.is_some());
        !was && entry.complete
    });
    if changed {
        bump();
    }
}

/// The current look's cached pages (buffered, paired with the page's
/// look/count reset if the document changed).
pub fn pages(doc: Doc) -> Vec<Option<Arc<PageText>>> {
    let look = doc.look.get_untracked();
    let total = doc.pages.with_untracked(|p| p.len());
    CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let entry = ensure_cache_entry(&mut map, doc.id, look, total);
        entry.pages.clone()
    })
}

/// One cached page's text, if it has been extracted for the current look.
pub fn cached_page(doc: Doc, page: usize) -> Option<Arc<PageText>> {
    let look = doc.look.get_untracked();
    let total = doc.pages.with_untracked(|p| p.len());
    CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let entry = ensure_cache_entry(&mut map, doc.id, look, total);
        entry.pages.get(page).and_then(|p| p.clone())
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
    let missing: Vec<usize> = CACHES.with(|c| {
        let mut map = c.borrow_mut();
        let entry = ensure_cache_entry(&mut map, doc.id, look, total);
        let mut missing: Vec<usize> =
            pages.iter().copied().filter(|&p| entry.pages.get(p).is_none_or(|s| s.is_none())).collect();
        missing.sort_unstable();
        missing.dedup();
        missing
    });
    if !missing.is_empty() {
        let Some((bytes, config)) = doc_source(doc.id) else {
            return Err("The document is no longer open".to_string());
        };
        let mut renderer = PageRenderer::new(bytes, config);
        let mut batch = Vec::with_capacity(missing.len());
        for page in missing {
            let rendered = renderer.render(RenderRequest {
                page,
                kind: RequestKind::Text,
                scale: 1.0,
                ..Default::default()
            });
            let text = rendered.text.unwrap_or_else(|| Arc::new(PageText::default()));
            batch.push((page, text));
        }
        let changed = CACHES.with(|c| {
            let mut map = c.borrow_mut();
            let Some(entry) = map.get_mut(&doc.id) else { return false };
            if entry.look != look || entry.pages.len() != total {
                return false;
            }
            let mut changed = false;
            for (page, text) in batch {
                if let Some(slot) = entry.pages.get_mut(page)
                    && slot.is_none()
                {
                    *slot = Some(text);
                    changed = true;
                }
            }
            if entry.pages.iter().all(|p| p.is_some()) {
                let was = entry.complete;
                entry.complete = true;
                entry.extracting = false;
                changed |= !was;
            }
            changed
        });
        if changed {
            bump();
        }
    }
    CACHES.with(|c| {
        let map = c.borrow();
        let entry = map.get(&doc.id).ok_or_else(|| "The document is no longer open".to_string())?;
        if entry.look != look || entry.pages.len() != total {
            return Err("The document changed while reading its text".to_string());
        }
        pages
            .iter()
            .map(|&page| {
                entry
                    .pages
                    .get(page)
                    .and_then(|slot| slot.clone())
                    .ok_or_else(|| format!("Couldn't read the text of page {}", page + 1))
            })
            .collect()
    })
}

/// Drops a closed document's text cache.
pub fn forget(doc: DocId) {
    CACHES.with(|c| {
        c.borrow_mut().remove(&doc);
    });
}
