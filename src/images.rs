//! Lossy image optimisation on save: downsample images drawn at more than `max_dpi`, re-encode
//! them as JPEG (optionally picking the lowest quality that keeps a target SSIM), convert them
//! to gray, or turn scanned two-tone pages into 1-bit Flate.
//!
//! The pass runs on the [`PdfBuilder`] after a document's pages have been grafted into it:
//! images are keyed by their source object id, so an image shared by several pages (or several
//! Form XObjects) is re-encoded exactly once and every reference keeps pointing at it. Only
//! images whose placed size is known (found by walking the page content streams, Form XObjects
//! and annotation appearances with the current transformation matrix) are touched, and a result
//! is only used when it is smaller than the original bytes.
//!
//! Left alone: stencil masks and 1-bit images, colour-key masked images, images with a `/Matte`
//! soft mask, JPX images with alpha, images with a non-default `/Decode`, unsupported colour
//! spaces (Lab, Pattern, DeviceN with more than one tint) and anything below
//! [`MIN_DIMENSION_AREA`] pixels or [`MIN_BYTES`] bytes. Indexed images keep their palette: they
//! are re-deflated (or given a gray palette with [`ImageOptions::grayscale`]) but never turned
//! into JPEG.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use hayro::hayro_syntax::Filter;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::content::UntypedIter;
use hayro::hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Stream};
use hayro::hayro_syntax::page::Resources;
use hayro::kurbo::Affine;

use crate::redact::{first_name_operand, form_matrix, numeric_operands};
use crate::redact_image::{
    Cs, DecodedImage, MAX_IMAGE_SAMPLES, components_to_rgb, decode_colour_image, get_decode,
    get_u32,
};
use crate::redact_vector::{GsTracker, affine_from};
use crate::writer::{PdfBuilder, PdfObj};

/// Options for lossy image recompression on save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageOptions {
    /// JPEG quality, 1-100 (with `min_ssim`, the highest quality that may be used).
    pub quality: u8,
    /// Downsample images placed at more than this many pixels per inch. `None` keeps every
    /// image's pixel size.
    pub max_dpi: Option<u32>,
    /// Convert colour images to DeviceGray.
    pub grayscale: bool,
    /// Store essentially two-tone gray/RGB images (scanned text and line art) as 1-bit Flate at
    /// no more than this resolution (pixels per inch on the page). `None` disables the test.
    pub bilevel: Option<u32>,
    /// Pick each JPEG's quality by similarity: the lowest quality from `min_quality` up to
    /// `quality` whose mean 8x8 luma SSIM against the (resampled) source is at least this, in
    /// thousandths (955 means 0.955). `None` encodes every image at `quality`.
    pub min_ssim: Option<u16>,
    /// The lowest quality the `min_ssim` search may pick, 1-100.
    pub min_quality: u8,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            quality: 75,
            max_dpi: Some(150),
            grayscale: false,
            bilevel: None,
            min_ssim: None,
            min_quality: 30,
        }
    }
}

/// Images with fewer pixels than this (64 x 64) are not worth recompressing.
pub const MIN_DIMENSION_AREA: usize = 64 * 64;
/// Images whose stream is smaller than this are not worth recompressing.
pub const MIN_BYTES: usize = 4096;
/// Downsample only when the image is at least this much sharper than `max_dpi`.
const RESAMPLE_ABOVE: f64 = 1.25;
/// A same-size JPEG re-encode of a JPEG must save at least this fraction, or it is kept.
const MIN_JPEG_SAVING: f64 = 0.10;
/// Flate images that compress better than this ratio are line art or flat colour, where JPEG
/// artefacts show; they are kept.
const MIN_FLATE_RATIO: f64 = 0.15;
/// Form XObject nesting followed when looking for placements.
const MAX_FORM_DEPTH: usize = 12;
/// Form XObject visits allowed per page, to bound adversarial nesting.
const MAX_FORM_VISITS: usize = 10_000;
/// The largest width or height JPEG can represent.
const MAX_JPEG_DIM: usize = 65_535;
/// Images drawn at less than this resolution are never made 1-bit.
const MIN_SCAN_DPI: f64 = 200.0;
/// SSIM bisection stops when the quality range is this narrow.
const SSIM_STEP: u8 = 3;

// ---------------------------------------------------------------------------------------------
// Placement discovery
// ---------------------------------------------------------------------------------------------

/// Largest size (in points) an image is drawn at, over all its uses.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Placement {
    w: f64,
    h: f64,
}

#[derive(Default)]
struct PlacementWalker {
    places: BTreeMap<ObjectIdentifier, Placement>,
    visits: usize,
}

impl PlacementWalker {
    fn record(&mut self, id: ObjectIdentifier, ctm: Affine) {
        let [a, b, c, d, ..] = ctm.as_coeffs();
        let (w, h) = (a.hypot(b), c.hypot(d));
        if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
            return;
        }
        let e = self.places.entry(id).or_default();
        e.w = e.w.max(w);
        e.h = e.h.max(h);
    }

    fn walk<'a>(
        &mut self,
        mut ops: UntypedIter<'a>,
        resources: &Resources<'a>,
        ctm: Affine,
        depth: usize,
    ) {
        let mut gs = GsTracker::new(ctm);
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
                        Some(b"Image") => self.record(xs.obj_id(), gs.ctm()),
                        Some(b"Form") => self.walk_form(&xs, resources, gs.ctm(), depth),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// Walk a Form XObject drawn with `ctm` (before the form's own `/Matrix`).
    fn walk_form<'a>(
        &mut self,
        form: &Stream<'a>,
        parent: &Resources<'a>,
        ctm: Affine,
        depth: usize,
    ) {
        if depth >= MAX_FORM_DEPTH || self.visits >= MAX_FORM_VISITS {
            return;
        }
        self.visits += 1;
        let Ok(decoded) = form.decoded() else {
            return;
        };
        let resources = form
            .dict()
            .get::<Dict<'a>>(b"Resources")
            .map(Resources::new)
            .unwrap_or_else(|| parent.clone());
        self.walk(
            UntypedIter::new(&decoded),
            &resources,
            ctm * form_matrix(form),
            depth + 1,
        );
    }

    /// Walk the normal appearance of an annotation, scaled from its `/BBox` onto its `/Rect`.
    fn walk_annotation<'a>(&mut self, annot: &Dict<'a>, parent: &Resources<'a>) {
        let Some(ap) = annot.get::<Dict<'a>>(b"AP") else {
            return;
        };
        let form = match ap.get::<Stream<'a>>(b"N") {
            Some(s) => s,
            None => {
                let Some(states) = ap.get::<Dict<'a>>(b"N") else {
                    return;
                };
                let Some(state) = annot.get::<Name<'_>>(b"AS") else {
                    return;
                };
                let Some(s) = states.get::<Stream<'a>>(state.as_ref()) else {
                    return;
                };
                s
            }
        };
        let nums = |d: &Dict<'a>, key: &[u8]| -> Option<[f64; 4]> {
            let v: Vec<f64> = d.get::<Array<'_>>(key)?.iter::<f64>().collect();
            Some([*v.first()?, *v.get(1)?, *v.get(2)?, *v.get(3)?])
        };
        let (Some(rect), Some(bbox)) = (nums(annot, b"Rect"), nums(form.dict(), b"BBox")) else {
            return;
        };
        let (rw, rh) = ((rect[2] - rect[0]).abs(), (rect[3] - rect[1]).abs());
        let (bw, bh) = ((bbox[2] - bbox[0]).abs(), (bbox[3] - bbox[1]).abs());
        if bw < 1e-6 || bh < 1e-6 {
            return;
        }
        let ctm = Affine::scale_non_uniform(rw / bw, rh / bh);
        self.walk_form(&form, parent, ctm, 0);
    }
}

fn collect_placements(pdf: &Pdf) -> BTreeMap<ObjectIdentifier, Placement> {
    let mut walker = PlacementWalker::default();
    for page in pdf.pages().iter() {
        walker.visits = 0;
        walker.walk(page.operations(), page.resources(), Affine::IDENTITY, 0);
        if let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") {
            for annot in annots.iter::<Dict<'_>>() {
                walker.walk_annotation(&annot, page.resources());
            }
        }
    }
    walker.places
}

// ---------------------------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------------------------

/// Re-encoded stream data.
struct Encoded {
    data: Vec<u8>,
    jpeg: bool,
    w: usize,
    h: usize,
    bpc: u8,
}

/// What to change about one image object.
struct Recoded {
    /// New stream data, or `None` to keep the existing bytes (dictionary edits only).
    data: Option<Encoded>,
    /// Replacement `/ColorSpace`, or `None` to keep it.
    cs: Option<PdfObj>,
}

/// Recompress the placed images of `pdf` inside `builder`. `id_map` maps source object ids to the
/// builder ids they were imported as; images that were not imported are skipped.
pub(crate) fn optimize_images(
    builder: &mut PdfBuilder,
    pdf: &Pdf,
    id_map: &HashMap<ObjectIdentifier, u32>,
    opts: &ImageOptions,
) {
    let places = collect_placements(pdf);
    let xref = pdf.xref();
    let mut done_masks: HashSet<u32> = HashSet::new();
    for (oid, place) in places {
        let Some(&dst) = id_map.get(&oid) else {
            continue;
        };
        let Some(stream) = xref.get::<Stream<'_>>(oid) else {
            continue;
        };
        if stream.dict().get::<Name<'_>>(b"Subtype").as_deref() != Some(b"Image") {
            continue;
        }
        let Some(rec) = recompress(&stream, place, opts) else {
            continue;
        };
        let resized = rec.data.as_ref().map(|e| (e.w, e.h)).filter(|&(w, h)| {
            let dict = stream.dict();
            get_u32(dict, b"Width", b"W").is_some_and(|ow| ow as usize != w)
                || get_u32(dict, b"Height", b"H").is_some_and(|oh| oh as usize != h)
        });
        apply(builder, dst, rec);
        if let Some((tw, th)) = resized {
            shrink_soft_mask(builder, dst, &stream, tw, th, &mut done_masks);
        }
    }
}

fn apply(builder: &mut PdfBuilder, dst: u32, rec: Recoded) {
    let Some(obj @ PdfObj::Stream { .. }) = builder.get_mut(dst) else {
        return;
    };
    if let Some(cs) = rec.cs {
        obj.dict_set(b"ColorSpace", cs);
    }
    let Some(enc) = rec.data else {
        return;
    };
    for key in [&b"DecodeParms"[..], b"DP", b"Decode", b"SMaskInData"] {
        obj.dict_remove(key);
    }
    let filter: &[u8] = if enc.jpeg {
        b"DCTDecode"
    } else {
        b"FlateDecode"
    };
    obj.dict_set(b"Filter", PdfObj::name(filter));
    obj.dict_set(b"Width", PdfObj::Int(enc.w as i64));
    obj.dict_set(b"Height", PdfObj::Int(enc.h as i64));
    obj.dict_set(b"BitsPerComponent", PdfObj::Int(i64::from(enc.bpc)));
    if let PdfObj::Stream { data, .. } = obj {
        *data = enc.data;
    }
}

/// Downsample an 8-bit gray soft mask to the main image's new size when it is larger.
fn shrink_soft_mask(
    builder: &mut PdfBuilder,
    image_dst: u32,
    image: &Stream<'_>,
    tw: usize,
    th: usize,
    done: &mut HashSet<u32>,
) {
    let Some(mask_dst) = builder
        .get(image_dst)
        .and_then(|o| o.dict_get(b"SMask"))
        .and_then(PdfObj::as_ref)
    else {
        return;
    };
    if !done.insert(mask_dst) {
        return;
    }
    let Some(mask) = image.dict().get::<Stream<'_>>(b"SMask") else {
        return;
    };
    let md = mask.dict();
    if md.contains_key(b"Matte") || md.contains_key(b"Decode") || md.contains_key(b"F") {
        return;
    }
    let raw_len = mask.raw_data().len();
    let Some(DecodedImage { raster, cs, alpha }) = decode_colour_image(&mask, None, true) else {
        return;
    };
    if raster.bpc != 8 || raster.comps != 1 || !matches!(cs, Cs::Gray) || alpha.is_some() {
        return;
    }
    let (mw, mh) = (raster.w as usize, raster.h as usize);
    let (nw, nh) = (mw.min(tw), mh.min(th));
    if (nw, nh) == (mw, mh) || nw == 0 || nh == 0 {
        return;
    }
    let small = downsample(&raster.data, mw, mh, 1, nw, nh);
    let data = deflate(&small);
    if data.len() >= raw_len {
        return;
    }
    let rec = Recoded {
        data: Some(Encoded {
            data,
            jpeg: false,
            w: nw,
            h: nh,
            bpc: 8,
        }),
        cs: None,
    };
    apply(builder, mask_dst, rec);
}

// ---------------------------------------------------------------------------------------------
// Per-image pipeline
// ---------------------------------------------------------------------------------------------

fn has_raster_filter(stream: &Stream<'_>) -> (bool, bool) {
    let filters = stream.filters();
    let jpeg = filters.contains(&Filter::DctDecode);
    let lossy_or_bilevel = filters.iter().any(|f| {
        matches!(
            f,
            Filter::DctDecode | Filter::JpxDecode | Filter::CcittFaxDecode | Filter::Jbig2Decode
        )
    });
    (jpeg, lossy_or_bilevel)
}

/// Whether `/Decode` is absent or the default for `cs`.
fn default_decode(dict: &Dict<'_>, cs: &Cs, bpc: u8) -> bool {
    let d = get_decode(dict);
    if d.is_empty() {
        return true;
    }
    let (hi, n) = match cs {
        Cs::Indexed { .. } => (f64::from((1u32 << bpc.min(16)) - 1), 1),
        other => (1.0, other.comps()),
    };
    d.len() == 2 * n
        && d.as_chunks::<2>()
            .0
            .iter()
            .all(|p| p[0].abs() < 1e-9 && (p[1] - hi).abs() < 1e-9)
}

fn recompress(stream: &Stream<'_>, place: Placement, opts: &ImageOptions) -> Option<Recoded> {
    let dict = stream.dict();
    if matches!(
        dict.get::<Object<'_>>(b"ImageMask"),
        Some(Object::Boolean(true))
    ) || matches!(dict.get::<Object<'_>>(b"Mask"), Some(Object::Array(_)))
        || dict.contains_key(b"F")
        || dict.get::<i64>(b"SMaskInData").is_some_and(|v| v != 0)
    {
        return None;
    }
    // A /Matte soft mask expects premultiplied colours at the mask's size.
    if let Some(sm) = dict.get::<Stream<'_>>(b"SMask")
        && sm.dict().contains_key(b"Matte")
    {
        return None;
    }
    let has_smask = dict.contains_key(b"SMask");
    let w = get_u32(dict, b"Width", b"W")? as usize;
    let h = get_u32(dict, b"Height", b"H")? as usize;
    if w.checked_mul(h)? < MIN_DIMENSION_AREA
        || w > MAX_JPEG_DIM
        || h > MAX_JPEG_DIM
        || (w as u64) * (h as u64) > MAX_IMAGE_SAMPLES
    {
        return None;
    }
    let raw_len = stream.raw_data().len();
    if raw_len < MIN_BYTES {
        return None;
    }
    let (source_jpeg, raster_source) = has_raster_filter(stream);

    let DecodedImage { raster, cs, alpha } = decode_colour_image(stream, None, false)?;
    if alpha.is_some() || !default_decode(dict, &cs, raster.bpc) {
        return None;
    }
    let (rw, rh) = (raster.w as usize, raster.h as usize);

    match &cs {
        Cs::Indexed { base, palette } => {
            recompress_indexed(stream, &raster, base, palette, raw_len, opts)
        }
        Cs::Ink(n) if *n > 1 => None,
        _ if raster.bpc != 8 || rw > MAX_JPEG_DIM || rh > MAX_JPEG_DIM => None,
        _ => {
            let comps = cs.comps();
            let samples = rw.checked_mul(rh)?.checked_mul(comps)?;
            if raster.data.len() != samples {
                return None;
            }
            let px = &raster.data;
            let rgb_like = matches!(cs, Cs::Gray | Cs::Rgb);
            if let Some(dpi) = opts.bilevel.filter(|&v| v > 0)
                && rgb_like
                && !has_smask
                && let Some(rec) = try_bilevel(px, rw, rh, comps, place, dpi, raw_len)
            {
                return Some(rec);
            }
            let (tw, th) = target_size(rw, rh, place, opts);
            let resized = (tw, th) != (rw, rh);
            let gray = opts.grayscale && comps > 1;
            // Line art and flat colour stay exact unless converted to gray.
            let flate_ratio = raw_len as f64 / samples as f64;
            if !gray && !raster_source && flate_ratio < MIN_FLATE_RATIO {
                return None;
            }
            if !gray && !resized && comps != 1 && comps != 3 {
                return None;
            }
            let (mut work, mut wc) = (std::borrow::Cow::Borrowed(px.as_slice()), comps);
            if gray {
                work = std::borrow::Cow::Owned(to_gray(px, &cs));
                wc = 1;
            }
            if resized {
                work = std::borrow::Cow::Owned(downsample(&work, rw, rh, wc, tw, th));
            }
            let limit = if !resized && source_jpeg {
                raw_len as f64 * (1.0 - MIN_JPEG_SAVING)
            } else {
                raw_len as f64
            };
            let cs_out = gray.then(|| PdfObj::name(b"DeviceGray"));
            let enc = if matches!(wc, 1 | 3) {
                let data = encode_jpeg_ssim(&work, tw, th, wc, opts)?;
                Encoded {
                    data,
                    jpeg: true,
                    w: tw,
                    h: th,
                    bpc: 8,
                }
            } else if resized {
                // CMYK: no JPEG; the resampled samples are stored with Flate.
                Encoded {
                    data: deflate(&work),
                    jpeg: false,
                    w: tw,
                    h: th,
                    bpc: 8,
                }
            } else {
                return None;
            };
            ((enc.data.len() as f64) < limit).then_some(Recoded {
                data: Some(enc),
                cs: cs_out,
            })
        }
    }
}

/// Indexed images keep their indices (and so their palette). They are re-deflated when that is
/// smaller, and with `grayscale` get a gray palette.
fn recompress_indexed(
    stream: &Stream<'_>,
    raster: &crate::redact_image::Raster,
    base: &Cs,
    palette: &[u8],
    raw_len: usize,
    opts: &ImageOptions,
) -> Option<Recoded> {
    let n = base.comps();
    let entries = palette.len().checked_div(n)?;
    if entries == 0 {
        return None;
    }
    let mut cs = None;
    if opts.grayscale && !matches!(base, Cs::Gray) {
        let hival = stream
            .dict()
            .get::<Array<'_>>(b"ColorSpace")
            .and_then(|a| a.iter::<i64>().nth(2))
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(entries - 1)
            .min(entries - 1)
            .min(255);
        let mut lookup = Vec::with_capacity(hival + 1);
        for entry in palette.chunks_exact(n).take(hival + 1) {
            let [r, g, b] = components_to_rgb(base, entry);
            lookup.push(luma(r * 255.0, g * 255.0, b * 255.0));
        }
        cs = Some(PdfObj::Array(vec![
            PdfObj::name(b"Indexed"),
            PdfObj::name(b"DeviceGray"),
            PdfObj::Int(hival as i64),
            PdfObj::string(&lookup),
        ]));
    }
    let data = deflate(&raster.data);
    let data = (data.len() < raw_len).then_some(Encoded {
        w: raster.w as usize,
        h: raster.h as usize,
        bpc: raster.bpc,
        jpeg: false,
        data,
    });
    if cs.is_none() && data.is_none() {
        return None;
    }
    Some(Recoded { data, cs })
}

/// The size to encode a `w x h` image drawn at `place` at: smaller only when it is sharper than
/// `max_dpi` by more than [`RESAMPLE_ABOVE`]. Never larger.
fn target_size(w: usize, h: usize, place: Placement, opts: &ImageOptions) -> (usize, usize) {
    if let Some(dpi) = opts.max_dpi.filter(|&v| v > 0) {
        let need_w = place.w / 72.0 * f64::from(dpi);
        let need_h = place.h / 72.0 * f64::from(dpi);
        let scale = (need_w / w as f64).max(need_h / h as f64);
        if scale.is_finite() && scale * RESAMPLE_ABOVE < 1.0 {
            return (
                ((w as f64 * scale).round() as usize).clamp(1, w),
                ((h as f64 * scale).round() as usize).clamp(1, h),
            );
        }
    }
    (w, h)
}

// ---------------------------------------------------------------------------------------------
// Pixel helpers
// ---------------------------------------------------------------------------------------------

fn luma(r: f64, g: f64, b: f64) -> u8 {
    (0.299 * r + 0.587 * g + 0.114 * b)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// One gray sample per pixel (Rec. 601 luma; CMYK through its naive RGB equivalent).
fn to_gray(px: &[u8], cs: &Cs) -> Vec<u8> {
    match cs {
        Cs::Rgb => px
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| {
                let v = 299 * u32::from(p[0]) + 587 * u32::from(p[1]) + 114 * u32::from(p[2]);
                ((v + 500) / 1000) as u8
            })
            .collect(),
        Cs::Cmyk => px
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let k = 255 - u32::from(p[3]);
                let ch = |v: u8| f64::from((255 - u32::from(v)) * k / 255);
                luma(ch(p[0]), ch(p[1]), ch(p[2]))
            })
            .collect(),
        _ => px.to_vec(),
    }
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    if enc.write_all(data).is_err() {
        return data.to_vec();
    }
    enc.finish().unwrap_or_else(|_| data.to_vec())
}

/// Per-output-pixel source spans of an area-average resize: `(source index, weight)`.
fn spans(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let ratio = from as f64 / to as f64;
    (0..to)
        .map(|o| {
            let x0 = o as f64 * ratio;
            let x1 = (x0 + ratio).min(from as f64);
            let mut v = Vec::new();
            let mut x = x0.floor() as usize;
            while (x as f64) < x1 && x < from {
                let lo = x0.max(x as f64);
                let hi = x1.min(x as f64 + 1.0);
                if hi > lo {
                    v.push((x, ((hi - lo) / ratio) as f32));
                }
                x += 1;
            }
            v
        })
        .collect()
}

/// Area-average (box filter) downsampling of `c`-channel 8-bit samples from `w x h` to
/// `tw x th`: each output pixel averages the source area it covers. Streams source rows, so only
/// the (small) output is held in `f32`.
fn downsample(px: &[u8], w: usize, h: usize, c: usize, tw: usize, th: usize) -> Vec<u8> {
    let row_len = tw * c;
    let mut out = vec![0u8; row_len * th];
    if px.len() < w * c * h || w == 0 || h == 0 || tw == 0 || th == 0 {
        return out;
    }
    let xs = spans(w, tw);
    let ys = spans(h, th);
    let mut by_src: Vec<Vec<(usize, f32)>> = vec![Vec::new(); h];
    for (oy, span) in ys.iter().enumerate() {
        for &(sy, wt) in span {
            if let Some(list) = by_src.get_mut(sy) {
                list.push((oy, wt));
            }
        }
    }
    let mut acc = vec![0f32; row_len * th];
    let mut line = vec![0f32; row_len];
    for (src, targets) in px.chunks_exact(w * c).zip(&by_src) {
        if targets.is_empty() {
            continue;
        }
        for (span, out_px) in xs.iter().zip(line.chunks_exact_mut(c)) {
            for (k, d) in out_px.iter_mut().enumerate() {
                *d = span
                    .iter()
                    .map(|&(x, wt)| f32::from(src[x * c + k]) * wt)
                    .sum();
            }
        }
        for &(oy, wt) in targets {
            let dst = &mut acc[oy * row_len..(oy + 1) * row_len];
            for (a, l) in dst.iter_mut().zip(&line) {
                *a += l * wt;
            }
        }
    }
    for (o, a) in out.iter_mut().zip(&acc) {
        *o = a.round().clamp(0.0, 255.0) as u8;
    }
    out
}

// ---------------------------------------------------------------------------------------------
// JPEG
// ---------------------------------------------------------------------------------------------

/// `N`-component (gray or RGB) samples for `jpeg_encoder`. A custom buffer keeps the encoder
/// monomorphised for just the two colour types used here.
struct JpegSamples<'a, const N: usize>(&'a [u8], u16, u16);

impl<const N: usize> jpeg_encoder::ImageBuffer for JpegSamples<'_, N> {
    fn get_jpeg_color_type(&self) -> jpeg_encoder::JpegColorType {
        if N == 1 {
            jpeg_encoder::JpegColorType::Luma
        } else {
            jpeg_encoder::JpegColorType::Ycbcr
        }
    }

    fn width(&self) -> u16 {
        self.1
    }

    fn height(&self) -> u16 {
        self.2
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        let row = usize::from(self.1) * N;
        let start = usize::from(y) * row;
        let line = self.0.get(start..start + row).unwrap_or_default();
        let [b0, b1, b2, _] = buffers;
        if N == 1 {
            b0.extend_from_slice(line);
        } else {
            for p in line.as_chunks::<3>().0 {
                let (l, cb, cr) = jpeg_encoder::rgb_to_ycbcr(p[0], p[1], p[2]);
                b0.push(l);
                b1.push(cb);
                b2.push(cr);
            }
        }
    }
}

fn encode_jpeg(px: &[u8], w: usize, h: usize, comps: usize, quality: u8) -> Option<Vec<u8>> {
    let (w16, h16) = (u16::try_from(w).ok()?, u16::try_from(h).ok()?);
    if px.len() < w.checked_mul(h)?.checked_mul(comps)? {
        return None;
    }
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    // Optimised Huffman tables with 4:2:0 colour make the PDF decoder (zune-jpeg) misread the
    // chroma, so only gray JPEGs get them.
    enc.set_optimized_huffman_tables(comps == 1);
    match comps {
        1 => enc.encode_image(JpegSamples::<1>(px, w16, h16)),
        3 => enc.encode_image(JpegSamples::<3>(px, w16, h16)),
        _ => return None,
    }
    .ok()?;
    Some(out)
}

/// Luma of a JPEG made by [`encode_jpeg`].
fn decode_jpeg_luma(data: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::Luma)
        .set_max_width(w.max(1))
        .set_max_height(h.max(1));
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), opts);
    let px = dec.decode().ok()?;
    (px.len() == w.checked_mul(h)?).then_some(px)
}

/// A JPEG of `px` at `opts.quality`, or with `opts.min_ssim` at the lowest quality from
/// `opts.min_quality` up whose SSIM against `px` reaches the target (about four encodes). When
/// none does, `opts.quality`.
fn encode_jpeg_ssim(
    px: &[u8],
    w: usize,
    h: usize,
    comps: usize,
    opts: &ImageOptions,
) -> Option<Vec<u8>> {
    let quality = opts.quality.clamp(1, 100);
    let Some(target) = opts.min_ssim.map(|v| f64::from(v.clamp(1, 1000)) / 1000.0) else {
        return encode_jpeg(px, w, h, comps, quality);
    };
    let reference = if comps == 1 {
        std::borrow::Cow::Borrowed(px)
    } else {
        std::borrow::Cow::Owned(to_gray(px, &Cs::Rgb))
    };
    let (mut lo, mut hi) = (opts.min_quality.clamp(1, quality), quality);
    let mut best = None;
    while hi.saturating_sub(lo) > SSIM_STEP {
        let mid = lo + (hi - lo) / 2;
        let data = encode_jpeg(px, w, h, comps, mid)?;
        let got = decode_jpeg_luma(&data, w, h).map_or(0.0, |g| ssim(&reference, &g, w, h));
        if got >= target {
            hi = mid;
            best = Some(data);
        } else {
            lo = mid + 1;
        }
    }
    match best {
        Some(data) => Some(data),
        None => encode_jpeg(px, w, h, comps, quality),
    }
}

/// Mean SSIM of two `w x h` gray images over non-overlapping 8x8 blocks (Wang et al. 2004:
/// K1 0.01, K2 0.03, L 255, sample variances). 0 when the sizes disagree or there is no full
/// block, which makes the quality search keep its top quality.
fn ssim(a: &[u8], b: &[u8], w: usize, h: usize) -> f64 {
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);
    let Some(n) = w.checked_mul(h) else {
        return 0.0;
    };
    if a.len() != n || b.len() != n || w < 8 || h < 8 {
        return 0.0;
    }
    let mut sums = vec![[0.0f64; 5]; w / 8];
    let (mut total, mut blocks) = (0.0, 0.0);
    for (ba, bb) in a.chunks_exact(w * 8).zip(b.chunks_exact(w * 8)) {
        sums.fill([0.0; 5]);
        for (ra, rb) in ba.chunks_exact(w).zip(bb.chunks_exact(w)) {
            for (s, (ca, cb)) in sums
                .iter_mut()
                .zip(ra.as_chunks::<8>().0.iter().zip(rb.as_chunks::<8>().0))
            {
                for (&x, &y) in ca.iter().zip(cb) {
                    let (x, y) = (f64::from(x), f64::from(y));
                    s[0] += x;
                    s[1] += y;
                    s[2] += x * x;
                    s[3] += y * y;
                    s[4] += x * y;
                }
            }
        }
        for &[sx, sy, sxx, syy, sxy] in &sums {
            let (mx, my) = (sx / 64.0, sy / 64.0);
            let vx = (sxx - sx * mx) / 63.0;
            let vy = (syy - sy * my) / 63.0;
            let cov = (sxy - sx * my) / 63.0;
            total += (2.0 * mx * my + C1) * (2.0 * cov + C2)
                / ((mx * mx + my * my + C1) * (vx + vy + C2));
            blocks += 1.0;
        }
    }
    if blocks > 0.0 { total / blocks } else { 0.0 }
}

// ---------------------------------------------------------------------------------------------
// Two-tone (scanned) images
// ---------------------------------------------------------------------------------------------

/// Chroma (largest difference between RGB channels) above which a pixel counts as coloured.
const SCAN_CHROMA: u8 = 48;
/// A black-and-white image has at most this share of coloured pixels...
const SCAN_MAX_COLOURED: f64 = 0.002;
/// ...and at least this many pixels: small images save little.
const SCAN_MIN_PIXELS: usize = 250_000;
/// The most common gray among ink (below the cut) is at most this...
const SCAN_MAX_INK: u8 = 64;
/// ...and among paper at least this, so making them black and white moves neither far.
const SCAN_MIN_PAPER: u8 = 160;
/// At most this share of pixels lies in the middle half between ink and paper.
const SCAN_MAX_MID: f64 = 0.08;
/// Off-level pixels (further than an eighth of the ink-paper distance from both, and not on an
/// edge) are counted in tiles of this many pixels square...
const SCAN_TILE: usize = 32;
/// ...and no tile may have more than this share of them: an area of gray, a gradient or a photo.
const SCAN_MAX_TILE_OFF: f64 = 0.16;
/// A pixel is on an edge when both ink and paper lie within this many pixels (a square window).
const SCAN_EDGE_REACH: usize = 2;

/// How black and white an image's gray samples are.
#[derive(Debug, Clone, Copy)]
struct ScanStats {
    /// Otsu's threshold: samples below it are ink.
    cut: u8,
    /// The most common gray below the cut, and at or above it.
    ink: u8,
    paper: u8,
    /// Share of samples in the middle half between `ink` and `paper`.
    mid: f64,
    /// The largest share of off-level samples in any tile; 1 without counting when the other
    /// checks already fail.
    tile_off: f64,
}

impl ScanStats {
    fn of(gray: &[u8], w: usize, h: usize) -> Option<Self> {
        if w < SCAN_TILE || h < SCAN_TILE || gray.len() != w.checked_mul(h)? {
            return None;
        }
        let mut hist = [0u64; 256];
        for &g in gray {
            hist[usize::from(g)] += 1;
        }
        let total = gray.len() as f64;
        let sum: f64 = hist
            .iter()
            .enumerate()
            .map(|(i, &c)| i as f64 * c as f64)
            .sum();
        // Otsu: the cut maximising the between-class variance.
        let (mut best, mut cut) = (0.0f64, None);
        let (mut n0, mut s0) = (0.0f64, 0.0f64);
        for (i, &c) in hist.iter().enumerate().take(255) {
            n0 += c as f64;
            s0 += i as f64 * c as f64;
            let n1 = total - n0;
            if n0 == 0.0 || n1 == 0.0 {
                continue;
            }
            let d = s0 / n0 - (sum - s0) / n1;
            let v = n0 * n1 * d * d;
            if v > best {
                best = v;
                cut = Some(i + 1);
            }
        }
        let cut = cut?;
        let mode = |r: std::ops::Range<usize>| {
            let mut m = (r.start, 0u64);
            for i in r {
                if hist[i] > m.1 {
                    m = (i, hist[i]);
                }
            }
            m.0
        };
        let (ink, paper) = (mode(0..cut), mode(cut..256));
        let (inkf, paperf) = (ink as f64, paper as f64);
        let span = paperf - inkf;
        let (lo, hi) = (inkf + span / 4.0, paperf - span / 4.0);
        let mids: u64 = hist
            .iter()
            .enumerate()
            .filter(|&(i, _)| (i as f64) > lo && (i as f64) < hi)
            .map(|(_, &c)| c)
            .sum();
        let mid = mids as f64 / total;
        let (cut8, ink8, paper8) = (
            u8::try_from(cut).ok()?,
            u8::try_from(ink).ok()?,
            u8::try_from(paper).ok()?,
        );
        let stats = |tile_off| Self {
            cut: cut8,
            ink: ink8,
            paper: paper8,
            mid,
            tile_off,
        };
        if ink8 > SCAN_MAX_INK || paper8 < SCAN_MIN_PAPER || mid > SCAN_MAX_MID {
            return Some(stats(1.0));
        }
        let mut off = [false; 256];
        for (i, o) in off.iter_mut().enumerate() {
            let g = i as f64;
            *o = (g - inkf).abs().min((g - paperf).abs()) > span / 8.0;
        }
        // Each row's ink (bit 0) and paper (bit 1) within reach across.
        let r = SCAN_EDGE_REACH;
        let mut across = vec![0u8; gray.len()];
        for (src, dst) in gray.chunks_exact(w).zip(across.chunks_exact_mut(w)) {
            for (x, d) in dst.iter_mut().enumerate() {
                for &g in &src[x.saturating_sub(r)..(x + r + 1).min(w)] {
                    *d |= if usize::from(g) < cut { 1 } else { 2 };
                }
            }
        }
        let (tx, ty) = (w / SCAN_TILE, h / SCAN_TILE);
        let mut tiles = vec![0usize; tx * ty];
        let near_rows: Vec<&[u8]> = across.chunks_exact(w).collect();
        let used_w = tx * SCAN_TILE;
        for (y, row) in gray.chunks_exact(w).take(ty * SCAN_TILE).enumerate() {
            let near = &near_rows[y.saturating_sub(r)..(y + r + 1).min(h)];
            let band = &mut tiles[(y / SCAN_TILE) * tx..];
            for (x, &g) in row.iter().enumerate().take(used_w) {
                if off[usize::from(g)] {
                    let n = near.iter().fold(0u8, |a, row| a | row[x]);
                    if n != 3 {
                        band[x / SCAN_TILE] += 1;
                    }
                }
            }
        }
        let area = (SCAN_TILE * SCAN_TILE) as f64;
        let tile_off = tiles.iter().map(|&c| c as f64 / area).fold(0.0, f64::max);
        Some(stats(tile_off))
    }

    fn bilevel(&self) -> bool {
        self.ink <= SCAN_MAX_INK
            && self.paper >= SCAN_MIN_PAPER
            && self.mid <= SCAN_MAX_MID
            && self.tile_off <= SCAN_MAX_TILE_OFF
    }
}

/// 1-bit Flate of a gray or RGB image that is really black and white, at no more than `dpi`.
fn try_bilevel(
    px: &[u8],
    w: usize,
    h: usize,
    comps: usize,
    place: Placement,
    dpi: u32,
    raw_len: usize,
) -> Option<Recoded> {
    if w.checked_mul(h)? < SCAN_MIN_PIXELS {
        return None;
    }
    let have = (w as f64 / (place.w / 72.0)).min(h as f64 / (place.h / 72.0));
    if !have.is_finite() || have.round() < MIN_SCAN_DPI {
        return None;
    }
    if comps == 3 {
        let limit = (SCAN_MAX_COLOURED * (w * h) as f64) as usize;
        let coloured = px
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|p| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) > SCAN_CHROMA)
            .take(limit + 1)
            .count();
        if coloured > limit {
            return None;
        }
    }
    let gray = if comps == 3 {
        std::borrow::Cow::Owned(to_gray(px, &Cs::Rgb))
    } else {
        std::borrow::Cow::Borrowed(px)
    };
    let stats = ScanStats::of(&gray, w, h)?;
    if !stats.bilevel() {
        return None;
    }
    let scale = f64::from(dpi) / have;
    let (sw, sh) = if scale * RESAMPLE_ABOVE < 1.0 {
        (
            ((w as f64 * scale).round() as usize).clamp(1, w),
            ((h as f64 * scale).round() as usize).clamp(1, h),
        )
    } else {
        (w, h)
    };
    let small;
    let gray: &[u8] = if (sw, sh) == (w, h) {
        &gray
    } else {
        small = downsample(&gray, w, h, 1, sw, sh);
        &small
    };
    // Ink is 0 and paper 1.
    let stride = sw.div_ceil(8);
    let mut bits = vec![0u8; stride * sh];
    for (src, dst) in gray.chunks_exact(sw).zip(bits.chunks_exact_mut(stride)) {
        for (x, &g) in src.iter().enumerate() {
            if g >= stats.cut {
                dst[x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    let data = deflate(&bits);
    if (data.len() as f64) >= raw_len as f64 * (1.0 - MIN_JPEG_SAVING) {
        return None;
    }
    // Ink and paper keep their grays so the page stays as bright.
    let cs = if (stats.ink, stats.paper) == (0, 255) {
        PdfObj::name(b"DeviceGray")
    } else {
        PdfObj::Array(vec![
            PdfObj::name(b"Indexed"),
            PdfObj::name(b"DeviceGray"),
            PdfObj::Int(1),
            PdfObj::string(&[stats.ink, stats.paper]),
        ])
    };
    Some(Recoded {
        data: Some(Encoded {
            data,
            jpeg: false,
            w: sw,
            h: sh,
            bpc: 1,
        }),
        cs: Some(cs),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsample_averages_areas() {
        // 4x2 gray -> 2x1: each output is the mean of a 2x2 block.
        let px = [0u8, 100, 50, 50, 100, 200, 50, 150];
        assert_eq!(downsample(&px, 4, 2, 1, 2, 1), vec![100, 75]);
        // Fractional ratio keeps a constant image constant.
        let flat = vec![77u8; 10 * 10 * 3];
        assert!(downsample(&flat, 10, 10, 3, 3, 7).iter().all(|&v| v == 77));
    }

    #[test]
    fn ssim_is_one_for_equal_images_and_falls_with_noise() {
        let a: Vec<u8> = (0..64 * 64).map(|i| ((i * 7) % 251) as u8).collect();
        assert!((ssim(&a, &a, 64, 64) - 1.0).abs() < 1e-9);
        let b: Vec<u8> = a.iter().map(|&v| v.wrapping_add(90)).collect();
        assert!(ssim(&a, &b, 64, 64) < 0.9);
        assert_eq!(ssim(&a, &a[..10], 64, 64), 0.0);
    }

    #[test]
    fn target_size_never_upscales_and_respects_slack() {
        let opts = ImageOptions::default();
        let p = Placement { w: 144.0, h: 144.0 };
        assert_eq!(target_size(1200, 1200, p, &opts), (300, 300));
        // Close to the target resolution: left alone.
        assert_eq!(target_size(350, 350, p, &opts), (350, 350));
        assert_eq!(target_size(100, 100, p, &opts), (100, 100));
    }

    #[test]
    fn jpeg_round_trips_through_the_luma_decoder() {
        let px: Vec<u8> = (0..64 * 64 * 3).map(|i| ((i / 3) % 256) as u8).collect();
        let jpeg = encode_jpeg(&px, 64, 64, 3, 90).unwrap();
        let luma = decode_jpeg_luma(&jpeg, 64, 64).unwrap();
        assert_eq!(luma.len(), 64 * 64);
        assert!(ssim(&to_gray(&px, &Cs::Rgb), &luma, 64, 64) > 0.9);
    }
}
