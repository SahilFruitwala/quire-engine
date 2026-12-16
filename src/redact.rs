//! True content-stripping PDF redaction: physically removes text glyphs intersecting
//! redaction rectangles from page content streams and paints opaque redaction boxes.

use std::collections::HashMap;
use std::fmt::Write;

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_syntax::content::Instruction;
use hayro::hayro_interpret::hayro_syntax::object::Object;
use hayro::hayro_interpret::hayro_syntax::page::Page;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::kurbo::{Affine, BezPath, Point, Rect, Shape};

use crate::ops::{
    SaveOptions, build_info_dict, graft_page, read_metadata, upright_rect_to_pdf_box,
};
use crate::writer::{PdfBuilder, PdfObj};
use crate::{Document, EngineError};

/// Redact rectangular regions (`[x, y, w, h]` in upright page points) on one or more pages.
///
/// Text-showing operations whose glyphs intersect any redaction box are stripped from the page
/// content stream (preserving non-redacted glyphs, vectors, and images), and opaque filled
/// rectangles in `color` (`[r, g, b]` in `0..=1`) are painted over each redacted region.
pub fn redact_pages(
    doc: &Document,
    redactions: &[(usize, Vec<[f32; 4]>)],
    color: [f32; 3],
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();

    let mut page_rects: HashMap<usize, Vec<Rect>> = HashMap::new();
    for (page_idx, rects) in redactions {
        if *page_idx >= pages.len() {
            return Err(EngineError::PageOutOfRange {
                page: *page_idx,
                count: pages.len(),
            });
        }
        let entry = page_rects.entry(*page_idx).or_default();
        for &[x, y, w, h] in rects {
            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
                return Err(EngineError::InvalidArgument(
                    "redaction rect [x, y, w, h] must be finite with w > 0 and h > 0".to_string(),
                ));
            }
            entry.push(Rect::new(
                f64::from(x),
                f64::from(y),
                f64::from(x + w),
                f64::from(y + h),
            ));
        }
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());

    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if let Some(rects) = page_rects.get(&idx)
            && !rects.is_empty()
        {
            let cleaned_stream = rewrite_redacted_content(page, rects, color);
            let stream_id = builder.add_flate_stream(Vec::new(), &cleaned_stream);
            if let Some(pobj) = builder.get_mut(pid) {
                pobj.dict_set(b"Contents", PdfObj::Ref(stream_id));
            }
        }
        page_ids.push(pid);
    }

    let pages_root = builder.build_page_tree(&page_ids);
    let catalog_id = builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ]));
    let info_id = build_info_dict(&mut builder, &read_metadata(pdf));
    builder.write_pdf(catalog_id, info_id, opts.compress)
}

/// Probe which glyph runs on `page` intersect any redaction rect.
struct RedactProbe<'r> {
    rects: &'r [Rect],
    /// For each text-showing run in execution order: `true` if any glyph intersects a redaction rect.
    run_hits: Vec<bool>,
    last_fill_sig: Option<(usize, i64, i64)>,
}

impl<'a> Device<'a> for RedactProbe<'_> {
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
            DrawMode::Fill(_) => self.last_fill_sig = Some(sig),
            DrawMode::Stroke(_) => {
                if self.last_fill_sig == Some(sig) {
                    self.last_fill_sig = None;
                    return;
                }
                self.last_fill_sig = None;
            }
            _ => self.last_fill_sig = None,
        }

        let mut hit = false;
        for glyph in glyphs {
            let full = props.transform * glyph.transform();
            let local = match &**glyph {
                Glyph::Outline(g) => {
                    let b = g.outline().bounding_box();
                    if b.width() > 0.0 || b.height() > 0.0 {
                        Rect::new(b.x0.min(0.0), b.y0.min(-200.0), b.x1.max(250.0), b.y1.max(850.0))
                    } else {
                        Rect::new(0.0, -200.0, 280.0, 750.0)
                    }
                }
                Glyph::Type3(t3) => {
                    let adv = f64::from(t3.advance_width().unwrap_or(500.0)).max(1.0);
                    Rect::new(0.0, -200.0, adv, 800.0)
                }
            };
            let bbox = transform_bbox(full, local);
            if self.rects.iter().any(|r| rects_overlap(bbox, *r)) {
                hit = true;
                break;
            }
        }
        self.run_hits.push(hit);
    }
}

fn rewrite_redacted_content<'a>(page: &'a Page<'a>, rects: &[Rect], color: [f32; 3]) -> Vec<u8> {
    let (width, height) = page.render_dimensions();
    let target = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    let transform = page.initial_transform(true).to_kurbo();
    let cache = InterpreterCache::new();
    let settings = InterpreterSettings::default();
    let mut state = Context::new(transform, target, &cache, page.xref(), settings);
    let mut probe = RedactProbe {
        rects,
        run_hits: Vec::new(),
        last_fill_sig: None,
    };
    interpret_page(page, &mut state, &mut probe);

    let mut out = Vec::new();
    let mut run_idx = 0usize;

    let mut ops = page.operations();
    while let Some(instr) = ops.next() {
        let op = instr.operator.as_ref();
        let is_text_show = matches!(op, b"Tj" | b"TJ" | b"'" | b"\"");
        if is_text_show {
            let should_strip = probe.run_hits.get(run_idx).copied().unwrap_or(false);
            run_idx += 1;
            if should_strip {
                // Preserve line-advance semantics for `'` and `"` without emitting text.
                if op == b"'" || op == b"\"" {
                    out.extend_from_slice(b"T*\n");
                }
                continue;
            }
        }
        write_instruction(&instr, &mut out);
    }

    // Paint opaque redaction rectangles over the stripped regions.
    let cb = page.intersected_crop_box();
    let (base_w, base_h) = page.base_dimensions();
    let rot = page.rotation();
    let [r, g, b] = color;
    let mut overlay = format!("\nq\n{r:.3} {g:.3} {b:.3} rg\n");
    for rect in rects {
        let pdf_box = upright_rect_to_pdf_box(
            [
                rect.x0 as f32,
                rect.y0 as f32,
                (rect.x1 - rect.x0) as f32,
                (rect.y1 - rect.y0) as f32,
            ],
            cb.x0,
            cb.y0,
            f64::from(base_w),
            f64::from(base_h),
            rot,
        );
        let _ = writeln!(
            overlay,
            "{:.2} {:.2} {:.2} {:.2} re f",
            pdf_box[0],
            pdf_box[1],
            (pdf_box[2] - pdf_box[0]).abs(),
            (pdf_box[3] - pdf_box[1]).abs()
        );
    }
    overlay.push_str("Q\n");
    out.extend_from_slice(overlay.as_bytes());
    out
}

fn write_instruction(instr: &Instruction<'_, '_>, out: &mut Vec<u8>) {
    for operand in instr.operands() {
        write_syntax_object(operand, out);
        out.push(b' ');
    }
    out.extend_from_slice(instr.operator.as_ref());
    out.push(b'\n');
}

fn write_syntax_object(obj: &Object<'_>, out: &mut Vec<u8>) {
    match obj {
        Object::Null(_) => out.extend_from_slice(b"null"),
        Object::Boolean(true) => out.extend_from_slice(b"true"),
        Object::Boolean(false) => out.extend_from_slice(b"false"),
        Object::Number(n) => {
            let f = n.as_f64();
            let i = n.as_i64();
            if f.fract() == 0.0 && (i as f64) == f {
                out.extend_from_slice(i.to_string().as_bytes());
            } else {
                let s = format!("{f:.4}");
                let trimmed = s.trim_end_matches('0').trim_end_matches('.');
                out.extend_from_slice(trimmed.as_bytes());
            }
        }
        Object::Name(n) => {
            out.push(b'/');
            for &b in n.as_ref() {
                if b <= 0x20 || b >= 0x7F || matches!(b, b'#' | b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'%') {
                    out.extend_from_slice(format!("#{b:02X}").as_bytes());
                } else {
                    out.push(b);
                }
            }
        }
        Object::String(s) => {
            let bytes = s.as_bytes();
            let printable = bytes
                .iter()
                .all(|&b| (0x20..=0x7E).contains(&b) || matches!(b, b'\n' | b'\r' | b'\t'));
            if printable {
                out.push(b'(');
                for &b in bytes {
                    match b {
                        b'(' | b')' | b'\\' => {
                            out.push(b'\\');
                            out.push(b);
                        }
                        b'\n' => out.extend_from_slice(b"\\n"),
                        b'\r' => out.extend_from_slice(b"\\r"),
                        b'\t' => out.extend_from_slice(b"\\t"),
                        _ => out.push(b),
                    }
                }
                out.push(b')');
            } else {
                out.push(b'<');
                for &b in bytes {
                    out.extend_from_slice(format!("{b:02X}").as_bytes());
                }
                out.push(b'>');
            }
        }
        Object::Array(arr) => {
            out.push(b'[');
            for (idx, item) in arr.iter::<Object<'_>>().enumerate() {
                if idx > 0 {
                    out.push(b' ');
                }
                write_syntax_object(&item, out);
            }
            out.push(b']');
        }
        Object::Dict(dict) => {
            out.extend_from_slice(b"<<");
            for key in dict.keys() {
                let kb: &[u8] = key.as_ref();
                if let Some(val) = dict.get::<Object<'_>>(kb) {
                    out.push(b' ');
                    out.push(b'/');
                    out.extend_from_slice(kb);
                    out.push(b' ');
                    write_syntax_object(&val, out);
                }
            }
            out.extend_from_slice(b" >>");
        }
        Object::Stream(_) => {}
    }
}

fn transform_bbox(t: Affine, r: Rect) -> Rect {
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

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x1 >= b.x0 && a.x0 <= b.x1 && a.y1 >= b.y0 && a.y0 <= b.y1
}
