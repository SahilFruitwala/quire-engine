//! Page annotations (read, add, delete) and direct text/image stamping (JPEG & PNG).

use std::collections::HashMap;
use std::fmt::Write;
use std::io::Cursor;

use hayro::hayro_syntax::object::dict::keys::{A, ANNOTS, CONTENTS, RECT, S, SUBTYPE, URI};
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, Rect};

use crate::fonts::FontEmbedder;
use crate::forms::{
    add_page_xobjects, append_content_stream, escape_pdf_literal, pdf_rect_to_upright, q_balance,
};
use crate::ops::{
    SaveOptions, build_page_id_map, collect_named_dests, decode_pdf_text, encode_pdf_text,
    finalize_single_doc, graft_page, read_metadata, resolve_dest_page, upright_rect_to_pdf_box,
};
use crate::writer::{PdfBuilder, PdfObj};
use crate::{Document, EngineError};

/// Existing annotation summary on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationInfo {
    pub kind: String,
    /// Upright top-left bounding box `[x, y, w, h]` in page points.
    pub rect: [f32; 4],
    pub contents: String,
    /// External URI target for `/Link` annotations with a `/URI` action, if present.
    pub uri: Option<String>,
    /// Resolved 0-based destination page index for internal `/Link` annotations, if present.
    pub dest_page: Option<usize>,
}

/// Annotation to add onto a page (coordinates in upright page points, top-left origin).
#[derive(Debug, Clone)]
pub enum NewAnnotation {
    Highlight {
        rect: [f32; 4],
        color: [f32; 3],
        contents: Option<String>,
    },
    Underline {
        rect: [f32; 4],
        color: [f32; 3],
        contents: Option<String>,
    },
    StrikeOut {
        rect: [f32; 4],
        color: [f32; 3],
        contents: Option<String>,
    },
    Note {
        x: f32,
        y: f32,
        contents: String,
        color: [f32; 3],
    },
    Square {
        rect: [f32; 4],
        color: [f32; 3],
        border_width: f32,
    },
    FreeText {
        rect: [f32; 4],
        text: String,
        font_size: f32,
        color: [f32; 3],
    },
    Ink {
        /// Polylines in upright page points: `Vec<Vec<[x, y]>>`.
        strokes: Vec<Vec<[f32; 2]>>,
        color: [f32; 3],
        width: f32,
    },
}

/// Direct text stamp (or watermark) drawn onto a page's content stream.
#[derive(Debug, Clone)]
pub struct TextStamp {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub color: [f32; 3],
    /// Opacity in `0.0..=1.0` (defaults to `1.0`).
    pub opacity: f32,
    /// Counter-clockwise rotation angle in degrees (defaults to `0.0`).
    pub rotation: f32,
}

impl Default for TextStamp {
    fn default() -> Self {
        Self {
            text: String::new(),
            x: 0.0,
            y: 0.0,
            size: 12.0,
            color: [0.0, 0.0, 0.0],
            opacity: 1.0,
            rotation: 0.0,
        }
    }
}

/// Direct image stamp (JPEG or PNG) embedded as a PDF Image XObject on a page.
#[derive(Debug, Clone)]
pub struct ImageStamp {
    pub bytes: Vec<u8>,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Read annotations on a 0-based page.
pub fn read_annotations(
    doc: &Document,
    page_index: usize,
) -> Result<Vec<AnnotationInfo>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    let page = pages
        .get(page_index)
        .ok_or_else(|| EngineError::PageOutOfRange {
            page: page_index,
            count: pages.len(),
        })?;
    let xref = pdf.xref();
    let Some(annots) = page.raw().get::<Array<'_>>(ANNOTS) else {
        return Ok(Vec::new());
    };

    let page_id_map = build_page_id_map(pdf);
    let named_dests = xref
        .get::<Dict<'_>>(xref.root_id())
        .map(|root| collect_named_dests(pdf, &root, &page_id_map))
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in annots.raw_iter() {
        let dict = match item {
            MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
            MaybeRef::NotRef(Object::Dict(d)) => Some(d),
            _ => None,
        };
        let Some(d) = dict else {
            continue;
        };
        let kind = d
            .get::<Name<'_>>(SUBTYPE)
            .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
            .unwrap_or_else(|| "Unknown".to_string());
        let rect = d
            .get::<Rect>(RECT)
            .map(|r| pdf_rect_to_upright(r, page))
            .unwrap_or([0.0; 4]);
        let contents = d
            .get::<hayro::hayro_syntax::object::String<'_>>(CONTENTS)
            .map(|s| decode_pdf_text(s.as_bytes()))
            .unwrap_or_default();
        let uri = d.get::<Dict<'_>>(A).and_then(|action| {
            if action.get::<Name<'_>>(S).as_deref() == Some(b"URI") {
                action
                    .get::<hayro::hayro_syntax::object::String<'_>>(URI)
                    .map(|s| decode_pdf_text(s.as_bytes()))
            } else {
                None
            }
        });
        let dest_page = resolve_dest_page(&d, &page_id_map, &named_dests);
        out.push(AnnotationInfo {
            kind,
            rect,
            contents,
            uri,
            dest_page,
        });
    }
    Ok(out)
}

/// Add one or more annotations to `page_index` and return new PDF bytes.
pub fn add_annotations(
    doc: &Document,
    page_index: usize,
    new_annots: &[NewAnnotation],
    font: Option<&[u8]>,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    if page_index >= pages.len() {
        return Err(EngineError::PageOutOfRange {
            page: page_index,
            count: pages.len(),
        });
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());

    let helv_id = add_helvetica_font(&mut builder);
    let mut embedded = font
        .map(|bytes| FontEmbedder::new(&mut builder, bytes))
        .transpose()?;

    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if idx == page_index {
            let cb = page.intersected_crop_box();
            let (base_w, base_h) = page.base_dimensions();
            let rot = page.rotation();

            let mut existing_annots = builder
                .get(pid)
                .and_then(|p| p.dict_get(b"Annots"))
                .and_then(|a| builder.resolve(a))
                .and_then(|a| a.as_array())
                .map(|a| a.to_vec())
                .unwrap_or_default();

            for annot in new_annots {
                let aid = build_annotation_obj(
                    &mut builder,
                    annot,
                    cb.x0,
                    cb.y0,
                    f64::from(base_w),
                    f64::from(base_h),
                    rot,
                    helv_id,
                    embedded.as_mut(),
                );
                existing_annots.push(PdfObj::Ref(aid));
            }

            if let Some(pobj) = builder.get_mut(pid) {
                pobj.dict_set(b"Annots", PdfObj::Array(existing_annots));
            }
        }
        page_ids.push(pid);
    }
    if let Some(font) = embedded.filter(FontEmbedder::is_used) {
        font.finish(&mut builder)?;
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

/// Delete annotation at `annot_index` on `page_index` and return new PDF bytes.
pub fn delete_annotation(
    doc: &Document,
    page_index: usize,
    annot_index: usize,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    if page_index >= pages.len() {
        return Err(EngineError::PageOutOfRange {
            page: page_index,
            count: pages.len(),
        });
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());

    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if idx == page_index {
            let mut annots = builder
                .get(pid)
                .and_then(|p| p.dict_get(b"Annots"))
                .and_then(|a| builder.resolve(a))
                .and_then(|a| a.as_array())
                .map(|a| a.to_vec())
                .unwrap_or_default();
            if annot_index >= annots.len() {
                return Err(EngineError::InvalidArgument(format!(
                    "annotation index {annot_index} out of range (count: {})",
                    annots.len()
                )));
            }
            annots.remove(annot_index);
            if let Some(pobj) = builder.get_mut(pid) {
                if annots.is_empty() {
                    pobj.dict_remove(b"Annots");
                } else {
                    pobj.dict_set(b"Annots", PdfObj::Array(annots));
                }
            }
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

/// Draw a text stamp (or watermark) directly onto a page's content stream.
pub fn stamp_text(
    doc: &Document,
    page_index: usize,
    stamp: &TextStamp,
    font: Option<&[u8]>,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    validate_text_stamp(stamp)?;
    let pdf = doc.pdf();
    let pages = pdf.pages();
    if page_index >= pages.len() {
        return Err(EngineError::PageOutOfRange {
            page: page_index,
            count: pages.len(),
        });
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());

    let helv_id = add_helvetica_font(&mut builder);
    let mut embedded = font
        .map(|bytes| FontEmbedder::new(&mut builder, bytes))
        .transpose()?;

    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if idx == page_index {
            let cm = page_stamp_cm(page, stamp.x, stamp.y, stamp.size);
            let (shown, stamp_font_id) = match embedded.as_mut() {
                Some(e) => (e.encode(&stamp.text), e.font_id()),
                None => (format!("({})", escape_pdf_literal(&stamp.text)), helv_id),
            };
            let gs_name = if stamp.opacity < 0.999 {
                let gs_id = add_opacity_ext_gstate(&mut builder, stamp.opacity);
                add_page_ext_gstate(&mut builder, pid, b"QStampGS", gs_id);
                Some("QStampGS")
            } else {
                None
            };
            let ops = text_stamp_ops(stamp, &cm, &shown, "QStampHelv", gs_name);
            let stream_id = builder.add_flate_stream(Vec::new(), ops.as_bytes());
            append_content_stream(&mut builder, pid, stream_id, q_balance(page));
            add_page_font(&mut builder, pid, b"QStampHelv", stamp_font_id);
        }
        page_ids.push(pid);
    }
    if let Some(font) = embedded.filter(FontEmbedder::is_used) {
        font.finish(&mut builder)?;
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

/// Embed a JPEG or PNG image onto `page_index` at upright `[x, y, w, h]` points.
pub fn stamp_image(
    doc: &Document,
    page_index: usize,
    stamp: &ImageStamp,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    validate_image_size(stamp.w, stamp.h)?;
    let pdf = doc.pdf();
    let pages = pdf.pages();
    if page_index >= pages.len() {
        return Err(EngineError::PageOutOfRange {
            page: page_index,
            count: pages.len(),
        });
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());

    let img_xobj_id = build_image_xobject(&mut builder, &stamp.bytes)?;

    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if idx == page_index {
            let cm = page_stamp_cm(page, stamp.x, stamp.y, stamp.h);
            let ops = image_stamp_ops(stamp.w, stamp.h, &cm, "QStampImg");
            let stream_id = builder.add_flate_stream(Vec::new(), ops.as_bytes());
            append_content_stream(&mut builder, pid, stream_id, q_balance(page));
            add_page_xobjects(
                &mut builder,
                pid,
                vec![(b"QStampImg".to_vec(), PdfObj::Ref(img_xobj_id))],
            );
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

/// Shared stamp validation, used by `stamp_text` and `draw`.
pub(crate) fn validate_text_stamp(stamp: &TextStamp) -> Result<(), EngineError> {
    if !stamp.size.is_finite() || stamp.size <= 0.0 {
        return Err(EngineError::InvalidArgument(
            "stamp text size must be finite and > 0".to_string(),
        ));
    }
    if !stamp.opacity.is_finite() || !(0.0..=1.0).contains(&stamp.opacity) {
        return Err(EngineError::InvalidArgument(
            "stamp text opacity must be finite and in 0..=1".to_string(),
        ));
    }
    if !stamp.rotation.is_finite() {
        return Err(EngineError::InvalidArgument(
            "stamp text rotation must be finite".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_image_size(w: f32, h: f32) -> Result<(), EngineError> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(EngineError::InvalidArgument(
            "image stamp w and h must be finite and > 0".to_string(),
        ));
    }
    Ok(())
}

/// The unrotated-user-space matrix for a stamp whose upright anchor is `(x, y)` and whose local
/// frame is `h` points tall (see [`upright_origin_cm`]).
pub(crate) fn page_stamp_cm(
    page: &hayro::hayro_syntax::page::Page<'_>,
    x: f32,
    y: f32,
    h: f32,
) -> [f64; 6] {
    let cb = page.intersected_crop_box();
    let (base_w, base_h) = page.base_dimensions();
    upright_origin_cm(
        f64::from(x),
        f64::from(y),
        f64::from(h),
        cb.x0,
        cb.y0,
        f64::from(base_w),
        f64::from(base_h),
        page.rotation(),
    )
}

/// The `q ... Q` block that draws one text stamp. `shown` is the already encoded string operand.
pub(crate) fn text_stamp_ops(
    stamp: &TextStamp,
    cm: &[f64; 6],
    shown: &str,
    font_name: &str,
    gs_name: Option<&str>,
) -> String {
    let [r, g, b] = stamp.color;
    let mut ops = format!(
        "q\n{:.4} {:.4} {:.4} {:.4} {:.2} {:.2} cm\n",
        cm[0], cm[1], cm[2], cm[3], cm[4], cm[5]
    );
    if stamp.rotation.abs() > 1e-3 {
        let rad = f64::from(stamp.rotation).to_radians();
        let (sin, cos) = rad.sin_cos();
        let _ = writeln!(ops, "{cos:.4} {sin:.4} {:.4} {cos:.4} 0 0 cm", -sin);
    }
    if let Some(gs) = gs_name {
        let _ = writeln!(ops, "/{gs} gs");
    }
    let _ = write!(
        ops,
        "{r:.3} {g:.3} {b:.3} rg\nBT\n/{font_name} {:.2} Tf\n0 0 Td\n{shown} Tj\nET\nQ\n",
        stamp.size
    );
    ops
}

/// The `q ... Q` block that draws one image XObject scaled to `w` x `h`.
pub(crate) fn image_stamp_ops(w: f32, h: f32, cm: &[f64; 6], name: &str) -> String {
    format!(
        "q\n{:.4} {:.4} {:.4} {:.4} {:.2} {:.2} cm\n{w:.2} 0 0 {h:.2} 0 0 cm\n/{name} Do\nQ\n",
        cm[0], cm[1], cm[2], cm[3], cm[4], cm[5]
    )
}

pub(crate) fn add_helvetica_font(builder: &mut PdfBuilder) -> u32 {
    builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Font")),
        (b"Subtype".to_vec(), PdfObj::name(b"Type1")),
        (b"BaseFont".to_vec(), PdfObj::name(b"Helvetica")),
    ]))
}

fn add_opacity_ext_gstate(builder: &mut PdfBuilder, opacity: f32) -> u32 {
    builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"ExtGState")),
        (b"ca".to_vec(), PdfObj::Real(f64::from(opacity))),
        (b"CA".to_vec(), PdfObj::Real(f64::from(opacity))),
    ]))
}

/// Affine matrix `[a, b, c, d, e, f]` mapping a local upright coordinate frame whose origin is
/// at upright `(x, y + h)` (with `+X` right and `+Y` up) into unrotated PDF user space.
#[allow(clippy::too_many_arguments)]
fn upright_origin_cm(
    x: f64,
    y: f64,
    h: f64,
    cb_x0: f64,
    cb_y0: f64,
    base_w: f64,
    base_h: f64,
    rot: hayro::hayro_syntax::page::Rotation,
) -> [f64; 6] {
    use hayro::hayro_syntax::page::Rotation;
    match rot {
        Rotation::None => [1.0, 0.0, 0.0, 1.0, cb_x0 + x, cb_y0 + base_h - (y + h)],
        Rotation::Horizontal => [0.0, 1.0, -1.0, 0.0, cb_x0 + y + h, cb_y0 + x],
        Rotation::Flipped => [-1.0, 0.0, 0.0, -1.0, cb_x0 + base_w - x, cb_y0 + y + h],
        Rotation::FlippedHorizontal => [
            0.0,
            -1.0,
            1.0,
            0.0,
            cb_x0 + base_w - (y + h),
            cb_y0 + base_h - x,
        ],
    }
}

fn add_page_ext_gstate(builder: &mut PdfBuilder, page_id: u32, name: &[u8], gs_id: u32) {
    let res_obj = builder
        .get(page_id)
        .and_then(|p| p.dict_get(b"Resources"))
        .and_then(|r| builder.resolve(r))
        .cloned()
        .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
    let mut res = match res_obj {
        PdfObj::Dict(d) => PdfObj::Dict(d),
        _ => PdfObj::Dict(Vec::new()),
    };
    let mut gstates = res
        .dict_get(b"ExtGState")
        .and_then(|g| builder.resolve(g))
        .cloned()
        .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
    gstates.dict_set(name, PdfObj::Ref(gs_id));
    res.dict_set(b"ExtGState", gstates);
    if let Some(pobj) = builder.get_mut(page_id) {
        pobj.dict_set(b"Resources", res);
    }
}

pub(crate) fn build_image_xobject(
    builder: &mut PdfBuilder,
    bytes: &[u8],
) -> Result<u32, EngineError> {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        // JPEG: parse SOF marker for dimensions and channels, embed raw DCTDecode stream.
        let (w, h, comps) = parse_jpeg_dimensions(bytes)
            .ok_or_else(|| EngineError::InvalidArgument("invalid JPEG image bytes".to_string()))?;
        let cs = match comps {
            1 => b"DeviceGray".as_slice(),
            4 => b"DeviceCMYK".as_slice(),
            _ => b"DeviceRGB".as_slice(),
        };
        let id = builder.add(PdfObj::Stream {
            dict: vec![
                (b"Type".to_vec(), PdfObj::name(b"XObject")),
                (b"Subtype".to_vec(), PdfObj::name(b"Image")),
                (b"Width".to_vec(), PdfObj::Int(i64::from(w))),
                (b"Height".to_vec(), PdfObj::Int(i64::from(h))),
                (b"ColorSpace".to_vec(), PdfObj::name(cs)),
                (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
                (b"Filter".to_vec(), PdfObj::name(b"DCTDecode")),
            ],
            data: bytes.to_vec(),
        });
        return Ok(id);
    }

    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|e| EngineError::InvalidArgument(format!("invalid PNG image: {e}")))?;
        let mut buf = vec![0; reader.output_buffer_size().unwrap_or(0)];
        let info = reader
            .next_frame(&mut buf)
            .map_err(|e| EngineError::InvalidArgument(format!("PNG decode failed: {e}")))?;
        let pixels = &buf[..info.buffer_size()];

        let (rgb, alpha, cs) = match info.color_type {
            png::ColorType::Rgb => (pixels.to_vec(), None, b"DeviceRGB".as_slice()),
            png::ColorType::Grayscale => (pixels.to_vec(), None, b"DeviceGray".as_slice()),
            png::ColorType::Rgba => {
                let mut c = Vec::with_capacity((pixels.len() / 4) * 3);
                let mut a = Vec::with_capacity(pixels.len() / 4);
                for px in pixels.as_chunks::<4>().0 {
                    c.extend_from_slice(&px[..3]);
                    a.push(px[3]);
                }
                (c, Some(a), b"DeviceRGB".as_slice())
            }
            png::ColorType::GrayscaleAlpha => {
                let mut c = Vec::with_capacity(pixels.len() / 2);
                let mut a = Vec::with_capacity(pixels.len() / 2);
                for px in pixels.as_chunks::<2>().0 {
                    c.push(px[0]);
                    a.push(px[1]);
                }
                (c, Some(a), b"DeviceGray".as_slice())
            }
            _ => {
                return Err(EngineError::InvalidArgument(
                    "unsupported PNG color type".to_string(),
                ));
            }
        };

        let mut dict = vec![
            (b"Type".to_vec(), PdfObj::name(b"XObject")),
            (b"Subtype".to_vec(), PdfObj::name(b"Image")),
            (b"Width".to_vec(), PdfObj::Int(i64::from(info.width))),
            (b"Height".to_vec(), PdfObj::Int(i64::from(info.height))),
            (b"ColorSpace".to_vec(), PdfObj::name(cs)),
            (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
        ];
        if let Some(alpha_bytes) = alpha {
            let smask_id = builder.add_flate_stream(
                vec![
                    (b"Type".to_vec(), PdfObj::name(b"XObject")),
                    (b"Subtype".to_vec(), PdfObj::name(b"Image")),
                    (b"Width".to_vec(), PdfObj::Int(i64::from(info.width))),
                    (b"Height".to_vec(), PdfObj::Int(i64::from(info.height))),
                    (b"ColorSpace".to_vec(), PdfObj::name(b"DeviceGray")),
                    (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
                ],
                &alpha_bytes,
            );
            dict.push((b"SMask".to_vec(), PdfObj::Ref(smask_id)));
        }
        return Ok(builder.add_flate_stream(dict, &rgb));
    }

    Err(EngineError::InvalidArgument(
        "image stamp supports JPEG and PNG formats only".to_string(),
    ))
}

fn parse_jpeg_dimensions(data: &[u8]) -> Option<(u16, u16, u8)> {
    let mut i = 2;
    while i + 4 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        ) && i + 9 < data.len()
        {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]);
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]);
            let comps = data[i + 9];
            return Some((w, h, comps));
        }
        let seg_len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if seg_len < 2 {
            break;
        }
        i += 2 + seg_len;
    }
    None
}

fn add_page_font(builder: &mut PdfBuilder, page_id: u32, name: &[u8], font_id: u32) {
    let res_obj = builder
        .get(page_id)
        .and_then(|p| p.dict_get(b"Resources"))
        .and_then(|r| builder.resolve(r))
        .cloned()
        .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
    let mut res = match res_obj {
        PdfObj::Dict(d) => PdfObj::Dict(d),
        _ => PdfObj::Dict(Vec::new()),
    };
    let mut fonts = res
        .dict_get(b"Font")
        .and_then(|f| builder.resolve(f))
        .cloned()
        .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
    fonts.dict_set(name, PdfObj::Ref(font_id));
    res.dict_set(b"Font", fonts);
    if let Some(pobj) = builder.get_mut(page_id) {
        pobj.dict_set(b"Resources", res);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_annotation_obj(
    builder: &mut PdfBuilder,
    annot: &NewAnnotation,
    cb_x0: f64,
    cb_y0: f64,
    base_w: f64,
    base_h: f64,
    rot: hayro::hayro_syntax::page::Rotation,
    helv_id: u32,
    embedded: Option<&mut FontEmbedder>,
) -> u32 {
    match annot {
        NewAnnotation::Highlight {
            rect,
            color,
            contents,
        }
        | NewAnnotation::Underline {
            rect,
            color,
            contents,
        }
        | NewAnnotation::StrikeOut {
            rect,
            color,
            contents,
        } => {
            let subtype: &[u8] = match annot {
                NewAnnotation::Highlight { .. } => b"Highlight",
                NewAnnotation::Underline { .. } => b"Underline",
                _ => b"StrikeOut",
            };
            let b = upright_rect_to_pdf_box(*rect, cb_x0, cb_y0, base_w, base_h, rot);
            let w = (b[2] - b[0]).abs().max(1.0);
            let h = (b[3] - b[1]).abs().max(1.0);
            let [r, g, bl] = *color;
            let ap_ops = match subtype {
                b"Highlight" => {
                    format!("q /GS0 gs {r:.3} {g:.3} {bl:.3} rg 0 0 {w:.2} {h:.2} re f Q\n")
                }
                b"Underline" => format!("q {r:.3} {g:.3} {bl:.3} RG 1 w 0 1 m {w:.2} 1 l S Q\n"),
                _ => format!(
                    "q {r:.3} {g:.3} {bl:.3} RG 1 w 0 {:.2} m {w:.2} {:.2} l S Q\n",
                    h * 0.5,
                    h * 0.5
                ),
            };
            let gs_id = builder.add(PdfObj::Dict(vec![
                (b"Type".to_vec(), PdfObj::name(b"ExtGState")),
                (b"ca".to_vec(), PdfObj::Real(0.35)),
                (b"BM".to_vec(), PdfObj::name(b"Multiply")),
            ]));
            let ap_id = builder.add_flate_stream(
                vec![
                    (b"Type".to_vec(), PdfObj::name(b"XObject")),
                    (b"Subtype".to_vec(), PdfObj::name(b"Form")),
                    (
                        b"BBox".to_vec(),
                        PdfObj::Array(vec![
                            PdfObj::Int(0),
                            PdfObj::Int(0),
                            PdfObj::Real(w),
                            PdfObj::Real(h),
                        ]),
                    ),
                    (
                        b"Resources".to_vec(),
                        PdfObj::Dict(vec![(
                            b"ExtGState".to_vec(),
                            PdfObj::Dict(vec![(b"GS0".to_vec(), PdfObj::Ref(gs_id))]),
                        )]),
                    ),
                ],
                ap_ops.as_bytes(),
            );
            let mut d = vec![
                (b"Type".to_vec(), PdfObj::name(b"Annot")),
                (b"Subtype".to_vec(), PdfObj::name(subtype)),
                (b"F".to_vec(), PdfObj::Int(4)),
                (
                    b"Rect".to_vec(),
                    PdfObj::Array(b.iter().map(|&v| PdfObj::Real(v)).collect()),
                ),
                (
                    b"QuadPoints".to_vec(),
                    PdfObj::Array(vec![
                        PdfObj::Real(b[0]),
                        PdfObj::Real(b[3]),
                        PdfObj::Real(b[2]),
                        PdfObj::Real(b[3]),
                        PdfObj::Real(b[0]),
                        PdfObj::Real(b[1]),
                        PdfObj::Real(b[2]),
                        PdfObj::Real(b[1]),
                    ]),
                ),
                (
                    b"C".to_vec(),
                    PdfObj::Array(vec![
                        PdfObj::Real(f64::from(r)),
                        PdfObj::Real(f64::from(g)),
                        PdfObj::Real(f64::from(bl)),
                    ]),
                ),
                (
                    b"AP".to_vec(),
                    PdfObj::Dict(vec![(b"N".to_vec(), PdfObj::Ref(ap_id))]),
                ),
            ];
            if let Some(c) = contents {
                d.push((b"Contents".to_vec(), PdfObj::Str(encode_pdf_text(c))));
            }
            builder.add(PdfObj::Dict(d))
        }
        NewAnnotation::Note {
            x,
            y,
            contents,
            color,
        } => {
            let b =
                upright_rect_to_pdf_box([*x, *y, 20.0, 20.0], cb_x0, cb_y0, base_w, base_h, rot);
            let [r, g, bl] = *color;
            builder.add(PdfObj::Dict(vec![
                (b"Type".to_vec(), PdfObj::name(b"Annot")),
                (b"Subtype".to_vec(), PdfObj::name(b"Text")),
                (b"F".to_vec(), PdfObj::Int(4)),
                (
                    b"Rect".to_vec(),
                    PdfObj::Array(b.iter().map(|&v| PdfObj::Real(v)).collect()),
                ),
                (b"Contents".to_vec(), PdfObj::Str(encode_pdf_text(contents))),
                (
                    b"C".to_vec(),
                    PdfObj::Array(vec![
                        PdfObj::Real(f64::from(r)),
                        PdfObj::Real(f64::from(g)),
                        PdfObj::Real(f64::from(bl)),
                    ]),
                ),
                (b"Name".to_vec(), PdfObj::name(b"Comment")),
            ]))
        }
        NewAnnotation::Square {
            rect,
            color,
            border_width,
        } => {
            let b = upright_rect_to_pdf_box(*rect, cb_x0, cb_y0, base_w, base_h, rot);
            let w = (b[2] - b[0]).abs().max(1.0);
            let h = (b[3] - b[1]).abs().max(1.0);
            let lw = border_width.max(0.5);
            let [r, g, bl] = *color;
            let ops = format!(
                "q {r:.3} {g:.3} {bl:.3} RG {lw:.2} w {:.2} {:.2} {:.2} {:.2} re S Q\n",
                lw * 0.5,
                lw * 0.5,
                (w - f64::from(lw)).max(0.5),
                (h - f64::from(lw)).max(0.5),
            );
            let ap_id = builder.add_flate_stream(
                vec![
                    (b"Type".to_vec(), PdfObj::name(b"XObject")),
                    (b"Subtype".to_vec(), PdfObj::name(b"Form")),
                    (
                        b"BBox".to_vec(),
                        PdfObj::Array(vec![
                            PdfObj::Int(0),
                            PdfObj::Int(0),
                            PdfObj::Real(w),
                            PdfObj::Real(h),
                        ]),
                    ),
                ],
                ops.as_bytes(),
            );
            builder.add(PdfObj::Dict(vec![
                (b"Type".to_vec(), PdfObj::name(b"Annot")),
                (b"Subtype".to_vec(), PdfObj::name(b"Square")),
                (b"F".to_vec(), PdfObj::Int(4)),
                (
                    b"Rect".to_vec(),
                    PdfObj::Array(b.iter().map(|&v| PdfObj::Real(v)).collect()),
                ),
                (
                    b"C".to_vec(),
                    PdfObj::Array(vec![
                        PdfObj::Real(f64::from(r)),
                        PdfObj::Real(f64::from(g)),
                        PdfObj::Real(f64::from(bl)),
                    ]),
                ),
                (
                    b"BS".to_vec(),
                    PdfObj::Dict(vec![(b"W".to_vec(), PdfObj::Real(f64::from(lw)))]),
                ),
                (
                    b"AP".to_vec(),
                    PdfObj::Dict(vec![(b"N".to_vec(), PdfObj::Ref(ap_id))]),
                ),
            ]))
        }
        NewAnnotation::FreeText {
            rect,
            text,
            font_size,
            color,
        } => {
            let b = upright_rect_to_pdf_box(*rect, cb_x0, cb_y0, base_w, base_h, rot);
            let w = (b[2] - b[0]).abs().max(1.0);
            let h = (b[3] - b[1]).abs().max(1.0);
            let fs = font_size.clamp(6.0, 72.0);
            let [r, g, bl] = *color;
            let (shown, text_font_id) = match embedded {
                Some(e) => (e.encode(text), e.font_id()),
                None => (format!("({})", escape_pdf_literal(text)), helv_id),
            };
            let y_pos = (h - f64::from(fs)).max(2.0);
            let ops = format!(
                "q BT /Helv {fs:.2} Tf {r:.3} {g:.3} {bl:.3} rg 2 {y_pos:.2} Td {shown} Tj ET Q\n"
            );
            let ap_id = builder.add_flate_stream(
                vec![
                    (b"Type".to_vec(), PdfObj::name(b"XObject")),
                    (b"Subtype".to_vec(), PdfObj::name(b"Form")),
                    (
                        b"BBox".to_vec(),
                        PdfObj::Array(vec![
                            PdfObj::Int(0),
                            PdfObj::Int(0),
                            PdfObj::Real(w),
                            PdfObj::Real(h),
                        ]),
                    ),
                    (
                        b"Resources".to_vec(),
                        PdfObj::Dict(vec![(
                            b"Font".to_vec(),
                            PdfObj::Dict(vec![(b"Helv".to_vec(), PdfObj::Ref(text_font_id))]),
                        )]),
                    ),
                ],
                ops.as_bytes(),
            );
            let da = format!("/Helv {fs:.1} Tf {r:.3} {g:.3} {bl:.3} rg");
            builder.add(PdfObj::Dict(vec![
                (b"Type".to_vec(), PdfObj::name(b"Annot")),
                (b"Subtype".to_vec(), PdfObj::name(b"FreeText")),
                (b"F".to_vec(), PdfObj::Int(4)),
                (
                    b"Rect".to_vec(),
                    PdfObj::Array(b.iter().map(|&v| PdfObj::Real(v)).collect()),
                ),
                (b"Contents".to_vec(), PdfObj::Str(encode_pdf_text(text))),
                (b"DA".to_vec(), PdfObj::Str(da.into_bytes())),
                (
                    b"AP".to_vec(),
                    PdfObj::Dict(vec![(b"N".to_vec(), PdfObj::Ref(ap_id))]),
                ),
            ]))
        }
        NewAnnotation::Ink {
            strokes,
            color,
            width,
        } => {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut pdf_strokes: Vec<Vec<[f64; 2]>> = Vec::new();
            for stroke in strokes {
                let mut pts = Vec::new();
                for &[sx, sy] in stroke {
                    let b = upright_rect_to_pdf_box(
                        [sx, sy, 0.0, 0.0],
                        cb_x0,
                        cb_y0,
                        base_w,
                        base_h,
                        rot,
                    );
                    let px = b[0];
                    let py = b[1];
                    min_x = min_x.min(px);
                    min_y = min_y.min(py);
                    max_x = max_x.max(px);
                    max_y = max_y.max(py);
                    pts.push([px, py]);
                }
                if !pts.is_empty() {
                    pdf_strokes.push(pts);
                }
            }
            if !min_x.is_finite() {
                min_x = 0.0;
                min_y = 0.0;
                max_x = 1.0;
                max_y = 1.0;
            }
            let lw = f64::from(width.max(0.5));
            let bx0 = min_x - lw;
            let by0 = min_y - lw;
            let bx1 = max_x + lw;
            let by1 = max_y + lw;
            let [r, g, bl] = *color;

            let mut ops = format!("q {r:.3} {g:.3} {bl:.3} RG {lw:.2} w 1 J 1 j\n");
            let mut ink_list = Vec::new();
            for pts in &pdf_strokes {
                let mut arr = Vec::with_capacity(pts.len() * 2);
                for (i, &[px, py]) in pts.iter().enumerate() {
                    arr.push(PdfObj::Real(px));
                    arr.push(PdfObj::Real(py));
                    let lx = px - bx0;
                    let ly = py - by0;
                    if i == 0 {
                        let _ = writeln!(ops, "{lx:.2} {ly:.2} m");
                    } else {
                        let _ = writeln!(ops, "{lx:.2} {ly:.2} l");
                    }
                }
                ops.push_str("S\n");
                ink_list.push(PdfObj::Array(arr));
            }
            ops.push_str("Q\n");

            let ap_id = builder.add_flate_stream(
                vec![
                    (b"Type".to_vec(), PdfObj::name(b"XObject")),
                    (b"Subtype".to_vec(), PdfObj::name(b"Form")),
                    (
                        b"BBox".to_vec(),
                        PdfObj::Array(vec![
                            PdfObj::Int(0),
                            PdfObj::Int(0),
                            PdfObj::Real((bx1 - bx0).max(1.0)),
                            PdfObj::Real((by1 - by0).max(1.0)),
                        ]),
                    ),
                ],
                ops.as_bytes(),
            );

            builder.add(PdfObj::Dict(vec![
                (b"Type".to_vec(), PdfObj::name(b"Annot")),
                (b"Subtype".to_vec(), PdfObj::name(b"Ink")),
                (b"F".to_vec(), PdfObj::Int(4)),
                (
                    b"Rect".to_vec(),
                    PdfObj::Array(vec![
                        PdfObj::Real(bx0),
                        PdfObj::Real(by0),
                        PdfObj::Real(bx1),
                        PdfObj::Real(by1),
                    ]),
                ),
                (b"InkList".to_vec(), PdfObj::Array(ink_list)),
                (
                    b"C".to_vec(),
                    PdfObj::Array(vec![
                        PdfObj::Real(f64::from(r)),
                        PdfObj::Real(f64::from(g)),
                        PdfObj::Real(f64::from(bl)),
                    ]),
                ),
                (
                    b"BS".to_vec(),
                    PdfObj::Dict(vec![(b"W".to_vec(), PdfObj::Real(lw))]),
                ),
                (
                    b"AP".to_vec(),
                    PdfObj::Dict(vec![(b"N".to_vec(), PdfObj::Ref(ap_id))]),
                ),
            ]))
        }
    }
}

pub fn annotations_to_json(annots: &[AnnotationInfo]) -> String {
    let mut out = String::with_capacity(annots.len() * 80 + 2);
    out.push('[');
    for (idx, a) in annots.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"kind\":\"");
        crate::text::write_json_escaped(&a.kind, &mut out);
        let _ = write!(
            out,
            "\",\"rect\":[{:.2},{:.2},{:.2},{:.2}],\"contents\":\"",
            a.rect[0], a.rect[1], a.rect[2], a.rect[3]
        );
        crate::text::write_json_escaped(&a.contents, &mut out);
        out.push_str("\",\"uri\":");
        match &a.uri {
            Some(u) => {
                out.push('"');
                crate::text::write_json_escaped(u, &mut out);
                out.push('"');
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"destPage\":");
        match a.dest_page {
            Some(p) => {
                let _ = write!(out, "{p}");
            }
            None => out.push_str("null"),
        }
        out.push('}');
    }
    out.push(']');
    out
}
