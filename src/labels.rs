//! PDF `/PageLabels` number-tree reading, formatting, and writing (ISO 32000-1 §12.4.2).

use std::collections::HashMap;
use std::fmt::Write as FmtWrite;

use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, String as PdfString};
use hayro::hayro_syntax::xref::XRef;

use crate::ops::{
    CatalogExtras, SaveOptions, decode_pdf_text, encode_pdf_text, finalize_single_doc_with_extras,
    graft_page, read_metadata,
};
use crate::writer::{PdfBuilder, PdfObj};
use crate::{Document, EngineError};

/// Numbering style for a `/PageLabels` range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageLabelStyle {
    /// Decimal Arabic numerals (`1, 2, 3, ...`), PDF `/D`.
    #[default]
    Decimal,
    /// Uppercase Roman numerals (`I, II, III, ...`), PDF `/R`.
    UpperRoman,
    /// Lowercase Roman numerals (`i, ii, iii, ...`), PDF `/r`.
    LowerRoman,
    /// Uppercase letters (`A..Z, AA..ZZ, ...`), PDF `/A`.
    UpperAlpha,
    /// Lowercase letters (`a..z, aa..zz, ...`), PDF `/a`.
    LowerAlpha,
    /// No numbering portion (prefix only).
    None,
}

impl PageLabelStyle {
    /// Short PDF style code (`"D"`, `"R"`, `"r"`, `"A"`, `"a"`, or `""`).
    pub fn as_code(self) -> &'static str {
        match self {
            Self::Decimal => "D",
            Self::UpperRoman => "R",
            Self::LowerRoman => "r",
            Self::UpperAlpha => "A",
            Self::LowerAlpha => "a",
            Self::None => "",
        }
    }

    /// Parse a style code (`"D"`, `"R"`, `"r"`, `"A"`, `"a"`, or `""` / `"none"`).
    pub fn from_code(code: &str) -> Result<Self, EngineError> {
        match code {
            "D" => Ok(Self::Decimal),
            "R" => Ok(Self::UpperRoman),
            "r" => Ok(Self::LowerRoman),
            "A" => Ok(Self::UpperAlpha),
            "a" => Ok(Self::LowerAlpha),
            "" | "none" => Ok(Self::None),
            other => Err(EngineError::InvalidArgument(format!(
                "invalid page label style {other:?}; expected D, R, r, A, a, or empty"
            ))),
        }
    }

    fn as_pdf_name(self) -> Option<&'static [u8]> {
        match self {
            Self::Decimal => Some(b"D"),
            Self::UpperRoman => Some(b"R"),
            Self::LowerRoman => Some(b"r"),
            Self::UpperAlpha => Some(b"A"),
            Self::LowerAlpha => Some(b"a"),
            Self::None => None,
        }
    }
}

/// A `/PageLabels` range starting at 0-based `page`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLabelRange {
    /// 0-based starting page index.
    pub page: usize,
    /// Numbering style.
    pub style: PageLabelStyle,
    /// Optional prefix prepended to the formatted number.
    pub prefix: Option<String>,
    /// Starting number for the first page in this range (default `1`, must be >= 1).
    pub start: u32,
}

/// Read `/PageLabels` ranges from `pdf`, sorted by starting page index.
pub fn read_page_labels(pdf: &Pdf) -> Vec<PageLabelRange> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(tree) = root.get::<Dict<'_>>(b"PageLabels") else {
        return Vec::new();
    };

    let mut out = Vec::new();
    collect_number_tree(xref, &tree, &mut out, 0);
    out.sort_by_key(|r| r.page);
    out.dedup_by_key(|r| r.page);
    out
}

fn collect_number_tree(xref: &XRef, node: &Dict<'_>, out: &mut Vec<PageLabelRange>, depth: usize) {
    if depth > 64 {
        return;
    }
    if let Some(nums) = node.get::<Array<'_>>(b"Nums") {
        let mut iter = nums.raw_iter();
        while let (Some(k_obj), Some(v_obj)) = (iter.next(), iter.next()) {
            let page_num = match k_obj {
                MaybeRef::NotRef(Object::Number(n)) => {
                    let v = n.as_i64();
                    if v >= 0 { Some(v as usize) } else { None }
                }
                _ => None,
            };
            let dict = match v_obj {
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
                _ => None,
            };
            if let (Some(page), Some(d)) = (page_num, dict) {
                out.push(parse_label_dict(page, &d));
            }
        }
    }
    if let Some(kids) = node.get::<Array<'_>>(b"Kids") {
        for kid in kids.raw_iter() {
            let child = match kid {
                MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                _ => None,
            };
            if let Some(d) = child {
                collect_number_tree(xref, &d, out, depth + 1);
            }
        }
    }
}

fn parse_label_dict(page: usize, dict: &Dict<'_>) -> PageLabelRange {
    let style = match dict.get::<Name<'_>>(b"S").as_deref() {
        Some(b"D") => PageLabelStyle::Decimal,
        Some(b"R") => PageLabelStyle::UpperRoman,
        Some(b"r") => PageLabelStyle::LowerRoman,
        Some(b"A") => PageLabelStyle::UpperAlpha,
        Some(b"a") => PageLabelStyle::LowerAlpha,
        _ => PageLabelStyle::None,
    };
    let prefix = dict.get::<PdfString<'_>>(b"P").map(|s| decode_pdf_text(&s));
    let start = dict
        .get::<i64>(b"St")
        .filter(|&v| v >= 1)
        .map(|v| v.min(i64::from(u32::MAX)) as u32)
        .unwrap_or(1);

    PageLabelRange {
        page,
        style,
        prefix,
        start,
    }
}

/// Format the display label for a 0-based `page_index` given sorted `ranges`.
pub fn format_page_label(ranges: &[PageLabelRange], page_index: usize) -> String {
    let active = ranges.iter().rfind(|r| r.page <= page_index);
    let Some(range) = active else {
        return (page_index + 1).to_string();
    };
    let mut out = range.prefix.clone().unwrap_or_default();
    let offset = (page_index - range.page) as u32;
    let num = range.start.max(1).saturating_add(offset);
    match range.style {
        PageLabelStyle::Decimal => {
            let _ = write!(out, "{num}");
        }
        PageLabelStyle::UpperRoman => out.push_str(&to_roman(num, true)),
        PageLabelStyle::LowerRoman => out.push_str(&to_roman(num, false)),
        PageLabelStyle::UpperAlpha => out.push_str(&to_alpha(num, true)),
        PageLabelStyle::LowerAlpha => out.push_str(&to_alpha(num, false)),
        PageLabelStyle::None => {}
    }
    out
}

fn to_roman(mut n: u32, upper: bool) -> String {
    if n == 0 {
        return String::new();
    }
    const TABLE: &[(u32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(val, sym) in TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    if upper { out } else { out.to_lowercase() }
}

fn to_alpha(n: u32, upper: bool) -> String {
    if n == 0 {
        return String::new();
    }
    let idx = n - 1;
    let repeat = (idx / 26) as usize + 1;
    let base = if upper { b'A' } else { b'a' };
    let ch = char::from(base + (idx % 26) as u8);
    std::iter::repeat_n(ch, repeat).collect()
}

/// Replace `/PageLabels` on `doc` and return new PDF bytes.
pub fn set_page_labels(
    doc: &Document,
    ranges: &[PageLabelRange],
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let pdf = doc.pdf();
    let pages = pdf.pages();
    let mut sorted: Vec<PageLabelRange> = ranges.to_vec();
    for r in &mut sorted {
        if r.start == 0 {
            return Err(EngineError::InvalidArgument(
                "page label start must be >= 1".to_string(),
            ));
        }
        if r.page >= pages.len() && !pages.is_empty() {
            return Err(EngineError::PageOutOfRange {
                page: r.page,
                count: pages.len(),
            });
        }
    }
    sorted.sort_by_key(|r| r.page);
    sorted.dedup_by_key(|r| r.page);

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());
    for page in pages.iter() {
        page_ids.push(graft_page(&mut builder, pdf.xref(), page, &mut id_map));
    }

    let labels_obj = if sorted.is_empty() {
        None
    } else {
        let mut nums = Vec::with_capacity(sorted.len() * 2);
        for r in &sorted {
            nums.push(PdfObj::Int(r.page as i64));
            let mut dict = vec![(b"Type".to_vec(), PdfObj::name(b"PageLabel"))];
            if let Some(s) = r.style.as_pdf_name() {
                dict.push((b"S".to_vec(), PdfObj::name(s)));
            }
            if let Some(ref p) = r.prefix
                && !p.is_empty()
            {
                dict.push((b"P".to_vec(), PdfObj::Str(encode_pdf_text(p))));
            }
            if r.start != 1 {
                dict.push((b"St".to_vec(), PdfObj::Int(i64::from(r.start))));
            }
            nums.push(PdfObj::Dict(dict));
        }
        let tree_id = builder.add(PdfObj::Dict(vec![(b"Nums".to_vec(), PdfObj::Array(nums))]));
        Some(PdfObj::Ref(tree_id))
    };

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
            page_labels_override: Some(labels_obj),
            embedded_files_override: None,
            encrypt: None,
            merge_info: false,
        },
        opts,
    )
}

/// Serialize `PageLabelRange` slice to JSON for WASM consumers.
pub fn page_labels_to_json(ranges: &[PageLabelRange]) -> String {
    let mut out = String::from("[");
    for (idx, r) in ranges.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"page\":{},\"style\":\"{}\",\"prefix\":",
            r.page,
            r.style.as_code()
        );
        match &r.prefix {
            Some(p) => {
                out.push('"');
                crate::text::write_json_escaped(p, &mut out);
                out.push('"');
            }
            None => out.push_str("null"),
        }
        let _ = write!(out, ",\"start\":{}}}", r.start);
    }
    out.push(']');
    out
}
