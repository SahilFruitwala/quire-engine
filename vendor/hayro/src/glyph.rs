use crate::direct::{composite_cached_glyph, tint_bytes};
use crate::glyph_cache::{GlyphBatch, MemoPlace};
use crate::{GlobalState, Renderer, convert_fill_rule};
use fearless_simd::{Simd, dispatch};
use hayro_interpret::font::{Glyph, GlyphRun, OutlineGlyph};
use hayro_interpret::hayro_cmap::WritingMode;
use hayro_interpret::{DrawMode, DrawProps, FillRule, Paint, StrokeProps};
use kurbo::{Affine, BezPath, Rect, Shape};
use std::rc::Rc;
use vello_cpu::color::{AlphaColor, Srgb};

const MIN_HINTING_PPEM: f64 = 4.0;
const MAX_HINTING_PPEM: f64 = 128.0;

impl Renderer<'_> {
    fn fill_glyph<'a>(
        &mut self,
        glyph: &Glyph<'a>,
        props: DrawProps<'a>,
        transform: Affine,
        hint: bool,
    ) {
        match glyph {
            Glyph::Outline(glyph) => {
                let id = glyph.identifier().glyph_key();
                let (outline, transform, _) =
                    fill_outline(self.global, glyph, id, props.transform * transform, hint);
                let props = DrawProps { transform, ..props };

                self.fill_path(outline.as_ref(), props, FillRule::NonZero);
            }
            Glyph::Type3(glyph) => {
                self.in_type3_glyph = true;
                glyph.interpret(self, props.transform, transform, &props.paint);
                self.in_type3_glyph = false;
            }
        }
    }

    fn stroke_glyph<'a>(
        &mut self,
        glyph: &Glyph<'a>,
        props: DrawProps<'a>,
        transform: Affine,
        stroke_props: &StrokeProps,
    ) {
        match glyph {
            Glyph::Outline(glyph) => {
                let outline = cached_outline(self.global, glyph, glyph.identifier().glyph_key());
                self.stroke_path(
                    &(transform * outline.as_ref().clone()),
                    props,
                    stroke_props,
                    true,
                );
            }
            Glyph::Type3(glyph) => {
                glyph.interpret(self, props.transform, transform, &props.paint);
            }
        }
    }

    // TODO: Also hint stroked and clipping text, which can be off from hinted fills.
    // TODO: Don't hint text that is filled with a pattern.
    fn hint(&self, glyph_run: &GlyphRun<'_, '_>) -> bool {
        self.global.hinting && glyph_run.writing_mode() == WritingMode::Horizontal
    }

    fn transformed_fill_outlines(
        &self,
        glyph_run: &GlyphRun<'_, '_>,
        transform: Affine,
    ) -> Vec<BezPath> {
        let inverse = transform.inverse();

        glyph_run
            .glyphs()
            .iter()
            .filter_map(|glyph| {
                let Glyph::Outline(outline) = &**glyph else {
                    return None;
                };

                let (path, glyph_transform, _) = fill_outline(
                    self.global,
                    outline,
                    outline.identifier().glyph_key(),
                    transform * glyph.transform(),
                    self.hint(glyph_run),
                );
                Some(inverse * glyph_transform * path.as_ref().clone())
            })
            .collect()
    }

    fn transformed_outlines(&self, glyph_run: &GlyphRun<'_, '_>) -> Vec<BezPath> {
        glyph_run
            .glyphs()
            .iter()
            .filter_map(|glyph| {
                let Glyph::Outline(outline) = &**glyph else {
                    return None;
                };

                let outline = cached_outline(self.global, outline, outline.identifier().glyph_key());
                Some(glyph.transform() * outline.as_ref().clone())
            })
            .collect()
    }

    fn outline_bbox(outlines: &[BezPath]) -> Rect {
        outlines
            .iter()
            .filter(|outline| !outline.elements().is_empty())
            .map(Shape::bounding_box)
            .reduce(|bbox, glyph_bbox| bbox.union(glyph_bbox))
            .unwrap_or(Rect::ZERO)
    }

    fn begin_fill_run(&mut self, props: &DrawProps<'_>, bbox: Rect) -> Option<BezPath> {
        self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
        self.apply_draw_props(props, None);

        let clip_path = self.set_paint(&props.paint, || bbox, false);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, FillRule::NonZero);
        }

        clip_path
    }

    fn begin_stroke_run(
        &mut self,
        props: &DrawProps<'_>,
        stroke_props: &StrokeProps,
        bbox: Rect,
    ) -> Option<BezPath> {
        self.apply_draw_props(props, None);
        self.set_stroke_properties(stroke_props, true);

        let clip_path = self.set_paint(&props.paint, || bbox, true);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, FillRule::NonZero);
        }

        clip_path
    }

    fn finish_run(&mut self, clip_path: Option<BezPath>) {
        if clip_path.is_some() {
            self.pop_clip();
        }
    }

    fn fill_outline_run(&mut self, glyph_run: &GlyphRun<'_, '_>, props: &DrawProps<'_>) {
        match &props.paint {
            Paint::Color(color) => {
                let color = color.to_rgba().to_rgba8();
                let color = AlphaColor::from_rgba8(color[0], color[1], color[2], color[3]);
                let hint = self.hint(glyph_run);
                let use_cache = self.global.glyph_caching
                    && self.global.aliasing_threshold.is_none()
                    && glyph_run.writing_mode() == WritingMode::Horizontal;
                let batching = use_cache && self.can_batch_glyphs(props, color);
                let (width, height) = (i32::from(self.ctx.width()), i32::from(self.ctx.height()));
                let mut batch = GlyphBatch::default();
                let clip_path = self.begin_fill_run(props, Rect::ZERO);
                // quire patch: where opaque glyphs may be composited into the target
                // directly, see `direct.rs`.
                let direct_ok = use_cache && self.can_direct_glyphs(props);
                let direct_bounds = if direct_ok && self.direct_available() {
                    self.clip_bounds()
                } else {
                    None
                };
                let glyphs = glyph_run.glyphs();
                let level = self.global.level;
                dispatch!(level, simd => self.fill_outline_run_inner(
                    simd,
                    glyphs,
                    props,
                    color,
                    hint,
                    use_cache,
                    batching,
                    direct_ok,
                    direct_bounds,
                    width,
                    height,
                    &mut batch,
                ));
                if !batch.is_empty() {
                    self.flush_glyphs(&mut batch, color);
                }
                self.finish_run(clip_path);
            }
            Paint::Pattern(_) => {
                let outlines = self.transformed_fill_outlines(glyph_run, props.transform);
                let clip_path = self.begin_fill_run(props, Self::outline_bbox(&outlines));
                for outline in &outlines {
                    self.ctx.fill_path(outline);
                }
                self.finish_run(clip_path);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn fill_outline_run_inner<S: Simd>(
        &mut self,
        simd: S,
        glyphs: &[hayro_interpret::font::PositionedGlyph<'_>],
        props: &DrawProps<'_>,
        color: AlphaColor<Srgb>,
        hint: bool,
        use_cache: bool,
        batching: bool,
        direct_ok: bool,
        direct_bounds: Option<(i32, i32, i32, i32)>,
        width: i32,
        height: i32,
        batch: &mut GlyphBatch,
    ) {
        let tint = tint_bytes(color);
        let mut i = 0;
        let mut direct_failed = false;

        while i < glyphs.len() {
            let Glyph::Outline(outline) = &*glyphs[i] else {
                i += 1;
                continue;
            };

            let id = outline.identifier().glyph_key();
            let full = props.transform * glyphs[i].transform();
            if !use_cache {
                let (path, transform, _) = fill_outline(self.global, outline, id, full, hint);
                self.ctx.set_paint(color);
                self.ctx.set_transform(transform);
                self.ctx.fill_path(path.as_ref());
                i += 1;
                continue;
            }

            let placement = self.global.memo_glyph_place(
                &mut self.glyph_memo,
                outline,
                id,
                full,
                hint,
            );

            match placement {
                MemoPlace::Empty => {
                    i += 1;
                }
                MemoPlace::Cached {
                    entry_idx,
                    subpixel,
                    x,
                    y,
                } => {
                    let cached = self.glyph_memo.cached(entry_idx, subpixel);
                    let gx = x + cached.x;
                    let gy = y + cached.y;
                    let gr = gx + cached.width();
                    let gb = gy + cached.height();

                    if (batching || direct_ok)
                        && (gr <= 0 || gb <= 0 || gx >= width || gy >= height)
                    {
                        i += 1;
                        continue;
                    }

                    if !direct_failed
                        && let Some(bounds) = direct_bounds
                        && gx >= bounds.0
                        && gy >= bounds.1
                        && gr <= bounds.2
                        && gb <= bounds.3
                    {
                        if !batch.is_empty() {
                            self.flush_glyphs(batch, color);
                        }
                        if self.ctx.has_layers() {
                            direct_failed = true;
                        } else if let Some(d) = self.direct.as_deref_mut() {
                            match d.prepare(self.ctx) {
                                Ok((data, tw, th)) => {
                                    let cached = self.glyph_memo.cached(entry_idx, subpixel);
                                    composite_cached_glyph(
                                        simd, data, tw, th, cached, gx, gy, tint, bounds,
                                    );
                                    let mut dirty = (gy, gb);
                                    i += 1;
                                    // Stay in the direct loop across consecutive direct glyphs.
                                    while i < glyphs.len() {
                                        let Glyph::Outline(outline) = &*glyphs[i] else {
                                            i += 1;
                                            continue;
                                        };
                                        let id = outline.identifier().glyph_key();
                                        let full = props.transform * glyphs[i].transform();
                                        match self.global.memo_glyph_place(
                                            &mut self.glyph_memo,
                                            outline,
                                            id,
                                            full,
                                            hint,
                                        ) {
                                            MemoPlace::Empty => {
                                                i += 1;
                                            }
                                            MemoPlace::Cached {
                                                entry_idx,
                                                subpixel,
                                                x,
                                                y,
                                            } => {
                                                let cached =
                                                    self.glyph_memo.cached(entry_idx, subpixel);
                                                let gx = x + cached.x;
                                                let gy = y + cached.y;
                                                let gr = gx + cached.width();
                                                let gb = gy + cached.height();
                                                if gr <= 0
                                                    || gb <= 0
                                                    || gx >= width
                                                    || gy >= height
                                                {
                                                    i += 1;
                                                    continue;
                                                }
                                                if gx >= bounds.0
                                                    && gy >= bounds.1
                                                    && gr <= bounds.2
                                                    && gb <= bounds.3
                                                {
                                                    composite_cached_glyph(
                                                        simd, data, tw, th, cached, gx, gy, tint,
                                                        bounds,
                                                    );
                                                    dirty.0 = dirty.0.min(gy);
                                                    dirty.1 = dirty.1.max(gb);
                                                    i += 1;
                                                } else {
                                                    break;
                                                }
                                            }
                                            MemoPlace::Uncached { .. } => {
                                                break;
                                            }
                                        }
                                    }
                                    if let Some(d) = self.direct.as_deref_mut() {
                                        d.mark_dirty(dirty.0, dirty.1);
                                    }
                                    continue;
                                }
                                Err(disabled) => {
                                    if disabled {
                                        self.direct_disabled = Some(true);
                                    }
                                    direct_failed = true;
                                }
                            }
                        } else {
                            direct_failed = true;
                        }
                    }

                    let placed = self.glyph_memo.placed(entry_idx, subpixel, x, y);
                    if !batching {
                        self.draw_glyph_coverage(
                            placed.cached_coverage(),
                            placed.x,
                            placed.y,
                            color,
                        );
                    } else {
                        if !batch.accepts(&placed) {
                            self.flush_glyphs(batch, color);
                        }
                        batch.push(placed);
                    }
                    i += 1;
                }
                MemoPlace::Uncached { path, transform } => {
                    if !batch.is_empty() {
                        self.flush_glyphs(batch, color);
                    }
                    self.ctx.set_paint(color);
                    self.ctx.set_transform(transform);
                    self.ctx.fill_path(path.as_ref());
                    i += 1;
                }
            }
        }
    }

    fn stroke_outline_run(
        &mut self,
        glyph_run: &GlyphRun<'_, '_>,
        props: &DrawProps<'_>,
        stroke_props: &StrokeProps,
    ) {
        match &props.paint {
            Paint::Color(_) => {
                let clip_path = self.begin_stroke_run(props, stroke_props, Rect::ZERO);
                for glyph in glyph_run.glyphs() {
                    let Glyph::Outline(outline) = &**glyph else {
                        continue;
                    };

                    let outline = cached_outline(self.global, outline, outline.identifier().glyph_key());
                    let outline = glyph.transform() * outline.as_ref().clone();
                    self.ctx.stroke_path(&outline);
                }
                self.finish_run(clip_path);
            }
            Paint::Pattern(_) => {
                let outlines = self.transformed_outlines(glyph_run);
                let clip_path =
                    self.begin_stroke_run(props, stroke_props, Self::outline_bbox(&outlines));
                for outline in &outlines {
                    self.ctx.stroke_path(outline);
                }
                self.finish_run(clip_path);
            }
        }
    }

    fn draw_glyphs_individually<'a>(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        let hint = self.hint(glyph_run);
        for glyph in glyph_run.glyphs() {
            let transform = glyph.transform();
            match draw_mode {
                DrawMode::Fill(_) => {
                    Self::fill_glyph(self, glyph, props.clone(), transform, hint);
                }
                DrawMode::Stroke(stroke) => {
                    Self::stroke_glyph(self, glyph, props.clone(), transform, stroke);
                }
                DrawMode::FillAndStroke(_, stroke) => {
                    Self::fill_glyph(self, glyph, props.clone(), transform, hint);
                    Self::stroke_glyph(self, glyph, props.clone(), transform, stroke);
                }
                DrawMode::Invisible => {}
            }
        }
    }

    pub(super) fn draw_glyph_run<'a>(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        let outlines_only = glyph_run
            .glyphs()
            .iter()
            .all(|glyph| matches!(&**glyph, Glyph::Outline(_)));

        if !outlines_only {
            self.draw_glyphs_individually(glyph_run, props, draw_mode);

            return;
        }

        match draw_mode {
            DrawMode::Fill(_) => self.fill_outline_run(glyph_run, &props),
            DrawMode::Stroke(stroke) => self.stroke_outline_run(glyph_run, &props, stroke),
            DrawMode::FillAndStroke(_, stroke) => {
                self.fill_outline_run(glyph_run, &props);
                self.stroke_outline_run(glyph_run, &props, stroke);
            }
            DrawMode::Invisible => {}
        }
    }
}

pub(crate) fn fill_outline(
    global: &GlobalState,
    glyph: &OutlineGlyph,
    id: u128,
    transform: Affine,
    hint: bool,
) -> (Rc<BezPath>, Affine, bool) {
    let [a, b, c, d, e, f] = transform.as_coeffs();
    let ppem = d.abs() * 1000.0;

    if hint && b == 0.0 && (MIN_HINTING_PPEM..=MAX_HINTING_PPEM).contains(&ppem) {
        let ppem = ppem as f32;

        if let Some(hinted) = cached_hinted_outline(global, glyph, id, ppem) {
            return (hinted, Affine::new([a, b, c, d, e, f.round()]), true);
        }
    }

    (cached_outline(global, glyph, id), transform, false)
}

fn cached_hinted_outline(
    global: &GlobalState,
    glyph: &OutlineGlyph,
    id: u128,
    ppem: f32,
) -> Option<Rc<BezPath>> {
    cached_path(global, id, ppem, || {
        glyph.hinted_outline(ppem, &global.hinting_cache)
    })
}

fn cached_outline(global: &GlobalState, glyph: &OutlineGlyph, id: u128) -> Rc<BezPath> {
    cached_path(global, id, 0.0, || Some(glyph.outline())).unwrap_or_default()
}

fn cached_path(
    global: &GlobalState,
    id: u128,
    ppem: f32,
    path: impl FnOnce() -> Option<BezPath>,
) -> Option<Rc<BezPath>> {
    let key = (id, ppem.to_bits());

    if let Some(path) = global.outline_cache.borrow().get(&key) {
        return path.clone();
    }

    let path = path().map(Rc::new);
    global.outline_cache.borrow_mut().insert(key, path.clone());
    path
}
