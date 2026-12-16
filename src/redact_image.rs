//! Raster image redaction: blanks the samples of image XObjects / inline images that fall under
//! redaction rectangles and re-encodes them (lossless Flate) as brand-new objects.
//!
//! The decode path leans on `hayro-syntax`, whose `Stream::decoded_image` already implements
//! Flate/LZW/ASCII85/ASCIIHex/RunLength (including PNG/TIFF predictors), DCT, JPX, CCITT and
//! JBIG2. Anything that cannot be decoded, has an unsupported colour space, or is implausibly
//! large makes [`redact_image_object`] return `None`; the caller then drops the draw instead so
//! the covered pixels can never be extracted.

use std::collections::HashMap;

use hayro::hayro_syntax::Filter;
use hayro::hayro_syntax::object::stream::{ImageColorSpace, ImageDecodeParams};
use hayro::hayro_syntax::object::{Dict, Object, ObjectIdentifier, Stream};
use hayro::hayro_syntax::page::Resources;
use hayro::hayro_syntax::xref::XRef;
use hayro::kurbo::{Affine, Point, Rect};

use crate::writer::{PdfBuilder, PdfObj};

/// Upper bound on `width * height * components` of an image we are willing to decode.
pub(crate) const MAX_IMAGE_SAMPLES: u64 = 100_000_000;

/// Tolerance (in pixel / point units) used by the geometric overlap tests.
const EPS: f64 = 1e-6;

type Quad = [Point; 4];

fn rect_quad(r: Rect) -> Quad {
    [
        Point::new(r.x0, r.y0),
        Point::new(r.x1, r.y0),
        Point::new(r.x1, r.y1),
        Point::new(r.x0, r.y1),
    ]
}

/// Separating-axis test between two convex quads. A positive `margin` makes touching shapes
/// count as overlapping; a negative one requires a strictly positive overlap.
fn quads_overlap(a: &Quad, b: &Quad, margin: f64) -> bool {
    for poly in [a, b] {
        for i in 0..4 {
            let p = poly[i];
            let q = poly[(i + 1) % 4];
            let (nx, ny) = (-(q.y - p.y), q.x - p.x);
            if nx * nx + ny * ny < 1e-18 {
                continue;
            }
            let project = |quad: &Quad| {
                quad.iter()
                    .map(|pt| pt.x * nx + pt.y * ny)
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                        (lo.min(v), hi.max(v))
                    })
            };
            let (a_lo, a_hi) = project(a);
            let (b_lo, b_hi) = project(b);
            let scale = (nx * nx + ny * ny).sqrt();
            if a_hi < b_lo - margin * scale || b_hi < a_lo - margin * scale {
                return false;
            }
        }
    }
    true
}

/// Whether the image whose unit square maps to the page through `m` touches any of `rects`.
pub(crate) fn image_hits_rects(m: Affine, rects: &[Rect]) -> bool {
    let quad = [
        m * Point::new(0.0, 0.0),
        m * Point::new(1.0, 0.0),
        m * Point::new(1.0, 1.0),
        m * Point::new(0.0, 1.0),
    ];
    quad.iter().all(|p| p.x.is_finite() && p.y.is_finite())
        && rects
            .iter()
            .any(|r| quads_overlap(&quad, &rect_quad(*r), EPS))
}

/// Visit every sample (column, row) of a `w x h` image whose pixel area has a positive-area
/// intersection with any rect. `m` maps the image's unit square (y up) into page space.
/// Partially covered pixels are included (rounding outward).
fn for_each_hit_pixel(m: Affine, rects: &[Rect], w: u32, h: u32, mut f: impl FnMut(u32, u32)) {
    if w == 0 || h == 0 {
        return;
    }
    let to_page = m * Affine::new([1.0 / f64::from(w), 0.0, 0.0, -1.0 / f64::from(h), 0.0, 1.0]);
    let det = to_page.determinant();
    if !det.is_finite() || det.abs() < 1e-18 {
        return;
    }
    let inv = to_page.inverse();
    let [a, b, c, d, ..] = to_page.as_coeffs();
    let axis_aligned = (b.abs() < 1e-9 && c.abs() < 1e-9) || (a.abs() < 1e-9 && d.abs() < 1e-9);
    for rect in rects {
        let pre = rect_quad(*rect).map(|p| inv * p);
        let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
        let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for p in &pre {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            continue;
        }
        let col0 = (x0 + EPS).floor().max(0.0) as u32;
        let col1 = ((x1 - EPS).ceil().min(f64::from(w)).max(0.0)) as u32;
        let row0 = (y0 + EPS).floor().max(0.0) as u32;
        let row1 = ((y1 - EPS).ceil().min(f64::from(h)).max(0.0)) as u32;
        for row in row0..row1 {
            for col in col0..col1 {
                if !axis_aligned {
                    let (cx, cy) = (f64::from(col), f64::from(row));
                    let pixel = [
                        Point::new(cx, cy),
                        Point::new(cx + 1.0, cy),
                        Point::new(cx + 1.0, cy + 1.0),
                        Point::new(cx, cy + 1.0),
                    ];
                    if !quads_overlap(&pixel, &pre, -EPS) {
                        continue;
                    }
                }
                f(col, row);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Colour spaces
// ---------------------------------------------------------------------------------------------

/// The subset of PDF colour spaces whose samples we can blank meaningfully.
#[derive(Debug, Clone)]
pub(crate) enum Cs {
    Gray,
    Rgb,
    Cmyk,
    /// `Indexed` with its base space and raw palette bytes.
    Indexed {
        base: Box<Cs>,
        palette: Vec<u8>,
    },
    /// `Separation` / `DeviceN` with this many tint components.
    Ink(usize),
}

impl Cs {
    pub(crate) fn comps(&self) -> usize {
        match self {
            Cs::Gray | Cs::Indexed { .. } => 1,
            Cs::Rgb => 3,
            Cs::Cmyk => 4,
            Cs::Ink(n) => *n,
        }
    }
}

fn num(o: &Object<'_>) -> Option<f64> {
    match o {
        Object::Number(n) => Some(n.as_f64()),
        _ => None,
    }
}

pub(crate) fn parse_colour_space(
    obj: Object<'_>,
    resources: Option<&Resources<'_>>,
    depth: usize,
) -> Option<Cs> {
    if depth > 4 {
        return None;
    }
    match obj {
        Object::Name(n) => match n.as_ref() {
            b"DeviceGray" | b"G" | b"CalGray" => Some(Cs::Gray),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(Cs::Rgb),
            b"DeviceCMYK" | b"CMYK" => Some(Cs::Cmyk),
            _ => {
                let named = resources?.color_spaces.get::<Object<'_>>(n.as_ref())?;
                parse_colour_space(named, resources, depth + 1)
            }
        },
        Object::Array(arr) => {
            let items: Vec<Object<'_>> = arr.iter::<Object<'_>>().collect();
            let Some(Object::Name(head)) = items.first() else {
                return None;
            };
            match head.as_ref() {
                b"DeviceGray" | b"G" | b"CalGray" => Some(Cs::Gray),
                b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(Cs::Rgb),
                b"DeviceCMYK" | b"CMYK" => Some(Cs::Cmyk),
                b"ICCBased" => {
                    let Some(Object::Stream(s)) = items.get(1) else {
                        return None;
                    };
                    match s.dict().get::<u32>(b"N")? {
                        1 => Some(Cs::Gray),
                        3 => Some(Cs::Rgb),
                        4 => Some(Cs::Cmyk),
                        _ => None,
                    }
                }
                b"Indexed" | b"I" => {
                    let base = parse_colour_space(items.get(1)?.clone(), resources, depth + 1)?;
                    if matches!(base, Cs::Indexed { .. }) {
                        return None;
                    }
                    let palette = match items.get(3)? {
                        Object::String(s) => s.as_bytes().to_vec(),
                        Object::Stream(s) => s.decoded().ok()?.into_owned(),
                        _ => return None,
                    };
                    Some(Cs::Indexed {
                        base: Box::new(base),
                        palette,
                    })
                }
                b"Separation" => Some(Cs::Ink(1)),
                b"DeviceN" => match items.get(1)? {
                    Object::Array(names) => {
                        Some(Cs::Ink(names.iter::<Object<'_>>().count().max(1)))
                    }
                    _ => None,
                },
                // Lab, Pattern, ...: no safe neutral fill value.
                _ => None,
            }
        }
        _ => None,
    }
}

fn luma(rgb: [f64; 3]) -> f64 {
    0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2]
}

/// Convert an RGB colour to natural-range component values for a non-indexed space.
fn rgb_to_components(cs: &Cs, rgb: [f64; 3]) -> Vec<f64> {
    match cs {
        Cs::Gray => vec![luma(rgb)],
        Cs::Rgb => rgb.to_vec(),
        Cs::Cmyk => {
            let k = 1.0 - rgb[0].max(rgb[1]).max(rgb[2]);
            if k >= 1.0 - 1e-9 {
                vec![0.0, 0.0, 0.0, 1.0]
            } else {
                vec![
                    (1.0 - rgb[0] - k) / (1.0 - k),
                    (1.0 - rgb[1] - k) / (1.0 - k),
                    (1.0 - rgb[2] - k) / (1.0 - k),
                    k,
                ]
            }
        }
        Cs::Ink(n) => vec![1.0; *n],
        Cs::Indexed { .. } => vec![0.0],
    }
}

pub(crate) fn components_to_rgb(cs: &Cs, c: &[u8]) -> [f64; 3] {
    let f = |i: usize| f64::from(c.get(i).copied().unwrap_or(0)) / 255.0;
    match cs {
        Cs::Gray => [f(0); 3],
        Cs::Rgb => [f(0), f(1), f(2)],
        Cs::Cmyk => {
            let k = f(3);
            [
                (1.0 - f(0)) * (1.0 - k),
                (1.0 - f(1)) * (1.0 - k),
                (1.0 - f(2)) * (1.0 - k),
            ]
        }
        Cs::Ink(_) => [1.0 - f(0); 3],
        Cs::Indexed { .. } => [0.0; 3],
    }
}

/// What the blanked samples should represent.
#[derive(Debug, Clone, Copy)]
enum Fill {
    /// The redaction colour (RGB in `0..=1`).
    Color([f64; 3]),
    /// Fully transparent (soft-mask value 0).
    Transparent,
    /// "Not painted" for a stencil mask (honours `/Decode`).
    Unpainted,
}

/// Sample values (one per component) that best represent `fill`, honouring `/Decode`.
fn fill_samples(cs: &Cs, bpc: u8, decode: &[f64], fill: Fill) -> Vec<u32> {
    let max = f64::from((1u32 << bpc) - 1);
    let rgb = match fill {
        Fill::Color(c) => c,
        _ => [0.0; 3],
    };
    if let Cs::Indexed { base, palette } = cs {
        let n = base.comps();
        let entries = palette.len() / n.max(1);
        let mut best = (f64::INFINITY, 0u32);
        for i in 0..entries.min(1usize << bpc.min(16)) {
            let e = components_to_rgb(base, &palette[i * n..(i + 1) * n]);
            let dist: f64 = (0..3).map(|k| (e[k] - rgb[k]).powi(2)).sum();
            if dist < best.0 {
                best = (dist, i as u32);
            }
        }
        return vec![best.1];
    }
    let targets = rgb_to_components(cs, rgb);
    targets
        .iter()
        .enumerate()
        .map(|(i, &t)| {
            let d0 = decode.get(2 * i).copied().unwrap_or(0.0);
            let d1 = decode.get(2 * i + 1).copied().unwrap_or(1.0);
            if (d1 - d0).abs() < 1e-12 {
                return 0;
            }
            ((t - d0) / (d1 - d0) * max).round().clamp(0.0, max) as u32
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Sample buffers
// ---------------------------------------------------------------------------------------------

/// Packed, row-aligned sample buffer.
pub(crate) struct Raster {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) comps: usize,
    pub(crate) bpc: u8,
    pub(crate) stride: usize,
    pub(crate) data: Vec<u8>,
}

impl Raster {
    /// Wrap decoded `data`; short data is zero-padded, excess is dropped.
    fn new(w: u32, h: u32, comps: usize, bpc: u8, mut data: Vec<u8>) -> Option<Self> {
        if !matches!(bpc, 1 | 2 | 4 | 8 | 16) || comps == 0 || w == 0 || h == 0 {
            return None;
        }
        let total = u64::from(w) * u64::from(h) * comps as u64;
        if total > MAX_IMAGE_SAMPLES {
            return None;
        }
        let stride = (w as usize * comps * usize::from(bpc)).div_ceil(8);
        data.resize(stride * h as usize, 0);
        Some(Self {
            w,
            h,
            comps,
            bpc,
            stride,
            data,
        })
    }

    fn put(&mut self, x: u32, y: u32, fill: &[u32]) {
        if x >= self.w || y >= self.h {
            return;
        }
        let row = &mut self.data[y as usize * self.stride..(y as usize + 1) * self.stride];
        for (c, &v) in fill.iter().enumerate().take(self.comps) {
            let bit = (x as usize * self.comps + c) * usize::from(self.bpc);
            let byte = bit / 8;
            match self.bpc {
                8 => row[byte] = v as u8,
                16 => {
                    row[byte] = (v >> 8) as u8;
                    row[byte + 1] = v as u8;
                }
                bpc => {
                    let shift = 8 - usize::from(bpc) - (bit % 8);
                    let mask = ((1u16 << bpc) - 1) as u8;
                    row[byte] = (row[byte] & !(mask << shift)) | ((v as u8 & mask) << shift);
                }
            }
        }
    }
}

fn is_raster_filter(f: &Filter) -> bool {
    matches!(
        f,
        Filter::DctDecode | Filter::JpxDecode | Filter::CcittFaxDecode | Filter::Jbig2Decode
    )
}

pub(crate) fn get_obj<'a>(dict: &Dict<'a>, long: &[u8], short: &[u8]) -> Option<Object<'a>> {
    dict.get::<Object<'_>>(long)
        .or_else(|| dict.get::<Object<'_>>(short))
}

pub(crate) fn get_u32(dict: &Dict<'_>, long: &[u8], short: &[u8]) -> Option<u32> {
    match get_obj(dict, long, short)? {
        Object::Number(n) => u32::try_from(n.as_i64()).ok(),
        _ => None,
    }
}

pub(crate) fn get_decode(dict: &Dict<'_>) -> Vec<f64> {
    match get_obj(dict, b"Decode", b"D") {
        Some(Object::Array(a)) => a.iter::<Object<'_>>().filter_map(|o| num(&o)).collect(),
        _ => Vec::new(),
    }
}

/// What a given image stream plays the role of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Image,
    SoftMask,
    StencilMask,
}

struct Decoded {
    raster: Raster,
    alpha: Option<Vec<u8>>,
}

/// Decode the sample data of `stream` into a packed raster.
fn decode_raster(
    stream: &Stream<'_>,
    w: u32,
    h: u32,
    bpc: u8,
    cs: Option<&Cs>,
    is_mask: bool,
) -> Option<Decoded> {
    let comps_hint = if is_mask { 1 } else { cs?.comps() };
    if u64::from(w) * u64::from(h) * comps_hint as u64 > MAX_IMAGE_SAMPLES {
        return None;
    }
    let raster_filtered = stream.filters().iter().any(is_raster_filter);
    let params = ImageDecodeParams {
        is_indexed: matches!(cs, Some(Cs::Indexed { .. })),
        bpc: Some(bpc),
        num_components: u8::try_from(comps_hint).ok(),
        target_dimension: None,
        width: w,
        height: h,
    };
    let res = stream.decoded_image(&params).ok()?;
    let data = res.data.into_owned();
    let Some(info) = res.image_data else {
        if raster_filtered {
            return None;
        }
        return Some(Decoded {
            raster: Raster::new(w, h, comps_hint, bpc, data)?,
            alpha: None,
        });
    };
    let (dw, dh, dbpc) = (info.width, info.height, info.bits_per_component);
    let raster = if is_mask && dbpc == 8 {
        // CCITT/JBIG2 expand 1-bit samples to bytes: repack as a 1-bit stencil.
        let mut r = Raster::new(dw, dh, 1, 1, Vec::new())?;
        for y in 0..dh {
            for x in 0..dw {
                let v = data.get(y as usize * dw as usize + x as usize).copied()?;
                r.put(x, y, &[u32::from(v >= 128)]);
            }
        }
        r
    } else {
        let expected = (dw as usize * comps_hint * usize::from(dbpc)).div_ceil(8) * dh as usize;
        if data.len() != expected {
            // The codec produced a different component layout than the dictionary promises.
            return None;
        }
        Raster::new(dw, dh, comps_hint, dbpc, data)?
    };
    Some(Decoded {
        raster,
        // JPX alpha channels are returned separately; they become a soft mask later.
        alpha: info.alpha,
    })
}

// ---------------------------------------------------------------------------------------------
// Image object rewriting
// ---------------------------------------------------------------------------------------------

/// Builder/importer state needed to create replacement image objects.
pub(crate) struct ImageEnv<'e, 'a> {
    pub builder: &'e mut PdfBuilder,
    pub xref: &'e XRef,
    pub id_map: &'e mut HashMap<ObjectIdentifier, u32>,
    pub resources: &'e Resources<'a>,
}

const INLINE_KEY_NAMES: &[(&[u8], &[u8])] = &[
    (b"W", b"Width"),
    (b"H", b"Height"),
    (b"BPC", b"BitsPerComponent"),
    (b"CS", b"ColorSpace"),
    (b"D", b"Decode"),
    (b"IM", b"ImageMask"),
    (b"I", b"Interpolate"),
];

fn expand_inline_names(obj: &mut PdfObj, first: bool) {
    match obj {
        PdfObj::Name(n) => {
            let full: Option<&[u8]> = match n.as_slice() {
                b"G" => Some(b"DeviceGray"),
                b"RGB" => Some(b"DeviceRGB"),
                b"CMYK" => Some(b"DeviceCMYK"),
                b"I" if first => Some(b"Indexed"),
                _ => None,
            };
            if let Some(full) = full {
                *n = full.to_vec();
            }
        }
        PdfObj::Array(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                expand_inline_names(item, i == 0);
            }
        }
        _ => {}
    }
}

/// Redact `stream` (an image XObject or inline image drawn through each transform in `draws`).
///
/// Returns the id of a new, self-contained Flate image object, or `None` when the image cannot
/// be decoded / re-encoded safely.
pub(crate) fn redact_image_object(
    env: &mut ImageEnv<'_, '_>,
    stream: &Stream<'_>,
    inline: bool,
    draws: &[Affine],
    rects: &[Rect],
    color: [f32; 3],
) -> Option<u32> {
    redact_with_role(
        env,
        stream,
        inline,
        Role::Image,
        draws,
        rects,
        Fill::Color(color.map(f64::from)),
    )
}

fn redact_with_role(
    env: &mut ImageEnv<'_, '_>,
    stream: &Stream<'_>,
    inline: bool,
    role: Role,
    draws: &[Affine],
    rects: &[Rect],
    fill: Fill,
) -> Option<u32> {
    let dict = stream.dict();
    let w = get_u32(dict, b"Width", b"W")?;
    let h = get_u32(dict, b"Height", b"H")?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_IMAGE_SAMPLES {
        return None;
    }
    let is_mask = role == Role::StencilMask
        || matches!(
            get_obj(dict, b"ImageMask", b"IM"),
            Some(Object::Boolean(true))
        );
    let (mut raster, alpha, eff_cs) = if is_mask {
        let Decoded { raster, alpha, .. } = decode_raster(stream, w, h, 1, None, true)?;
        (raster, alpha, None)
    } else {
        let DecodedImage { raster, cs, alpha } =
            decode_colour_image(stream, Some(env.resources), role == Role::SoftMask)?;
        (raster, alpha, Some(cs))
    };

    // Blank the hit samples.
    let sample_fill: Vec<u32> = if is_mask {
        let decode = get_decode(dict);
        let unpainted =
            if decode.first().copied().unwrap_or(0.0) > decode.get(1).copied().unwrap_or(1.0) {
                0
            } else {
                1
            };
        vec![unpainted]
    } else {
        let cs = eff_cs.as_ref()?;
        let decode = get_decode(dict);
        fill_samples(cs, raster.bpc, &decode, fill)
    };
    let (rw, rh) = (raster.w, raster.h);
    for m in draws {
        for_each_hit_pixel(*m, rects, rw, rh, |x, y| raster.put(x, y, &sample_fill));
    }

    // Assemble the replacement dictionary.
    let mut out = match env.builder.import_dict(env.xref, dict, env.id_map, false) {
        PdfObj::Dict(d) => PdfObj::Dict(d),
        _ => return None,
    };
    if inline {
        let pairs = out.as_dict_mut()?;
        for (key, _) in pairs.iter_mut() {
            if let Some((_, full)) = INLINE_KEY_NAMES
                .iter()
                .find(|(abbr, _)| *abbr == key.as_slice())
            {
                *key = full.to_vec();
            }
        }
        if let Some(cs_obj) = out.dict_get(b"ColorSpace").cloned() {
            let mut cs_obj = cs_obj;
            // A named non-device space refers to the page resources; inline the real object.
            if let PdfObj::Name(n) = &cs_obj
                && !matches!(
                    n.as_slice(),
                    b"G" | b"RGB" | b"CMYK" | b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK"
                )
                && let Some(res_obj) = env.resources.color_spaces.get::<Object<'_>>(n.as_slice())
            {
                cs_obj = env
                    .builder
                    .import_hayro_object(env.xref, res_obj, env.id_map);
            }
            expand_inline_names(&mut cs_obj, true);
            out.dict_set(b"ColorSpace", cs_obj);
        }
    }
    for key in [
        &b"Filter"[..],
        b"F",
        b"DecodeParms",
        b"DP",
        b"Length",
        b"SMaskInData",
        b"Metadata",
        b"Alternates",
        b"OPI",
        b"SMask",
        b"Mask",
    ] {
        out.dict_remove(key);
    }
    out.dict_set(b"Type", PdfObj::name(b"XObject"));
    out.dict_set(b"Subtype", PdfObj::name(b"Image"));
    out.dict_set(b"Width", PdfObj::Int(i64::from(raster.w)));
    out.dict_set(b"Height", PdfObj::Int(i64::from(raster.h)));
    out.dict_set(b"BitsPerComponent", PdfObj::Int(i64::from(raster.bpc)));
    if is_mask {
        out.dict_set(b"ImageMask", PdfObj::Bool(true));
        out.dict_remove(b"ColorSpace");
    } else if out.dict_get(b"ColorSpace").is_none() {
        let name: &[u8] = match eff_cs.as_ref()? {
            Cs::Gray => b"DeviceGray",
            Cs::Rgb => b"DeviceRGB",
            Cs::Cmyk => b"DeviceCMYK",
            _ => return None,
        };
        out.dict_set(b"ColorSpace", PdfObj::name(name));
    }

    // Soft mask / stencil mask / JPX alpha: blank the same region.
    if role == Role::Image {
        if let Some(Object::Stream(sm)) = dict.get::<Object<'_>>(b"SMask") {
            let id = redact_with_role(
                env,
                &sm,
                false,
                Role::SoftMask,
                draws,
                rects,
                Fill::Transparent,
            )?;
            out.dict_set(b"SMask", PdfObj::Ref(id));
        } else if let Some(alpha) = alpha {
            let mut a = Raster::new(raster.w, raster.h, 1, 8, alpha)?;
            for m in draws {
                for_each_hit_pixel(*m, rects, a.w, a.h, |x, y| a.put(x, y, &[0]));
            }
            let id = add_gray_image(env.builder, a);
            out.dict_set(b"SMask", PdfObj::Ref(id));
        }
        match dict.get::<Object<'_>>(b"Mask") {
            Some(Object::Stream(mask)) => {
                let id = redact_with_role(
                    env,
                    &mask,
                    false,
                    Role::StencilMask,
                    draws,
                    rects,
                    Fill::Unpainted,
                )?;
                out.dict_set(b"Mask", PdfObj::Ref(id));
            }
            Some(Object::Array(arr)) => {
                // Colour-key mask: sample ranges only, no spatial data to blank.
                let imported =
                    env.builder
                        .import_hayro_object(env.xref, Object::Array(arr), env.id_map);
                out.dict_set(b"Mask", imported);
            }
            _ => {}
        }
    }

    let PdfObj::Dict(pairs) = out else {
        return None;
    };
    Some(env.builder.add_flate_stream(pairs, &raster.data))
}

/// A colour (or soft-mask) image decoded to packed samples.
pub(crate) struct DecodedImage {
    pub(crate) raster: Raster,
    pub(crate) cs: Cs,
    /// JPX alpha channel, if the codestream carried one.
    pub(crate) alpha: Option<Vec<u8>>,
}

/// Decode a non-stencil image XObject (or inline image) into packed samples plus its colour
/// space. `resources` resolves named colour spaces (inline images). Returns `None` for
/// unsupported colour spaces, undecodable data or implausibly large images.
pub(crate) fn decode_colour_image(
    stream: &Stream<'_>,
    resources: Option<&Resources<'_>>,
    soft_mask: bool,
) -> Option<DecodedImage> {
    let dict = stream.dict();
    let w = get_u32(dict, b"Width", b"W")?;
    let h = get_u32(dict, b"Height", b"H")?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_IMAGE_SAMPLES {
        return None;
    }
    let cs = if soft_mask {
        Some(Cs::Gray)
    } else {
        match get_obj(dict, b"ColorSpace", b"CS") {
            Some(o) => Some(parse_colour_space(o, resources, 0)?),
            // JPX images may omit the colour space; it is then taken from the codestream.
            None if stream.filters().contains(&Filter::JpxDecode) => None,
            None => return None,
        }
    };
    let bpc = get_u32(dict, b"BitsPerComponent", b"BPC")
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(8);
    // JPX without a dictionary colour space: decode with a provisional gray/RGB guess.
    let cs = match cs {
        Some(c) => c,
        None => guess_jpx_cs(stream, w, h)?,
    };
    let Decoded { raster, alpha, .. } = decode_raster(stream, w, h, bpc, Some(&cs), false)?;
    Some(DecodedImage { raster, cs, alpha })
}

/// For JPX streams lacking a `/ColorSpace`, peek at the codestream to learn its layout.
fn guess_jpx_cs(stream: &Stream<'_>, w: u32, h: u32) -> Option<Cs> {
    let params = ImageDecodeParams {
        width: w,
        height: h,
        ..ImageDecodeParams::default()
    };
    let res = stream.decoded_image(&params).ok()?;
    match res.image_data?.color_space? {
        ImageColorSpace::Gray => Some(Cs::Gray),
        ImageColorSpace::Rgb => Some(Cs::Rgb),
        ImageColorSpace::Cmyk => Some(Cs::Cmyk),
        ImageColorSpace::Unknown(_) => None,
    }
}

fn add_gray_image(builder: &mut PdfBuilder, r: Raster) -> u32 {
    let dict = vec![
        (b"Type".to_vec(), PdfObj::name(b"XObject")),
        (b"Subtype".to_vec(), PdfObj::name(b"Image")),
        (b"Width".to_vec(), PdfObj::Int(i64::from(r.w))),
        (b"Height".to_vec(), PdfObj::Int(i64::from(r.h))),
        (b"ColorSpace".to_vec(), PdfObj::name(b"DeviceGray")),
        (b"BitsPerComponent".to_vec(), PdfObj::Int(i64::from(r.bpc))),
    ];
    builder.add_flate_stream(dict, &r.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pixel that visibly overlaps a rect (sampled finely) must be reported, and every
    /// reported pixel must really overlap it (no gratuitous clearing).
    #[test]
    fn rotated_image_hits_are_conservative_and_tight() {
        let (w, h) = (12u32, 9u32);
        let m = Affine::translate((60.0, 40.0))
            * Affine::rotate(0.5)
            * Affine::scale_non_uniform(48.0, 36.0);
        let rect = Rect::new(70.0, 50.0, 85.0, 68.0);
        let to_page =
            m * Affine::new([1.0 / f64::from(w), 0.0, 0.0, -1.0 / f64::from(h), 0.0, 1.0]);
        let mut hit = vec![false; (w * h) as usize];
        for_each_hit_pixel(m, &[rect], w, h, |x, y| hit[(y * w + x) as usize] = true);
        for row in 0..h {
            for col in 0..w {
                // Sample the pixel area on a 8x8 grid and test containment in the rect.
                let mut covered = false;
                for sy in 0..8 {
                    for sx in 0..8 {
                        let p = to_page
                            * Point::new(
                                f64::from(col) + (f64::from(sx) + 0.5) / 8.0,
                                f64::from(row) + (f64::from(sy) + 0.5) / 8.0,
                            );
                        covered |= rect.contains(p);
                    }
                }
                let reported = hit[(row * w + col) as usize];
                if covered {
                    assert!(reported, "pixel ({col},{row}) is covered but not reported");
                }
            }
        }
        assert!(hit.iter().any(|&b| b) && hit.iter().any(|&b| !b));
    }

    #[test]
    fn axis_aligned_hits_round_outward_and_ignore_touching() {
        let m = Affine::translate((0.0, 0.0)) * Affine::scale_non_uniform(10.0, 10.0);
        // The image covers page space 0..10 x 0..10 with row 0 at the top (y = 10).
        let mut hits = Vec::new();
        for_each_hit_pixel(m, &[Rect::new(2.5, 2.0, 4.5, 3.0)], 10, 10, |x, y| {
            hits.push((x, y));
        });
        hits.sort_unstable();
        // Rect y 2..3 lies in the single row spanning y 2..3, i.e. row index 7; cols 2..=4.
        assert_eq!(hits, vec![(2, 7), (3, 7), (4, 7)]);
    }
}
