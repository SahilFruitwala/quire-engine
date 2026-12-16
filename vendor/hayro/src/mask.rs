use crate::{GlobalState, Renderer, convert_blend_mode, derive_settings};
use hayro_interpret::{BlendMode, CacheKey, MaskType, SoftMask};
use kurbo::Rect;
use vello_cpu::color::PremulRgba8;
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::geometry::RectU16;
use vello_cpu::{Mask, Pixmap, RenderSettings};

impl Renderer<'_> {
    pub(super) fn apply_soft_mask(&mut self, mask: Option<&SoftMask<'_>>) {
        let settings = *self.ctx.render_settings();
        let global = self.global;
        let mask = mask.map(|m| {
            let width = self.ctx.width();
            let height = self.ctx.height();

            self.soft_mask_cache
                .entry(m.cache_key())
                .or_insert_with(|| draw_soft_mask(m, settings, width, height, global))
                .clone()
        });

        if let Some(mask) = mask {
            self.ctx.set_mask(mask);
        } else {
            self.ctx.reset_mask();
        }
    }

    pub(super) fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'_>>,
        blend_mode: BlendMode,
    ) {
        let settings = *self.ctx.render_settings();
        let global = self.global;
        self.layer_depth += 1;
        self.note_blend_mode(blend_mode);
        self.ctx.push_layer(
            None,
            Some(convert_blend_mode(blend_mode)),
            Some(opacity),
            // TODO: Deduplicate
            mask.map(|m| {
                let width = self.ctx.width();
                let height = self.ctx.height();

                self.soft_mask_cache
                    .entry(m.cache_key())
                    .or_insert_with(|| draw_soft_mask(&m, settings, width, height, global))
                    .clone()
            }),
            None,
        );
    }

    pub(super) fn pop_transparency_group(&mut self) {
        self.layer_depth -= 1;
        self.ctx.pop_layer();
    }
}

fn draw_soft_mask(
    mask: &SoftMask<'_>,
    settings: RenderSettings,
    width: u16,
    height: u16,
    global: &GlobalState,
) -> Mask {
    let mut ctx = vello_cpu::RenderContext::new_with(width, height, derive_settings(&settings));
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

    // Everything the mask group draws is clipped to its bounding box. Outside of it, every pixel
    // is either transparent or the background color. So only a window around the box is rendered
    // (the scene itself keeps its size and coordinates, only the part of it that is copied into
    // the pixmap is cropped) and converted to mask values. That is a lot cheaper than doing so for
    // the whole page, as the conversion costs more than rendering a simple mask.
    let window = pixel_window(mask.bounding_box(), width, height);
    let mut pix = Pixmap::new(window.width(), window.height());
    let mut resources = vello_cpu::Resources::default();
    render_window(&renderer.ctx, &mut pix, window, &mut resources);

    let outside = outside_pixel(&pix, window, width, height);
    #[cfg(debug_assertions)]
    assert_uniform_outside(&renderer.ctx, &pix, window, outside, &mut resources);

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

/// A pixel that is outside of the bounding box the window was derived from, if the window is
/// not the whole target.
///
/// A side of the window that is not on the border of the target is a margin of at least one pixel
/// around the box, so the pixels along it are outside of the box.
fn outside_pixel(pix: &Pixmap, window: RectU16, width: u16, height: u16) -> PremulRgba8 {
    let corner = if window.x0 > 0 || window.y0 > 0 || window.width() == 1 && window.height() == 1 {
        Some((0, 0))
    } else if window.x1 < width {
        Some((window.width() - 1, 0))
    } else if window.y1 < height {
        Some((0, window.height() - 1))
    } else {
        None
    };

    corner.map_or(PremulRgba8::from_u32(0), |(x, y)| pix.sample(x, y))
}

/// In debug builds, check the assumptions the window relies on by rendering the whole scene.
#[cfg(debug_assertions)]
fn assert_uniform_outside(
    ctx: &vello_cpu::RenderContext,
    window_pix: &Pixmap,
    window: RectU16,
    outside: PremulRgba8,
    resources: &mut vello_cpu::Resources,
) {
    let full = RectU16::new(0, 0, ctx.width(), ctx.height());
    let mut pix = Pixmap::new(full.width(), full.height());
    render_window(ctx, &mut pix, full, resources);
    for y in 0..pix.height() {
        for x in 0..pix.width() {
            let in_window =
                (window.x0..window.x1).contains(&x) && (window.y0..window.y1).contains(&y);
            let expected = if in_window {
                window_pix.sample(x - window.x0, y - window.y0)
            } else {
                outside
            };
            assert_eq!(
                pix.sample(x, y),
                expected,
                "soft mask window differs from the full render at ({x}, {y})"
            );
        }
    }
}
