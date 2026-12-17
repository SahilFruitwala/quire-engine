//! Tracking which tile rows of a reused target are still the clear color (quire patch).
//!
//! When the same target buffer is rendered into again and again, a row that was a solid clear
//! color at the end of the last render, and that nothing draws on in this render, already holds
//! the pixels that clearing it would write. [`CleanRows`] remembers which rows those are, so that
//! the clear of such a row is skipped.
//!
//! The state is handed to the rasterizer through a thread local: [`install`] it, render the root
//! target with [`crate::RenderContext::render_with`] (which only consults it for a target that it
//! can track exactly, and otherwise distrusts every row), then [`uninstall`] it. Rows that the
//! caller writes to itself must be reported with [`CleanRows::mark_dirty_pixel_rows`].

use alloc::vec::Vec;
use core::cell::RefCell;

const DIRTY: u8 = 0;
const CLEAN: u8 = 1;
const UNVISITED: u8 = 2;

/// Per tile row: whether the target holds the clear color there.
#[derive(Debug, Default)]
pub struct CleanRows {
    width: u16,
    height: u16,
    /// State at the end of the previous page: `CLEAN` or `DIRTY`.
    prev: Vec<u8>,
    prev_bg: Option<[u8; 4]>,
    /// State during this page: `UNVISITED`, `CLEAN` (cleared, untouched since) or `DIRTY`.
    next: Vec<u8>,
    bg: Option<[u8; 4]>,
    poisoned: bool,
    in_progress: bool,
}

impl CleanRows {
    /// A tracker that knows nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget everything: no row is known to be clean.
    pub fn invalidate(&mut self) {
        self.prev.iter_mut().for_each(|s| *s = DIRTY);
        self.prev_bg = None;
    }

    /// Start a page rendered into a target of `width` x `height` pixels. A size change, or a page
    /// that was never finished, drops what is known.
    pub fn begin_page(&mut self, width: u16, height: u16) {
        let rows = usize::from(height).div_ceil(4);
        if self.width != width
            || self.height != height
            || self.prev.len() != rows
            || self.in_progress
        {
            self.width = width;
            self.height = height;
            self.prev = alloc::vec![DIRTY; rows];
            self.prev_bg = None;
        }
        self.next.clear();
        self.next.resize(rows, UNVISITED);
        self.bg = None;
        self.poisoned = false;
        self.in_progress = true;
    }

    /// Finish the page: the rows that are still the clear color are the ones to skip next time.
    pub fn end_page(&mut self) {
        if !self.in_progress {
            return;
        }
        self.in_progress = false;
        if self.poisoned || self.bg.is_none() || self.next.len() != self.prev.len() {
            self.invalidate();
            return;
        }
        for (p, n) in self.prev.iter_mut().zip(&self.next) {
            *p = if *n == CLEAN { CLEAN } else { DIRTY };
        }
        self.prev_bg = self.bg;
    }

    /// Mark every row of the current page as already cleared to `px`.
    pub fn mark_all_clean(&mut self, px: [u8; 4]) {
        if !self.in_progress || self.next.is_empty() {
            return;
        }
        self.bg = Some(px);
        self.next.fill(CLEAN);
    }

    /// Clear any tile rows of `data` (`width` x `height` RGBA8) that are not already `px`, and mark
    /// every row clean with `px`.
    pub fn clear_dirty_rows(&mut self, data: &mut [u8], width: u16, height: u16, px: [u8; 4]) {
        let stride = usize::from(width) * 4;
        let expected_len = stride * usize::from(height);
        if data.len() != expected_len {
            return;
        }
        if !self.in_progress
            || self.poisoned
            || self.width != width
            || self.height != height
            || self.next.len() != self.prev.len()
        {
            fill_pixels(data, px);
            if self.in_progress && !self.next.is_empty() {
                self.bg = Some(px);
                self.poisoned = false;
                self.next.fill(CLEAN);
            }
            return;
        }

        let rows = self.next.len();
        let prev_matches = self.prev_bg == Some(px);
        let mut r = 0;
        while r < rows {
            let is_clean = self.next[r] == CLEAN
                || (self.next[r] == UNVISITED && prev_matches && self.prev[r] == CLEAN);
            if is_clean {
                self.next[r] = CLEAN;
                r += 1;
                continue;
            }
            let start = r;
            while r < rows {
                let row_clean = self.next[r] == CLEAN
                    || (self.next[r] == UNVISITED && prev_matches && self.prev[r] == CLEAN);
                if row_clean {
                    break;
                }
                self.next[r] = CLEAN;
                r += 1;
            }
            let y0 = (start * 4).min(usize::from(height));
            let y1 = (r * 4).min(usize::from(height));
            fill_pixels(&mut data[y0 * stride..y1 * stride], px);
        }
        self.bg = Some(px);
    }

    /// Report that pixel rows `y0..y1` of the target were written to.
    pub fn mark_dirty_pixel_rows(&mut self, y0: i32, y1: i32) {
        if self.next.is_empty() {
            return;
        }
        let y0 = y0.max(0) as usize / 4;
        let y1 = ((y1.max(0) as usize).div_ceil(4)).min(self.next.len());
        for s in self.next.get_mut(y0..y1).unwrap_or(&mut []) {
            *s = DIRTY;
        }
    }

    fn clear_row(&mut self, row: usize, px: [u8; 4]) -> bool {
        match self.bg {
            None => self.bg = Some(px),
            Some(b) if b != px => {
                self.poisoned = true;
                return false;
            }
            _ => {}
        }
        let Some(state) = self.next.get_mut(row) else {
            self.poisoned = true;
            return false;
        };
        let skip = match *state {
            CLEAN => true,
            UNVISITED => self.prev.get(row) == Some(&CLEAN) && self.prev_bg == Some(px),
            _ => false,
        };
        *state = CLEAN;
        skip
    }

    fn dirty_row(&mut self, row: usize) {
        match self.next.get_mut(row) {
            Some(s) => *s = DIRTY,
            None => self.poisoned = true,
        }
    }
}

#[derive(Default)]
struct Slot {
    rows: Option<CleanRows>,
    /// A `render_with` is running that may be tracked exactly.
    trackable: bool,
    /// The root target is being rasterized.
    active: bool,
    /// The root target was rasterized under tracking in the running `render_with`.
    consumed: bool,
}

#[cfg(feature = "std")]
std::thread_local! {
    static SLOT: RefCell<Slot> = RefCell::new(Slot::default());
}

#[cfg(feature = "std")]
fn with<R>(f: impl FnOnce(&mut Slot) -> R) -> R {
    SLOT.with(|s| f(&mut s.borrow_mut()))
}

// Without `std` there is no thread local: nothing is tracked, and nothing is ever skipped.
#[cfg(not(feature = "std"))]
fn with<R>(f: impl FnOnce(&mut Slot) -> R) -> R {
    f(&mut Slot::default())
}

/// Make `rows` the tracker of the next renders on this thread.
pub fn install(rows: CleanRows) {
    with(|s| s.rows = Some(rows));
}

/// Take the tracker back.
pub fn uninstall() -> Option<CleanRows> {
    with(|s| {
        s.trackable = false;
        s.active = false;
        s.rows.take()
    })
}

/// A `render_with` starts; `trackable` if the target is the scene's size at offset zero.
pub(crate) fn begin_render(trackable: bool) {
    with(|s| {
        s.trackable = trackable;
        s.active = false;
        s.consumed = false;
    });
}

/// The root target is about to be rasterized (single-threaded dispatcher only).
pub(crate) fn activate() {
    with(|s| {
        if s.rows.is_some() && s.trackable {
            s.active = true;
            s.consumed = true;
        }
    });
}

pub(crate) fn deactivate() {
    with(|s| s.active = false);
}

/// A `render_with` ended: if the tracker was installed but not consulted, nothing it knows holds.
pub(crate) fn end_render() {
    with(|s| {
        s.active = false;
        if !s.consumed
            && let Some(rows) = s.rows.as_mut()
        {
            rows.poisoned = true;
        }
    });
}

/// A row of the root target is cleared to `px` with no commands on it. Returns whether the clear
/// can be skipped because the row already holds `px`.
pub(crate) fn clear_row(row: usize, px: [u8; 4]) -> bool {
    with(|s| {
        if !s.active {
            return false;
        }
        s.rows.as_mut().is_some_and(|r| r.clear_row(row, px))
    })
}

/// A row of the root target is drawn on.
pub(crate) fn dirty_row(row: usize) {
    with(|s| {
        if s.active
            && let Some(r) = s.rows.as_mut()
        {
            r.dirty_row(row);
        }
    });
}

fn fill_pixels(data: &mut [u8], px: [u8; 4]) {
    if px[0] == px[1] && px[1] == px[2] && px[2] == px[3] {
        data.fill(px[0]);
    } else {
        for p in data.as_chunks_mut::<4>().0 {
            *p = px;
        }
    }
}
