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
use crate::glyph_cache::PlacedGlyph;
use kurbo::{Affine, BezPath, PathEl, Rect};
use vello_cpu::color::{AlphaColor, Srgb};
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
}

#[derive(Default)]
pub(crate) struct DirectFlags {
    /// Whether the target was cleared and holds what was drawn so far.
    flushed: bool,
    flushes: u32,
    /// No more glyphs are drawn directly on this page.
    disabled: bool,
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
    fn render(&mut self, ctx: &mut RenderContext);
    fn pixels(&mut self) -> (&mut [u8], u16, u16);
}

impl DirectOps for DirectState<'_> {
    fn flags(&mut self) -> &mut DirectFlags {
        &mut self.flags
    }

    fn render(&mut self, ctx: &mut RenderContext) {
        DirectState::render(self, ctx);
    }

    fn pixels(&mut self) -> (&mut [u8], u16, u16) {
        (self.target.data, self.target.width, self.target.height)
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
        let target = PixmapMut::new(t.width, t.height, t.data)
            .expect("target length equals width * height * 4");
        let target_init = if self.flags.flushed {
            TargetInit::SrcOver
        } else {
            TargetInit::Clear(t.background)
        };
        ctx.render_with(
            target,
            t.resources,
            RasterizerSettings {
                target_init,
                ..Default::default()
            },
        );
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

    /// Composite `glyph` into the target directly, after rendering everything drawn before it.
    /// Returns `false`, drawing nothing, if it has to go through the render context instead.
    ///
    /// The caller checks that the glyph lies within [`Renderer::clip_bounds`] and has drawn every
    /// glyph it holds back.
    pub(crate) fn draw_glyph_direct(&mut self, glyph: &PlacedGlyph) -> bool {
        if self.ctx.has_layers() {
            return false;
        }
        let Some(direct) = self.direct.as_deref_mut() else {
            return false;
        };
        let flags = direct.flags();
        if flags.disabled {
            return false;
        }
        if !flags.flushed || self.ctx.has_commands() {
            if flags.flushes >= MAX_FLUSHES || !self.ctx.can_clear_commands() {
                flags.disabled = true;
                self.direct_disabled = Some(true);
                return false;
            }
            flags.flushes += 1;
            direct.render(self.ctx);
            let cleared = self.ctx.clear_commands();
            debug_assert!(cleared);
        }
        direct.flags().used = true;

        let (data, tw, th) = direct.pixels();
        let (tw, th) = (i32::from(tw), i32::from(th));
        let coverage = glyph.coverage().data();
        let gw = usize::from(glyph.coverage().width());
        let stride = tw as usize * 4;
        // A glyph that lies within the target (nearly all) needs no clipping of its runs.
        let inside = glyph.x >= 0 && glyph.y >= 0 && glyph.right() <= tw && glyph.bottom() <= th;
        for run in glyph.runs() {
            let y = glyph.y + i32::from(run.y);
            let mut x0 = glyph.x + i32::from(run.x);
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
            let dst = &mut data
                [y as usize * stride + x0 as usize * 4..y as usize * stride + x1 as usize * 4];
            if run.solid {
                // `(c * 0 + 255) >> 8 == 0`, and the alpha becomes `0 + 255`.
                for px in dst.as_chunks_mut::<4>().0 {
                    *px = [0, 0, 0, 255];
                }
            } else {
                let sx = (x0 - glyph.x) as usize;
                let src = &coverage[usize::from(run.y) * gw + sx..][..(x1 - x0) as usize];
                composite_pixels(dst, src);
            }
        }
        true
    }
}

/// Composite the premultiplied pixels `(0, 0, 0, a)` with the coverages `a` of `src` over the RGBA8
/// pixels of `dst`, exactly as vello_cpu's `u8` pipeline does:
/// `dst = (dst * (255 - a) + 255) >> 8 + src`.
#[inline(always)]
fn composite_pixels(dst: &mut [u8], src: &[u8]) {
    for (px, &a) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
        let inv = 255 - u16::from(a);
        for (i, c) in px.iter_mut().enumerate() {
            let add = if i == 3 { a } else { 0 };
            *c = (((u16::from(*c) * inv + 255) >> 8) as u8).wrapping_add(add);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::composite_pixels;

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
}
