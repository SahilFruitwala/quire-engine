//! AcroForm field inspection, filling (with appearance stream generation), and flattening.

use std::collections::HashMap;
use std::fmt::Write;

use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::dict::keys::{
    ACRO_FORM, ANNOTS, AS, FF, FIELDS, FT, KIDS, P, RECT, T, V,
};
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Rect};

use crate::fonts::FontEmbedder;
use crate::ops::{
    SaveOptions, carry_info_dict, decode_pdf_text, encode_pdf_text, rotation_to_degrees,
};
use crate::writer::{PdfBuilder, PdfObj};
use crate::{Document, EngineError};

/// Metadata and current value of an AcroForm field.
#[derive(Debug, Clone, PartialEq)]
pub struct FormField {
    pub name: String,
    /// `"text" | "checkbox" | "radio" | "button" | "choice" | "signature" | "unknown"`
    pub kind: String,
    pub value: String,
    /// 0-based page index where the widget appears, if resolvable.
    pub page: Option<usize>,
    /// Upright top-left bounding box `[x, y, w, h]` in page points, if resolvable.
    pub rect: Option<[f32; 4]>,
    pub read_only: bool,
}

/// Read all AcroForm fields from an opened PDF.
pub fn read_form_fields(pdf: &Pdf) -> Vec<FormField> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(acroform) = root.get::<Dict<'_>>(ACRO_FORM) else {
        return Vec::new();
    };
    let Some(fields) = acroform.get::<Array<'_>>(FIELDS) else {
        return Vec::new();
    };

    // Map page ObjectIdentifier -> 0-based page index, and widget ObjectIdentifier -> page index.
    let mut page_id_map = HashMap::new();
    let mut widget_page_map = HashMap::new();
    for (idx, page) in pdf.pages().iter().enumerate() {
        if let Some(pid) = page.raw().obj_id() {
            page_id_map.insert(pid, idx);
        }
        if let Some(annots) = page.raw().get::<Array<'_>>(ANNOTS) {
            for item in annots.raw_iter() {
                if let MaybeRef::Ref(r) = item {
                    widget_page_map.insert(ObjectIdentifier::from(r), idx);
                }
            }
        }
    }

    let mut out = Vec::new();
    for item in fields.raw_iter() {
        let dict = match item {
            MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
            MaybeRef::NotRef(Object::Dict(d)) => Some(d),
            _ => None,
        };
        if let Some(d) = dict {
            collect_fields(
                pdf,
                &d,
                "",
                None,
                0,
                &page_id_map,
                &widget_page_map,
                &mut out,
                0,
            );
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_fields(
    pdf: &Pdf,
    dict: &Dict<'_>,
    prefix: &str,
    inherited_ft: Option<&[u8]>,
    inherited_ff: i64,
    page_id_map: &HashMap<ObjectIdentifier, usize>,
    widget_page_map: &HashMap<ObjectIdentifier, usize>,
    out: &mut Vec<FormField>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    let xref = pdf.xref();
    let local_name = dict
        .get::<hayro::hayro_syntax::object::String<'_>>(T)
        .map(|s| decode_pdf_text(s.as_bytes()))
        .unwrap_or_default();
    let full_name = match (prefix.is_empty(), local_name.is_empty()) {
        (true, _) => local_name,
        (false, true) => prefix.to_string(),
        (false, false) => format!("{prefix}.{local_name}"),
    };

    let ft_name = dict.get::<Name<'_>>(FT);
    let ft: Option<&[u8]> = ft_name.as_deref().or(inherited_ft);
    let ff = dict.get::<i64>(FF).unwrap_or(inherited_ff);

    // Check if /Kids contains non-widget child fields vs widget annotations.
    let mut widget_kids = Vec::new();
    if let Some(kids) = dict.get::<Array<'_>>(KIDS) {
        let mut child_dicts = Vec::new();
        let mut has_named_kids = false;
        for item in kids.raw_iter() {
            let child = match item {
                MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                _ => None,
            };
            if let Some(cd) = child {
                if cd.contains_key(T) {
                    has_named_kids = true;
                }
                child_dicts.push(cd);
            }
        }
        if has_named_kids {
            for cd in &child_dicts {
                collect_fields(
                    pdf,
                    cd,
                    &full_name,
                    ft,
                    ff,
                    page_id_map,
                    widget_page_map,
                    out,
                    depth + 1,
                );
            }
            return;
        }
        widget_kids = child_dicts;
    }

    let kind = classify_field(ft, ff).to_string();
    let value = read_field_value(dict, &kind);
    let page_of = |d: &Dict<'_>| {
        d.get_ref(P)
            .and_then(|r| page_id_map.get(&ObjectIdentifier::from(r)).copied())
            .or_else(|| d.obj_id().and_then(|id| widget_page_map.get(&id).copied()))
    };
    let page = page_of(dict).or_else(|| widget_kids.iter().find_map(page_of));
    let rect = dict
        .get::<Rect>(RECT)
        .or_else(|| widget_kids.iter().find_map(|w| w.get::<Rect>(RECT)))
        .and_then(|r| {
            let p = page.and_then(|idx| pdf.pages().get(idx))?;
            Some(pdf_rect_to_upright(r, p))
        });

    out.push(FormField {
        name: full_name,
        kind,
        value,
        page,
        rect,
        read_only: (ff & 1) != 0,
    });
}

fn classify_field(ft: Option<&[u8]>, ff: i64) -> &'static str {
    match ft {
        Some(b"Tx") => "text",
        Some(b"Ch") => "choice",
        Some(b"Sig") => "signature",
        Some(b"Btn") => {
            if (ff & (1 << 16)) != 0 {
                "button"
            } else if (ff & (1 << 15)) != 0 {
                "radio"
            } else {
                "checkbox"
            }
        }
        _ => "unknown",
    }
}

fn read_field_value(dict: &Dict<'_>, kind: &str) -> String {
    if let Some(s) = dict.get::<hayro::hayro_syntax::object::String<'_>>(V) {
        return decode_pdf_text(s.as_bytes());
    }
    if let Some(n) = dict.get::<Name<'_>>(V) {
        return String::from_utf8_lossy(n.as_ref()).into_owned();
    }
    if kind == "checkbox"
        && let Some(as_name) = dict.get::<Name<'_>>(AS)
    {
        return String::from_utf8_lossy(as_name.as_ref()).into_owned();
    }
    String::new()
}

/// Fill AcroForm fields by dotted field name and regenerate clean appearance streams.
///
/// If `flatten` is true, field appearances are baked into page content streams and interactive
/// widgets + `/AcroForm` are removed.
pub fn fill_form(
    doc: &Document,
    values: &[(String, String)],
    flatten: bool,
    font: Option<&[u8]>,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let xref = pdf.xref();
    let value_map: HashMap<&str, &str> = values
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    // Import full catalog with shared id_map so /AcroForm /Fields and page /Annots share object IDs.
    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let root_id = builder.import_ref(xref, xref.root_id(), &mut id_map, false);

    // Ensure Helvetica font object exists for regenerated appearances.
    let helv_id = builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Font")),
        (b"Subtype".to_vec(), PdfObj::name(b"Type1")),
        (b"BaseFont".to_vec(), PdfObj::name(b"Helvetica")),
    ]));
    // Optional embedded Unicode font (subset written once, after all appearances are built).
    let mut embedded = font
        .map(|bytes| FontEmbedder::new(&mut builder, bytes))
        .transpose()?;

    // Locate /AcroForm (either indirect ref or inline dict on /Catalog).
    let acroform_id = match builder
        .get(root_id)
        .and_then(|c| c.dict_get(b"AcroForm"))
        .cloned()
    {
        Some(PdfObj::Ref(id)) => Some(id),
        Some(inline_dict @ PdfObj::Dict(_)) => {
            let promoted = builder.add(inline_dict);
            if let Some(root) = builder.get_mut(root_id) {
                root.dict_set(b"AcroForm", PdfObj::Ref(promoted));
            }
            Some(promoted)
        }
        _ => None,
    };

    if let Some(af_id) = acroform_id {
        let field_ids: Vec<u32> = builder
            .get(af_id)
            .and_then(|af| af.dict_get(b"Fields"))
            .and_then(|f| builder.resolve(f))
            .and_then(|f| f.as_array())
            .map(|arr| arr.iter().filter_map(|o| o.as_ref()).collect())
            .unwrap_or_default();

        for fid in field_ids {
            update_field_recursive(
                &mut builder,
                fid,
                "",
                None,
                0,
                &value_map,
                helv_id,
                &mut embedded,
                0,
            );
        }

        if let Some(af) = builder.get_mut(af_id) {
            af.dict_set(b"NeedAppearances", PdfObj::Bool(false));
        }
    }

    if let Some(font) = embedded.filter(FontEmbedder::is_used) {
        font.finish(&mut builder)?;
    }

    if flatten {
        // Bake every widget annotation's /AP /N onto its page content stream, then drop widgets & /AcroForm.
        let pages: Vec<(u32, QBalance)> = pdf
            .pages()
            .iter()
            .filter_map(|p| {
                let pid = p.raw().obj_id().and_then(|oid| id_map.get(&oid).copied())?;
                Some((pid, q_balance(p)))
            })
            .collect();

        for (pid, balance) in pages {
            flatten_page_widgets(&mut builder, pid, balance);
        }
        if let Some(root) = builder.get_mut(root_id) {
            root.dict_remove(b"AcroForm");
        }
    }

    let info_id = carry_info_dict(&mut builder, pdf);
    builder.write_pdf(root_id, info_id, opts.compress)
}

#[allow(clippy::too_many_arguments)]
fn update_field_recursive(
    builder: &mut PdfBuilder,
    field_id: u32,
    prefix: &str,
    inherited_ft: Option<&[u8]>,
    inherited_ff: i64,
    value_map: &HashMap<&str, &str>,
    helv_id: u32,
    embedded: &mut Option<FontEmbedder>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    let Some(field) = builder.get(field_id).cloned() else {
        return;
    };

    let local_name = match field.dict_get(b"T") {
        Some(PdfObj::Str(bytes)) => decode_pdf_text(bytes),
        _ => String::new(),
    };
    let full_name = match (prefix.is_empty(), local_name.is_empty()) {
        (true, _) => local_name,
        (false, true) => prefix.to_string(),
        (false, false) => format!("{prefix}.{local_name}"),
    };

    let local_ft = match field.dict_get(b"FT") {
        Some(PdfObj::Name(n)) => Some(n.clone()),
        _ => None,
    };
    let ft_slice: Option<&[u8]> = local_ft.as_deref().or(inherited_ft);
    let ff = field
        .dict_get(b"Ff")
        .and_then(|o| o.as_i64())
        .unwrap_or(inherited_ff);

    // Recurse into /Kids if present.
    let kids: Vec<u32> = field
        .dict_get(b"Kids")
        .and_then(|k| builder.resolve(k))
        .and_then(|k| k.as_array())
        .map(|arr| arr.iter().filter_map(|o| o.as_ref()).collect())
        .unwrap_or_default();

    let has_named_kids = kids
        .iter()
        .any(|&kid| builder.get(kid).and_then(|k| k.dict_get(b"T")).is_some());

    if has_named_kids {
        for kid in kids {
            update_field_recursive(
                builder,
                kid,
                &full_name,
                ft_slice,
                ff,
                value_map,
                helv_id,
                embedded,
                depth + 1,
            );
        }
        return;
    }

    let Some(&new_val) = value_map.get(full_name.as_str()) else {
        return;
    };

    let kind = classify_field(ft_slice, ff);
    let target_widgets: Vec<u32> = if kids.is_empty() {
        vec![field_id]
    } else {
        kids
    };

    match kind {
        "text" | "choice" => {
            if let Some(fobj) = builder.get_mut(field_id) {
                fobj.dict_set(b"V", PdfObj::Str(encode_pdf_text(new_val)));
            }
            for wid in target_widgets {
                if let Some(rect) = extract_rect_from_obj(builder.get(wid)) {
                    let w = (rect[2] - rect[0]).abs().max(1.0);
                    let h = (rect[3] - rect[1]).abs().max(1.0);
                    let ap_id =
                        build_text_appearance(builder, w, h, new_val, helv_id, embedded.as_mut());
                    if let Some(wobj) = builder.get_mut(wid) {
                        wobj.dict_set(
                            b"AP",
                            PdfObj::Dict(vec![(b"N".to_vec(), PdfObj::Ref(ap_id))]),
                        );
                    }
                }
            }
        }
        "checkbox" => {
            let checked = matches!(
                new_val.trim().to_ascii_lowercase().as_str(),
                "true" | "yes" | "1" | "on" | "checked"
            );
            // Detect existing non-/Off appearance state name if present, else default to /Yes.
            let on_name: Vec<u8> = target_widgets
                .iter()
                .find_map(|&wid| detect_on_state_name(builder, wid))
                .unwrap_or_else(|| b"Yes".to_vec());
            let state_name: Vec<u8> = if checked {
                on_name.clone()
            } else {
                b"Off".to_vec()
            };
            if let Some(fobj) = builder.get_mut(field_id) {
                fobj.dict_set(b"V", PdfObj::Name(state_name.clone()));
                fobj.dict_set(b"AS", PdfObj::Name(state_name.clone()));
            }
            for wid in target_widgets {
                if let Some(rect) = extract_rect_from_obj(builder.get(wid)) {
                    let w = (rect[2] - rect[0]).abs().max(1.0);
                    let h = (rect[3] - rect[1]).abs().max(1.0);
                    let yes_ap = build_checkbox_appearance(builder, w, h, true);
                    let off_ap = build_checkbox_appearance(builder, w, h, false);
                    if let Some(wobj) = builder.get_mut(wid) {
                        wobj.dict_set(b"AS", PdfObj::Name(state_name.clone()));
                        wobj.dict_set(
                            b"AP",
                            PdfObj::Dict(vec![(
                                b"N".to_vec(),
                                PdfObj::Dict(vec![
                                    (on_name.clone(), PdfObj::Ref(yes_ap)),
                                    (b"Off".to_vec(), PdfObj::Ref(off_ap)),
                                ]),
                            )]),
                        );
                    }
                }
            }
        }
        "radio" => {
            let trimmed = new_val.trim();
            let chosen_name: Vec<u8> = if trimmed.is_empty() {
                b"Off".to_vec()
            } else {
                trimmed.trim_start_matches('/').as_bytes().to_vec()
            };
            if let Some(fobj) = builder.get_mut(field_id) {
                fobj.dict_set(b"V", PdfObj::Name(chosen_name.clone()));
            }
            for wid in target_widgets {
                let widget_on = detect_on_state_name(builder, wid);
                let is_selected = widget_on.as_deref() == Some(chosen_name.as_slice());
                let widget_state = if is_selected {
                    chosen_name.clone()
                } else {
                    b"Off".to_vec()
                };
                if let Some(wobj) = builder.get_mut(wid) {
                    wobj.dict_set(b"AS", PdfObj::Name(widget_state));
                }
            }
        }
        _ => {
            if let Some(fobj) = builder.get_mut(field_id) {
                fobj.dict_set(b"V", PdfObj::Str(encode_pdf_text(new_val)));
            }
        }
    }
}

fn detect_on_state_name(builder: &PdfBuilder, widget_id: u32) -> Option<Vec<u8>> {
    let ap = builder
        .get(widget_id)?
        .dict_get(b"AP")
        .and_then(|v| builder.resolve(v))?;
    let n = ap.dict_get(b"N").and_then(|v| builder.resolve(v))?;
    let dict = n.as_dict()?;
    dict.iter()
        .find(|(k, _)| k.as_slice() != b"Off")
        .map(|(k, _)| k.clone())
}

fn build_text_appearance(
    builder: &mut PdfBuilder,
    w: f64,
    h: f64,
    text: &str,
    helv_id: u32,
    embedded: Option<&mut FontEmbedder>,
) -> u32 {
    let mut font_size = (h * 0.65).clamp(6.0, 14.0);
    let (shown, font_id) = match embedded {
        Some(e) => {
            // Shrink to fit the field width using the embedded font's real advance widths.
            let avail = (w - 4.0).max(1.0);
            let text_w = f64::from(e.measure(text, font_size as f32));
            if text_w > avail {
                font_size = (font_size * avail / text_w).max(4.0);
            }
            (e.encode(text), e.font_id())
        }
        None => (format!("({})", escape_pdf_literal(text)), helv_id),
    };
    let baseline_y = ((h - font_size) * 0.5 + font_size * 0.2).max(1.0);
    let stream = format!(
        "/Tx BMC\nq\n0 0 {w:.2} {h:.2} re W n\nBT\n/Helv {font_size:.2} Tf\n0 g\n2 {baseline_y:.2} Td\n{shown} Tj\nET\nQ\nEMC\n"
    );
    let resources = PdfObj::Dict(vec![(
        b"Font".to_vec(),
        PdfObj::Dict(vec![(b"Helv".to_vec(), PdfObj::Ref(font_id))]),
    )]);
    builder.add_flate_stream(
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
            (b"Resources".to_vec(), resources),
        ],
        stream.as_bytes(),
    )
}

fn build_checkbox_appearance(builder: &mut PdfBuilder, w: f64, h: f64, checked: bool) -> u32 {
    let stream = if checked {
        let lw = (w.min(h) * 0.14).max(1.0);
        format!(
            "q\n0 0 0 RG\n{lw:.2} w\n1 J\n{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l S\nQ\n",
            w * 0.2,
            h * 0.5,
            w * 0.42,
            h * 0.22,
            w * 0.82,
            h * 0.78
        )
    } else {
        String::new()
    };
    builder.add_flate_stream(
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
        stream.as_bytes(),
    )
}

fn flatten_page_widgets(builder: &mut PdfBuilder, page_id: u32, balance: QBalance) {
    let Some(page) = builder.get(page_id).cloned() else {
        return;
    };
    let Some(annots_arr) = page
        .dict_get(b"Annots")
        .and_then(|a| builder.resolve(a))
        .and_then(|a| a.as_array())
        .map(|a| a.to_vec())
    else {
        return;
    };

    let mut kept_annots = Vec::new();
    let mut xobj_entries = Vec::new();
    let mut draw_ops = String::new();
    let mut counter = 0usize;

    for annot_ref in annots_arr {
        let Some(annot) = builder.resolve(&annot_ref).cloned() else {
            kept_annots.push(annot_ref);
            continue;
        };
        let is_widget =
            matches!(annot.dict_get(b"Subtype"), Some(PdfObj::Name(n)) if n == b"Widget");
        if !is_widget {
            kept_annots.push(annot_ref);
            continue;
        }
        // Resolve /AP /N (either direct stream ref, indirect state dict, or inline state dict).
        let ap_stream_id = annot
            .dict_get(b"AP")
            .and_then(|ap| builder.resolve(ap))
            .and_then(|ap| {
                let n = ap.dict_get(b"N")?;
                if let Some(id) = n.as_ref()
                    && matches!(builder.get(id), Some(PdfObj::Stream { .. }))
                {
                    return Some(id);
                }
                let state_dict = builder.resolve(n)?;
                let state = match annot.dict_get(b"AS") {
                    Some(PdfObj::Name(s)) => s.as_slice(),
                    _ => b"Yes",
                };
                state_dict.dict_get(state)?.as_ref()
            });

        if let (Some(ap_id), Some(rect)) = (ap_stream_id, extract_rect_from_obj(Some(&annot))) {
            let x0 = rect[0].min(rect[2]);
            let y0 = rect[1].min(rect[3]);
            let rw = (rect[2] - rect[0]).abs();
            let rh = (rect[3] - rect[1]).abs();
            let (sx, sy, tx, ty) = match extract_bbox_from_obj(builder.get(ap_id)) {
                Some([bx0, by0, bx1, by1]) => {
                    let bw = (bx1 - bx0).abs();
                    let bh = (by1 - by0).abs();
                    if bw > 1e-4 && bh > 1e-4 && rw > 1e-4 && rh > 1e-4 {
                        let sx = rw / bw;
                        let sy = rh / bh;
                        (sx, sy, x0 - bx0.min(bx1) * sx, y0 - by0.min(by1) * sy)
                    } else {
                        (1.0, 1.0, x0, y0)
                    }
                }
                None => (1.0, 1.0, x0, y0),
            };
            let xname = format!("QFlat{counter}");
            counter += 1;
            xobj_entries.push((xname.as_bytes().to_vec(), PdfObj::Ref(ap_id)));
            let _ = writeln!(
                draw_ops,
                "q {sx:.4} 0 0 {sy:.4} {tx:.2} {ty:.2} cm /{xname} Do Q"
            );
        }
    }

    if !draw_ops.is_empty() {
        let overlay_id = builder.add_flate_stream(Vec::new(), draw_ops.as_bytes());
        append_content_stream(builder, page_id, overlay_id, balance);
        add_page_xobjects(builder, page_id, xobj_entries);
    }

    if let Some(pobj) = builder.get_mut(page_id) {
        if kept_annots.is_empty() {
            pobj.dict_remove(b"Annots");
        } else {
            pobj.dict_set(b"Annots", PdfObj::Array(kept_annots));
        }
    }
}

/// How the `q`/`Q` operators of a page's original content nest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QBalance {
    /// Most `Q` operators seen without a matching earlier `q` (popping below the start depth).
    pub underflow: usize,
    /// `q` operators still open at the end (counting from the lowest depth reached).
    pub open: usize,
}

/// Scans a page's content for unmatched `q`/`Q` operators.
pub(crate) fn q_balance(page: &hayro::hayro_syntax::page::Page<'_>) -> QBalance {
    let mut depth: isize = 0;
    let mut lowest: isize = 0;
    let mut ops = page.operations();
    while let Some(instr) = ops.next() {
        match instr.operator.as_ref() {
            b"q" => depth += 1,
            b"Q" => {
                depth -= 1;
                lowest = lowest.min(depth);
            }
            _ => {}
        }
    }
    QBalance {
        underflow: lowest.unsigned_abs(),
        open: (depth - lowest).unsigned_abs(),
    }
}

/// The operators that wrap a page's original content so none of its graphics state (CTM, clip,
/// colours) can leak into anything appended after it, however unbalanced its `q`/`Q` are.
///
/// One `q` per excess `Q` is opened first, so those `Q`s pop a save of ours instead of
/// underflowing (where a later `cm` would change the base state); then enough `Q`s close
/// every level the content left open plus our own.
pub(crate) fn q_wrap(balance: QBalance) -> (Vec<u8>, Vec<u8>) {
    (
        b"q\n".repeat(1 + balance.underflow),
        b"\nQ\n".repeat(1 + balance.open),
    )
}

/// Appends `stream_id` to the page's content, isolating the original content as [`q_wrap`]
/// describes. `balance` must come from [`q_balance`] on the page's original content.
pub(crate) fn append_content_stream(
    builder: &mut PdfBuilder,
    page_id: u32,
    stream_id: u32,
    balance: QBalance,
) {
    let (opening, closing) = q_wrap(balance);
    let existing = builder
        .get(page_id)
        .and_then(|p| p.dict_get(b"Contents"))
        .cloned();
    let new_contents = match existing {
        None => PdfObj::Ref(stream_id),
        Some(PdfObj::Ref(r)) => {
            let q_open = builder.add(PdfObj::Stream {
                dict: Vec::new(),
                data: opening.clone(),
            });
            let q_close = builder.add(PdfObj::Stream {
                dict: Vec::new(),
                data: closing.clone(),
            });
            let mut next = vec![PdfObj::Ref(q_open)];
            if let Some(PdfObj::Array(arr)) = builder.get(r).cloned() {
                next.extend(arr);
            } else {
                next.push(PdfObj::Ref(r));
            }
            next.push(PdfObj::Ref(q_close));
            next.push(PdfObj::Ref(stream_id));
            PdfObj::Array(next)
        }
        Some(PdfObj::Array(arr)) => {
            let q_open = builder.add(PdfObj::Stream {
                dict: Vec::new(),
                data: opening.clone(),
            });
            let q_close = builder.add(PdfObj::Stream {
                dict: Vec::new(),
                data: closing.clone(),
            });
            let mut next = Vec::with_capacity(arr.len() + 3);
            next.push(PdfObj::Ref(q_open));
            next.extend(arr);
            next.push(PdfObj::Ref(q_close));
            next.push(PdfObj::Ref(stream_id));
            PdfObj::Array(next)
        }
        _ => PdfObj::Ref(stream_id),
    };
    if let Some(pobj) = builder.get_mut(page_id) {
        pobj.dict_set(b"Contents", new_contents);
    }
}

fn extract_bbox_from_obj(obj: Option<&PdfObj>) -> Option<[f64; 4]> {
    let arr = obj?.dict_get(b"BBox")?.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    Some([
        arr[0].as_f64()?,
        arr[1].as_f64()?,
        arr[2].as_f64()?,
        arr[3].as_f64()?,
    ])
}

pub(crate) fn add_page_xobjects(
    builder: &mut PdfBuilder,
    page_id: u32,
    entries: Vec<(Vec<u8>, PdfObj)>,
) {
    if entries.is_empty() {
        return;
    }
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
    let mut xobjs = res
        .dict_get(b"XObject")
        .and_then(|x| builder.resolve(x))
        .cloned()
        .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
    for (k, v) in entries {
        xobjs.dict_set(&k, v);
    }
    res.dict_set(b"XObject", xobjs);
    if let Some(pobj) = builder.get_mut(page_id) {
        pobj.dict_set(b"Resources", res);
    }
}

fn extract_rect_from_obj(obj: Option<&PdfObj>) -> Option<[f64; 4]> {
    let arr = obj?.dict_get(b"Rect")?.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    Some([
        arr[0].as_f64()?,
        arr[1].as_f64()?,
        arr[2].as_f64()?,
        arr[3].as_f64()?,
    ])
}

pub(crate) fn pdf_rect_to_upright(r: Rect, page: &hayro::hayro_syntax::page::Page<'_>) -> [f32; 4] {
    let cb = page.intersected_crop_box();
    let (base_w, base_h) = page.base_dimensions();
    let rot = rotation_to_degrees(page.rotation());
    let x0 = r.x0 - cb.x0;
    let y0 = r.y0 - cb.y0;
    let x1 = r.x1 - cb.x0;
    let y1 = r.y1 - cb.y0;
    let (ux0, uy0, ux1, uy1) = match rot {
        90 => (y0, x0, y1, x1),
        180 => (f64::from(base_w) - x1, y0, f64::from(base_w) - x0, y1),
        270 => (
            f64::from(base_h) - y1,
            f64::from(base_w) - x1,
            f64::from(base_h) - y0,
            f64::from(base_w) - x0,
        ),
        _ => (x0, f64::from(base_h) - y1, x1, f64::from(base_h) - y0),
    };
    let min_x = ux0.min(ux1);
    let min_y = uy0.min(uy1);
    let w = (ux1 - ux0).abs();
    let h = (uy1 - uy0).abs();
    [min_x as f32, min_y as f32, w as f32, h as f32]
}

pub(crate) fn escape_pdf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\\' => out.push_str("\\\\"),
            c if c.is_ascii() && (c as u32) >= 0x20 && (c as u32) <= 0x7E => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

pub fn form_fields_to_json(fields: &[FormField]) -> String {
    let mut out = String::with_capacity(fields.len() * 80 + 2);
    out.push('[');
    for (idx, f) in fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":\"");
        crate::text::write_json_escaped(&f.name, &mut out);
        out.push_str("\",\"kind\":\"");
        crate::text::write_json_escaped(&f.kind, &mut out);
        out.push_str("\",\"value\":\"");
        crate::text::write_json_escaped(&f.value, &mut out);
        out.push_str("\",\"page\":");
        match f.page {
            Some(p) => {
                let _ = write!(out, "{p}");
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"rect\":");
        match f.rect {
            Some([x, y, w, h]) => {
                let _ = write!(out, "[{x:.2},{y:.2},{w:.2},{h:.2}]");
            }
            None => out.push_str("null"),
        }
        let _ = write!(out, ",\"readOnly\":{}}}", f.read_only);
    }
    out.push(']');
    out
}
