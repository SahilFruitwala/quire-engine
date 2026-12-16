//! Document-level & page-level operations: graft/merge/split/reorder/delete, rotate, crop,
//! blank page insertion, metadata, outlines/bookmarks, search, and lossless save/compress.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::dict::keys::{A, D, DEST, FIRST, NEXT, OUTLINES, S, TITLE};
use hayro::hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier};
use hayro::hayro_syntax::page::Rotation;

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

    let page_id_map = build_page_id_map(pdf);
    let named_dests = collect_named_dests(pdf, &root, &page_id_map);

    let mut visited = HashSet::new();
    walk_outline_siblings(xref, &outlines, &page_id_map, &named_dests, &mut visited, 0)
}

pub(crate) fn build_page_id_map(pdf: &Pdf) -> HashMap<ObjectIdentifier, usize> {
    let mut page_id_map = HashMap::new();
    for (idx, page) in pdf.pages().iter().enumerate() {
        if let Some(id) = page.raw().obj_id() {
            page_id_map.insert(id, idx);
        }
    }
    page_id_map
}

pub(crate) fn collect_named_dests(
    pdf: &Pdf,
    root: &Dict<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> HashMap<Vec<u8>, usize> {
    let mut map = HashMap::new();
    let xref = pdf.xref();

    // PDF 1.1: /Catalog /Dests dictionary
    if let Some(dests_dict) = root.get::<Dict<'_>>(b"Dests") {
        for key in dests_dict.keys() {
            let kb: &[u8] = key.as_ref();
            if let Some(page) = resolve_dest_entry_from_dict(&dests_dict, kb, page_id_map) {
                map.insert(kb.to_vec(), page);
            }
        }
    }

    // PDF 1.2+: /Catalog /Names /Dests name tree
    if let Some(names_dict) = root.get::<Dict<'_>>(b"Names")
        && let Some(dests_tree) = names_dict.get::<Dict<'_>>(b"Dests")
    {
        walk_dest_name_tree(xref, &dests_tree, page_id_map, &mut map, 0);
    }

    map
}

fn walk_dest_name_tree(
    xref: &hayro::hayro_syntax::xref::XRef,
    node: &Dict<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
    out: &mut HashMap<Vec<u8>, usize>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    if let Some(names_arr) = node.get::<Array<'_>>(b"Names") {
        let mut iter = names_arr.raw_iter();
        while let (Some(k_item), Some(v_item)) = (iter.next(), iter.next()) {
            let key_bytes = match k_item {
                hayro::hayro_syntax::object::MaybeRef::NotRef(Object::String(s)) => {
                    Some(s.as_bytes().to_vec())
                }
                hayro::hayro_syntax::object::MaybeRef::Ref(r) => xref
                    .get::<hayro::hayro_syntax::object::String<'_>>(r.into())
                    .map(|s| s.as_bytes().to_vec()),
                _ => None,
            };
            let Some(kb) = key_bytes else {
                continue;
            };
            let val_obj = match v_item {
                hayro::hayro_syntax::object::MaybeRef::Ref(r) => xref.get::<Object<'_>>(r.into()),
                hayro::hayro_syntax::object::MaybeRef::NotRef(o) => Some(o),
            };
            if let Some(obj) = val_obj
                && let Some(page) = page_from_dest_object(&obj, page_id_map)
            {
                out.insert(kb, page);
            }
        }
    }
    if let Some(kids_arr) = node.get::<Array<'_>>(b"Kids") {
        for item in kids_arr.raw_iter() {
            let child = match item {
                hayro::hayro_syntax::object::MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
                hayro::hayro_syntax::object::MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                _ => None,
            };
            if let Some(cd) = child {
                walk_dest_name_tree(xref, &cd, page_id_map, out, depth + 1);
            }
        }
    }
}

fn resolve_dest_entry_from_dict(
    dict: &Dict<'_>,
    key: &[u8],
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Option<usize> {
    let obj = dict.get::<Object<'_>>(key)?;
    page_from_dest_object(&obj, page_id_map)
}

fn page_from_dest_object(
    obj: &Object<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
) -> Option<usize> {
    match obj {
        Object::Array(arr) => page_from_dest_array(arr, page_id_map),
        Object::Dict(d) => d
            .get::<Array<'_>>(D)
            .and_then(|arr| page_from_dest_array(&arr, page_id_map)),
        _ => None,
    }
}

fn walk_outline_siblings(
    xref: &hayro::hayro_syntax::xref::XRef,
    parent: &Dict<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
    named_dests: &HashMap<Vec<u8>, usize>,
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
        let page = resolve_dest_page(&dict, page_id_map, named_dests);
        let children =
            walk_outline_siblings(xref, &dict, page_id_map, named_dests, visited, depth + 1);
        items.push(OutlineItem {
            title,
            page,
            children,
        });
        cur_ref = dict.get_ref(NEXT);
    }
    items
}

pub(crate) fn resolve_dest_page(
    dict: &Dict<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
    named_dests: &HashMap<Vec<u8>, usize>,
) -> Option<usize> {
    if let Some(dest) = dict.get::<Object<'_>>(DEST)
        && let Some(p) = resolve_dest_value(&dest, page_id_map, named_dests)
    {
        return Some(p);
    }
    if let Some(action) = dict.get::<Dict<'_>>(A)
        && action.get::<Name<'_>>(S).as_deref() == Some(b"GoTo")
        && let Some(dest) = action.get::<Object<'_>>(D)
    {
        return resolve_dest_value(&dest, page_id_map, named_dests);
    }
    None
}

fn resolve_dest_value(
    dest: &Object<'_>,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
    named_dests: &HashMap<Vec<u8>, usize>,
) -> Option<usize> {
    match dest {
        Object::Array(arr) => page_from_dest_array(arr, page_id_map),
        Object::Name(n) => named_dests.get(n.as_ref()).copied(),
        Object::String(s) => named_dests.get(s.as_bytes()).copied(),
        _ => None,
    }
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
///
/// Finds all non-overlapping occurrences within each text item and computes a proportional
/// horizontal bounding box for each match.
pub fn search_document(
    doc: &Document,
    query: &str,
    case_sensitive: bool,
) -> Result<Vec<SearchMatch>, EngineError> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let needle_chars: Vec<char> = if case_sensitive {
        query.chars().collect()
    } else {
        query.to_lowercase().chars().collect()
    };
    let needle_len = needle_chars.len();
    if needle_len == 0 {
        return Ok(Vec::new());
    }

    let mut matches = Vec::new();
    // Goes through the document's text cache: shared fonts are parsed once, not once per page,
    // and what `text()` already parsed is reused.
    for page in 0..doc.page_count() {
        let positioned = doc.positioned_text(page)?;
        for entry in positioned {
            let item = entry.item;
            let char_boxes = entry.char_boxes;
            let orig_chars: Vec<char> = item.str.chars().collect();
            let total_chars = orig_chars.len();
            if total_chars < needle_len {
                continue;
            }
            let hay_chars: Vec<char> = if case_sensitive {
                orig_chars.clone()
            } else {
                orig_chars.iter().flat_map(|c| c.to_lowercase()).collect()
            };
            if hay_chars.len() == total_chars && char_boxes.len() == total_chars {
                let mut pos = 0usize;
                while pos + needle_len <= total_chars {
                    if hay_chars[pos..pos + needle_len] == needle_chars[..] {
                        let matched_str: String =
                            orig_chars[pos..pos + needle_len].iter().collect();
                        let mut min_x = f64::INFINITY;
                        let mut min_y = f64::INFINITY;
                        let mut max_x = f64::NEG_INFINITY;
                        let mut max_y = f64::NEG_INFINITY;
                        for b in char_boxes[pos..pos + needle_len].iter().flatten() {
                            min_x = min_x.min(b.x0);
                            min_y = min_y.min(b.y0);
                            max_x = max_x.max(b.x1);
                            max_y = max_y.max(b.y1);
                        }
                        let (x, y, w, h) = if min_x.is_finite() {
                            (
                                min_x as f32,
                                min_y as f32,
                                (max_x - min_x).max(0.0) as f32,
                                (max_y - min_y).max(0.0) as f32,
                            )
                        } else {
                            let frac_start = pos as f32 / total_chars as f32;
                            let frac_len = needle_len as f32 / total_chars as f32;
                            (
                                item.x + item.w * frac_start,
                                item.y,
                                item.w * frac_len,
                                item.h,
                            )
                        };
                        matches.push(SearchMatch {
                            page,
                            str: matched_str,
                            x,
                            y,
                            w,
                            h,
                        });
                        pos += needle_len;
                    } else {
                        pos += 1;
                    }
                }
            } else {
                let hay_lower = item.str.to_lowercase();
                let needle_lower = query.to_lowercase();
                if hay_lower.contains(&needle_lower) {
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
    }
    Ok(matches)
}

/// Create a brand-new single-page blank PDF of `width x height` points.
pub fn create_blank_pdf(width: f32, height: f32) -> Result<Vec<u8>, EngineError> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(EngineError::InvalidArgument(
            "blank page width and height must be finite and > 0".to_string(),
        ));
    }
    let mut builder = PdfBuilder::new();
    let pid = make_blank_page(&mut builder, width, height);
    let pages_root = builder.build_page_tree(&[pid]);
    let catalog_id = builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ]));
    builder.write_pdf(catalog_id, None, false)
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
    let mut catalog = vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ];
    // The output takes the first input's document-level metadata: /Info and XMP.
    let first = inputs[0].0.pdf();
    if let Some(xmp) = carry_xmp_metadata(&mut builder, first, None) {
        catalog.push((b"Metadata".to_vec(), xmp));
    }
    let catalog_id = builder.add(PdfObj::Dict(catalog));
    let info_id = carry_info_dict(&mut builder, first);

    builder.write_pdf(catalog_id, info_id, opts.compress)
}

/// Graft a single page from `xref` into `builder`, flattening inherited page attributes.
pub(crate) fn graft_page(
    builder: &mut PdfBuilder,
    xref: &hayro::hayro_syntax::xref::XRef,
    page: &hayro::hayro_syntax::page::Page<'_>,
    id_map: &mut HashMap<ObjectIdentifier, u32>,
) -> u32 {
    let pid = builder.alloc();
    if let Some(oid) = page.raw().obj_id() {
        id_map.insert(oid, pid);
    }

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

    builder.set(pid, page_obj);
    pid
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

/// Optional overrides for catalog-level trees (`/PageLabels`, `/Names /EmbeddedFiles`) and encryption.
#[derive(Default)]
pub(crate) struct CatalogExtras<'a> {
    /// `Some(Some(obj))` replaces `/PageLabels`, `Some(None)` removes it, `None` preserves source.
    pub page_labels_override: Option<Option<PdfObj>>,
    /// `Some(Some(obj))` replaces `/Names /EmbeddedFiles`, `Some(None)` removes it, `None` preserves source.
    pub embedded_files_override: Option<Option<PdfObj>>,
    /// Optional AES-128 encryption configuration.
    pub encrypt: Option<&'a crate::encrypt::EncryptOptions>,
    /// Treat the `metadata` argument as a partial update of the source `/Info` dictionary
    /// (see [`build_merged_info_dict`]) instead of as the whole new dictionary.
    pub merge_info: bool,
}

/// Finalize a modified single-document PDF while preserving `/Outlines`, `/AcroForm`,
/// `/PageLabels`, and `/Names`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_single_doc(
    builder: &mut PdfBuilder,
    pdf: &Pdf,
    page_ids: &[u32],
    id_map: &mut HashMap<ObjectIdentifier, u32>,
    metadata: &Metadata,
    outline_override: Option<&[OutlineItem]>,
    outline_shift: Option<usize>,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    finalize_single_doc_with_extras(
        builder,
        pdf,
        page_ids,
        id_map,
        metadata,
        outline_override,
        outline_shift,
        CatalogExtras::default(),
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_single_doc_with_extras(
    builder: &mut PdfBuilder,
    pdf: &Pdf,
    page_ids: &[u32],
    id_map: &mut HashMap<ObjectIdentifier, u32>,
    metadata: &Metadata,
    outline_override: Option<&[OutlineItem]>,
    outline_shift: Option<usize>,
    extras: CatalogExtras<'_>,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pages_root = builder.build_page_tree(page_ids);
    let mut catalog = vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ];

    // Preserve or replace /Outlines.
    let outline_id = match outline_override {
        Some(items) => build_outline_tree(builder, items, page_ids),
        None => {
            let mut existing = read_outline(pdf);
            if let Some(at) = outline_shift {
                shift_outline_pages(&mut existing, at);
            }
            build_outline_tree(builder, &existing, page_ids)
        }
    };
    if let Some(oid) = outline_id {
        catalog.push((b"Outlines".to_vec(), PdfObj::Ref(oid)));
    }

    let xref = pdf.xref();
    let src_root = xref.get::<Dict<'_>>(xref.root_id());

    // Preserve /AcroForm if present on the source catalog.
    if let Some(ref root) = src_root
        && let Some(raw_af) = root.get_raw::<Object<'_>>(b"AcroForm")
    {
        let af_obj = match raw_af {
            hayro::hayro_syntax::object::MaybeRef::Ref(r) => {
                PdfObj::Ref(builder.import_ref(xref, r.into(), id_map, false))
            }
            hayro::hayro_syntax::object::MaybeRef::NotRef(Object::Dict(d)) => {
                builder.import_dict(xref, &d, id_map, false)
            }
            _ => PdfObj::Null,
        };
        if !matches!(af_obj, PdfObj::Null) {
            catalog.push((b"AcroForm".to_vec(), af_obj));
        }
    }

    // Preserve or replace /PageLabels.
    match extras.page_labels_override {
        Some(Some(obj)) => catalog.push((b"PageLabels".to_vec(), obj)),
        Some(None) => {}
        None => {
            if let Some(ref root) = src_root
                && let Some(raw_pl) = root.get_raw::<Object<'_>>(b"PageLabels")
            {
                let pl_obj = match raw_pl {
                    hayro::hayro_syntax::object::MaybeRef::Ref(r) => {
                        PdfObj::Ref(builder.import_ref(xref, r.into(), id_map, false))
                    }
                    hayro::hayro_syntax::object::MaybeRef::NotRef(Object::Dict(d)) => {
                        builder.import_dict(xref, &d, id_map, false)
                    }
                    _ => PdfObj::Null,
                };
                if !matches!(pl_obj, PdfObj::Null) {
                    catalog.push((b"PageLabels".to_vec(), pl_obj));
                }
            }
        }
    }

    // Preserve or update /Names (including /EmbeddedFiles).
    match extras.embedded_files_override {
        None => {
            if let Some(ref root) = src_root
                && let Some(raw_names) = root.get_raw::<Object<'_>>(b"Names")
            {
                let names_obj = match raw_names {
                    hayro::hayro_syntax::object::MaybeRef::Ref(r) => {
                        PdfObj::Ref(builder.import_ref(xref, r.into(), id_map, false))
                    }
                    hayro::hayro_syntax::object::MaybeRef::NotRef(Object::Dict(d)) => {
                        builder.import_dict(xref, &d, id_map, false)
                    }
                    _ => PdfObj::Null,
                };
                if !matches!(names_obj, PdfObj::Null) {
                    catalog.push((b"Names".to_vec(), names_obj));
                }
            }
        }
        Some(ef_override) => {
            let mut pairs: Vec<(Vec<u8>, PdfObj)> = Vec::new();
            if let Some(ref root) = src_root
                && let Some(names_dict) = root.get::<Dict<'_>>(b"Names")
                && let PdfObj::Dict(existing_pairs) =
                    builder.import_dict(xref, &names_dict, id_map, false)
            {
                for (k, v) in existing_pairs {
                    if k != b"EmbeddedFiles" {
                        pairs.push((k, v));
                    }
                }
            }
            if let Some(ef_obj) = ef_override {
                pairs.push((b"EmbeddedFiles".to_vec(), ef_obj));
            }
            if !pairs.is_empty() {
                let names_id = builder.add(PdfObj::Dict(pairs));
                catalog.push((b"Names".to_vec(), PdfObj::Ref(names_id)));
            }
        }
    }

    // Preserve the XMP /Metadata stream, kept in step with a metadata update.
    let xmp_update = extras.merge_info.then_some(metadata);
    if let Some(xmp) = carry_xmp_metadata(builder, pdf, xmp_update) {
        catalog.push((b"Metadata".to_vec(), xmp));
    }

    let catalog_id = builder.add(PdfObj::Dict(catalog));
    let info_id = if extras.merge_info {
        build_merged_info_dict(builder, pdf, metadata)
    } else {
        // Every other edit carries the whole source /Info over, custom keys included.
        build_merged_info_dict(builder, pdf, &Metadata::default())
            .or_else(|| build_info_dict(builder, metadata))
    };
    builder.write_pdf_encrypted(catalog_id, info_id, opts.compress, extras.encrypt)
}

fn shift_outline_pages(items: &mut [OutlineItem], at: usize) {
    for item in items {
        if let Some(p) = item.page.as_mut()
            && *p >= at
        {
            *p += 1;
        }
        shift_outline_pages(&mut item.children, at);
    }
}

fn build_outline_tree(
    builder: &mut PdfBuilder,
    items: &[OutlineItem],
    page_ids: &[u32],
) -> Option<u32> {
    if items.is_empty() {
        return None;
    }
    let root_id = builder.alloc();
    let (first, last, total) = build_outline_level(builder, root_id, items, page_ids);
    let mut dict = vec![
        (b"Type".to_vec(), PdfObj::name(b"Outlines")),
        (b"Count".to_vec(), PdfObj::Int(total as i64)),
    ];
    if let Some(f) = first {
        dict.push((b"First".to_vec(), PdfObj::Ref(f)));
    }
    if let Some(l) = last {
        dict.push((b"Last".to_vec(), PdfObj::Ref(l)));
    }
    builder.set(root_id, PdfObj::Dict(dict));
    Some(root_id)
}

fn build_outline_level(
    builder: &mut PdfBuilder,
    parent_id: u32,
    items: &[OutlineItem],
    page_ids: &[u32],
) -> (Option<u32>, Option<u32>, usize) {
    if items.is_empty() {
        return (None, None, 0);
    }
    let ids: Vec<u32> = (0..items.len()).map(|_| builder.alloc()).collect();
    let mut total_count = items.len();

    for (idx, (item, &id)) in items.iter().zip(ids.iter()).enumerate() {
        let mut dict = vec![
            (b"Title".to_vec(), PdfObj::Str(encode_pdf_text(&item.title))),
            (b"Parent".to_vec(), PdfObj::Ref(parent_id)),
        ];
        if idx > 0 {
            dict.push((b"Prev".to_vec(), PdfObj::Ref(ids[idx - 1])));
        }
        if idx + 1 < ids.len() {
            dict.push((b"Next".to_vec(), PdfObj::Ref(ids[idx + 1])));
        }
        if let Some(page_idx) = item.page
            && let Some(&pid) = page_ids.get(page_idx)
        {
            dict.push((
                b"Dest".to_vec(),
                PdfObj::Array(vec![PdfObj::Ref(pid), PdfObj::name(b"Fit")]),
            ));
        }
        if !item.children.is_empty() {
            let (c_first, c_last, c_count) =
                build_outline_level(builder, id, &item.children, page_ids);
            if let Some(f) = c_first {
                dict.push((b"First".to_vec(), PdfObj::Ref(f)));
            }
            if let Some(l) = c_last {
                dict.push((b"Last".to_vec(), PdfObj::Ref(l)));
            }
            dict.push((b"Count".to_vec(), PdfObj::Int(c_count as i64)));
            total_count += c_count;
        }
        builder.set(id, PdfObj::Dict(dict));
    }

    (ids.first().copied(), ids.last().copied(), total_count)
}

/// Rewrite/save a single document cleanly (supports lossless compression & decryption drop).
pub fn save_document(doc: &Document, opts: SaveOptions) -> Result<Vec<u8>, EngineError> {
    save_document_with_images(doc, opts, None)
}

/// [`save_document`], optionally recompressing images lossily first.
pub fn save_document_with_images(
    doc: &Document,
    opts: SaveOptions,
    images: Option<&crate::images::ImageOptions>,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());
    for page in pages.iter() {
        page_ids.push(graft_page(&mut builder, pdf.xref(), page, &mut id_map));
    }
    if let Some(images) = images {
        crate::images::optimize_images(&mut builder, pdf, &id_map, images);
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

/// Rewrite/save a single document encrypted with AES-128 (V=4/R=4).
pub fn encrypt_document(
    doc: &Document,
    encrypt: &crate::encrypt::EncryptOptions,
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
    let meta = read_metadata(pdf);
    finalize_single_doc_with_extras(
        &mut builder,
        pdf,
        &page_ids,
        &mut id_map,
        &meta,
        None,
        None,
        CatalogExtras {
            page_labels_override: None,
            embedded_files_override: None,
            encrypt: Some(encrypt),
            merge_info: false,
        },
        opts,
    )
}

/// Replace the `/Outlines` bookmark tree and return new PDF bytes.
pub fn set_outline(
    doc: &Document,
    items: &[OutlineItem],
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    validate_outline_pages(items, pages.len())?;

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());
    for page in pages.iter() {
        page_ids.push(graft_page(&mut builder, pdf.xref(), page, &mut id_map));
    }
    let meta = read_metadata(pdf);
    finalize_single_doc(
        &mut builder,
        pdf,
        &page_ids,
        &mut id_map,
        &meta,
        Some(items),
        None,
        opts,
    )
}

fn validate_outline_pages(items: &[OutlineItem], page_count: usize) -> Result<(), EngineError> {
    for item in items {
        if let Some(p) = item.page
            && p >= page_count
        {
            return Err(EngineError::PageOutOfRange {
                page: p,
                count: page_count,
            });
        }
        validate_outline_pages(&item.children, page_count)?;
    }
    Ok(())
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

/// Crop a single page using upright top-left coordinates `[x, y, w, h]` in PDF points.
pub fn crop_page(
    doc: &Document,
    page_index: usize,
    rect: [f32; 4],
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let [x, y, w, h] = rect;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0
    {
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

    let meta = read_metadata(pdf);
    finalize_single_doc(
        &mut builder,
        pdf,
        &page_ids,
        &mut id_map,
        &meta,
        None,
        Some(at),
        opts,
    )
}

/// Update `/Info` metadata and return new PDF bytes.
///
/// This is a partial update: a `None` field leaves the key exactly as it is in the source,
/// `Some(non-empty)` sets it, and `Some("")` removes it. Every other `/Info` entry
/// (`CreationDate`, `ModDate`, custom keys, ...) is carried over unchanged; nothing is
/// stamped implicitly.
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

    finalize_single_doc_with_extras(
        &mut builder,
        pdf,
        &page_ids,
        &mut id_map,
        metadata,
        None,
        None,
        CatalogExtras {
            merge_info: true,
            ..Default::default()
        },
        opts,
    )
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

/// Build the new `/Info` dictionary as a partial update of the source one.
///
/// Starts from every entry of the source `/Info` (so unmodelled keys such as `CreationDate`,
/// `ModDate` and custom keys survive), then applies `update`: `Some(non-empty)` sets the key,
/// `Some("")` removes it, `None` leaves it as it was.
fn build_merged_info_dict(builder: &mut PdfBuilder, pdf: &Pdf, update: &Metadata) -> Option<u32> {
    let xref = pdf.xref();
    let mut info = find_source_info(pdf)
        .map(|dict| builder.import_dict(xref, &dict, &mut HashMap::new(), false))
        .unwrap_or_else(|| PdfObj::Dict(Vec::new()));

    let fields: &[(&[u8], &Option<String>)] = &[
        (b"Title", &update.title),
        (b"Author", &update.author),
        (b"Subject", &update.subject),
        (b"Keywords", &update.keywords),
        (b"Creator", &update.creator),
        (b"Producer", &update.producer),
    ];
    for &(key, val) in fields {
        match val {
            Some(s) if s.is_empty() => info.dict_remove(key),
            Some(s) => info.dict_set(key, PdfObj::Str(encode_pdf_text(s))),
            None => {}
        }
    }
    match info.as_dict() {
        Some(pairs) if !pairs.is_empty() => Some(builder.add(info)),
        _ => None,
    }
}

/// The source `/Info` dictionary copied whole (custom keys included). Falls back to the keys
/// hayro reads when the dictionary itself cannot be located.
pub(crate) fn carry_info_dict(builder: &mut PdfBuilder, pdf: &Pdf) -> Option<u32> {
    build_merged_info_dict(builder, pdf, &Metadata::default())
        .or_else(|| build_info_dict(builder, &read_metadata(pdf)))
}

/// The source catalog's XMP `/Metadata` stream, ready to put on the new catalog.
///
/// With `update`, the packet's mirrored properties (dc:title, dc:creator, dc:description,
/// pdf:Keywords, xmp:CreatorTool, pdf:Producer) are rewritten to match. A packet that cannot be
/// decoded or edited is carried over unchanged rather than dropped.
fn carry_xmp_metadata(
    builder: &mut PdfBuilder,
    pdf: &Pdf,
    update: Option<&Metadata>,
) -> Option<PdfObj> {
    let xref = pdf.xref();
    let root = xref.get::<Dict<'_>>(xref.root_id())?;
    let stream = root.get::<hayro::hayro_syntax::object::Stream<'_>>(b"Metadata")?;

    if let Some(update) = update
        && let Ok(decoded) = stream.decoded()
        && let Some(edited) = crate::xmp::update_xmp(&decoded, update)
    {
        let mut dict = match builder.import_dict(xref, stream.dict(), &mut HashMap::new(), false) {
            PdfObj::Dict(d) => d,
            _ => Vec::new(),
        };
        dict.retain(|(k, _)| !matches!(k.as_slice(), b"Length" | b"Filter" | b"DecodeParms"));
        let id = builder.add(PdfObj::Stream { dict, data: edited });
        return Some(PdfObj::Ref(id));
    }

    let obj = builder.import_hayro_object(xref, Object::Stream(stream), &mut HashMap::new());
    Some(PdfObj::Ref(builder.add(obj)))
}

/// The document's `/Info` dictionary, which hayro does not expose (it only parses a few keys).
///
/// The trailer's `/Info N G R` is located by scanning the file for the last such reference whose
/// target resolves to a dictionary; the last one wins so incremental updates override earlier
/// trailers. Classic trailers and cross-reference stream dictionaries are both plain text.
fn find_source_info(pdf: &Pdf) -> Option<Dict<'_>> {
    let data: &[u8] = pdf.data().as_ref();
    let xref = pdf.xref();
    let mut candidates = Vec::new();
    let mut from = 0;
    while let Some(pos) = find_bytes(&data[from..], b"/Info") {
        let start = from + pos + b"/Info".len();
        from = start;
        if let Some(id) = parse_indirect_ref(&data[start..]) {
            candidates.push(id);
        }
    }
    candidates
        .into_iter()
        .rev()
        .find_map(|id| xref.get::<Dict<'_>>(id))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Parse `<ws> N <ws> G <ws> R` at the start of `bytes`.
fn parse_indirect_ref(bytes: &[u8]) -> Option<ObjectIdentifier> {
    let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | 0);
    let mut i = 0;
    let number = |i: &mut usize| -> Option<u32> {
        let ws_start = *i;
        while bytes.get(*i).copied().is_some_and(is_ws) {
            *i += 1;
        }
        if *i == ws_start {
            return None;
        }
        let digits_start = *i;
        while bytes.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        std::str::from_utf8(&bytes[digits_start..*i])
            .ok()?
            .parse()
            .ok()
    };
    let obj = number(&mut i)?;
    let generation = number(&mut i)?;
    while bytes.get(i).copied().is_some_and(is_ws) {
        i += 1;
    }
    if bytes.get(i) != Some(&b'R') {
        return None;
    }
    Some(ObjectIdentifier::new(obj, i32::try_from(generation).ok()?))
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
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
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
