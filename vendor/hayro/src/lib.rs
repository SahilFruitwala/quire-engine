/*!
A crate for rendering PDF files.

This crate allows you to render pages of a PDF file into bitmaps. It is supposed to be relatively
lightweight, since we do not have any dependencies on the GPU. All the rendering happens on the CPU.

The ultimate goal of this crate is to be a *feature-complete* and *performant* PDF rasterizer.
While there is still work to be done on both fronts, this crate is currently the most comprehensive and feature-complete
implementation of a PDF rasterizer in pure Rust. This claim is supported by the fact that we currently
include over 1500 PDF files in our regression test suite. The majority of those have been scraped
from the `pdf.js` and `PDFBOX` test suites and therefore represent a very large and diverse sample
of PDF files.

There are still some limitations, including lack of support for isolated and knockout
transparency groups as well as a range of smaller features. But you should be able to render the vast majority
of PDF files without too many issues.

## Safety
This crate forbids unsafe code via a crate-level attribute.

## Examples
For usage examples, see the [example](https://github.com/LaurenzV/hayro/tree/main/hayro/examples) in
the GitHub repository.

## Cargo features
This crate has two default features:
- `embed-fonts`: See the description of [`hayro-interpret`](https://docs.rs/hayro-interpret/latest/hayro_interpret/#cargo-features) for more information.
- `embed-cmaps`: See the description of [`hayro-interpret`](https://docs.rs/hayro-interpret/latest/hayro_interpret/#cargo-features) for more information.
*/

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use fearless_simd::Level;
use glyph_cache::{GlyphCache, GlyphMemo};
use hayro_interpret::Device;
use hayro_interpret::FillRule;
use hayro_interpret::InterpreterCache;
use hayro_interpret::InterpreterSettings;
use hayro_interpret::font::{GlyphRun, HintingCache};
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::util::{RectExt, TransformExt};
use hayro_interpret::{BlendMode, Context, DrawMode, DrawProps, ImageDrawProps, SoftMask};
use hayro_interpret::{ClipPath, interpret_page};
use kurbo::{Affine, BezPath, Rect};
use pic_scale::Scaler;
use rustc_hash::FxHashMap;
use std::cell::{OnceCell, RefCell};
use std::ops::RangeInclusive;
use std::rc::Rc;

pub use hayro_interpret;
pub use hayro_interpret::hayro_syntax;
pub use kurbo;
pub use vello_cpu;

use vello_cpu::color::palette::css::{TRANSPARENT, WHITE};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{Compose, Fill, Mix};
use vello_cpu::{Pixmap, RenderContext, peniko};

mod clip;
mod direct;
mod glyph;
mod glyph_cache;
mod image;
mod mask;
mod paint;
mod path;
mod tiling;

type OutlineCache = FxHashMap<(u128, u32), Option<Rc<BezPath>>>;

pub(crate) struct GlobalState {
    level: Level,
    outline_cache: Rc<RefCell<OutlineCache>>,
    glyph_cache: Rc<RefCell<GlyphCache>>,
    hinting_cache: HintingCache,
    glyph_memo: Rc<RefCell<GlyphMemo>>,
    scaler: OnceCell<Scaler>,
    force_image_interpolation: bool,
    aliasing_threshold: Option<u8>,
    hinting: bool,
    glyph_caching: bool,
}

impl GlobalState {
    pub(crate) fn new(cache: &RenderCache<'_>, settings: &RenderSettings) -> Self {
        Self {
            level: Level::new(),
            outline_cache: cache.outline_cache.clone(),
            glyph_cache: cache.glyph_cache.clone(),
            hinting_cache: cache.hinting_cache.clone(),
            glyph_memo: cache.glyph_memo.clone(),
            scaler: OnceCell::new(),
            force_image_interpolation: settings.force_image_interpolation,
            aliasing_threshold: settings.aliasing_threshold,
            hinting: settings.hinting,
            glyph_caching: settings.glyph_caching,
        }
    }

    #[inline]
    pub(crate) fn scaler(&self) -> &Scaler {
        self.scaler
            .get_or_init(|| Scaler::new(image::RESAMPLING_FUNCTION))
    }
}

pub(crate) struct Renderer<'r> {
    global: &'r GlobalState,
    pub(crate) ctx: &'r mut RenderContext,
    pub(crate) inside_pattern: bool,
    pub(crate) soft_mask_cache: FxHashMap<u128, mask::SoftMaskEntry>,
    pub(crate) in_type3_glyph: bool,
    /// Whether the target is known to be fully opaque outside of transparency groups.
    pub(crate) opaque_target: bool,
    /// The number of transparency groups that are currently open.
    pub(crate) layer_depth: u32,
    /// Whether something with a blend mode other than normal was drawn.
    pub(crate) blend_seen: bool,
    /// Whether the bitmaps of several glyphs were combined into one.
    pub(crate) batched_glyphs: bool,
    /// The glyphs drawn on this page so far.
    pub(crate) glyph_memo: GlyphMemo,
    /// The pixels each pushed clip covers completely, if known (quire patch).
    pub(crate) clips: Vec<direct::ClipRect>,
    /// Where glyphs are drawn directly, if anywhere (quire patch).
    pub(crate) direct: Option<&'r mut dyn direct::DirectOps>,
    /// `Some(false)` while glyphs may be drawn directly.
    pub(crate) direct_disabled: Option<bool>,
    /// Reusable render context and resources for soft masks on this page.
    pub(crate) mask_ctx: Option<RenderContext>,
    pub(crate) mask_resources: Option<vello_cpu::Resources>,
}

impl<'r> Renderer<'r> {
    pub(crate) fn new(ctx: &'r mut RenderContext, global: &'r GlobalState) -> Self {
        Self {
            global,
            ctx,
            inside_pattern: false,
            soft_mask_cache: FxHashMap::default(),
            in_type3_glyph: false,
            opaque_target: false,
            layer_depth: 0,
            blend_seen: false,
            batched_glyphs: false,
            glyph_memo: GlyphMemo::default(),
            clips: Vec::new(),
            direct: None,
            direct_disabled: None,
            mask_ctx: None,
            mask_resources: None,
        }
    }

    fn misses_target(&self, bbox: Rect) -> bool {
        let target = Rect::new(0.0, 0.0, self.ctx.width() as f64, self.ctx.height() as f64);
        !bbox.overlaps(target)
    }

    fn child_context(&self, width: u16, height: u16) -> RenderContext {
        let mut ctx =
            RenderContext::new_with(width, height, derive_settings(self.ctx.render_settings()));
        ctx.set_aliasing_threshold(self.global.aliasing_threshold);
        ctx
    }

    /// `bbox` is a user-space box that contains everything the draw can touch (anti-aliased edges
    /// aside), or `None` if that is not known. It only limits how much of a soft mask is computed.
    fn apply_draw_props(&mut self, props: &DrawProps<'_>, bbox: Option<Rect>) {
        self.ctx.set_transform(props.transform);
        let device_bbox = bbox.map(|bbox| props.transform.transform_rect_bbox(bbox));
        self.apply_soft_mask(props.soft_mask.as_ref(), device_bbox);
        self.note_blend_mode(props.blend_mode);
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode));
    }

    /// `device_bbox` contains everything the image draw can touch, see [`Self::apply_draw_props`].
    fn apply_image_props(&mut self, props: &ImageDrawProps<'_>, device_bbox: Option<Rect>) {
        self.ctx.set_transform(props.transform);
        self.apply_soft_mask(props.soft_mask.as_ref(), device_bbox);
        self.note_blend_mode(props.blend_mode);
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode));
    }

    /// Remember that the page uses a blend mode other than normal. vello_cpu then draws the whole
    /// page onto a transparent buffer first, so the target is not opaque after all and the glyphs
    /// that were combined (see [`Renderer::flush_glyphs`]) have to be drawn one by one instead.
    pub(crate) fn note_blend_mode(&mut self, blend_mode: BlendMode) {
        if !matches!(blend_mode, BlendMode::Normal) {
            self.blend_seen = true;
        }
    }
}

impl<'a, 'r> Device<'a> for Renderer<'r> {
    fn draw_image(&mut self, image: hayro_interpret::Image<'a, '_>, props: ImageDrawProps<'a>) {
        Self::draw_pdf_image(self, image, props);
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        Self::push_clip_path(self, clip_path);
    }

    fn push_clip_rect(&mut self, rect: &Rect) {
        Self::push_clip_rect(self, rect);
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        _: bool,
        _: bool,
    ) {
        Self::push_transparency_group(self, opacity, mask, blend_mode);
    }

    fn pop_clip(&mut self) {
        Self::pop_clip(self);
    }

    fn pop_transparency_group(&mut self) {
        Self::pop_transparency_group(self);
    }

    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        Self::draw_path(self, path, props, draw_mode);
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        Self::draw_rect(self, rect, props, draw_mode);
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        Self::draw_glyph_run(self, glyph_run, props, draw_mode);
    }
}

/// A cache shared across renders of pages from the same PDF.
// TODO: Allow clearing the cache.
#[derive(Default)]
pub struct RenderCache<'a> {
    pub(crate) interpreter_cache: InterpreterCache<'a>,
    pub(crate) outline_cache: Rc<RefCell<OutlineCache>>,
    pub(crate) glyph_cache: Rc<RefCell<GlyphCache>>,
    pub(crate) hinting_cache: HintingCache,
    pub(crate) glyph_memo: Rc<RefCell<GlyphMemo>>,
}

impl<'a> RenderCache<'a> {
    /// Create a new render cache.
    pub fn new() -> Self {
        Self {
            interpreter_cache: InterpreterCache::new(),
            outline_cache: Rc::new(RefCell::new(FxHashMap::default())),
            glyph_cache: Rc::new(RefCell::new(GlyphCache::default())),
            hinting_cache: HintingCache::new(),
            glyph_memo: Rc::new(RefCell::new(GlyphMemo::default())),
        }
    }
}

/// Settings for rendering a page.
#[derive(Clone, Copy)]
pub struct RenderSettings {
    /// Whether all images should forcibly be rendered with bilinear interpolation.
    pub force_image_interpolation: bool,
    /// Coverage threshold above which pixels are painted, or `None` for anti-aliasing.
    pub aliasing_threshold: Option<u8>,
    /// Whether text should be hinted.
    pub hinting: bool,
    /// Whether rasterized glyphs should be cached and reused.
    pub glyph_caching: bool,
    /// Whether the target the page is rendered onto is cleared to an opaque color before the page
    /// is drawn. [`render_into`] only knows what it is drawing, not what it is drawn onto, so
    /// optimizations that need an opaque target are only used when this is set. They are exact
    /// (the output does not change) as long as the page has no blend modes; if it does, the page is
    /// drawn a second time without them.
    pub opaque_target: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            force_image_interpolation: false,
            aliasing_threshold: None,
            hinting: true,
            glyph_caching: true,
            opaque_target: false,
        }
    }
}

/// Settings for the output pixmap.
#[derive(Clone, Copy)]
pub struct PixmapSettings {
    /// Horizontal scale factor.
    pub x_scale: f32,
    /// Vertical scale factor.
    pub y_scale: f32,
    /// Background color.
    pub bg_color: AlphaColor<Srgb>,
}

impl Default for PixmapSettings {
    fn default() -> Self {
        Self {
            x_scale: 1.0,
            y_scale: 1.0,
            bg_color: TRANSPARENT,
        }
    }
}

/// Render a page to a pixmap with the given settings.
pub fn render<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    pixmap_settings: &PixmapSettings,
) -> Pixmap {
    let (width, height) = page.render_dimensions();
    let mut ctx = RenderContext::new(
        (width * pixmap_settings.x_scale) as u16,
        (height * pixmap_settings.y_scale) as u16,
    );
    let transform = Affine::scale_non_uniform(
        pixmap_settings.x_scale as f64,
        pixmap_settings.y_scale as f64,
    ) * page.initial_transform(true).to_kurbo();
    render_into(
        page,
        cache,
        interpreter_settings,
        render_settings,
        &mut ctx,
        transform,
    );
    ctx.flush();

    let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pixmap,
        &mut vello_cpu::Resources::default(),
        vello_cpu::RasterizerSettings {
            target_init: vello_cpu::TargetInit::Clear(pixmap_settings.bg_color),
            ..Default::default()
        },
    );
    pixmap
}

/// Render a page into the given [`RenderContext`] with the given transform.
///
/// If [`RenderSettings::opaque_target`] is set, the context must not contain anything that was
/// drawn before: the page may be drawn a second time after the context has been reset.
pub fn render_into<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    ctx: &mut RenderContext,
    transform: Affine,
) {
    let redo = render_page(
        page,
        cache,
        interpreter_settings,
        render_settings,
        ctx,
        transform,
        render_settings.opaque_target,
    );

    if redo {
        // The page uses blend modes after all: draw it again without the shortcuts that are only
        // exact on an opaque target.
        ctx.reset();
        render_page(
            page,
            cache,
            interpreter_settings,
            render_settings,
            ctx,
            transform,
            false,
        );
    }
}

pub use direct::DirectTarget;

/// Render a page into `target` with the given transform, using `ctx` for the drawing (quire
/// patch).
///
/// The result is the same as [`render_into`] followed by rendering `ctx` into the target cleared
/// to `target.background`, but with [`RenderSettings::opaque_target`] set and an opaque
/// background, opaque black glyphs are composited into the target directly. The context must not
/// contain anything that was drawn before.
pub fn render_into_target<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    ctx: &mut RenderContext,
    transform: Affine,
    target: DirectTarget<'_>,
) {
    let use_direct = render_settings.opaque_target
        && target.background.components[3] == 1.0
        && ctx.can_clear_commands();
    let mut state = direct::DirectState::new(target);

    if !use_direct {
        render_into(
            page,
            cache,
            interpreter_settings,
            render_settings,
            ctx,
            transform,
        );
        state.render_fresh(ctx);
        return;
    }

    let redo = render_page_with(
        page,
        cache,
        interpreter_settings,
        render_settings,
        ctx,
        transform,
        true,
        Some(&mut state),
    );
    if redo {
        // Something was drawn with a blend mode after all: the shortcuts of an opaque target were
        // not exact. Draw the whole page again without them.
        ctx.reset();
        render_page(
            page,
            cache,
            interpreter_settings,
            render_settings,
            ctx,
            transform,
            false,
        );
        state.render_fresh(ctx);
    } else {
        state.finish(ctx);
    }
}

/// Draw the page, and return whether it has to be drawn again because the shortcuts of an opaque
/// target were used for something that turned out not to be drawn onto an opaque target.
fn render_page<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    ctx: &mut RenderContext,
    transform: Affine,
    opaque_target: bool,
) -> bool {
    render_page_with(
        page,
        cache,
        interpreter_settings,
        render_settings,
        ctx,
        transform,
        opaque_target,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_page_with<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    ctx: &mut RenderContext,
    transform: Affine,
    opaque_target: bool,
    direct: Option<&mut direct::DirectState<'_>>,
) -> bool {
    let target = Rect::new(0.0, 0.0, ctx.width() as f64, ctx.height() as f64);
    let mut state = Context::new(
        transform,
        target,
        &cache.interpreter_cache,
        page.xref(),
        interpreter_settings.clone(),
    );
    ctx.take_current_state();
    ctx.reset_mask();
    ctx.reset_filter_effect();
    ctx.set_aliasing_threshold(render_settings.aliasing_threshold);

    let global = GlobalState::new(cache, render_settings);
    let mut device = Renderer::new(ctx, &global);
    device.glyph_memo = core::mem::take(&mut *global.glyph_memo.borrow_mut());
    device.opaque_target = opaque_target;
    if let Some(direct) = direct {
        device.direct = Some(direct);
        device.direct_disabled = Some(false);
    }
    let crop_box = page.intersected_crop_box().to_kurbo();
    let [a, b, c, d, _, _] = transform.as_coeffs();
    let axis_aligned = (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0);
    let mapped_crop_box = transform
        .transform_rect_bbox(crop_box)
        .inflate(1.0 / 256.0, 1.0 / 256.0);
    let clip_crop_box = !axis_aligned || !mapped_crop_box.contains_rect(target);

    if clip_crop_box {
        device.ctx.set_transform(transform);
        device.ctx.push_clip_rect(&crop_box);
        device.track_clip(direct::transformed_rect(crop_box, transform));
    }

    interpret_page(page, &mut state, &mut device);

    if clip_crop_box {
        device.pop_clip();
    }

    let used = device.direct.as_deref_mut().is_some_and(|d| d.flags().used);
    let redo = (device.batched_glyphs || used) && device.blend_seen;
    *global.glyph_memo.borrow_mut() = device.glyph_memo;
    redo
}

#[doc(hidden)]
pub fn render_pdf(
    pdf: &Pdf,
    scale: f32,
    settings: InterpreterSettings,
    render_settings: &RenderSettings,
    range: Option<RangeInclusive<usize>>,
) -> Option<Vec<Pixmap>> {
    let cache = RenderCache::new();
    let rendered = pdf
        .pages()
        .iter()
        .enumerate()
        .flat_map(|(idx, page)| {
            if range.clone().is_some_and(|range| !range.contains(&idx)) {
                return None;
            }

            let pixmap = render(
                page,
                &cache,
                &settings,
                render_settings,
                &PixmapSettings {
                    x_scale: scale,
                    y_scale: scale,
                    bg_color: WHITE,
                },
            );

            Some(pixmap)
        })
        .collect();

    Some(rendered)
}

pub(crate) fn derive_settings(settings: &vello_cpu::RenderSettings) -> vello_cpu::RenderSettings {
    vello_cpu::RenderSettings {
        num_threads: 0,
        ..*settings
    }
}

fn convert_fill_rule(fill_rule: FillRule) -> Fill {
    match fill_rule {
        FillRule::NonZero => Fill::NonZero,
        FillRule::EvenOdd => Fill::EvenOdd,
    }
}

fn convert_blend_mode(blend_mode: BlendMode) -> peniko::BlendMode {
    let mix = match blend_mode {
        BlendMode::Normal => Mix::Normal,
        BlendMode::Multiply => Mix::Multiply,
        BlendMode::Screen => Mix::Screen,
        BlendMode::Overlay => Mix::Overlay,
        BlendMode::Darken => Mix::Darken,
        BlendMode::Lighten => Mix::Lighten,
        BlendMode::ColorDodge => Mix::ColorDodge,
        BlendMode::ColorBurn => Mix::ColorBurn,
        BlendMode::HardLight => Mix::HardLight,
        BlendMode::SoftLight => Mix::SoftLight,
        BlendMode::Difference => Mix::Difference,
        BlendMode::Exclusion => Mix::Exclusion,
        BlendMode::Hue => Mix::Hue,
        BlendMode::Saturation => Mix::Saturation,
        BlendMode::Color => Mix::Color,
        BlendMode::Luminosity => Mix::Luminosity,
    };

    peniko::BlendMode::new(mix, Compose::SrcOver)
}
