use crate::{GlobalState, Renderer, convert_blend_mode, derive_settings};
use hayro_interpret::{BlendMode, CacheKey, MaskType, SoftMask};
use kurbo::Rect;
use vello_cpu::color::PremulRgba8;
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::geometry::RectU16;
use vello_cpu::{Mask, Pixmap, RenderSettings};

/// The soft masks computed for one mask group (and transfer function etc., see
/// [`SoftMask::cache_key`]) on one page.
#[derive(Default)]
pub(crate) struct SoftMaskEntry {
    /// The mask, computed for every pixel the mask group can touch.
    full: Option<Mask>,
    /// The mask, computed only for the pixels in the window. Outside of it, its values are
    /// arbitrary. It may only be used for draws that touch nothing outside of the window.
    cropped: Option<(RectU16, Mask)>,
}

impl Renderer<'_> {
    /// Set the soft mask for the following draw. `draw_bbox` is a device-space box that contains
    /// every pixel the draw can touch (an anti-aliased edge may still reach into the pixel next to
    /// it), or `None` if that is not known.
    pub(super) fn apply_soft_mask(&mut self, mask: Option<&SoftMask<'_>>, draw_bbox: Option<Rect>) {
        let mask = mask.map(|m| self.soft_mask(m, draw_bbox));

        if let Some(mask) = mask {
            self.ctx.set_mask(mask);
        } else {
            self.ctx.reset_mask();
        }
    }

    /// The mask for a draw that touches no pixel outside of `draw_bbox`.
    ///
    /// Computing a mask costs about the same for every pixel of its window, and the group of a soft
    /// mask often spans the whole page while the draw it masks is small. So the mask is computed
    /// only for the window the draw can touch, if it is smaller than the group's. Outside of that
    /// window the mask values are wrong, but the draw has no coverage there, so it does not matter
    /// what it is multiplied with. The mask is cached with its window, and a draw outside of the
    /// window of the cached mask gets the full mask instead (computed once, then cached), so a
    /// mask shared by many draws costs at most one cropped and one full computation.
    fn soft_mask(&mut self, m: &SoftMask<'_>, draw_bbox: Option<Rect>) -> Mask {
        let settings = *self.ctx.render_settings();
        let global = self.global;
        let (width, height) = (self.ctx.width(), self.ctx.height());
        let group_window = pixel_window(m.bounding_box(), width, height);
        let crop = draw_bbox
            // One more pixel of margin than the group's window has, for curve flattening and stroke
            // expansion tolerances.
            .map(|bbox| pixel_window(bbox.inflate(1.0, 1.0), width, height))
            .map(|draw_window| intersect_window(group_window, draw_window))
            .filter(|crop| *crop != group_window);

        let entry = self.soft_mask_cache.get(&m.cache_key());
        if let Some(full) = entry.and_then(|e| e.full.as_ref()) {
            return full.clone();
        }

        if let Some(crop) = crop
            && let Some((window, mask)) = entry.and_then(|e| e.cropped.as_ref())
            && contains_window(*window, crop)
        {
            return mask.clone();
        }

        let mut cached_ctx = self.mask_ctx.take();
        let mut cached_res = self.mask_resources.take();
        let has_cropped = entry.is_some_and(|e| e.cropped.is_some());

        let result = if let Some(crop) = crop.filter(|_| !has_cropped) {
            let mask = draw_soft_mask(
                m,
                settings,
                width,
                height,
                global,
                crop,
                group_window,
                &mut cached_ctx,
                &mut cached_res,
            );
            let entry = self.soft_mask_cache.entry(m.cache_key()).or_default();
            entry.cropped = Some((crop, mask.clone()));
            mask
        } else {
            let mask = draw_soft_mask(
                m,
                settings,
                width,
                height,
                global,
                group_window,
                group_window,
                &mut cached_ctx,
                &mut cached_res,
            );
            let entry = self.soft_mask_cache.entry(m.cache_key()).or_default();
            entry.full = Some(mask.clone());
            entry.cropped = None;
            mask
        };

        self.mask_ctx = cached_ctx;
        self.mask_resources = cached_res;
        result
    }

    pub(super) fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'_>>,
        blend_mode: BlendMode,
    ) {
        self.layer_depth += 1;
        self.note_blend_mode(blend_mode);
        // What the group draws is not known yet, so its mask is computed in full.
        let mask = mask.map(|m| self.soft_mask(&m, None));
        self.ctx.push_layer(
            None,
            Some(convert_blend_mode(blend_mode)),
            Some(opacity),
            mask,
            None,
        );
    }

    pub(super) fn pop_transparency_group(&mut self) {
        self.layer_depth -= 1;
        self.ctx.pop_layer();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_soft_mask(
    mask: &SoftMask<'_>,
    settings: RenderSettings,
    width: u16,
    height: u16,
    global: &GlobalState,
    window: RectU16,
    group_window: RectU16,
    cached_ctx: &mut Option<vello_cpu::RenderContext>,
    cached_res: &mut Option<vello_cpu::Resources>,
) -> Mask {
    let mut ctx = match cached_ctx.take() {
        Some(mut c) => {
            c.reset_and_resize(width, height);
            c
        }
        None => vello_cpu::RenderContext::new_with(width, height, derive_settings(&settings)),
    };
    ctx.set_aliasing_threshold(global.aliasing_threshold);
    let mut renderer = Renderer::new(&mut ctx, global);

    let bg_color = mask.background_color().to_rgba();
    let apply_bg = bg_color.to_rgba8() != BLACK.to_rgba8().to_u8_array();

    if apply_bg {
        renderer
            .ctx
            .set_paint(AlphaColor::<Srgb>::new(bg_color.components()));
        renderer
            .ctx
            .fill_rect(&Rect::new(0.0, 0.0, width as f64, height as f64));
        renderer.ctx.push_layer(None, None, None, None, None);
    }

    mask.interpret(&mut renderer);

    if apply_bg {
        renderer.ctx.pop_layer();
    }

    renderer.ctx.flush();

    // Only the pixels in `window` are rendered (the scene itself keeps its size and coordinates,
    // only the part of it that is copied into the pixmap is cropped) and converted to mask values.
    // That is a lot cheaper than doing so for the whole page, as the conversion costs more than
    // rendering a simple mask.
    //
    // Everything the mask group draws is clipped to its bounding box, so outside of
    // `group_window` every pixel is either transparent or the background color, which is then used
    // for the rest of the mask. `window` is either `group_window` or cropped further to a draw,
    // and then the mask values in `group_window` but outside of `window` are never looked at.
    let mut pix = Pixmap::new(window.width(), window.height());
    let mut resources = cached_res.take().unwrap_or_default();
    render_window(&renderer.ctx, &mut pix, window, &mut resources);

    let outside = outside_pixel(&pix, window, group_window, width, height);
    #[cfg(debug_assertions)]
    assert_window_matches(
        &renderer.ctx,
        &pix,
        window,
        group_window,
        outside,
        &mut resources,
    );
    let outside = outside.unwrap_or(PremulRgba8::from_u32(0));
    *cached_res = Some(resources);
    *cached_ctx = Some(ctx);

    let transfer_lut = mask.transfer_function().map(|transfer_function| {
        let mut lut: [u8; 256] = std::array::from_fn(|i| i as u8);
        transfer_function.apply_to(&mut lut);
        lut
    });

    Mask::from_pixmap_window(
        &pix,
        matches!(mask.mask_type(), MaskType::Alpha),
        (window.x0, window.y0),
        (width, height),
        outside,
        transfer_lut.as_ref(),
    )
}

/// Render the part of the scene that lies in `window` into `pix` (which has the size of `window`).
fn render_window(
    ctx: &vello_cpu::RenderContext,
    pix: &mut Pixmap,
    window: RectU16,
    resources: &mut vello_cpu::Resources,
) {
    ctx.render_with(
        pix,
        resources,
        vello_cpu::RasterizerSettings {
            offset: (-i32::from(window.x0), -i32::from(window.y0)),
            ..Default::default()
        },
    );
}

/// The pixels (clamped to the target) that can be touched when drawing something that is clipped
/// to `bbox`, with a one pixel margin so anti-aliased edges are always inside.
///
/// If the box lies completely outside of the target, a single pixel is returned instead of an
/// empty window. As nothing is drawn there, it is a pixel that is outside of the box.
fn pixel_window(bbox: Rect, width: u16, height: u16) -> RectU16 {
    let full = RectU16::new(0, 0, width, height);
    if !(bbox.x0.is_finite() && bbox.y0.is_finite() && bbox.x1.is_finite() && bbox.y1.is_finite()) {
        return full;
    }

    let clamp = |value: f64, max: u16| value.clamp(0.0, f64::from(max)) as u16;
    let window = RectU16::new(
        clamp(bbox.x0.floor() - 1.0, width),
        clamp(bbox.y0.floor() - 1.0, height),
        clamp(bbox.x1.ceil() + 1.0, width),
        clamp(bbox.y1.ceil() + 1.0, height),
    );

    if window.x0 < window.x1 && window.y0 < window.y1 {
        window
    } else {
        RectU16::new(0, 0, 1.min(width), 1.min(height))
    }
}

/// The color of the pixels outside of `group_window` (the window around the bounding box of the
/// mask group), sampled from `pix`, the render of `window`, which is `group_window` or a part of
/// it. `None` if it cannot be sampled, which is only the case if no pixel that can be drawn to is
/// both outside of `group_window` and next to `window`, so the value is never looked at.
///
/// A side of `group_window` that is not on the border of the target is a margin of at least one
/// pixel around the box, so the pixels along it are outside of the box. If a draw reaches beyond
/// such a side, the window cropped to the draw ends at that side too, so it has such pixels.
fn outside_pixel(
    pix: &Pixmap,
    window: RectU16,
    group_window: RectU16,
    width: u16,
    height: u16,
) -> Option<PremulRgba8> {
    let (last_x, last_y) = (window.width() - 1, window.height() - 1);
    let corner = if window == group_window && window.width() == 1 && window.height() == 1 {
        // The box lies outside of the target, see `pixel_window`.
        Some((0, 0))
    } else if window.x0 == group_window.x0 && group_window.x0 > 0
        || window.y0 == group_window.y0 && group_window.y0 > 0
    {
        Some((0, 0))
    } else if window.x1 == group_window.x1 && group_window.x1 < width {
        Some((last_x, 0))
    } else if window.y1 == group_window.y1 && group_window.y1 < height {
        Some((0, last_y))
    } else {
        None
    };

    corner.map(|(x, y)| pix.sample(x, y))
}

/// In debug builds, check the assumptions the window relies on by rendering the whole scene: the
/// pixels in `window` are the same as in a render of the whole scene, and if `outside` is given,
/// every pixel outside of `group_window` is that color.
#[cfg(debug_assertions)]
fn assert_window_matches(
    ctx: &vello_cpu::RenderContext,
    window_pix: &Pixmap,
    window: RectU16,
    group_window: RectU16,
    outside: Option<PremulRgba8>,
    resources: &mut vello_cpu::Resources,
) {
    let full = RectU16::new(0, 0, ctx.width(), ctx.height());
    let mut pix = Pixmap::new(full.width(), full.height());
    render_window(ctx, &mut pix, full, resources);
    let contains =
        |w: RectU16, x: u16, y: u16| (w.x0..w.x1).contains(&x) && (w.y0..w.y1).contains(&y);
    for y in 0..pix.height() {
        for x in 0..pix.width() {
            let expected = if contains(window, x, y) {
                window_pix.sample(x - window.x0, y - window.y0)
            } else if let Some(outside) = outside.filter(|_| !contains(group_window, x, y)) {
                outside
            } else {
                continue;
            };
            assert_eq!(
                pix.sample(x, y),
                expected,
                "soft mask window differs from the full render at ({x}, {y})"
            );
        }
    }
}

/// The pixels in both windows. If there are none, a single pixel of `outer` (the draw does not
/// touch any pixel of the mask group then, so its mask values do not matter).
fn intersect_window(outer: RectU16, inner: RectU16) -> RectU16 {
    let window = RectU16::new(
        outer.x0.max(inner.x0),
        outer.y0.max(inner.y0),
        outer.x1.min(inner.x1),
        outer.y1.min(inner.y1),
    );
    if window.x0 < window.x1 && window.y0 < window.y1 {
        window
    } else {
        RectU16::new(
            outer.x0,
            outer.y0,
            outer.x0 + outer.width().min(1),
            outer.y0 + outer.height().min(1),
        )
    }
}

fn contains_window(outer: RectU16, inner: RectU16) -> bool {
    outer.x0 <= inner.x0 && outer.y0 <= inner.y0 && inner.x1 <= outer.x1 && inner.y1 <= outer.y1
}
