use crate::Renderer;
use ab_glyph_rasterizer::{Rasterizer, point};
use hayro_interpret::font::OutlineGlyph;
use hayro_interpret::{BlendMode, DrawProps};
use kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use rustc_hash::FxHashMap;
use std::rc::Rc;
use std::sync::Arc;
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{self, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, Mask, Tint, TintMode};

const SUBPIXEL_STEPS: f64 = 4.0;
const MAX_CACHED_SIZE: f64 = 128.0;

pub(crate) type GlyphCache = FxHashMap<GlyphKey, Option<Arc<CachedGlyph>>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GlyphKey {
    glyph: u128,
    hinted: bool,
    linear: [u64; 4],
    subpixel: u8,
}

pub(crate) struct CachedGlyph {
    /// The coverage of each pixel, one byte per pixel.
    pub(crate) coverage: Mask,
    pub(crate) x: i32,
    pub(crate) y: i32,
    /// The pixels of `coverage` that are not transparent, as runs (quire patch, see
    /// `direct.rs`).
    pub(crate) runs: Vec<CoverageRun>,
}

impl CachedGlyph {
    #[inline(always)]
    pub(crate) fn width(&self) -> i32 {
        i32::from(self.coverage.width())
    }

    #[inline(always)]
    pub(crate) fn height(&self) -> i32 {
        i32::from(self.coverage.height())
    }

    #[inline(always)]
    pub(crate) fn coverage(&self) -> &Mask {
        &self.coverage
    }

    #[inline(always)]
    pub(crate) fn runs(&self) -> &[CoverageRun] {
        &self.runs
    }
}

/// Pixels `x..x + len` of row `y` of a glyph bitmap, all fully covered (`solid`) or all partly
/// covered (quire patch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CoverageRun {
    pub(crate) y: u16,
    pub(crate) x: u16,
    pub(crate) len: u16,
    pub(crate) solid: bool,
}

/// Split the non-zero pixels of a `width` wide coverage map into runs.
///
/// A run of fully covered pixels is only split off when it is long enough to be worth it; other
/// runs may contain a few transparent or fully covered pixels, which the blend leaves as they are
/// or turns black, so compositing a run gives the same result as compositing each of its pixels.
pub(crate) fn coverage_runs(data: &[u8], width: u16) -> Vec<CoverageRun> {
    /// Transparent gaps up to this long are composited along with the pixels around them.
    const MAX_GAP: usize = 4;
    /// Fully covered stretches at least this long become runs of their own.
    const MIN_SOLID: usize = 8;

    let mut runs = Vec::new();
    if width == 0 {
        return runs;
    }
    for (y, row) in data.chunks_exact(usize::from(width)).enumerate() {
        let mut push = |start: usize, end: usize, solid: bool| {
            if end > start {
                runs.push(CoverageRun {
                    y: y as u16,
                    x: start as u16,
                    len: (end - start) as u16,
                    solid,
                });
            }
        };
        let mut x = 0;
        while x < row.len() {
            if row[x] == 0 {
                x += 1;
                continue;
            }
            // A span of non-zero pixels, bridging short gaps.
            let start = x;
            let mut end = x;
            while x < row.len() {
                if row[x] != 0 {
                    x += 1;
                    end = x;
                } else if row[x..]
                    .iter()
                    .take(MAX_GAP + 1)
                    .position(|&c| c != 0)
                    .is_some()
                {
                    x += 1;
                } else {
                    break;
                }
            }
            x = end;
            // Split off long fully covered stretches.
            let mut run_start = start;
            let mut i = start;
            while i < end {
                if row[i] == 255 {
                    let solid_start = i;
                    while i < end && row[i] == 255 {
                        i += 1;
                    }
                    if i - solid_start >= MIN_SOLID {
                        push(run_start, solid_start, false);
                        push(solid_start, i, true);
                        run_start = i;
                    }
                } else {
                    i += 1;
                }
            }
            push(run_start, end, false);
        }
    }
    runs
}

/// A cached glyph at its position on the target.
pub(crate) struct PlacedGlyph {
    cached: Arc<CachedGlyph>,
    /// The position of the top left corner of the glyph's bitmap on the target.
    pub(crate) x: i32,
    pub(crate) y: i32,
}

impl PlacedGlyph {
    fn width(&self) -> i32 {
        i32::from(self.cached.coverage.width())
    }

    fn height(&self) -> i32 {
        i32::from(self.cached.coverage.height())
    }

    pub(crate) fn right(&self) -> i32 {
        self.x + self.width()
    }

    pub(crate) fn bottom(&self) -> i32 {
        self.y + self.height()
    }

    pub(crate) fn cached_coverage(&self) -> Mask {
        self.cached.coverage.clone()
    }
}

/// Glyphs of one run whose bitmaps are drawn together, see [`Renderer::flush_glyphs`].
#[derive(Default)]
pub(crate) struct GlyphBatch {
    glyphs: Vec<PlacedGlyph>,
    /// The bounds `(x0, y0, x1, y1)` of all glyphs.
    bounds: (i32, i32, i32, i32),
}

/// Bitmaps are only combined while they stay within this many pixels of each other...
const MAX_GAP: i32 = 24;
/// ... and the combined bitmap stays within these dimensions.
const MAX_BATCH_WIDTH: i32 = 4096;
const MAX_BATCH_HEIGHT: i32 = 96;
const MAX_BATCH_GLYPHS: usize = 128;

impl GlyphBatch {
    pub(crate) fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    /// Whether `glyph` may join the glyphs of the batch.
    pub(crate) fn accepts(&self, glyph: &PlacedGlyph) -> bool {
        if self.glyphs.is_empty() {
            return true;
        }

        let (x0, y0, x1, y1) = self.bounds;
        self.glyphs.len() < MAX_BATCH_GLYPHS
            && glyph.x <= x1 + MAX_GAP
            && glyph.right() >= x0 - MAX_GAP
            && glyph.right().max(x1) - glyph.x.min(x0) <= MAX_BATCH_WIDTH
            && glyph.bottom().max(y1) - glyph.y.min(y0) <= MAX_BATCH_HEIGHT
    }

    pub(crate) fn push(&mut self, glyph: PlacedGlyph) {
        self.bounds = if self.glyphs.is_empty() {
            (glyph.x, glyph.y, glyph.right(), glyph.bottom())
        } else {
            let (x0, y0, x1, y1) = self.bounds;
            (
                x0.min(glyph.x),
                y0.min(glyph.y),
                x1.max(glyph.right()),
                y1.max(glyph.bottom()),
            )
        };
        self.glyphs.push(glyph);
    }
}

/// The pixel position `(x, y)` of a glyph drawn with `transform`, and its sub-pixel offset.
fn glyph_position(transform: Affine) -> (i32, i32, u8) {
    let [_, _, _, _, e, f] = transform.as_coeffs();
    position(e, f)
}

/// [`glyph_position`] of a transform with the translation `(e, f)`.
#[inline(always)]
fn position(e: f64, f: f64) -> (i32, i32, u8) {
    let steps = round_half_away(e * SUBPIXEL_STEPS) as i64;
    let x = steps.div_euclid(SUBPIXEL_STEPS as i64) as i32;
    let subpixel = steps.rem_euclid(SUBPIXEL_STEPS as i64) as u8;
    let y = round_half_away(f) as i32;
    (x, y, subpixel)
}

/// `x.round()` (quire patch). WebAssembly has no instruction that rounds halves away from zero, so
/// `f64::round` is a call into a software routine, which showed up in profiles of text pages
/// (twice per glyph); there [`round_via_trunc`] is used instead.
#[inline(always)]
fn round_half_away(x: f64) -> f64 {
    if cfg!(target_arch = "wasm32") {
        round_via_trunc(x)
    } else {
        x.round()
    }
}

/// `x.round()` from `trunc`, which WebAssembly does have. The fractional part `x - x.trunc()` is
/// exact, so this equals `x.round()` for every `x`, including halves, negative numbers,
/// infinities and NaN.
#[inline(always)]
fn round_via_trunc(x: f64) -> f64 {
    let t = x.trunc();
    if (x - t).abs() >= 0.5 {
        t + 1.0_f64.copysign(x)
    } else {
        t
    }
}

#[cfg(test)]
mod tests {
    use super::round_via_trunc;

    #[test]
    fn round_via_trunc_is_round() {
        let mut values = vec![
            0.0, -0.0, 0.5, -0.5, 1.5, -1.5, 2.5, -2.5, 0.49999999999999994, -0.49999999999999994,
            0.5000000000000001, 4503599627370495.5, 4503599627370496.0, 9007199254740993.0,
            f64::MAX, f64::MIN, f64::INFINITY, f64::NEG_INFINITY, f64::MIN_POSITIVE, 1e-320,
        ];
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..200_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            // Positions in quarter pixels, offsets around halves, and arbitrary values.
            values.push(((seed % 40_000) as f64 - 20_000.0) / 8.0);
            values.push(((seed >> 20) % 4_000_000) as f64 / 4.0 - 500_000.0 + 1e-9);
            values.push(f64::from_bits(seed));
        }
        for x in values {
            let (a, b) = (round_via_trunc(x), x.round());
            assert!(
                a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()),
                "{x:e}: {a:e} against {b:e}"
            );
        }
    }
}

/// What is known about the bitmap of a glyph at one sub-pixel offset.
#[derive(Clone, Default)]
enum GlyphSlot {
    /// Not looked up yet.
    #[default]
    Unknown,
    Uncached,
    Empty,
    Glyph(Arc<CachedGlyph>),
}

struct MemoEntry {
    id: u128,
    hint: bool,
    linear: [u64; 4],
    path: Rc<BezPath>,
    hinted: bool,
    slots: [GlyphSlot; SUBPIXEL_STEPS as usize],
}

/// A small direct-mapped table of the glyphs drawn across pages, see [`Renderer::memo_glyph_place`].
#[derive(Default)]
pub(crate) struct GlyphMemo {
    entries: Vec<Option<MemoEntry>>,
}

const MEMO_ENTRIES: usize = 512;

impl GlyphMemo {
    #[inline(always)]
    fn ensure_init(&mut self) {
        if self.entries.is_empty() {
            self.entries.resize_with(MEMO_ENTRIES, || None);
        }
    }

    #[inline(always)]
    fn index(id: u128, linear: &[u64; 4]) -> usize {
        let h = (id as u64) ^ ((id >> 64) as u64) ^ linear[0].rotate_left(17) ^ linear[3];
        (h.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize % MEMO_ENTRIES
    }

    #[inline(always)]
    pub(crate) fn cached(&self, entry_idx: usize, subpixel: u8) -> &CachedGlyph {
        let entry = self.entries[entry_idx].as_ref().unwrap();
        match &entry.slots[usize::from(subpixel)] {
            GlyphSlot::Glyph(cached) => cached,
            _ => unreachable!("MemoPlace::Cached only produced for GlyphSlot::Glyph"),
        }
    }

    #[inline(always)]
    pub(crate) fn placed(&self, entry_idx: usize, subpixel: u8, x: i32, y: i32) -> PlacedGlyph {
        let entry = self.entries[entry_idx].as_ref().unwrap();
        let GlyphSlot::Glyph(cached) = &entry.slots[usize::from(subpixel)] else {
            unreachable!("MemoPlace::Cached only produced for GlyphSlot::Glyph");
        };
        PlacedGlyph {
            x: x + cached.x,
            y: y + cached.y,
            cached: cached.clone(),
        }
    }
}

/// What the glyph cache has for a glyph, without cloning `Rc` or `Arc` on a cache hit.
pub(crate) enum MemoPlace {
    /// The glyph has no pixels.
    Empty,
    /// The glyph bitmap is in `GlyphMemo::entries[entry_idx].slots[subpixel]`.
    Cached {
        entry_idx: usize,
        subpixel: u8,
        x: i32,
        y: i32,
    },
    /// The glyph is too large to be cached.
    Uncached {
        path: Rc<BezPath>,
        transform: Affine,
    },
}

impl GlobalState {
    /// The bitmap of a glyph at a sub-pixel offset, from the cache or rasterized.
    fn cached_glyph(
        &self,
        glyph: u128,
        hinted: bool,
        outline: &BezPath,
        transform: Affine,
        subpixel: u8,
    ) -> GlyphSlot {
        let [a, b, c, d, _, _] = transform.as_coeffs();
        let key = GlyphKey {
            glyph,
            hinted,
            linear: [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()],
            subpixel,
        };

        let cached = self.glyph_cache.borrow().get(&key).cloned();
        let cached = match cached {
            Some(cached) => cached,
            None => {
                let offset = f64::from(subpixel) / SUBPIXEL_STEPS;
                let Some(rasterized) = rasterize(outline, Affine::new([a, b, c, d, offset, 0.0]))
                else {
                    return GlyphSlot::Uncached;
                };
                let rasterized = rasterized.map(Arc::new);
                self.glyph_cache
                    .borrow_mut()
                    .insert(key, rasterized.clone());
                rasterized
            }
        };

        match cached {
            None => GlyphSlot::Empty,
            Some(cached) => GlyphSlot::Glyph(cached),
        }
    }

    /// Look up or populate `glyph_memo` for a filled glyph without cloning `Rc<BezPath>` or
    /// `Arc<CachedGlyph>` on cache hits.
    ///
    /// The common case, a glyph that was drawn like this before, needs one look at its entry and
    /// is inlined into the glyph loop (quire patch); everything else is
    /// [`Self::memo_glyph_place_slow`].
    #[inline(always)]
    pub(crate) fn memo_glyph_place(
        &self,
        glyph_memo: &mut GlyphMemo,
        outline: &OutlineGlyph,
        id: u128,
        transform: Affine,
        hint: bool,
    ) -> MemoPlace {
        glyph_memo.ensure_init();
        let [a, b, c, d, e, f] = transform.as_coeffs();
        let linear = [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()];
        let index = GlyphMemo::index(id, &linear);

        if let Some(entry) = &glyph_memo.entries[index]
            && entry.id == id
            && entry.hint == hint
            && entry.linear == linear
        {
            // `fill_outline` rounds the vertical offset of hinted glyphs, and the position rounds
            // it again, which changes nothing.
            let (x, y, subpixel) = position(e, f);
            match &entry.slots[usize::from(subpixel)] {
                GlyphSlot::Glyph(_) => {
                    return MemoPlace::Cached {
                        entry_idx: index,
                        subpixel,
                        x,
                        y,
                    };
                }
                GlyphSlot::Empty => return MemoPlace::Empty,
                GlyphSlot::Unknown | GlyphSlot::Uncached => {}
            }
        }

        self.memo_glyph_place_slow(glyph_memo, outline, id, transform, hint)
    }

    #[inline(never)]
    fn memo_glyph_place_slow(
        &self,
        glyph_memo: &mut GlyphMemo,
        outline: &OutlineGlyph,
        id: u128,
        transform: Affine,
        hint: bool,
    ) -> MemoPlace {
        glyph_memo.ensure_init();
        let [a, b, c, d, e, f] = transform.as_coeffs();
        let linear = [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()];
        let index = GlyphMemo::index(id, &linear);

        let hit = matches!(
            &glyph_memo.entries[index],
            Some(entry) if entry.id == id && entry.hint == hint && entry.linear == linear
        );
        if !hit {
            let (path, _, hinted) = crate::glyph::fill_outline(self, outline, id, transform, hint);
            glyph_memo.entries[index] = Some(MemoEntry {
                id,
                hint,
                linear,
                path,
                hinted,
                slots: Default::default(),
            });
        }

        let entry = glyph_memo.entries[index].as_ref().unwrap();
        let hinted = entry.hinted;
        // `fill_outline` rounds the vertical offset of hinted glyphs and keeps everything else.
        let transform = if hinted {
            Affine::new([a, b, c, d, e, f.round()])
        } else {
            transform
        };
        let (x, y, subpixel) = glyph_position(transform);

        if matches!(entry.slots[usize::from(subpixel)], GlyphSlot::Unknown) {
            let path = entry.path.clone();
            let slot = self.cached_glyph(id, hinted, &path, transform, subpixel);
            let entry = glyph_memo.entries[index].as_mut().unwrap();
            entry.slots[usize::from(subpixel)] = slot;
        }

        let entry = glyph_memo.entries[index].as_ref().unwrap();
        match &entry.slots[usize::from(subpixel)] {
            GlyphSlot::Unknown | GlyphSlot::Uncached => MemoPlace::Uncached {
                path: entry.path.clone(),
                transform,
            },
            GlyphSlot::Empty => MemoPlace::Empty,
            GlyphSlot::Glyph(_) => MemoPlace::Cached {
                entry_idx: index,
                subpixel,
                x,
                y,
            },
        }
    }
}

use crate::GlobalState;

impl Renderer<'_> {

    /// Whether the bitmaps of the glyphs of a run can be combined, which is only exact if
    /// compositing a fully transparent pixel leaves the target untouched and if the way a pixel is
    /// composited does not depend on the extent of the rectangle it is filled with.
    ///
    /// vello_cpu composites tiles that are fully covered by a rectangle slightly differently
    /// (rounding) from tiles that are only partly covered. For black text on an opaque target both
    /// agree, for anything else a different rectangle can change a pixel by one: a tinted glyph,
    /// or a target that has pixels which are neither fully transparent nor fully opaque.
    pub(crate) fn can_batch_glyphs(&self, props: &DrawProps<'_>, color: AlphaColor<Srgb>) -> bool {
        color == BLACK && self.can_direct_glyphs(props)
    }

    /// Whether glyphs of any solid color may be composited into the target directly (quire patch,
    /// see `direct.rs`): on an opaque target, with the normal blend mode, outside of transparency
    /// groups and without a soft mask. Each pixel is then composited on its own, so unlike
    /// batching this does not depend on the color.
    pub(crate) fn can_direct_glyphs(&self, props: &DrawProps<'_>) -> bool {
        self.opaque_target
            && self.layer_depth == 0
            && props.soft_mask.is_none()
            && matches!(props.blend_mode, BlendMode::Normal)
    }

    /// Draw the glyphs of `batch`, then empty it.
    ///
    /// Drawing a glyph costs a rectangle fill (strips, paint, commands) of its own. To avoid that
    /// for every character, the bitmaps of neighboring glyphs are copied into one bitmap that is
    /// drawn with a single fill. Pixels that are not covered by any glyph are fully transparent,
    /// which does not change what is below them, and a glyph that would share a non-transparent
    /// pixel with a glyph that is already in the bitmap starts a new bitmap instead, so every
    /// pixel is still composited exactly once, with the exact value it had before.
    pub(crate) fn flush_glyphs(&mut self, batch: &mut GlyphBatch, color: AlphaColor<Srgb>) {
        let glyphs = core::mem::take(&mut batch.glyphs);
        let mut start = 0;

        while start < glyphs.len() {
            let group = &glyphs[start..];
            let (x0, y0, x1, y1) = group.iter().fold(
                (i32::MAX, i32::MAX, i32::MIN, i32::MIN),
                |(x0, y0, x1, y1), g| {
                    (
                        x0.min(g.x),
                        y0.min(g.y),
                        x1.max(g.right()),
                        y1.max(g.bottom()),
                    )
                },
            );
            let (width, height) = (x1 - x0, y1 - y0);

            if group.len() == 1 || width > i32::from(u16::MAX) || height > i32::from(u16::MAX) {
                let g = &group[0];
                self.draw_glyph_coverage(g.cached.coverage.clone(), g.x, g.y, color);
                start += 1;
                continue;
            }

            let stride = width as usize;
            let mut data = vec![0_u8; stride * height as usize];
            let mut placed = 0;
            // Right edge of everything copied so far: glyphs that start behind it overlap nothing.
            let mut right = i32::MIN;
            let mut used = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);

            for g in group {
                if !blit_glyph(&mut data, stride, (x0, y0), g, right) {
                    break;
                }
                right = right.max(g.right());
                used = (
                    used.0.min(g.x),
                    used.1.min(g.y),
                    used.2.max(g.right()),
                    used.3.max(g.bottom()),
                );
                placed += 1;
            }

            if placed == 1 {
                let g = &group[0];
                self.draw_glyph_coverage(g.cached.coverage.clone(), g.x, g.y, color);
            } else {
                self.batched_glyphs = true;
                // Only the part of the bitmap that was written to can have visible pixels. The
                // fill covers whole rows of the used part: it is aligned to the pixel grid.
                let (ux0, uy0, ux1, uy1) = used;
                self.draw_glyph_coverage_region(
                    Mask::from_parts(data, width as u16, height as u16),
                    (x0, y0),
                    (ux0 - x0, uy0 - y0, ux1 - x0, uy1 - y0),
                    color,
                );
            }
            start += placed;
        }

        batch.glyphs = glyphs;
        batch.glyphs.clear();
    }

    /// Draw a glyph bitmap with its top left corner at `(x, y)`.
    pub(crate) fn draw_glyph_coverage(
        &mut self,
        coverage: Mask,
        x: i32,
        y: i32,
        color: AlphaColor<Srgb>,
    ) {
        let (width, height) = (i32::from(coverage.width()), i32::from(coverage.height()));
        self.draw_glyph_coverage_region(coverage, (x, y), (0, 0, width, height), color);
    }

    /// Draw the `(x0, y0, x1, y1)` part of a bitmap that has its top left corner at `origin`.
    ///
    /// The bitmap is drawn as an image of `(0, 0, 0, coverage)` pixels, tinted with `color`.
    fn draw_glyph_coverage_region(
        &mut self,
        coverage: Mask,
        origin: (i32, i32),
        region: (i32, i32, i32, i32),
        color: AlphaColor<Srgb>,
    ) {
        self.ctx.set_transform(Affine::translate((
            f64::from(origin.0),
            f64::from(origin.1),
        )));
        self.ctx.set_paint_transform(Affine::IDENTITY);
        self.ctx.set_paint(Image {
            image: ImageSource::Coverage(coverage),
            sampler: ImageSampler {
                x_extend: peniko::Extend::Pad,
                y_extend: peniko::Extend::Pad,
                quality: ImageQuality::Low,
                alpha: 1.0,
            },
        });
        let tint = color != BLACK;
        if tint {
            self.ctx.set_tint(Some(Tint {
                color,
                mode: TintMode::AlphaMask,
            }));
        }
        self.ctx.fill_rect(&Rect::new(
            f64::from(region.0),
            f64::from(region.1),
            f64::from(region.2),
            f64::from(region.3),
        ));
        if tint {
            self.ctx.set_tint(None);
        }
    }
}

/// Copy the coverage of `glyph` into `data`, a bitmap of `stride` bytes per row whose top left
/// pixel is at `origin`, unless a non-transparent pixel of the glyph is on a non-transparent pixel
/// of `data`, in which case `false` is returned and `data` is unchanged. Glyphs placed so far
/// end at or before `right` (they may extend beyond it in height only).
fn blit_glyph(
    data: &mut [u8],
    stride: usize,
    origin: (i32, i32),
    glyph: &PlacedGlyph,
    right: i32,
) -> bool {
    let src = glyph.cached.coverage.data();
    let src_stride = glyph.width() as usize;
    // Pixels left of `overlap` may be shared with earlier glyphs.
    let overlap = right.saturating_sub(glyph.x).clamp(0, glyph.width()) as usize;
    let dst_x = (glyph.x - origin.0) as usize;
    let dst_y = (glyph.y - origin.1) as usize;
    let rows = glyph.height() as usize;

    if overlap > 0 {
        for row in 0..rows {
            let src = &src[row * src_stride..][..overlap];
            let dst = &data[(dst_y + row) * stride + dst_x..][..overlap];
            let shared = src.iter().zip(dst).any(|(&s, &d)| s != 0 && d != 0);
            if shared {
                return false;
            }
        }
    }

    // Columns from `right` on were not written to yet, so they are still transparent (zero), and
    // where they overlap, at most one of the two pixels is not transparent. Or-ing therefore
    // keeps both, and unlike a copy it does not become a call to `memcpy` for every short row.
    for row in 0..rows {
        let src = &src[row * src_stride..][..src_stride];
        let dst = &mut data[(dst_y + row) * stride + dst_x..][..src_stride];
        for (d, s) in dst.iter_mut().zip(src) {
            *d |= *s;
        }
    }

    true
}

fn rasterize(outline: &BezPath, transform: Affine) -> Option<Option<CachedGlyph>> {
    let path = transform * outline.clone();
    let bbox = path.bounding_box();

    if bbox.width() > MAX_CACHED_SIZE || bbox.height() > MAX_CACHED_SIZE {
        return None;
    }

    if bbox.is_zero_area() {
        return Some(None);
    }

    let x0 = bbox.x0.floor();
    let y0 = bbox.y0.floor();
    let width = (bbox.x1.ceil() - x0) as u16;
    let height = (bbox.y1.ceil() - y0) as u16;

    let mut rasterizer = Rasterizer::new(usize::from(width), usize::from(height));
    let to_point = |p: Point| point((p.x - x0) as f32, (p.y - y0) as f32);
    let mut start = Point::ZERO;
    let mut last = Point::ZERO;

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                if last != start {
                    rasterizer.draw_line(to_point(last), to_point(start));
                }
                start = p;
                last = p;
            }
            PathEl::LineTo(p) => {
                rasterizer.draw_line(to_point(last), to_point(p));
                last = p;
            }
            PathEl::QuadTo(p1, p2) => {
                rasterizer.draw_quad(to_point(last), to_point(p1), to_point(p2));
                last = p2;
            }
            PathEl::CurveTo(p1, p2, p3) => {
                rasterizer.draw_cubic(to_point(last), to_point(p1), to_point(p2), to_point(p3));
                last = p3;
            }
            PathEl::ClosePath => {
                if last != start {
                    rasterizer.draw_line(to_point(last), to_point(start));
                }
                last = start;
            }
        }
    }

    if last != start {
        rasterizer.draw_line(to_point(last), to_point(start));
    }

    let mut data = vec![0; usize::from(width) * usize::from(height)];
    rasterizer.for_each_pixel(|idx, coverage| {
        data[idx] = (coverage.min(1.0) * 255.0).round() as u8;
    });

    let runs = coverage_runs(&data, width);
    Some(Some(CachedGlyph {
        coverage: Mask::from_parts(data, width, height),
        x: x0 as i32,
        y: y0 as i32,
        runs,
    }))
}
