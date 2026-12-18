//! Drawing cached glyphs straight into the target (quire patch).
//!
//! On an opaque target, opaque black text with the normal blend mode, outside of transparency
//! groups and inside nothing but rectangular clips that it does not touch, composites each pixel
//! as `bg * (255 - coverage) / 255` (rounded as vello_cpu's `u8` pipeline does), which does not
//! depend on anything but the pixel below. Instead of handing such glyphs to vello_cpu (which
//! copies them into a combined bitmap, composites that into its tile buffers and packs the tiles
//! into the target), they are composited into the target directly, like the glyph painters of
//! other PDF renderers do.
//!
//! To keep the order of drawing, everything that was drawn into the render context before such a
//! glyph is rendered into the target first, and the context's commands are dropped (its state and
//! clip stack are kept). Later content is rendered over the target (`TargetInit::SrcOver`). The
//! `u8` pipeline unpacks and packs the target losslessly, so rendering a page in several parts
//! gives the same pixels as rendering it at once.

use crate::Renderer;
use crate::glyph_cache::CachedGlyph;
use fearless_simd::{Bytes, Simd, SimdBase, SimdNarrow, SimdWiden, u8x16, u16x8, u32x4};
use kurbo::{Affine, BezPath, PathEl, Rect};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::track::CleanRows;
use vello_cpu::{PixmapMut, RasterizerSettings, RenderContext, Resources, TargetInit};

/// After this many partial renders, glyphs of the page go through vello_cpu again, so that pages
/// that alternate between text and other content thousands of times are not rendered as often.
const MAX_FLUSHES: u32 = 64;

/// The target that glyphs are drawn into directly.
pub struct DirectTarget<'t> {
    /// RGBA8 pixels, `width * height * 4` bytes.
    pub data: &'t mut [u8],
    /// Width of the target in pixels.
    pub width: u16,
    /// Height of the target in pixels.
    pub height: u16,
    /// The resources used to render into the target.
    pub resources: &'t mut Resources,
    /// The color the target is cleared to. It must be opaque.
    pub background: AlphaColor<Srgb>,
    /// Which rows of the target still hold the background from the last page rendered into it, so
    /// that clearing them can be skipped. Only rows that the render writes to are reported dirty.
    pub clean: Option<&'t mut CleanRows>,
    /// Whether `data` is already filled with `background` (for example by `Vec::resize(..., 255)`).
    pub precleared: bool,
}

#[derive(Default)]
pub(crate) struct DirectFlags {
    /// Whether the target was cleared and holds what was drawn so far.
    flushed: bool,
    flushes: u32,
    /// No more glyphs are drawn directly on this page.
    pub(crate) disabled: bool,
    /// Whether a glyph was drawn directly.
    pub(crate) used: bool,
}

pub(crate) struct DirectState<'t> {
    target: DirectTarget<'t>,
    pub(crate) flags: DirectFlags,
}

/// What the renderer needs of a [`DirectState`], without its lifetime.
pub(crate) trait DirectOps {
    fn flags(&mut self) -> &mut DirectFlags;
    /// Ensure everything in `ctx` is flushed to the target and return `Ok((data, width, height))`
    /// ready for direct glyph compositing, or `Err(disabled)` if direct compositing cannot be used.
    fn prepare(&mut self, ctx: &mut RenderContext) -> Result<(&mut [u8], u16, u16), bool>;
    /// Report that pixel rows `y0..y1` of the target are written to.
    fn mark_dirty(&mut self, y0: i32, y1: i32);
}

impl DirectOps for DirectState<'_> {
    fn flags(&mut self) -> &mut DirectFlags {
        &mut self.flags
    }

    fn prepare(&mut self, ctx: &mut RenderContext) -> Result<(&mut [u8], u16, u16), bool> {
        if self.flags.disabled {
            return Err(true);
        }
        if !self.flags.flushed || ctx.has_commands() {
            if self.flags.flushes >= MAX_FLUSHES || !ctx.can_clear_commands() {
                self.flags.disabled = true;
                return Err(true);
            }
            self.flags.flushes += 1;
            DirectState::render(self, ctx);
            let cleared = ctx.clear_commands();
            debug_assert!(cleared);
        }
        self.flags.used = true;
        Ok((self.target.data, self.target.width, self.target.height))
    }

    fn mark_dirty(&mut self, y0: i32, y1: i32) {
        if let Some(c) = self.target.clean.as_deref_mut() {
            c.mark_dirty_pixel_rows(y0, y1);
        }
    }
}

impl<'t> DirectState<'t> {
    pub(crate) fn new(target: DirectTarget<'t>) -> Self {
        Self {
            target,
            flags: DirectFlags::default(),
        }
    }

    /// Render the commands of `ctx` into the target: over what it holds, or onto the cleared
    /// target if nothing was rendered yet.
    pub(crate) fn render(&mut self, ctx: &mut RenderContext) {
        ctx.flush();
        let t = &mut self.target;
        if !self.flags.flushed
            && !ctx.has_commands()
            && t.background == vello_cpu::color::palette::css::WHITE
        {
            if t.precleared && self.flags.flushes <= 1 {
                self.flags.flushed = true;
                return;
            }
            if let Some(c) = t.clean.as_deref_mut() {
                c.clear_dirty_rows(t.data, t.width, t.height, [255, 255, 255, 255]);
            } else {
                t.data.fill(255);
            }
            self.flags.flushed = true;
            return;
        }
        let target = PixmapMut::new(t.width, t.height, &mut *t.data)
            .expect("target length equals width * height * 4");
        let target_init = if self.flags.flushed {
            TargetInit::SrcOver
        } else {
            TargetInit::Clear(t.background)
        };
        let tracked = t.clean.as_deref_mut().map(core::mem::take);
        if let Some(rows) = tracked {
            vello_cpu::track::install(rows);
        }
        ctx.render_with(
            target,
            t.resources,
            RasterizerSettings {
                target_init,
                ..Default::default()
            },
        );
        if let Some(c) = t.clean.as_deref_mut()
            && let Some(rows) = vello_cpu::track::uninstall()
        {
            *c = rows;
        }
        self.flags.flushed = true;
    }

    /// Render what is left in `ctx` at the end of the page.
    pub(crate) fn finish(&mut self, ctx: &mut RenderContext) {
        if !self.flags.flushed || ctx.has_commands() {
            self.render(ctx);
        }
    }

    /// Clear the target to the background and render `ctx` onto it, ignoring earlier renders.
    pub(crate) fn render_fresh(&mut self, ctx: &mut RenderContext) {
        self.flags.flushed = false;
        self.target.precleared = false;
        self.render(ctx);
    }
}

/// The pixels a clip covers completely, `(x0, y0, x1, y1)`, or `None` if the clip is not known to
/// be an axis-aligned rectangle.
pub(crate) type ClipRect = Option<(i32, i32, i32, i32)>;

/// The pixels that the device space rectangle `rect` covers completely.
pub(crate) fn full_pixels(rect: Rect) -> ClipRect {
    let rect = rect.abs();
    let (x0, y0, x1, y1) = (
        rect.x0.ceil(),
        rect.y0.ceil(),
        rect.x1.floor(),
        rect.y1.floor(),
    );
    let ok = [x0, y0, x1, y1]
        .iter()
        .all(|v| v.is_finite() && v.abs() < f64::from(i32::MAX / 2));
    ok.then(|| {
        (
            x0 as i32,
            y0 as i32,
            (x1 as i32).max(x0 as i32),
            (y1 as i32).max(y0 as i32),
        )
    })
}

/// The pixels covered completely by `rect` drawn with `transform`, if that is axis-aligned.
pub(crate) fn transformed_rect(rect: Rect, transform: Affine) -> ClipRect {
    let [a, b, c, d, _, _] = transform.as_coeffs();
    if (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0) {
        full_pixels(transform.transform_rect_bbox(rect))
    } else {
        None
    }
}

/// The pixels covered completely by `path` (in device space) if it is an axis-aligned rectangle.
pub(crate) fn path_rect(path: &BezPath) -> ClipRect {
    let mut pts = Vec::with_capacity(5);
    for (i, el) in path.elements().iter().enumerate() {
        match *el {
            PathEl::MoveTo(p) if i == 0 => pts.push(p),
            PathEl::LineTo(p) if i > 0 => pts.push(p),
            PathEl::ClosePath if i > 0 && i == path.elements().len() - 1 => {}
            _ => return None,
        }
    }
    if pts.len() == 5 && pts[4] == pts[0] {
        pts.pop();
    }
    if pts.len() != 4 {
        return None;
    }
    let [p0, p1, p2, p3] = [pts[0], pts[1], pts[2], pts[3]];
    let horizontal_first = p0.y == p1.y && p1.x == p2.x && p2.y == p3.y && p3.x == p0.x;
    let vertical_first = p0.x == p1.x && p1.y == p2.y && p2.x == p3.x && p3.y == p0.y;
    if horizontal_first || vertical_first {
        full_pixels(Rect::from_points(p0, p2))
    } else {
        None
    }
}

impl Renderer<'_> {
    pub(crate) fn track_clip(&mut self, clip: ClipRect) {
        self.clips.push(clip);
    }

    /// Whether glyphs of the current run may be drawn directly at all.
    pub(crate) fn direct_available(&self) -> bool {
        self.direct_disabled == Some(false)
            && !self.inside_pattern
            && !self.in_type3_glyph
            && self.layer_depth == 0
    }

    /// The pixels inside every clip, or `None` if a clip is not a rectangle.
    pub(crate) fn clip_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let target = (
            0,
            0,
            i32::from(self.ctx.width()),
            i32::from(self.ctx.height()),
        );
        self.clips.iter().try_fold(target, |(x0, y0, x1, y1), c| {
            let (cx0, cy0, cx1, cy1) = (*c)?;
            Some((x0.max(cx0), y0.max(cy0), x1.min(cx1), y1.min(cy1)))
        })
    }
}

/// Composite `glyph` placed at `(gx, gy)` directly into `data` (`tw` x `th` RGBA8).
///
/// `clip_bounds` is `(cx0, cy0, cx1, cy1)` from [`Renderer::clip_bounds`], only needed when
/// `tint != BLACK_TINT`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) fn composite_cached_glyph<S: Simd>(
    simd: S,
    data: &mut [u8],
    tw: u16,
    th: u16,
    glyph: &CachedGlyph,
    gx: i32,
    gy: i32,
    tint: [u8; 4],
    clip_bounds: (i32, i32, i32, i32),
) {
    let (tw, th) = (i32::from(tw), i32::from(th));
    let gw_i32 = i32::from(glyph.coverage().width());
    let gh_i32 = i32::from(glyph.coverage().height());
    let gr = gx + gw_i32;
    let gb = gy + gh_i32;

    let full = if tint == BLACK_TINT {
        (0, 0, 0, 0)
    } else {
        // The pixels of the tiles that the glyph's rectangle and all clips cover completely and
        // that no vertical edge of them touches: an edge on a tile border still makes the tile
        // right of it one that vello_cpu composites with a mask (horizontal edges do not).
        let (cx0, cy0, cx1, cy1) = clip_bounds;
        let (x0, y0) = (gx.max(cx0), gy.max(cy0));
        let (x1, y1) = (gr.min(cx1), gb.min(cy1));
        (
            (x0.div_euclid(4) + 1) * 4,
            (y0 + 3).div_euclid(4) * 4,
            x1.div_euclid(4) * 4,
            y1.div_euclid(4) * 4,
        )
    };

    let coverage = glyph.coverage().data();
    let gw = usize::from(glyph.coverage().width());
    let stride = tw as usize * 4;
    // A glyph that lies within the target (nearly all) needs no clipping of its runs.
    let inside = gx >= 0 && gy >= 0 && gr <= tw && gb <= th;
    if inside && tint == BLACK_TINT {
        // The common case, with one bounds check each for the destination and the coverage.
        let base = gy as usize * stride + gx as usize * 4;
        for run in glyph.runs() {
            let len = usize::from(run.len);
            let d0 = base + usize::from(run.y) * stride + usize::from(run.x) * 4;
            let dst = &mut data[d0..d0 + len * 4];
            if run.solid {
                dst.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
            } else {
                let s0 = usize::from(run.y) * gw + usize::from(run.x);
                let src = &coverage[s0..s0 + len];
                if len < 4 {
                    composite_pixels(dst, src);
                } else {
                    composite_pixels_simd(simd, dst, src);
                }
            }
        }
        return;
    }
    for run in glyph.runs() {
        let y = gy + i32::from(run.y);
        let mut x0 = gx + i32::from(run.x);
        let mut x1 = x0 + i32::from(run.len);
        if !inside {
            if y < 0 || y >= th {
                continue;
            }
            x0 = x0.max(0);
            x1 = x1.min(tw);
            if x0 >= x1 {
                continue;
            }
        }
        let row = &mut data[y as usize * stride..(y as usize + 1) * stride];
        let sx = (x0 - gx) as usize;
        let src = &coverage[usize::from(run.y) * gw + sx..][..(x1 - x0) as usize];
        if tint == BLACK_TINT {
            let dst = &mut row[x0 as usize * 4..x1 as usize * 4];
            if run.solid {
                // `(c * 0 + 255) >> 8 == 0`, and the alpha becomes `0 + 255`.
                dst.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
            } else {
                composite_pixels_simd(simd, dst, src);
            }
            continue;
        }
        // Other colors round differently in the tiles that the glyph's rectangle covers
        // completely and in the tiles it only touches (see `composite_tinted`).
        let full_row = y >= full.1 && y < full.3 && full.0 < full.2;
        let (f0, f1) = if full_row { (full.0, full.2) } else { (x1, x1) };
        let mut x = x0;
        while x < x1 {
            let (end, masked) = if x < f0 {
                (x1.min(f0), true)
            } else if x < f1 {
                (x1.min(f1), false)
            } else {
                (x1, true)
            };
            let dst = &mut row[x as usize * 4..end as usize * 4];
            let src = &src[(x - x0) as usize..(end - x0) as usize];
            if run.solid && tint[3] == 255 {
                // Coverage 255 gives the tint itself: `(c * 255 + 255) >> 8 == c`, and an
                // opaque tint leaves nothing of the pixel below.
                dst.as_chunks_mut::<4>().0.fill(tint);
            } else {
                composite_tinted(dst, src, tint, masked);
            }
            x = end;
        }
    }
}

const BLACK_TINT: [u8; 4] = [0, 0, 0, 255];

/// The premultiplied color as `u8`, as vello_cpu's tint of a coverage mask turns it into.
pub(crate) fn tint_bytes(color: AlphaColor<Srgb>) -> [u8; 4] {
    let [r, g, b, a] = color.premultiply().components;
    let to_u8 = |v: f32| (v * 255.0 + 0.5) as u8;
    [to_u8(r), to_u8(g), to_u8(b), to_u8(a)]
}

/// Composite the pixels `tint * a` (per channel `(t * a + 255) >> 8`) with the coverages `a` of
/// `src` over the RGBA8 pixels of `dst`, exactly as vello_cpu paints, tints and composites a
/// coverage mask. With `tint_a` the alpha of the tinted pixel and `s` its channel:
///
/// - In the 4x4 pixel tiles that the rectangle of the glyph covers completely (`masked` is
///   `false`): `dst = ((dst * (255 - tint_a) + 255) >> 8) + s`.
/// - In the tiles that it only touches, which vello_cpu composites with a mask value of 255 for
///   the pixels inside (`masked`): `dst = (dst * (255 - tint_a) + s * 255 + 255) >> 8`.
///
/// The two differ by one in some pixels, unless the tint is black. The tint must be
/// premultiplied (no channel above the alpha).
#[inline(always)]
fn composite_tinted(dst: &mut [u8], src: &[u8], tint: [u8; 4], masked: bool) {
    const LANES: u32 = 0x00FF_00FF;
    let t = u32::from_le_bytes(tint);
    let (t_rb, t_ga) = (t & LANES, (t >> 8) & LANES);
    for (px, &a) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
        let a = u32::from(a);
        // The tinted source pixel, channels in the lanes of red/blue and green/alpha.
        let s_rb = ((t_rb * a + LANES) >> 8) & LANES;
        let s_ga = ((t_ga * a + LANES) >> 8) & LANES;
        let inv = 255 - (s_ga >> 16);
        let p = u32::from_le_bytes(*px);
        let (rb, ga) = if masked {
            (
                (((p & LANES) * inv + s_rb * 255 + LANES) >> 8) & LANES,
                ((((p >> 8) & LANES) * inv + s_ga * 255 + LANES) >> 8) & LANES,
            )
        } else {
            // Adding in lanes, wrapping per byte like the `u8` addition.
            let d_rb = (((p & LANES) * inv + LANES) >> 8) & LANES;
            let d_ga = ((((p >> 8) & LANES) * inv + LANES) >> 8) & LANES;
            ((d_rb + s_rb) & LANES, (d_ga + s_ga) & LANES)
        };
        *px = (rb | (ga << 8)).to_le_bytes();
    }
}

/// Composite the premultiplied pixels `(0, 0, 0, a)` with the coverages `a` of `src` over the RGBA8
/// pixels of `dst`, 4 pixels at a time via SIMD plus a scalar tail, bit-identical to
/// [`composite_pixels`].
#[inline(always)]
fn composite_pixels_simd<S: Simd>(simd: S, dst: &mut [u8], src: &[u8]) {
    let (dst_chunks, dst_tail) = dst.as_chunks_mut::<16>();
    let (src_chunks, src_tail) = src.as_chunks::<4>();
    if !dst_chunks.is_empty() {
        let splat_255 = u8x16::splat(simd, 255);
        let alpha_mask = u32x4::splat(simd, u32::from_ne_bytes([0, 0, 0, 255])).to_bytes();
        let c255 = u16x8::splat(simd, 255);
        for (dst16, src4) in dst_chunks.iter_mut().zip(src_chunks) {
            let cov = u32x4::from_slice(
                simd,
                &[
                    u32::from(src4[0]) * 0x0101_0101,
                    u32::from(src4[1]) * 0x0101_0101,
                    u32::from(src4[2]) * 0x0101_0101,
                    u32::from(src4[3]) * 0x0101_0101,
                ],
            )
            .to_bytes();
            let inv = splat_255 - cov;
            let src_a = cov & alpha_mask;
            let d = u8x16::from_slice(simd, dst16);
            let (d_lo, d_hi) = d.widen();
            let (i_lo, i_hi) = inv.widen();
            let r_lo = (d_lo * i_lo + c255) >> 8;
            let r_hi = (d_hi * i_hi + c255) >> 8;
            let out = r_lo.narrow(r_hi) + src_a;
            out.store_slice(dst16);
        }
    }
    if !src_tail.is_empty() {
        composite_pixels(dst_tail, src_tail);
    }
}

/// Composite the premultiplied pixels `(0, 0, 0, a)` with the coverages `a` of `src` over the RGBA8
/// pixels of `dst`, exactly as vello_cpu's `u8` pipeline does:
/// `dst = (dst * (255 - a) + 255) >> 8 + src`.
#[inline(always)]
fn composite_pixels(dst: &mut [u8], src: &[u8]) {
    // Both channel pairs of a pixel are multiplied at once in 16-bit lanes of a `u32`: every lane
    // product plus 255 is at most 65280, so no lane carries into its neighbour.
    const LANES: u32 = 0x00FF_00FF;
    for (px, &a) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
        let inv = 255 - u32::from(a);
        let p = u32::from_le_bytes(*px);
        // Over opaque white (most text) the formula gives `(255 - a, 255 - a, 255 - a, 255)`.
        if p == u32::MAX {
            *px = (0xFF00_0000 | inv * 0x0001_0101).to_le_bytes();
            continue;
        }
        let rb = (((p & LANES) * inv + LANES) >> 8) & LANES;
        let ga = ((((p >> 8) & LANES) * inv + LANES) >> 8) & LANES;
        // Red and blue are lanes 0 and 2; green and alpha are lanes 0 and 2 of the shifted pixel.
        // The coverage is added to the alpha byte with wrapping, as the per-channel form does.
        let alpha = ((ga >> 16) as u8).wrapping_add(a);
        let ga = (ga & 0xFF) | (u32::from(alpha) << 16);
        *px = (rb | (ga << 8)).to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::{composite_pixels, composite_pixels_simd, composite_tinted};
    use fearless_simd::{Level, dispatch};

    /// The tinted compositing against the per-channel formulas written out, for arbitrary
    /// premultiplied tints, coverages and destination pixels.
    #[test]
    fn tinted_matches_per_channel_formulas() {
        let mut seed = 0x9e37_79b9_u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        for round in 0..600 {
            let alpha = if round % 3 == 0 { 255 } else { next() };
            let tint = [0, 0, 0, alpha].map(|_| 0u8);
            let mut tint = tint;
            tint[3] = alpha;
            for c in &mut tint[..3] {
                *c = (u16::from(next()) * u16::from(alpha) / 255) as u8;
            }
            let len = round % 37;
            let dst: Vec<u8> = (0..len * 4).map(|_| next()).collect();
            let src: Vec<u8> = (0..len)
                .map(|i| [0, 255, next()][(i + round) % 3])
                .collect();
            for masked in [false, true] {
                let mut got = dst.clone();
                composite_tinted(&mut got, &src, tint, masked);
                for (i, &a) in src.iter().enumerate() {
                    let s: Vec<u16> = tint
                        .iter()
                        .map(|&t| (u16::from(t) * u16::from(a) + 255) >> 8)
                        .collect();
                    for ch in 0..4 {
                        let c = u16::from(dst[i * 4 + ch]);
                        let expected = if masked {
                            ((c * (255 - s[3]) + s[ch] * 255 + 255) >> 8) as u8
                        } else {
                            (((c * (255 - s[3]) + 255) >> 8) as u8).wrapping_add(s[ch] as u8)
                        };
                        assert_eq!(got[i * 4 + ch], expected, "masked={masked} tint={tint:?}");
                    }
                }
            }
        }
    }

    /// Every coverage over every channel value, against vello_cpu's formula written out.
    #[test]
    fn composite_matches_formula() {
        for a in 0..=255_u16 {
            for c in 0..=255_u16 {
                let mut px = [c as u8, c as u8, c as u8, 255];
                composite_pixels(&mut px, &[a as u8]);
                let expected = ((c * (255 - a) + 255) >> 8) as u8;
                assert_eq!(px, [expected, expected, expected, 255], "a={a} c={c}");
            }
        }
    }

    /// Opaque white pixels (the fast path) mixed with other pixels, every coverage, runs of any
    /// length, against the per-channel formula written out.
    #[test]
    fn composite_over_white_matches_formula() {
        for len in 1..12_usize {
            for a in 0..=255_u16 {
                let dst: Vec<u8> = (0..len * 4)
                    .map(|i| if (i / 4) % 3 == 1 { (i * 37 % 256) as u8 } else { 255 })
                    .collect();
                let src = vec![a as u8; len];
                let mut got = dst.clone();
                composite_pixels(&mut got, &src);
                let mut got_simd = dst.clone();
                dispatch!(Level::new(), simd => composite_pixels_simd(simd, &mut got_simd, &src));
                assert_eq!(got_simd, got);
                for (i, &c) in dst.iter().enumerate() {
                    let add = if i % 4 == 3 { a } else { 0 };
                    let expected = (((u16::from(c) * (255 - a) + 255) >> 8) as u8).wrapping_add(add as u8);
                    assert_eq!(got[i], expected, "len={len} a={a} i={i}");
                }
            }
        }
    }

    /// Arbitrary pixels (including non-opaque ones), runs of any length, against the per-channel
    /// formula written out.
    #[test]
    fn composite_runs_match_per_channel_formula() {
        let mut seed = 0x1234_5678_u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        for len in 0..40 {
            let dst: Vec<u8> = (0..len * 4).map(|_| next()).collect();
            let src: Vec<u8> = (0..len).map(|_| next()).collect();
            let mut got = dst.clone();
            composite_pixels(&mut got, &src);
            let mut got_simd = dst.clone();
            dispatch!(Level::new(), simd => composite_pixels_simd(simd, &mut got_simd, &src));
            assert_eq!(got_simd, got, "simd len={len}");
            for (i, &a) in src.iter().enumerate() {
                for ch in 0..4 {
                    let c = u16::from(dst[i * 4 + ch]);
                    let add = if ch == 3 { a } else { 0 };
                    let expected = (((c * (255 - u16::from(a)) + 255) >> 8) as u8).wrapping_add(add);
                    assert_eq!(got[i * 4 + ch], expected, "len={len} px={i} ch={ch}");
                }
            }
        }
    }
}
