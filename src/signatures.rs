//! PDF digital signature field inspection (`/FT /Sig`, ISO 32000-1 §12.8).

use std::fmt::Write as FmtWrite;

use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, String as PdfString};
use hayro::hayro_syntax::xref::XRef;

use crate::ops::decode_pdf_text;

/// Metadata extracted from a `/FT /Sig` signature field in `/AcroForm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureInfo {
    /// Fully qualified AcroForm field name.
    pub field_name: String,
    /// Whether the signature field contains a `/V` signature value dictionary.
    pub signed: bool,
    /// Signature handler filter (e.g. `"Adobe.PPKLite"`).
    pub filter: Option<String>,
    /// Signature format sub-filter (e.g. `"adbe.pkcs7.detached"`, `"ETSI.CAdES.detached"`).
    pub sub_filter: Option<String>,
    /// Signer display name from `/Name`.
    pub signer_name: Option<String>,
    /// Signing reason from `/Reason`.
    pub reason: Option<String>,
    /// Signing location from `/Location`.
    pub location: Option<String>,
    /// Signing timestamp string from `/M`.
    pub signing_time: Option<String>,
    /// Signed `/ByteRange` `[offset1, len1, offset2, len2]` if present.
    pub byte_range: Option<[i64; 4]>,
    /// Whether `/ByteRange` starts at 0 and reaches the end of the PDF file.
    pub covers_whole_document: bool,
    /// Byte length of the raw `/Contents` PKCS#7/CMS payload (0 if unsigned).
    pub contents_len: usize,
}

/// Inspect all `/FT /Sig` signature fields in `pdf`.
pub fn read_signatures(pdf: &Pdf, pdf_byte_len: usize) -> Vec<SignatureInfo> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(acroform) = root.get::<Dict<'_>>(b"AcroForm") else {
        return Vec::new();
    };
    let Some(fields) = acroform.get::<Array<'_>>(b"Fields") else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for item in fields.raw_iter() {
        let dict = match item {
            MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
            MaybeRef::NotRef(Object::Dict(d)) => Some(d),
            _ => None,
        };
        if let Some(d) = dict {
            walk_sig_field(xref, &d, "", None, pdf_byte_len, &mut out, 0);
        }
    }
    out
}

fn walk_sig_field(
    xref: &XRef,
    dict: &Dict<'_>,
    parent_name: &str,
    inherited_ft: Option<&[u8]>,
    pdf_byte_len: usize,
    out: &mut Vec<SignatureInfo>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }

    let local_name = dict
        .get::<PdfString<'_>>(b"T")
        .map(|s| decode_pdf_text(&s))
        .unwrap_or_default();
    let full_name = if parent_name.is_empty() {
        local_name
    } else if local_name.is_empty() {
        parent_name.to_string()
    } else {
        format!("{parent_name}.{local_name}")
    };

    let own_ft = dict.get::<Name<'_>>(b"FT");
    let effective_ft: Option<&[u8]> = own_ft.as_deref().or(inherited_ft);

    // Check /Kids for nested non-widget field nodes.
    let mut has_field_kids = false;
    if let Some(kids) = dict.get::<Array<'_>>(b"Kids") {
        for kid in kids.raw_iter() {
            let child = match kid {
                MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                _ => None,
            };
            if let Some(cd) = child
                && (cd.get::<PdfString<'_>>(b"T").is_some()
                    || cd.get::<Name<'_>>(b"FT").is_some()
                    || cd.get::<Array<'_>>(b"Kids").is_some())
            {
                has_field_kids = true;
                walk_sig_field(
                    xref,
                    &cd,
                    &full_name,
                    effective_ft,
                    pdf_byte_len,
                    out,
                    depth + 1,
                );
            }
        }
    }

    if has_field_kids || effective_ft != Some(b"Sig") {
        return;
    }

    let v_dict = dict.get::<Dict<'_>>(b"V");
    let Some(v) = v_dict else {
        out.push(SignatureInfo {
            field_name: full_name,
            signed: false,
            filter: None,
            sub_filter: None,
            signer_name: None,
            reason: None,
            location: None,
            signing_time: None,
            byte_range: None,
            covers_whole_document: false,
            contents_len: 0,
        });
        return;
    };

    let filter = v
        .get::<Name<'_>>(b"Filter")
        .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned());
    let sub_filter = v
        .get::<Name<'_>>(b"SubFilter")
        .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned());
    let signer_name = v.get::<PdfString<'_>>(b"Name").map(|s| decode_pdf_text(&s));
    let reason = v
        .get::<PdfString<'_>>(b"Reason")
        .map(|s| decode_pdf_text(&s));
    let location = v
        .get::<PdfString<'_>>(b"Location")
        .map(|s| decode_pdf_text(&s));
    let signing_time = v.get::<PdfString<'_>>(b"M").map(|s| decode_pdf_text(&s));
    let contents_len = v.get::<PdfString<'_>>(b"Contents").map_or(0, |s| s.len());

    let byte_range = v.get::<Array<'_>>(b"ByteRange").and_then(|arr| {
        let nums: Vec<i64> = arr.iter::<i64>().collect();
        if nums.len() == 4 {
            Some([nums[0], nums[1], nums[2], nums[3]])
        } else {
            None
        }
    });

    let covers_whole_document = byte_range.is_some_and(|[o1, l1, o2, l2]| {
        o1 == 0
            && l1 >= 0
            && o2 >= l1
            && l2 >= 0
            && (o2.saturating_add(l2) as usize) == pdf_byte_len
    });

    out.push(SignatureInfo {
        field_name: full_name,
        signed: true,
        filter,
        sub_filter,
        signer_name,
        reason,
        location,
        signing_time,
        byte_range,
        covers_whole_document,
        contents_len,
    });
}

/// Serialize `SignatureInfo` slice to JSON for WASM consumers.
pub fn signatures_to_json(sigs: &[SignatureInfo]) -> String {
    let mut out = String::from("[");
    for (idx, s) in sigs.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"fieldName\":\"");
        crate::text::write_json_escaped(&s.field_name, &mut out);
        let _ = write!(out, "\",\"signed\":{}", s.signed);
        write_opt_str("filter", s.filter.as_deref(), &mut out);
        write_opt_str("subFilter", s.sub_filter.as_deref(), &mut out);
        write_opt_str("signerName", s.signer_name.as_deref(), &mut out);
        write_opt_str("reason", s.reason.as_deref(), &mut out);
        write_opt_str("location", s.location.as_deref(), &mut out);
        write_opt_str("signingTime", s.signing_time.as_deref(), &mut out);
        out.push_str(",\"byteRange\":");
        match s.byte_range {
            Some([a, b, c, d]) => {
                let _ = write!(out, "[{a},{b},{c},{d}]");
            }
            None => out.push_str("null"),
        }
        let _ = write!(
            out,
            ",\"coversWholeDocument\":{},\"contentsLen\":{}}}",
            s.covers_whole_document, s.contents_len
        );
    }
    out.push(']');
    out
}

fn write_opt_str(key: &str, val: Option<&str>, out: &mut String) {
    let _ = write!(out, ",\"{key}\":");
    match val {
        Some(s) => {
            out.push('"');
            crate::text::write_json_escaped(s, out);
            out.push('"');
        }
        None => out.push_str("null"),
    }
}
