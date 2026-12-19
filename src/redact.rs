//! True content-stripping PDF redaction: physically removes text glyphs, raster image samples
//! and vector paths intersecting redaction rectangles (page content streams and Form XObjects)
//! and paints opaque redaction boxes.
//!
//! * Text: glyph-level rewrite of `Tj`/`TJ`/`'`/`"` driven by a probe interpretation.
//! * Images (`redact_image`): each hit image XObject / inline image is decoded, the covered
//!   samples (and soft mask) are blanked, and the result is stored as a new Flate image; the
//!   page-local resource entry is repointed so other pages sharing the original are untouched.
//!   Undecodable images are dropped from the page instead.
//! * Vectors (`redact_vector`): a painted path that intersects a rect is removed whole (fill-only
//!   single rectangles are cut into the remaining fragments; near-page-sized background fills are
//!   kept). Clipping paths and `q`/`Q` balance are preserved.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::io::Write as IoWrite;

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_syntax::content::{Instruction, UntypedIter};
use hayro::hayro_interpret::hayro_syntax::object::{
    Array, Dict, Name, Object, ObjectIdentifier, Stream,
};
use hayro::hayro_interpret::hayro_syntax::page::{Page, Resources};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterSettings, SoftMask, interpret_page,
};
use hayro::kurbo::{Affine, BezPath, Point, Rect};

use crate::forms::{pdf_rect_to_upright, q_balance, q_wrap};
use crate::ops::{
    SaveOptions, finalize_single_doc, graft_page, read_metadata, upright_rect_to_pdf_box,
};
use crate::redact_image::{ImageEnv, image_hits_rects, redact_image_object};
use crate::redact_vector::{
    GsTracker, PendingPath, affine_from, is_page_background, is_path_construction, paint_kind,
};
use crate::text::{OutlineBoxCache, TextCache};
use crate::writer::{PdfBuilder, PdfObj};
use hayro::hayro_syntax::xref::XRef;

use crate::{Document, EngineError};

/// Redact rectangular regions (`[x, y, w, h]` in upright page points) on one or more pages.
///
/// Text-showing operations whose glyphs intersect any redaction box are stripped from the page
/// content stream (preserving non-redacted glyphs, vectors, and images), and opaque filled
/// rectangles in `color` (`[r, g, b]` in `0..=1`) are painted over each redacted region.
///
/// With [`RedactOptions::images`] the samples of raster images under a rect are blanked (or the
/// draw is dropped if the image cannot be decoded); with [`RedactOptions::vectors`] painted paths
/// and shadings intersecting a rect are removed.
pub fn redact_pages(
    doc: &Document,
    redactions: &[(usize, Vec<[f32; 4]>)],
    color: [f32; 3],
    opts: SaveOptions,
    ropts: RedactOptions,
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
        let uu = f64::from(crate::page_user_unit(&pages[*page_idx]));
        let entry = page_rects.entry(*page_idx).or_default();
        for &[x, y, w, h] in rects {
            if !x.is_finite()
                || !y.is_finite()
                || !w.is_finite()
                || !h.is_finite()
                || w <= 0.0
                || h <= 0.0
            {
                return Err(EngineError::InvalidArgument(
                    "redaction rect [x, y, w, h] must be finite with w > 0 and h > 0".to_string(),
                ));
            }
            entry.push(Rect::new(
                f64::from(x) / uu,
                f64::from(y) / uu,
                f64::from(x + w) / uu,
                f64::from(y + h) / uu,
            ));
        }
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());
    // One font/glyph cache for every redacted page, so a shared font is parsed once.
    let text_cache = TextCache::new();

    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if let Some(rects) = page_rects.get(&idx)
            && !rects.is_empty()
        {
            let cleaned_stream = rewrite_redacted_content(
                &mut builder,
                pid,
                page,
                rects,
                color,
                ropts,
                &mut id_map,
                &text_cache,
            );
            let stream_id = builder.add_flate_stream(Vec::new(), &cleaned_stream);
            if let Some(pobj) = builder.get_mut(pid) {
                pobj.dict_set(b"Contents", PdfObj::Ref(stream_id));
            }
            strip_redacted_annotations(&mut builder, pid, page, rects);
        }
        page_ids.push(pid);
    }

    let meta = read_metadata(pdf);
    finalize_single_doc(
        &mut builder,
        pdf,
        &page_ids,
        &mut id_map,
        &meta,
        None,
        None,
        opts,
    )
}

fn strip_redacted_annotations(
    builder: &mut PdfBuilder,
    page_id: u32,
    page: &Page<'_>,
    rects: &[Rect],
) {
    let Some(annots_arr) = builder
        .get(page_id)
        .and_then(|p| p.dict_get(b"Annots"))
        .and_then(|a| builder.resolve(a))
        .and_then(|a| a.as_array())
        .map(|a| a.to_vec())
    else {
        return;
    };

    let mut kept = Vec::with_capacity(annots_arr.len());
    for annot_ref in annots_arr {
        let overlaps = builder
            .resolve(&annot_ref)
            .and_then(|a| a.dict_get(b"Rect"))
            .and_then(|r| r.as_array())
            .and_then(|arr| {
                if arr.len() < 4 {
                    return None;
                }
                let pdf_r = hayro::hayro_syntax::object::Rect::new(
                    arr[0].as_f64()?,
                    arr[1].as_f64()?,
                    arr[2].as_f64()?,
                    arr[3].as_f64()?,
                );
                let [ux, uy, uw, uh] = pdf_rect_to_upright(pdf_r, page);
                let ur = Rect::new(
                    f64::from(ux),
                    f64::from(uy),
                    f64::from(ux + uw),
                    f64::from(uy + uh),
                );
                Some(rects.iter().any(|rr| rects_overlap(ur, *rr)))
            })
            .unwrap_or(false);
        if !overlaps {
            kept.push(annot_ref);
        }
    }

    if let Some(pobj) = builder.get_mut(page_id) {
        if kept.is_empty() {
            pobj.dict_remove(b"Annots");
        } else {
            pobj.dict_set(b"Annots", PdfObj::Array(kept));
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct GlyphHit {
    hit: bool,
    /// Estimated advance width in thousandths of text-space units (for `TJ` offset preservation).
    advance_1000: f64,
}

/// Probe which glyphs in each text-showing run on `page` intersect any redaction rect.
struct RedactProbe<'r> {
    rects: &'r [Rect],
    /// Shared across the pages of one redaction pass; memoizes per-glyph outline boxes.
    cache: &'r OutlineBoxCache,
    /// For each text-showing run in execution order: per-glyph hit & advance info.
    runs: Vec<Vec<GlyphHit>>,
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

        let mut glyph_hits = Vec::with_capacity(glyphs.len());
        for (idx, glyph) in glyphs.iter().enumerate() {
            let full = props.transform * glyph.transform();
            let local = match &**glyph {
                Glyph::Outline(g) => self
                    .cache
                    .outline_box(g)
                    .unwrap_or_else(|| Rect::new(0.0, -200.0, 280.0, 750.0)),
                Glyph::Type3(t3) => {
                    let adv = f64::from(t3.advance_width().unwrap_or(500.0)).max(1.0);
                    Rect::new(0.0, -200.0, adv, 800.0)
                }
            };
            let bbox = transform_bbox(full, local);
            let hit = self.rects.iter().any(|r| rects_overlap(bbox, *r));

            // Estimate glyph advance in thousandths of text space from the next glyph's origin.
            let advance_1000 = glyphs
                .get(idx + 1)
                .and_then(|next| {
                    let inv = full.inverse();
                    let next_origin = (props.transform * next.transform()) * Point::ORIGIN;
                    let local_next = inv * next_origin;
                    if local_next.x > 0.0 && local_next.x < 3000.0 {
                        Some(local_next.x)
                    } else {
                        None
                    }
                })
                .unwrap_or(local.x1.clamp(200.0, 1200.0));

            glyph_hits.push(GlyphHit { hit, advance_1000 });
        }
        self.runs.push(glyph_hits);
    }
}

/// Which redaction passes run besides the always-on text stripping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedactOptions {
    /// Blank the covered samples of raster images (or drop the draw if undecodable).
    pub images: bool,
    /// Drop painted vector paths / shadings that intersect a redaction rect.
    pub vectors: bool,
}

impl Default for RedactOptions {
    fn default() -> Self {
        Self {
            images: true,
            vectors: true,
        }
    }
}

type IdMap = HashMap<ObjectIdentifier, u32>;
/// `/XObject` entries to set plus names to delete.
type XObjectEdits = (Vec<(Vec<u8>, PdfObj)>, Vec<Vec<u8>>);

/// Shared state for one page rewrite.
struct RewriteCx<'r> {
    builder: &'r mut PdfBuilder,
    xref: &'r XRef,
    rects: &'r [Rect],
    opts: RedactOptions,
    color: [f32; 3],
    /// Page bounds in upright space (for background detection).
    page_bounds: Rect,
    runs: &'r [Vec<GlyphHit>],
    run_idx: usize,
    id_map: &'r mut IdMap,
    /// Image XObjects hit by a redaction rect -> every transform they are drawn with.
    image_draws: BTreeMap<ObjectIdentifier, Vec<Affine>>,
    /// Memoised outcome per hit image: `Some(new object id)` or `None` to drop the draw.
    image_plan: BTreeMap<ObjectIdentifier, Option<u32>>,
    /// Open marked-content sequences (`BMC`/`BDC` ... `EMC`), outermost first. Shared across
    /// Form XObjects because a span opened in a page covers what the forms it draws show.
    marked: Vec<MarkedSeq>,
    /// Counter for the names of rewritten `/Properties` entries.
    next_property: u32,
}

/// Marked-content keys whose values stand in for (or describe) the glyphs and images they
/// cover. Text extractors and screen readers prefer them to the glyphs themselves, so once
/// redaction removes content from a sequence they would still reveal what was removed.
const REPLACEMENT_TEXT_KEYS: [&[u8]; 3] = [b"ActualText", b"Alt", b"E"];

/// Where the properties of an open marked-content sequence come from.
enum MarkedProps {
    /// `BMC`, or `BDC` whose properties hold no replacement text. Nothing to scrub.
    Plain,
    /// `BDC` with an inline dictionary holding replacement text. Carries the whole `BDC`
    /// instruction rewritten without those keys.
    Inline(Vec<u8>),
    /// `BDC` naming a `/Resources /Properties` entry that holds replacement text.
    Named(Vec<u8>),
}

/// One open marked-content sequence.
struct MarkedSeq {
    props: MarkedProps,
    /// The tag operand as written, e.g. `/Span`.
    tag: Vec<u8>,
    /// Byte range of its `BDC` instruction in the output buffer of the stream that opened it.
    start: usize,
    end: usize,
    /// Content covered by the sequence was redacted.
    redacted: bool,
}

impl RewriteCx<'_> {
    /// Record that content inside every open marked-content sequence was redacted.
    fn mark_redacted(&mut self) {
        for seq in &mut self.marked {
            seq.redacted = true;
        }
    }
}

/// Pending edits to one `/Resources /XObject` dictionary.
#[derive(Default)]
struct XScope {
    set: Vec<(Vec<u8>, PdfObj)>,
    remove: HashSet<Vec<u8>>,
    /// Names whose `Do` was replaced by a rewritten copy.
    replaced: HashSet<Vec<u8>>,
    /// Names still drawn verbatim.
    kept: HashSet<Vec<u8>>,
    /// Scrubbed copies of `/Properties` entries, to add to the resources.
    props: Vec<(Vec<u8>, PdfObj)>,
    /// Original `/Properties` name -> name of its scrubbed copy.
    props_copy: HashMap<Vec<u8>, Vec<u8>>,
    /// `/Properties` names still used verbatim by a sequence that was not scrubbed.
    props_kept: HashSet<Vec<u8>>,
}

/// Pending edits to one `/Resources /Properties` dictionary: entries to add and names to delete.
type PropertyEdits = (Vec<(Vec<u8>, PdfObj)>, Vec<Vec<u8>>);

impl XScope {
    fn set(&mut self, name: Vec<u8>, obj: PdfObj) {
        self.set.retain(|(k, _)| *k != name);
        self.set.push((name, obj));
    }

    /// Entries to add and names to delete. Originals that were only ever drawn through a
    /// rewritten copy are deleted so the unredacted object is not left reachable.
    fn finish(self) -> (XObjectEdits, PropertyEdits) {
        let mut remove: Vec<Vec<u8>> = self.remove.into_iter().collect();
        remove.extend(self.replaced.difference(&self.kept).cloned());
        remove.sort();
        remove.dedup();
        // Likewise the unscrubbed original of a `/Properties` entry is deleted once nothing
        // draws through it any more, so its replacement text does not stay in the file.
        let mut prop_remove: Vec<Vec<u8>> = self
            .props_copy
            .into_keys()
            .filter(|name| !self.props_kept.contains(name))
            .collect();
        prop_remove.sort();
        ((self.set, remove), (self.props, prop_remove))
    }
}

fn apply_xobject_edits(
    builder: &PdfBuilder,
    resources: PdfObj,
    (set, remove): XObjectEdits,
    (props, props_remove): PropertyEdits,
) -> PdfObj {
    let mut res = match resources {
        PdfObj::Dict(d) => PdfObj::Dict(d),
        _ => PdfObj::Dict(Vec::new()),
    };
    if !set.is_empty() || !remove.is_empty() {
        let mut xobjs = res
            .dict_get(b"XObject")
            .and_then(|x| builder.resolve(x))
            .cloned()
            .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
        for name in &remove {
            xobjs.dict_remove(name);
        }
        for (k, v) in set {
            xobjs.dict_set(&k, v);
        }
        res.dict_set(b"XObject", xobjs);
    }
    if !props.is_empty() || !props_remove.is_empty() {
        let mut table = res
            .dict_get(b"Properties")
            .and_then(|x| builder.resolve(x))
            .cloned()
            .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
        for name in &props_remove {
            table.dict_remove(name);
        }
        for (k, v) in props {
            table.dict_set(&k, v);
        }
        res.dict_set(b"Properties", table);
    }
    res
}

pub(crate) fn numeric_operands(instr: &Instruction<'_, '_>) -> Vec<f64> {
    instr
        .operands()
        .filter_map(|o| match o {
            Object::Number(n) => Some(n.as_f64()),
            _ => None,
        })
        .collect()
}

pub(crate) fn first_name_operand(instr: &Instruction<'_, '_>) -> Option<Vec<u8>> {
    instr.operands().next().and_then(|o| match o {
        Object::Name(n) => Some(n.as_ref().to_vec()),
        _ => None,
    })
}

pub(crate) fn form_matrix(form: &Stream<'_>) -> Affine {
    form.dict()
        .get::<Array<'_>>(b"Matrix")
        .and_then(|a| affine_from(&a.iter::<f64>().collect::<Vec<_>>()))
        .unwrap_or(Affine::IDENTITY)
}

/// Pass 1: record the draw transforms of every image XObject that touches a redaction rect.
fn collect_image_draws<'a>(
    mut ops: UntypedIter<'a>,
    resources: &Resources<'a>,
    gs: &mut GsTracker,
    rects: &[Rect],
    draws: &mut BTreeMap<ObjectIdentifier, Vec<Affine>>,
    depth: usize,
) {
    while let Some(instr) = ops.next() {
        match instr.operator.as_ref() {
            b"q" => gs.save(),
            b"Q" => gs.restore(),
            b"cm" => {
                if let Some(m) = affine_from(&numeric_operands(&instr)) {
                    gs.concat(m);
                }
            }
            b"Do" => {
                let Some(name) = first_name_operand(&instr) else {
                    continue;
                };
                let Some(xs) = resources.x_objects.get::<Stream<'a>>(&name) else {
                    continue;
                };
                match xs.dict().get::<Name<'_>>(b"Subtype").as_deref() {
                    Some(b"Image") => {
                        if image_hits_rects(gs.ctm(), rects) {
                            draws.entry(xs.obj_id()).or_default().push(gs.ctm());
                        }
                    }
                    Some(b"Form") if depth < 16 => {
                        let Ok(decoded) = xs.decoded() else {
                            continue;
                        };
                        let child_resources = xs
                            .dict()
                            .get::<Dict<'a>>(b"Resources")
                            .map(Resources::new)
                            .unwrap_or_else(|| resources.clone());
                        let mut child_gs = GsTracker::new(gs.ctm() * form_matrix(&xs));
                        collect_image_draws(
                            UntypedIter::new(&decoded),
                            &child_resources,
                            &mut child_gs,
                            rects,
                            draws,
                            depth + 1,
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rewrite_redacted_content<'a>(
    builder: &mut PdfBuilder,
    page_id: u32,
    page: &'a Page<'a>,
    rects: &[Rect],
    color: [f32; 3],
    ropts: RedactOptions,
    id_map: &mut IdMap,
    text_cache: &TextCache<'a>,
) -> Vec<u8> {
    let (width, height) = page.render_dimensions();
    let target = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    let transform = page.initial_transform(true).to_kurbo();
    let settings = InterpreterSettings::default();
    let mut state = Context::new(
        transform,
        target,
        text_cache.interpreter(),
        page.xref(),
        settings,
    );
    let mut probe = RedactProbe {
        rects,
        cache: text_cache.glyphs(),
        runs: Vec::new(),
        last_fill_sig: None,
    };
    interpret_page(page, &mut state, &mut probe);

    let mut image_draws = BTreeMap::new();
    if ropts.images {
        collect_image_draws(
            page.operations(),
            page.resources(),
            &mut GsTracker::new(transform),
            rects,
            &mut image_draws,
            0,
        );
    }

    // Isolate original content so any leftover CTM/clip, even from unbalanced q/Q, does not
    // affect the overlay.
    let (opening, closing) = q_wrap(q_balance(page));
    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(&opening);
    let mut scope = XScope::default();
    {
        let mut cx = RewriteCx {
            builder: &mut *builder,
            xref: page.xref(),
            rects,
            opts: ropts,
            color,
            page_bounds: target,
            runs: &probe.runs,
            run_idx: 0,
            id_map: &mut *id_map,
            image_draws,
            image_plan: BTreeMap::new(),
            marked: Vec::new(),
            next_property: 0,
        };
        rewrite_ops_stream(
            &mut cx,
            page.operations(),
            page.resources(),
            &mut GsTracker::new(transform),
            &mut scope,
            &mut out,
            0,
        );
    }
    out.extend_from_slice(&closing);

    let (xobject_edits, prop_edits) = scope.finish();
    if !xobject_edits.0.is_empty()
        || !xobject_edits.1.is_empty()
        || !prop_edits.0.is_empty()
        || !prop_edits.1.is_empty()
    {
        let res_obj = builder
            .get(page_id)
            .and_then(|p| p.dict_get(b"Resources"))
            .and_then(|r| builder.resolve(r))
            .cloned()
            .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
        let res = apply_xobject_edits(builder, res_obj, xobject_edits, prop_edits);
        if let Some(pobj) = builder.get_mut(page_id) {
            pobj.dict_set(b"Resources", res);
        }
    }

    // Paint opaque redaction rectangles over the stripped regions.
    let cb = page.intersected_crop_box();
    let (base_w, base_h) = page.base_dimensions();
    let rot = page.rotation();
    let [r, g, b] = color;
    let mut overlay = format!("q\n{r:.3} {g:.3} {b:.3} rg\n");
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

/// Outcome of the image pass for one `Do`.
enum ImageAction {
    Keep,
    Replace(u32),
    Drop,
}

fn image_action(cx: &mut RewriteCx<'_>, xs: &Stream<'_>, resources: &Resources<'_>) -> ImageAction {
    let key = xs.obj_id();
    let Some(draws) = cx.image_draws.get(&key) else {
        return ImageAction::Keep;
    };
    let plan = match cx.image_plan.get(&key) {
        Some(p) => *p,
        None => {
            let mut env = ImageEnv {
                builder: &mut *cx.builder,
                xref: cx.xref,
                id_map: &mut *cx.id_map,
                resources,
            };
            let p = redact_image_object(&mut env, xs, false, draws, cx.rects, cx.color);
            cx.image_plan.insert(key, p);
            p
        }
    };
    plan.map_or(ImageAction::Drop, ImageAction::Replace)
}

/// Resolve a buffered path at its painting / clipping operator. Returns `true` if it was dropped.
fn resolve_path(
    cx: &RewriteCx<'_>,
    path: &mut PendingPath,
    op: &[u8],
    gs: &mut GsTracker,
    out: &mut Vec<u8>,
) -> bool {
    let bbox = path.bbox();
    let mut dropped = false;
    let mut hit_rects = Vec::new();
    if let Some((fill, stroke, close)) = paint_kind(op) {
        let hw = stroke.then(|| gs.stroke_half_width());
        hit_rects = path.hit_rects(cx.rects, fill, hw, close);
        dropped = !hit_rects.is_empty()
            && !(fill && path.only_rects() && is_page_background(bbox, cx.page_bounds, &hit_rects));
    }
    // A fill-only rectangle is re-emitted minus the covered area instead of vanishing.
    if dropped
        && path.clip.is_none()
        && let Some((true, false, _)) = paint_kind(op)
        && let Some(frags) = path.rect_fragments_outside(gs.ctm(), &hit_rects)
    {
        for [x, y, w, h] in frags {
            let _ = writeln!(out, "{x:.4} {y:.4} {w:.4} {h:.4} re\n{}", op_str(op));
        }
        path.clear();
        return true;
    }
    // A dropped path that also clips keeps its construction + clip, but paints nothing.
    if !dropped || path.clip.is_some() {
        out.extend_from_slice(&path.raw);
        match path.clip {
            Some(true) => out.extend_from_slice(b"W*\n"),
            Some(false) => out.extend_from_slice(b"W\n"),
            None => {}
        }
        if dropped {
            out.extend_from_slice(b"n\n");
        } else {
            out.extend_from_slice(op);
            out.push(b'\n');
        }
    }
    if path.clip.is_some() {
        gs.intersect_clip(bbox);
    }
    path.clear();
    dropped
}

fn op_str(op: &[u8]) -> &str {
    std::str::from_utf8(op).unwrap_or("f")
}

/// Emit a buffered path verbatim (used when an unexpected operator interrupts construction).
fn flush_path(path: &mut PendingPath, gs: &mut GsTracker, out: &mut Vec<u8>) {
    let bbox = path.bbox();
    out.extend_from_slice(&path.raw);
    match path.clip {
        Some(true) => out.extend_from_slice(b"W*\n"),
        Some(false) => out.extend_from_slice(b"W\n"),
        None => {}
    }
    if path.clip.is_some() {
        gs.intersect_clip(bbox);
    }
    path.clear();
}

fn write_inline_image(stream: &Stream<'_>, out: &mut Vec<u8>) {
    out.extend_from_slice(b"BI\n");
    let dict = stream.dict();
    for key in dict.keys() {
        let kb: &[u8] = key.as_ref();
        if let Some(val) = dict.get::<Object<'_>>(kb) {
            write_syntax_object(&Object::Name(key.clone()), out);
            out.push(b' ');
            write_syntax_object(&val, out);
            out.push(b'\n');
        }
    }
    out.extend_from_slice(b"ID\n");
    out.extend_from_slice(&stream.raw_data());
    out.extend_from_slice(b"\nEI\n");
}

fn rewrite_ops_stream<'a>(
    cx: &mut RewriteCx<'_>,
    mut ops: UntypedIter<'a>,
    resources: &Resources<'a>,
    gs: &mut GsTracker,
    scope: &mut XScope,
    out: &mut Vec<u8>,
    depth: usize,
) -> bool {
    let mut changed = false;
    let mut path = PendingPath::default();
    // Sequences below this index were opened by an enclosing stream.
    let marked_base = cx.marked.len();
    while let Some(instr) = ops.next() {
        let op = instr.operator.as_ref();

        if cx.opts.vectors {
            if is_path_construction(op) {
                path.push(op, &numeric_operands(&instr), gs.ctm());
                write_instruction(&instr, &mut path.raw);
                continue;
            }
            if !path.is_empty() {
                if matches!(op, b"W" | b"W*") {
                    path.clip = Some(op == b"W*");
                    continue;
                }
                if op == b"n" || paint_kind(op).is_some() {
                    if resolve_path(cx, &mut path, op, gs, out) {
                        changed = true;
                        cx.mark_redacted();
                    }
                    continue;
                }
                flush_path(&mut path, gs, out);
            }
            if op == b"sh" {
                let region = gs
                    .clip()
                    .map_or(cx.page_bounds, |c| c.intersect(cx.page_bounds));
                let hit: Vec<Rect> = cx
                    .rects
                    .iter()
                    .copied()
                    .filter(|r| rects_overlap(region, *r))
                    .collect();
                if !hit.is_empty() && !is_page_background(region, cx.page_bounds, &hit) {
                    changed = true;
                    cx.mark_redacted();
                    continue;
                }
            }
        }

        match op {
            b"q" => gs.save(),
            b"Q" => gs.restore(),
            b"cm" => {
                if let Some(m) = affine_from(&numeric_operands(&instr)) {
                    gs.concat(m);
                }
            }
            b"w" => {
                if let Some(&w) = numeric_operands(&instr).first() {
                    gs.set_line_width(w);
                }
            }
            _ => {}
        }

        if op == b"BI"
            && let Some(img) = instr.operands().find_map(|o| match o {
                Object::Stream(s) => Some(s.clone()),
                _ => None,
            })
        {
            if cx.opts.images && image_hits_rects(gs.ctm(), cx.rects) {
                changed = true;
                cx.mark_redacted();
                let mut env = ImageEnv {
                    builder: &mut *cx.builder,
                    xref: cx.xref,
                    id_map: &mut *cx.id_map,
                    resources,
                };
                if let Some(id) =
                    redact_image_object(&mut env, &img, true, &[gs.ctm()], cx.rects, cx.color)
                {
                    let name = format!("QRedI{id}").into_bytes();
                    out.push(b'/');
                    out.extend_from_slice(&name);
                    out.extend_from_slice(b" Do\n");
                    scope.set(name, PdfObj::Ref(id));
                }
            } else {
                write_inline_image(&img, out);
            }
            continue;
        }

        if op == b"Do"
            && let Some(name_bytes) = first_name_operand(&instr)
            && let Some(xs) = resources.x_objects.get::<Stream<'a>>(&name_bytes)
        {
            let subtype = xs.dict().get::<Name<'_>>(b"Subtype");
            if subtype.as_deref() == Some(b"Image") && cx.opts.images {
                match image_action(cx, &xs, resources) {
                    ImageAction::Keep => {
                        scope.kept.insert(name_bytes);
                    }
                    ImageAction::Replace(id) => {
                        cx.mark_redacted();
                        scope.set(name_bytes, PdfObj::Ref(id));
                        write_instruction(&instr, out);
                        changed = true;
                        continue;
                    }
                    ImageAction::Drop => {
                        cx.mark_redacted();
                        scope.remove.insert(name_bytes);
                        changed = true;
                        continue;
                    }
                }
            } else if subtype.as_deref() == Some(b"Form")
                && depth < 16
                && let Ok(decoded) = xs.decoded()
            {
                // Descend into Form XObjects in pre-order to stay in sync with `interpret_page`
                // and redact text, images and vectors living inside them too.
                let own_resources = xs.dict().get::<Dict<'a>>(b"Resources");
                let child_resources = own_resources
                    .clone()
                    .map(Resources::new)
                    .unwrap_or_else(|| resources.clone());
                let mut child_gs = GsTracker::new(gs.ctm() * form_matrix(&xs));
                let mut own_scope = XScope::default();
                let mut form_out = Vec::with_capacity(decoded.len());
                let form_changed = rewrite_ops_stream(
                    cx,
                    UntypedIter::new(&decoded),
                    &child_resources,
                    &mut child_gs,
                    // A form without /Resources draws through the parent's resources.
                    if own_resources.is_some() {
                        &mut own_scope
                    } else {
                        &mut *scope
                    },
                    &mut form_out,
                    depth + 1,
                );
                let (xobject_edits, prop_edits) = own_scope.finish();
                let resources_edited = !xobject_edits.0.is_empty()
                    || !xobject_edits.1.is_empty()
                    || !prop_edits.0.is_empty()
                    || !prop_edits.1.is_empty();
                if form_changed || resources_edited {
                    let mut form_dict =
                        match cx.builder.import_dict(cx.xref, xs.dict(), cx.id_map, false) {
                            PdfObj::Dict(d) => d,
                            _ => Vec::new(),
                        };
                    form_dict.retain(|(k, _)| {
                        !matches!(k.as_slice(), b"Length" | b"Filter" | b"DecodeParms")
                    });
                    if resources_edited {
                        let mut form_obj = PdfObj::Dict(form_dict);
                        let res = form_obj
                            .dict_get(b"Resources")
                            .and_then(|r| cx.builder.resolve(r))
                            .cloned()
                            .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
                        let res = apply_xobject_edits(cx.builder, res, xobject_edits, prop_edits);
                        form_obj.dict_set(b"Resources", res);
                        form_dict = match form_obj {
                            PdfObj::Dict(d) => d,
                            _ => Vec::new(),
                        };
                    }
                    let new_form_id = cx.builder.add_flate_stream(form_dict, &form_out);
                    let unique_name = format!("QRedF{new_form_id}").into_bytes();
                    out.push(b'/');
                    out.extend_from_slice(&unique_name);
                    out.extend_from_slice(b" Do\n");
                    scope.set(unique_name, PdfObj::Ref(new_form_id));
                    scope.replaced.insert(name_bytes);
                    changed = true;
                    continue;
                }
                scope.kept.insert(name_bytes);
            }
        }

        if matches!(op, b"BMC" | b"BDC" | b"EMC")
            && handle_marked_content(cx, &instr, op, marked_base, resources, scope, out)
        {
            continue;
        }

        let is_text_show = matches!(op, b"Tj" | b"TJ" | b"'" | b"\"");
        if is_text_show && instruction_has_text_bytes(&instr, op) {
            let hits = cx.runs.get(cx.run_idx).map(Vec::as_slice).unwrap_or(&[]);
            cx.run_idx += 1;
            let any_hit = hits.iter().any(|g| g.hit);
            if any_hit {
                changed = true;
                cx.mark_redacted();
                let all_hit = !hits.is_empty() && hits.iter().all(|g| g.hit);
                if all_hit {
                    if op == b"'" || op == b"\"" {
                        out.extend_from_slice(b"T*\n");
                    } else {
                        let total_adv: f64 = hits.iter().map(|g| g.advance_1000).sum();
                        if total_adv > 0.0 {
                            let _ = writeln!(out, "[{:.1}] TJ", -total_adv);
                        }
                    }
                    continue;
                }
                if rewrite_partial_text_instruction(&instr, op, hits, out) {
                    continue;
                }
                // Fallback for multi-byte CID fonts where byte boundaries don't match glyph count:
                // strip the whole run to guarantee redacted text is never leaked.
                if op == b"'" || op == b"\"" {
                    out.extend_from_slice(b"T*\n");
                }
                continue;
            }
        }
        write_instruction(&instr, out);
    }
    if !path.is_empty() {
        flush_path(&mut path, gs, out);
    }
    // Sequences a malformed stream left open end with the stream.
    cx.marked.truncate(marked_base);
    changed
}

/// `BMC`, `BDC` and `EMC`: track open marked-content sequences, and when one ends having had
/// content redacted, rewrite its `BDC` so the replacement text no longer reveals that content.
/// Returns `true` if `instr` was handled (and written).
fn handle_marked_content<'a>(
    cx: &mut RewriteCx<'_>,
    instr: &Instruction<'_, 'a>,
    op: &[u8],
    marked_base: usize,
    resources: &Resources<'a>,
    scope: &mut XScope,
    out: &mut Vec<u8>,
) -> bool {
    match op {
        b"BMC" | b"BDC" => {
            let start = out.len();
            write_instruction(instr, out);
            let mut tag = Vec::new();
            if let Some(first) = instr.operands().next() {
                write_syntax_object(first, &mut tag);
            }
            let props = if op == b"BDC" {
                match instr.operands().last() {
                    Some(Object::Dict(d)) if has_replacement_text(d) => {
                        let mut scrubbed = tag.clone();
                        scrubbed.push(b' ');
                        write_dict_without(d, &REPLACEMENT_TEXT_KEYS, &mut scrubbed);
                        scrubbed.extend_from_slice(b" BDC\n");
                        MarkedProps::Inline(scrubbed)
                    }
                    Some(Object::Name(n)) => {
                        let name: &[u8] = n.as_ref();
                        match resources.properties.get::<Dict<'_>>(name) {
                            Some(d) if has_replacement_text(&d) => {
                                MarkedProps::Named(name.to_vec())
                            }
                            _ => MarkedProps::Plain,
                        }
                    }
                    _ => MarkedProps::Plain,
                }
            } else {
                MarkedProps::Plain
            };
            cx.marked.push(MarkedSeq {
                props,
                tag,
                start,
                end: out.len(),
                redacted: false,
            });
            true
        }
        b"EMC" => {
            write_instruction(instr, out);
            if cx.marked.len() > marked_base
                && let Some(seq) = cx.marked.pop()
            {
                scrub_marked_sequence(cx, seq, resources, scope, out);
            }
            true
        }
        _ => false,
    }
}

fn has_replacement_text(dict: &Dict<'_>) -> bool {
    REPLACEMENT_TEXT_KEYS
        .iter()
        .any(|key| dict.contains_key(*key))
}

/// Rewrite the `BDC` of a finished sequence in `out` without its replacement text, if content
/// inside it was redacted. An inline dictionary is rewritten in place; a named `/Properties`
/// entry (possibly shared with sequences that were not redacted) is copied under a new name.
fn scrub_marked_sequence<'a>(
    cx: &mut RewriteCx<'_>,
    seq: MarkedSeq,
    resources: &Resources<'a>,
    scope: &mut XScope,
    out: &mut Vec<u8>,
) {
    let MarkedSeq {
        props,
        tag,
        start,
        end,
        redacted,
    } = seq;
    match props {
        MarkedProps::Plain => {}
        MarkedProps::Inline(scrubbed) => {
            if redacted {
                out.splice(start..end, scrubbed);
            }
        }
        MarkedProps::Named(name) if redacted => {
            let copy = match scope.props_copy.get(&name) {
                Some(copy) => copy.clone(),
                None => {
                    let mut table = match resources.properties.get::<Dict<'_>>(&name) {
                        Some(d) => cx.builder.import_dict(cx.xref, &d, cx.id_map, false),
                        None => PdfObj::Dict(Vec::new()),
                    };
                    for key in REPLACEMENT_TEXT_KEYS {
                        table.dict_remove(key);
                    }
                    let copy = format!("QRedP{}", cx.next_property).into_bytes();
                    cx.next_property += 1;
                    scope.props.push((copy.clone(), table));
                    scope.props_copy.insert(name.clone(), copy.clone());
                    copy
                }
            };
            let mut replacement = Vec::new();
            replacement.extend_from_slice(&tag);
            replacement.extend_from_slice(b" /");
            replacement.extend_from_slice(&copy);
            replacement.extend_from_slice(b" BDC\n");
            out.splice(start..end, replacement);
        }
        MarkedProps::Named(name) => {
            scope.props_kept.insert(name);
        }
    }
}

fn instruction_has_text_bytes(instr: &Instruction<'_, '_>, op: &[u8]) -> bool {
    match op {
        b"Tj" | b"'" | b"\"" => instr
            .operands()
            .any(|o| matches!(o, Object::String(s) if !s.as_bytes().is_empty())),
        b"TJ" => instr.operands().any(|o| match o {
            Object::Array(arr) => arr
                .iter::<Object<'_>>()
                .any(|item| matches!(item, Object::String(s) if !s.as_bytes().is_empty())),
            _ => false,
        }),
        _ => false,
    }
}

/// Rewrite a partially-redacted `Tj`/`TJ`/`'`/`"` instruction into a `TJ` array keeping only
/// non-hitting glyphs and replacing hitting glyphs with negative advance offsets.
/// Returns `true` if successfully rewritten, `false` if byte-to-glyph mapping is ambiguous.
fn rewrite_partial_text_instruction(
    instr: &Instruction<'_, '_>,
    op: &[u8],
    hits: &[GlyphHit],
    out: &mut Vec<u8>,
) -> bool {
    let operands: Vec<&Object<'_>> = instr.operands().collect();
    match op {
        b"Tj" | b"'" | b"\"" => {
            let Some(Object::String(s)) = operands.last().copied() else {
                return false;
            };
            let bytes = s.as_bytes();
            if bytes.len() != hits.len() {
                return false;
            }
            if op == b"\"" && operands.len() >= 3 {
                write_syntax_object(operands[0], out);
                out.extend_from_slice(b" Tw ");
                write_syntax_object(operands[1], out);
                out.extend_from_slice(b" Tc\nT*\n");
            } else if op == b"'" {
                out.extend_from_slice(b"T*\n");
            }
            out.push(b'[');
            emit_filtered_string_into_tj(bytes, hits, out);
            out.extend_from_slice(b"] TJ\n");
            true
        }
        b"TJ" => {
            let Some(Object::Array(arr)) = operands.last().copied() else {
                return false;
            };
            let items: Vec<Object<'_>> = arr.iter::<Object<'_>>().collect();
            let total_bytes: usize = items
                .iter()
                .filter_map(|o| match o {
                    Object::String(s) => Some(s.as_bytes().len()),
                    _ => None,
                })
                .sum();
            if total_bytes != hits.len() {
                return false;
            }
            out.push(b'[');
            let mut cursor = 0usize;
            for item in &items {
                match item {
                    Object::String(s) => {
                        let bytes = s.as_bytes();
                        let slice = &hits[cursor..cursor + bytes.len()];
                        cursor += bytes.len();
                        emit_filtered_string_into_tj(bytes, slice, out);
                    }
                    Object::Number(n) => {
                        out.push(b' ');
                        write_syntax_object(&Object::Number(*n), out);
                    }
                    _ => {}
                }
            }
            out.extend_from_slice(b"] TJ\n");
            true
        }
        _ => false,
    }
}

fn emit_filtered_string_into_tj(bytes: &[u8], hits: &[GlyphHit], out: &mut Vec<u8>) {
    let mut i = 0usize;
    while i < bytes.len() {
        if hits[i].hit {
            let mut gap = 0.0;
            while i < bytes.len() && hits[i].hit {
                gap += hits[i].advance_1000;
                i += 1;
            }
            if gap > 0.0 {
                let _ = write!(out, " {:.1}", -gap);
            }
        } else {
            let start = i;
            while i < bytes.len() && !hits[i].hit {
                i += 1;
            }
            out.push(b' ');
            write_raw_pdf_string(&bytes[start..i], out);
        }
    }
}

fn write_raw_pdf_string(bytes: &[u8], out: &mut Vec<u8>) {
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
            let _ = write!(out, "{b:02X}");
        }
        out.push(b'>');
    }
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
                if b <= 0x20
                    || b >= 0x7F
                    || matches!(
                        b,
                        b'#' | b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'%'
                    )
                {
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

/// Write `dict` as a direct dictionary, leaving out the entries named in `skip`.
fn write_dict_without(dict: &Dict<'_>, skip: &[&[u8]], out: &mut Vec<u8>) {
    out.extend_from_slice(b"<<");
    for key in dict.keys() {
        let kb: &[u8] = key.as_ref();
        if skip.contains(&kb) {
            continue;
        }
        if let Some(val) = dict.get::<Object<'_>>(kb) {
            out.extend_from_slice(b" ");
            write_syntax_object(&Object::Name(key.clone()), out);
            out.push(b' ');
            write_syntax_object(&val, out);
        }
    }
    out.extend_from_slice(b" >>");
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
