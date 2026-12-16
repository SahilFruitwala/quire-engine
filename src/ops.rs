//! Document-level & page-level operations: graft/merge/split/reorder/delete, rotate, crop,
//! blank page insertion, metadata, outlines/bookmarks, search, and lossless save/compress.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use hayro::hayro_syntax::object::dict::keys::{A, D, DEST, FIRST, NEXT, OUTLINES, S, TITLE};
use hayro::hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier};
use hayro::hayro_syntax::page::Rotation;
use hayro::hayro_syntax::Pdf;

use crate::writer::{PdfBuilder, PdfObj};
use crate::{Document, EngineError};

/// Document metadata (`/Info` dictionary).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
}

/// A bookmark / outline tree node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineItem {
    pub title: String,
    /// 0-based target page index, if resolvable.
    pub page: Option<usize>,
    pub children: Vec<OutlineItem>,
}

/// A document-wide search hit.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchMatch {
    pub page: usize,
    pub str: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Options for saving/optimizing a PDF.
#[derive(Debug, Clone, Copy, Default)]
pub struct SaveOptions {
    /// Lossless Flate compression of unfiltered streams + unreachable object GC.
    pub compress: bool,
}

/// Read `/Info` metadata from an opened `Pdf`.
pub fn read_metadata(pdf: &Pdf) -> Metadata {
    let meta = pdf.metadata();
    let decode = |opt: Option<&[u8]>| opt.map(decode_pdf_text).filter(|s| !s.is_empty());
    Metadata {
        title: decode(meta.title.as_deref()),
        author: decode(meta.author.as_deref()),
        subject: decode(meta.subject.as_deref()),
        keywords: decode(meta.keywords.as_deref()),
        creator: decode(meta.creator.as_deref()),
        producer: decode(meta.producer.as_deref()),
    }
}

/// Read the `/Outlines` bookmark tree from an opened `Pdf`.
pub fn read_outline(pdf: &Pdf) -> Vec<OutlineItem> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(outlines) = root.get::<Dict<'_>>(OUTLINES) else {
        return Vec::new();
    };

    // Map each page's indirect object ID -> 0-based page index.
    let mut page_id_map = HashMap::new();
    for (idx, page) in pdf.pages().iter().enumerate() {
        if let Some(id) = page.raw().obj_id() {
            page_id_map.insert(id, idx);
        }
    }

    let mut visited = HashSet::new();
    walk_outline_siblings(xref, &outlines, &page_id_map, &mut visited, 0)
}

fn walk_outline_siblings(
    xref: &hayro::hayro_syntax::xref::XRef,
    parent: &Dict<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
    visited: &mut HashSet<ObjectIdentifier>,
    depth: usize,
) -> Vec<OutlineItem> {
    if depth > 32 {
        return Vec::new();
    }
    let mut items = Vec::new();
    let mut cur_ref = parent.get_ref(FIRST);
    while let Some(obj_ref) = cur_ref {
        let oid: ObjectIdentifier = obj_ref.into();
        if !visited.insert(oid) {
            break;
        }
        let Some(dict) = xref.get::<Dict<'_>>(oid) else {
            break;
        };
        let title = dict
            .get::<hayro::hayro_syntax::object::String<'_>>(TITLE)
            .map(|s| decode_pdf_text(s.as_bytes()))
            .unwrap_or_default();
        let page = resolve_outline_page(&dict, page_id_map);
        let children = walk_outline_siblings(xref, &dict, page_id_map, visited, depth + 1);
        items.push(OutlineItem {
            title,
            page,
            children,
        });
        cur_ref = dict.get_ref(NEXT);
    }
    items
}

fn resolve_outline_page(
    dict: &Dict<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Option<usize> {
    if let Some(dest) = dict.get::<Array<'_>>(DEST) {
        return page_from_dest_array(&dest, page_id_map);
    }
    if let Some(action) = dict.get::<Dict<'_>>(A)
        && action.get::<Name<'_>>(S).as_deref() == Some(b"GoTo")
        && let Some(dest) = action.get::<Array<'_>>(D)
    {
        return page_from_dest_array(&dest, page_id_map);
    }
    None
}

fn page_from_dest_array(
    dest: &Array<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Option<usize> {
    let first = dest.raw_iter().next()?;
    match first {
        hayro::hayro_syntax::object::MaybeRef::Ref(r) => {
            let oid: ObjectIdentifier = r.into();
            page_id_map.get(&oid).copied()
        }
        hayro::hayro_syntax::object::MaybeRef::NotRef(Object::Number(n)) => {
            let idx = n.as_i64();
            if idx >= 0 { Some(idx as usize) } else { None }
        }
        _ => None,
    }
}

/// Search across all pages of `doc` for `query` and return matching positioned spans.
pub fn search_document(
    doc: &Document,
    query: &str,
    case_sensitive: bool,
) -> Result<Vec<SearchMatch>, EngineError> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let needle = if case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    };

    let mut matches = Vec::new();
    for page in 0..doc.page_count() {
        let items = doc.text(page)?;
        for item in items {
            let matched = if case_sensitive {
                item.str.contains(&needle)
            } else {
                item.str.to_lowercase().contains(&needle)
            };
            if matched {
                matches.push(SearchMatch {
                    page,
                    str: item.str,
                    x: item.x,
                    y: item.y,
                    w: item.w,
                    h: item.h,
                });
            }
        }
    }
    Ok(matches)
}

/// Graft selected pages from one or more documents into a brand-new clean PDF.
///
/// Handles merge, split, extract, reorder, and delete through one unified code path.
/// Inherited `/Resources`, `/MediaBox`, `/CropBox`, and `/Rotate` are flattened onto each page.
pub fn merge_documents(
    inputs: &[(&Document, Option<&[usize]>)],
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    if inputs.is_empty() {
        return Err(EngineError::InvalidArgument(
            "merge requires at least one input document".to_string(),
        ));
    }

    let mut builder = PdfBuilder::new();
    let mut page_ids = Vec::new();

    for &(doc, selection) in inputs {
        let pdf = doc.pdf();
        let xref = pdf.xref();
        let pages = pdf.pages();
        let mut id_map = HashMap::new();

        let indices: Vec<usize> = match selection {
            Some(sel) => sel.to_vec(),
            None => (0..pages.len()).collect(),
        };

        for page_idx in indices {
            let page = pages.get(page_idx).ok_or(EngineError::PageOutOfRange {
                page: page_idx,
                count: pages.len(),
            })?;
            let dst_page_id = graft_page(&mut builder, xref, page, &mut id_map);
            page_ids.push(dst_page_id);
        }
    }

    if page_ids.is_empty() {
        return Err(EngineError::InvalidArgument(
            "output document would have zero pages".to_string(),
        ));
    }

    let pages_root = builder.build_page_tree(&page_ids);
    let catalog_id = builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ]));

    let meta = read_metadata(inputs[0].0.pdf());
    let info_id = build_info_dict(&mut builder, &meta);

    builder.write_pdf(catalog_id, info_id, opts.compress)
}

/// Graft a single page from `xref` into `builder`, flattening inherited page attributes.
pub(crate) fn graft_page(
    builder: &mut PdfBuilder,
    xref: &hayro::hayro_syntax::xref::XRef,
    page: &hayro::hayro_syntax::page::Page<'_>,
    id_map: &mut HashMap<ObjectIdentifier, u32>,
) -> u32 {
    let mut page_obj = builder.import_dict(xref, page.raw(), id_map, true);
    page_obj.dict_set(b"Type", PdfObj::name(b"Page"));

    // Flatten inherited /MediaBox, /CropBox, /Rotate, and /Resources.
    let mb = page.media_box();
    page_obj.dict_set(
        b"MediaBox",
        PdfObj::Array(vec![
            PdfObj::Real(mb.x0),
            PdfObj::Real(mb.y0),
            PdfObj::Real(mb.x1),
            PdfObj::Real(mb.y1),
        ]),
    );
    let cb = page.crop_box();
    let cb_differs = (cb.x0 - mb.x0).abs() > 1e-4
        || (cb.y0 - mb.y0).abs() > 1e-4
        || (cb.x1 - mb.x1).abs() > 1e-4
        || (cb.y1 - mb.y1).abs() > 1e-4;
    if cb_differs {
        page_obj.dict_set(
            b"CropBox",
            PdfObj::Array(vec![
                PdfObj::Real(cb.x0),
                PdfObj::Real(cb.y0),
                PdfObj::Real(cb.x1),
                PdfObj::Real(cb.y1),
            ]),
        );
    }
    let rot_deg = rotation_to_degrees(page.rotation());
    if rot_deg != 0 {
        page_obj.dict_set(b"Rotate", PdfObj::Int(i64::from(rot_deg)));
    } else {
        page_obj.dict_remove(b"Rotate");
    }

    if page_obj.dict_get(b"Resources").is_none() {
        let res_dict = build_resources_dict(builder, xref, page, id_map);
        page_obj.dict_set(b"Resources", res_dict);
    }

    // Drop /StructParents since structure trees are not carried across graft.
    page_obj.dict_remove(b"StructParents");

    builder.add(page_obj)
}

fn build_resources_dict(
    builder: &mut PdfBuilder,
    xref: &hayro::hayro_syntax::xref::XRef,
    page: &hayro::hayro_syntax::page::Page<'_>,
    id_map: &mut HashMap<ObjectIdentifier, u32>,
) -> PdfObj {
    let res = page.resources();
    let mut pairs = Vec::new();
    let entries: &[(&[u8], &Dict<'_>)] = &[
        (b"ExtGState", &res.ext_g_states),
        (b"Font", &res.fonts),
        (b"Properties", &res.properties),
        (b"ColorSpace", &res.color_spaces),
        (b"XObject", &res.x_objects),
        (b"Pattern", &res.patterns),
        (b"Shading", &res.shadings),
    ];
    for &(name, d) in entries {
        if !d.is_empty() {
            pairs.push((name.to_vec(), builder.import_dict(xref, d, id_map, true)));
        }
    }
    PdfObj::Dict(pairs)
}

/// Rewrite/save a single document cleanly (supports lossless compression & decryption drop).
pub fn save_document(doc: &Document, opts: SaveOptions) -> Result<Vec<u8>, EngineError> {
    merge_documents(&[(doc, None)], opts)
}

/// Rotate selected pages by `delta_degrees` (must be a multiple of 90) and return new PDF bytes.
pub fn rotate_pages(
    doc: &Document,
    rotations: &[(usize, i32)],
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    for &(idx, deg) in rotations {
        if idx >= pages.len() {
            return Err(EngineError::PageOutOfRange {
                page: idx,
                count: pages.len(),
            });
        }
        if deg % 90 != 0 {
            return Err(EngineError::InvalidArgument(format!(
                "rotation must be a multiple of 90 degrees, got {deg}"
            )));
        }
    }

    let mut rot_map: HashMap<usize, i32> = HashMap::new();
    for &(idx, deg) in rotations {
        *rot_map.entry(idx).or_insert(0) += deg;
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());

    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if let Some(&delta) = rot_map.get(&idx) {
            let cur = rotation_to_degrees(page.rotation());
            let next = (cur + delta).rem_euclid(360);
            if let Some(pobj) = builder.get_mut(pid) {
                if next == 0 {
                    pobj.dict_remove(b"Rotate");
                } else {
                    pobj.dict_set(b"Rotate", PdfObj::Int(i64::from(next)));
                }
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

/// Crop a single page using upright top-left coordinates `[x, y, w, h]` in PDF points.
pub fn crop_page(
    doc: &Document,
    page_index: usize,
    rect: [f32; 4],
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let [x, y, w, h] = rect;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(EngineError::InvalidArgument(
            "crop rect [x, y, w, h] must be finite with w > 0 and h > 0".to_string(),
        ));
    }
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
            let cb = page.intersected_crop_box();
            let (base_w, base_h) = page.base_dimensions();
            // Convert upright top-left [x, y, w, h] into unrotated PDF user space.
            let pdf_rect = upright_rect_to_pdf_box(
                rect,
                cb.x0,
                cb.y0,
                f64::from(base_w),
                f64::from(base_h),
                page.rotation(),
            );
            if let Some(pobj) = builder.get_mut(pid) {
                pobj.dict_set(
                    b"CropBox",
                    PdfObj::Array(vec![
                        PdfObj::Real(pdf_rect[0]),
                        PdfObj::Real(pdf_rect[1]),
                        PdfObj::Real(pdf_rect[2]),
                        PdfObj::Real(pdf_rect[3]),
                    ]),
                );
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

/// Insert a blank page of `width x height` points at 0-based index `at` (`0..=page_count`).
pub fn insert_blank_page(
    doc: &Document,
    at: usize,
    width: f32,
    height: f32,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(EngineError::InvalidArgument(
            "blank page width and height must be finite and > 0".to_string(),
        ));
    }
    let pdf = doc.pdf();
    let pages = pdf.pages();
    if at > pages.len() {
        return Err(EngineError::PageOutOfRange {
            page: at,
            count: pages.len(),
        });
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len() + 1);

    for (idx, page) in pages.iter().enumerate() {
        if idx == at {
            page_ids.push(make_blank_page(&mut builder, width, height));
        }
        page_ids.push(graft_page(&mut builder, pdf.xref(), page, &mut id_map));
    }
    if at == pages.len() {
        page_ids.push(make_blank_page(&mut builder, width, height));
    }

    let pages_root = builder.build_page_tree(&page_ids);
    let catalog_id = builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ]));
    let info_id = build_info_dict(&mut builder, &read_metadata(pdf));
    builder.write_pdf(catalog_id, info_id, opts.compress)
}

/// Update `/Info` metadata and return new PDF bytes.
pub fn set_metadata(
    doc: &Document,
    metadata: &Metadata,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());

    for page in pages.iter() {
        page_ids.push(graft_page(&mut builder, pdf.xref(), page, &mut id_map));
    }

    let pages_root = builder.build_page_tree(&page_ids);
    let catalog_id = builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ]));
    let info_id = build_info_dict(&mut builder, metadata);
    builder.write_pdf(catalog_id, info_id, opts.compress)
}

fn make_blank_page(builder: &mut PdfBuilder, width: f32, height: f32) -> u32 {
    builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Page")),
        (
            b"MediaBox".to_vec(),
            PdfObj::Array(vec![
                PdfObj::Int(0),
                PdfObj::Int(0),
                PdfObj::Real(f64::from(width)),
                PdfObj::Real(f64::from(height)),
            ]),
        ),
        (b"Resources".to_vec(), PdfObj::Dict(Vec::new())),
    ]))
}

pub(crate) fn build_info_dict(builder: &mut PdfBuilder, meta: &Metadata) -> Option<u32> {
    let mut pairs = Vec::new();
    let fields: &[(&[u8], &Option<String>)] = &[
        (b"Title", &meta.title),
        (b"Author", &meta.author),
        (b"Subject", &meta.subject),
        (b"Keywords", &meta.keywords),
        (b"Creator", &meta.creator),
        (b"Producer", &meta.producer),
    ];
    for &(key, val) in fields {
        if let Some(s) = val {
            pairs.push((key.to_vec(), PdfObj::Str(encode_pdf_text(s))));
        }
    }
    if pairs.is_empty() {
        None
    } else {
        Some(builder.add(PdfObj::Dict(pairs)))
    }
}

pub(crate) fn rotation_to_degrees(rot: Rotation) -> i32 {
    match rot {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    }
}

pub(crate) fn upright_rect_to_pdf_box(
    rect: [f32; 4],
    cb_x0: f64,
    cb_y0: f64,
    base_w: f64,
    base_h: f64,
    rot: Rotation,
) -> [f64; 4] {
    let (x, y, w, h) = (
        f64::from(rect[0]),
        f64::from(rect[1]),
        f64::from(rect[2]),
        f64::from(rect[3]),
    );
    let (lx0, ly0, lx1, ly1) = match rot {
        Rotation::None => (x, base_h - (y + h), x + w, base_h - y),
        Rotation::Horizontal => (y, x, y + h, x + w),
        Rotation::Flipped => (base_w - (x + w), y, base_w - x, y + h),
        Rotation::FlippedHorizontal => (base_w - (y + h), base_h - (x + w), base_w - y, base_h - x),
    };
    [
        cb_x0 + lx0.min(lx1),
        cb_y0 + ly0.min(ly1),
        cb_x0 + lx0.max(lx1),
        cb_y0 + ly0.max(ly1),
    ]
}

pub(crate) fn decode_pdf_text(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        // PDFDocEncoding / Latin-1 fallback
        bytes.iter().map(|&b| char::from(b)).collect()
    }
}

pub(crate) fn encode_pdf_text(s: &str) -> Vec<u8> {
    if s.is_ascii() {
        s.as_bytes().to_vec()
    } else {
        let mut out = Vec::with_capacity(2 + s.len() * 2);
        out.extend_from_slice(&[0xFE, 0xFF]);
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_be_bytes());
        }
        out
    }
}

/// JSON serializers for WASM boundary (zero extra crates).
pub fn metadata_to_json(m: &Metadata) -> String {
    let mut out = String::from("{");
    let fields: &[(&str, &Option<String>)] = &[
        ("title", &m.title),
        ("author", &m.author),
        ("subject", &m.subject),
        ("keywords", &m.keywords),
        ("creator", &m.creator),
        ("producer", &m.producer),
    ];
    for (idx, &(k, v)) in fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{k}\":");
        match v {
            Some(s) => {
                out.push('"');
                crate::text::write_json_escaped(s, &mut out);
                out.push('"');
            }
            None => out.push_str("null"),
        }
    }
    out.push('}');
    out
}

pub fn outline_to_json(items: &[OutlineItem]) -> String {
    let mut out = String::new();
    write_outline_array(items, &mut out);
    out
}

fn write_outline_array(items: &[OutlineItem], out: &mut String) {
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"title\":\"");
        crate::text::write_json_escaped(&item.title, out);
        out.push_str("\",\"page\":");
        match item.page {
            Some(p) => {
                let _ = write!(out, "{p}");
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"children\":");
        write_outline_array(&item.children, out);
        out.push('}');
    }
    out.push(']');
}

pub fn search_matches_to_json(matches: &[SearchMatch]) -> String {
    let mut out = String::with_capacity(matches.len() * 64 + 2);
    out.push('[');
    for (idx, m) in matches.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"page\":{},\"str\":\"", m.page);
        crate::text::write_json_escaped(&m.str, &mut out);
        let _ = write!(
            out,
            "\",\"x\":{:.2},\"y\":{:.2},\"w\":{:.2},\"h\":{:.2}}}",
            m.x, m.y, m.w, m.h
        );
    }
    out.push(']');
    out
}
