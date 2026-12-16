//! Document-lifetime render and text caches.
//!
//! hayro's `RenderCache<'a>` and `InterpreterCache<'a>` hold values (parsed fonts) that borrow from
//! the `Pdf`, so they cannot simply sit next to it in a struct. `self_cell` owns the `Pdf` and the
//! caches together behind a safe API (its `unsafe` lives in that dependency; this crate stays
//! `#![forbid(unsafe_code)]`).
//!
//! hayro's cache keys are unique only within one document, so a cache is created together with its
//! `Pdf` and dropped with it. `Document` is immutable: every edit returns new bytes that are opened
//! as a new `Document`, which gets new caches. Nothing here is ever shared between documents.

use std::cell::{Cell, RefCell};

use hayro::RenderCache;
use hayro::hayro_syntax::Pdf;

use crate::text::TextCache;

/// Pages that go through a cache before it is dropped and rebuilt.
///
/// hayro caches never evict and expose no size, and WASM linear memory never shrinks, so the
/// cache is bounded by a page count: after this many pages the cache is replaced by an empty one
/// (freed memory is reused by later allocations). A page typically adds a handful of glyph
/// bitmaps and any new fonts, so 64 keeps a shared font parsed for a whole screenful of
/// documents while capping growth on very long ones. Counted separately for rendering and for
/// text extraction. `Document::clear_cache` resets both immediately.
pub(crate) const CACHE_RESET_PAGES: usize = 64;

/// A cache plus the number of pages that have used it since it was created.
pub(crate) struct Slot<C> {
    cache: RefCell<C>,
    pages: Cell<usize>,
}

impl<C: Default> Slot<C> {
    fn new() -> Self {
        Self {
            cache: RefCell::new(C::default()),
            pages: Cell::new(0),
        }
    }

    /// Run `f` for one page with the cache, first replacing the cache if it has served
    /// [`CACHE_RESET_PAGES`] pages. Output never depends on cache contents.
    pub(crate) fn with_page<R>(&self, f: impl FnOnce(&C) -> R) -> R {
        if self.pages.get() >= CACHE_RESET_PAGES {
            self.clear();
        }
        self.pages.set(self.pages.get() + 1);
        f(&self.cache.borrow())
    }

    pub(crate) fn clear(&self) {
        // Only fails on a re-entrant call from inside `with_page`, which nothing does.
        *self.cache.borrow_mut() = C::default();
        self.pages.set(0);
    }
}

/// The caches of one document.
pub(crate) struct Caches<'a> {
    pub(crate) render: Slot<RenderCache<'a>>,
    pub(crate) text: Slot<TextCache<'a>>,
}

impl Caches<'_> {
    fn new() -> Self {
        Self {
            render: Slot::new(),
            text: Slot::new(),
        }
    }

    pub(crate) fn clear(&self) {
        self.render.clear();
        self.text.clear();
    }
}

self_cell::self_cell!(
    /// A `Pdf` together with the caches that borrow from it.
    pub(crate) struct PdfCell {
        owner: Pdf,
        #[not_covariant]
        dependent: Caches,
    }
);

impl PdfCell {
    pub(crate) fn open(pdf: Pdf) -> Self {
        Self::new(pdf, |_| Caches::new())
    }

    pub(crate) fn pdf(&self) -> &Pdf {
        self.borrow_owner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_resets_after_the_page_limit_and_on_clear() {
        let slot: Slot<Vec<usize>> = Slot::new();
        let use_page = |slot: &Slot<Vec<usize>>| {
            slot.with_page(|_| ());
            slot.pages.get()
        };
        for expected in 1..=CACHE_RESET_PAGES {
            assert_eq!(use_page(&slot), expected);
        }
        // The next page finds the limit reached, rebuilds the cache and starts counting again.
        assert_eq!(use_page(&slot), 1);
        slot.clear();
        assert_eq!(slot.pages.get(), 0);
    }
}
