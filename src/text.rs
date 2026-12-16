//! Positioned text extraction via `hayro-interpret`'s `Device` trait.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write;

use hayro::hayro_interpret::font::{Glyph, GlyphIdentifier, GlyphRun, OutlineGlyph};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::hayro_syntax::page::Page;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::kurbo::{Affine, BezPath, Point, Rect, Shape};

/// A positioned text span in upright page points (top-left origin, Y downward).
#[derive(Debug, Clone, PartialEq)]
pub struct TextItem {
    pub str: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// A positioned text span along with per-character bounding boxes in upright page points.
#[doc(hidden)]
pub struct PositionedTextItem {
    pub item: TextItem,
    pub char_boxes: Vec<Option<Rect>>,
}

/// State that is worth keeping across the pages of one extraction pass (search, redaction).
///
/// Holds hayro's parsed-font cache, so an embedded font is inflated and parsed once instead of
/// once per page, and a per-outline bounding-box cache, so each distinct glyph's outline is
/// walked once instead of once per occurrence. Create one per pass and drop it afterwards.
#[doc(hidden)]
#[derive(Default)]
pub struct TextCache<'a> {
    interpreter: InterpreterCache<'a>,
    glyphs: OutlineBoxCache,
}

impl<'a> TextCache<'a> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn interpreter(&self) -> &InterpreterCache<'a> {
        &self.interpreter
    }

    pub(crate) fn glyphs(&self) -> &OutlineBoxCache {
        &self.glyphs
    }
}

/// Clamped glyph-space box per distinct outline, keyed by hayro's outline identity (the font
/// program's 128-bit content hash plus the glyph id), so two different fonts cannot share an
/// entry. `None` marks an empty outline (whitespace).
#[derive(Default)]
pub(crate) struct OutlineBoxCache(RefCell<HashMap<GlyphIdentifier, Option<Rect>>>);

impl OutlineBoxCache {
    /// Glyph-space box of an outline, widened to the fixed ascent/descent/advance floor, or
    /// `None` if the outline is empty. Computed once per distinct glyph.
    pub(crate) fn outline_box(&self, glyph: &OutlineGlyph) -> Option<Rect> {
        let key = glyph.identifier();
        if let Some(hit) = self.0.borrow().get(&key) {
            return *hit;
        }
        let bbox = glyph.outline().bounding_box();
        let clamped = (bbox.width() > 0.0 || bbox.height() > 0.0).then(|| {
            Rect::new(
                bbox.x0.min(0.0),
                bbox.y0.min(-200.0),
                bbox.x1.max(250.0),
                bbox.y1.max(850.0),
            )
        });
        self.0.borrow_mut().insert(key, clamped);
        clamped
    }
}

/// Extract positioned text items from a single page.
pub fn extract_page_text<'a>(page: &'a Page<'a>) -> Vec<TextItem> {
    extract_page_text_with_boxes(page)
        .into_iter()
        .map(|p| p.item)
        .collect()
}

/// Extract positioned text items with per-character bounding boxes (scaled by `/UserUnit`).
#[doc(hidden)]
pub fn extract_page_text_with_boxes<'a>(page: &'a Page<'a>) -> Vec<PositionedTextItem> {
    extract_page_text_with_boxes_cached(page, &TextCache::new())
}

/// Like [`extract_page_text_with_boxes`], reusing `cache` so fonts and glyph boxes carry over
/// between pages. Output is identical to the uncached call.
#[doc(hidden)]
pub fn extract_page_text_with_boxes_cached<'a>(
    page: &'a Page<'a>,
    cache: &TextCache<'a>,
) -> Vec<PositionedTextItem> {
    let (width, height) = page.render_dimensions();
    let target = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    let transform = page.initial_transform(true).to_kurbo();
    let settings = InterpreterSettings::default();
    let mut state = Context::new(transform, target, &cache.interpreter, page.xref(), settings);
    let mut device = TextDevice::new(target, cache.glyphs());

    interpret_page(page, &mut state, &mut device);
    let mut items = device.finish();

    let uu = f64::from(crate::page_user_unit(page));
    if (uu - 1.0).abs() > f64::EPSILON {
        let uu_f32 = uu as f32;
        for entry in &mut items {
            entry.item.x *= uu_f32;
            entry.item.y *= uu_f32;
            entry.item.w *= uu_f32;
            entry.item.h *= uu_f32;
            for r in entry.char_boxes.iter_mut().flatten() {
                *r = Rect::new(r.x0 * uu, r.y0 * uu, r.x1 * uu, r.y1 * uu);
            }
        }
    }
    items
}

struct TextDevice<'c> {
    page_rect: Rect,
    cache: &'c OutlineBoxCache,
    items: Vec<PositionedTextItem>,
    current: Option<ActiveSpan>,
    /// Tracks the previous Fill run so FillStroke doesn't duplicate text.
    last_fill_sig: Option<(usize, i64, i64)>,
}

impl<'c> TextDevice<'c> {
    fn new(page_rect: Rect, cache: &'c OutlineBoxCache) -> Self {
        Self {
            page_rect,
            cache,
            items: Vec::new(),
            current: None,
            last_fill_sig: None,
        }
    }
}

struct ActiveSpan {
    text: String,
    char_boxes: Vec<Option<Rect>>,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    /// Unit vector along the text baseline in page space.
    dir_x: f64,
    dir_y: f64,
    /// End point (projected along the baseline) of the previous glyph.
    last_end_x: f64,
    last_end_y: f64,
    em_height: f64,
}

impl TextDevice<'_> {
    fn flush_current(&mut self) {
        if let Some(mut span) = self.current.take() {
            while span.text.ends_with(char::is_whitespace) {
                span.text.pop();
                span.char_boxes.pop();
            }
            if !span.text.is_empty() {
                self.items.push(PositionedTextItem {
                    item: TextItem {
                        str: span.text,
                        x: span.min_x as f32,
                        y: span.min_y as f32,
                        w: (span.max_x - span.min_x).max(0.0) as f32,
                        h: (span.max_y - span.min_y).max(0.0) as f32,
                    },
                    char_boxes: span.char_boxes,
                });
            }
        }
    }

    fn finish(mut self) -> Vec<PositionedTextItem> {
        self.flush_current();
        self.items
    }

    fn push_glyph(
        &mut self,
        unicode: &str,
        bbox: Rect,
        origin: Point,
        end: Point,
        dir: (f64, f64),
        em_height: f64,
    ) {
        if unicode.is_empty() {
            return;
        }

        let is_whitespace = unicode.chars().all(char::is_whitespace);

        if let Some(span) = self.current.as_mut() {
            let ref_em = span.em_height.max(em_height).max(4.0);
            let same_dir = (dir.0 * span.dir_x + dir.1 * span.dir_y) > 0.95;
            let dx = origin.x - span.last_end_x;
            let dy = origin.y - span.last_end_y;
            let along = dx * span.dir_x + dy * span.dir_y;
            let perp = (-dx * span.dir_y + dy * span.dir_x).abs();

            if same_dir && perp <= ref_em * 0.45 && along >= -ref_em * 0.4 && along <= ref_em * 0.85
            {
                if !is_whitespace
                    && along > ref_em * 0.2
                    && !span.text.ends_with(char::is_whitespace)
                {
                    span.text.push(' ');
                    span.char_boxes.push(None);
                }
                if is_whitespace {
                    if !span.text.ends_with(' ') {
                        span.text.push(' ');
                        span.char_boxes.push(Some(bbox));
                    }
                } else {
                    for ch in unicode.chars() {
                        span.text.push(ch);
                        span.char_boxes.push(Some(bbox));
                    }
                }
                span.min_x = span.min_x.min(bbox.x0);
                span.min_y = span.min_y.min(bbox.y0);
                span.max_x = span.max_x.max(bbox.x1);
                span.max_y = span.max_y.max(bbox.y1);
                span.last_end_x = end.x;
                span.last_end_y = end.y;
                return;
            }
        }

        self.flush_current();

        if is_whitespace {
            return;
        }

        let char_count = unicode.chars().count();
        self.current = Some(ActiveSpan {
            text: unicode.to_string(),
            char_boxes: vec![Some(bbox); char_count],
            min_x: bbox.x0,
            min_y: bbox.y0,
            max_x: bbox.x1,
            max_y: bbox.y1,
            dir_x: dir.0,
            dir_y: dir.1,
            last_end_x: end.x,
            last_end_y: end.y,
            em_height: em_height.max(4.0),
        });
    }
}

impl<'a> Device<'a> for TextDevice<'_> {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        let glyphs = glyph_run.glyphs();
        if glyphs.is_empty() {
            return;
        }

        let first_origin = (props.transform * glyphs[0].transform()) * Point::ORIGIN;
        let sig = (
            glyphs.len(),
            (first_origin.x * 100.0).round() as i64,
            (first_origin.y * 100.0).round() as i64,
        );

        match draw_mode {
            DrawMode::Fill(_) => {
                self.last_fill_sig = Some(sig);
            }
            DrawMode::Stroke(_) => {
                if self.last_fill_sig == Some(sig) {
                    self.last_fill_sig = None;
                    return;
                }
                self.last_fill_sig = None;
            }
            DrawMode::Invisible | DrawMode::FillAndStroke(_, _) => {
                self.last_fill_sig = None;
            }
        }

        let mut buf = String::new();
        for (idx, glyph) in glyphs.iter().enumerate() {
            buf.clear();
            if let Some(bf) = glyph.as_unicode() {
                bf_string_to_str(&bf, &mut buf);
            } else {
                let code = glyph.char_code();
                if (0x20..=0x7E).contains(&code)
                    && let Some(ch) = char::from_u32(code)
                {
                    buf.push(ch);
                }
            }

            if buf.is_empty() {
                continue;
            }

            let full_transform = props.transform * glyph.transform();
            let origin = full_transform * Point::ORIGIN;
            let x_axis = full_transform * Point::new(1000.0, 0.0) - origin;
            let x_len = x_axis.hypot();
            let dir = if x_len > 1e-6 {
                (x_axis.x / x_len, x_axis.y / x_len)
            } else {
                (1.0, 0.0)
            };
            let em_vec = full_transform * Point::new(0.0, 1000.0) - origin;
            let em_height = em_vec.hypot().max(1.0);

            let local_rect =
                glyph_local_rect(self.cache, glyph, glyphs.get(idx + 1), props.transform);
            let bbox = transform_rect_bbox(full_transform, local_rect);
            if !rects_intersect(bbox, self.page_rect) {
                continue;
            }
            let end = full_transform * Point::new(local_rect.x1, 0.0);

            self.push_glyph(&buf, bbox, origin, end, dir, em_height);
        }
    }
}

fn bf_string_to_str(bf: &BfString, out: &mut String) {
    match bf {
        BfString::Char(ch) => {
            if *ch != '\0' {
                out.push(*ch);
            }
        }
        BfString::String(s) => {
            for ch in s.chars() {
                if ch != '\0' {
                    out.push(ch);
                }
            }
        }
    }
}

fn glyph_local_rect(
    cache: &OutlineBoxCache,
    glyph: &hayro::hayro_interpret::font::PositionedGlyph<'_>,
    next_glyph: Option<&hayro::hayro_interpret::font::PositionedGlyph<'_>>,
    props_transform: Affine,
) -> Rect {
    match &**glyph {
        Glyph::Outline(outline_glyph) => {
            if let Some(rect) = cache.outline_box(outline_glyph) {
                rect
            } else {
                // Whitespace or empty outline: estimate advance from next glyph if available.
                let adv = next_glyph
                    .and_then(|next| {
                        let inv = (props_transform * glyph.transform()).inverse();
                        let next_origin = (props_transform * next.transform()) * Point::ORIGIN;
                        let local_next = inv * next_origin;
                        if local_next.x > 0.0 && local_next.x < 2000.0 {
                            Some(local_next.x)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(280.0);
                Rect::new(0.0, -200.0, adv, 750.0)
            }
        }
        Glyph::Type3(t3) => {
            let adv = f64::from(t3.advance_width().unwrap_or(500.0)).max(1.0);
            Rect::new(0.0, -200.0, adv, 800.0)
        }
    }
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.x1 >= b.x0 && a.x0 <= b.x1 && a.y1 >= b.y0 && a.y0 <= b.y1
}

fn transform_rect_bbox(t: Affine, r: Rect) -> Rect {
    let corners = [
        t * Point::new(r.x0, r.y0),
        t * Point::new(r.x1, r.y0),
        t * Point::new(r.x1, r.y1),
        t * Point::new(r.x0, r.y1),
    ];
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in corners {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    Rect::new(min_x, min_y, max_x, max_y)
}

/// Serialize `TextItem` slices to JSON without pulling `serde` into the WASM bundle.
pub fn text_items_to_json(items: &[TextItem]) -> String {
    let mut out = String::with_capacity(items.len() * 48 + 2);
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"str\":\"");
        write_json_escaped(&item.str, &mut out);
        let _ = write!(
            out,
            "\",\"x\":{:.2},\"y\":{:.2},\"w\":{:.2},\"h\":{:.2}}}",
            sanitize_f32(item.x),
            sanitize_f32(item.y),
            sanitize_f32(item.w),
            sanitize_f32(item.h),
        );
    }
    out.push(']');
    out
}

fn sanitize_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

pub(crate) fn write_json_escaped(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}
