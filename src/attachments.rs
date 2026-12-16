//! PDF `/EmbeddedFiles` attachment reading, extraction, adding, and removal (ISO 32000-1 §7.11.4).

use std::collections::HashMap;
use std::fmt::Write as FmtWrite;

use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Object, Stream, String as PdfString,
};
use hayro::hayro_syntax::xref::XRef;

use crate::ops::{
    CatalogExtras, SaveOptions, decode_pdf_text, encode_pdf_text, finalize_single_doc_with_extras,
    graft_page, read_metadata,
};
use crate::writer::{PdfBuilder, PdfObj};
use crate::{Document, EngineError};

/// Metadata for an embedded file attachment in `/Names /EmbeddedFiles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    /// Name-tree key identifying the attachment.
    pub name: String,
    /// Display filename from `/UF` or `/F` (defaults to `name`).
    pub filename: String,
    /// Optional description from `/Desc`.
    pub description: Option<String>,
    /// Optional MIME subtype (e.g. `"text/plain"`).
    pub mime: Option<String>,
    /// Uncompressed payload size in bytes.
    pub size: usize,
}

struct AttachmentEntry {
    info: AttachmentInfo,
    data: Vec<u8>,
}

/// List all embedded file attachments in the document's `/Names /EmbeddedFiles` tree.
pub fn read_attachments(pdf: &Pdf) -> Vec<AttachmentInfo> {
    collect_all_entries(pdf)
        .into_iter()
        .map(|e| e.info)
        .collect()
}

/// Extract the raw decoded bytes of the named embedded file attachment.
pub fn read_attachment_bytes(pdf: &Pdf, name: &str) -> Result<Vec<u8>, EngineError> {
    for entry in collect_all_entries(pdf) {
        if entry.info.name == name {
            return Ok(entry.data);
        }
    }
    Err(EngineError::InvalidArgument(format!(
        "attachment {name:?} not found"
    )))
}

fn collect_all_entries(pdf: &Pdf) -> Vec<AttachmentEntry> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(names) = root.get::<Dict<'_>>(b"Names") else {
        return Vec::new();
    };
    let Some(ef_tree) = names.get::<Dict<'_>>(b"EmbeddedFiles") else {
        return Vec::new();
    };

    let mut out = Vec::new();
    collect_name_tree(xref, &ef_tree, &mut out, 0);
    out
}

fn collect_name_tree(xref: &XRef, node: &Dict<'_>, out: &mut Vec<AttachmentEntry>, depth: usize) {
    if depth > 64 {
        return;
    }
    if let Some(arr) = node.get::<Array<'_>>(b"Names") {
        let mut iter = arr.raw_iter();
        while let (Some(k_obj), Some(v_obj)) = (iter.next(), iter.next()) {
            let key = match k_obj {
                MaybeRef::NotRef(Object::String(s)) => Some(decode_pdf_text(&s)),
                MaybeRef::Ref(r) => xref
                    .get::<PdfString<'_>>(r.into())
                    .map(|s| decode_pdf_text(&s)),
                _ => None,
            };
            let filespec = match v_obj {
                MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                MaybeRef::Ref(r) => xref.get::<Dict<'_>>(r.into()),
                _ => None,
            };
            if let (Some(name), Some(fs)) = (key, filespec)
                && let Some(entry) = parse_filespec(name, &fs)
            {
                out.push(entry);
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
                collect_name_tree(xref, &d, out, depth + 1);
            }
        }
    }
}

fn parse_filespec(name: String, fs: &Dict<'_>) -> Option<AttachmentEntry> {
    let filename = fs
        .get::<PdfString<'_>>(b"UF")
        .or_else(|| fs.get::<PdfString<'_>>(b"F"))
        .map(|s| decode_pdf_text(&s))
        .unwrap_or_else(|| name.clone());
    let description = fs
        .get::<PdfString<'_>>(b"Desc")
        .map(|s| decode_pdf_text(&s));

    let ef = fs.get::<Dict<'_>>(b"EF")?;
    let stream = ef
        .get::<Stream<'_>>(b"UF")
        .or_else(|| ef.get::<Stream<'_>>(b"F"))?;
    let data = stream.decoded().ok()?.into_owned();
    let mime = stream
        .dict()
        .get::<Name<'_>>(b"Subtype")
        .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned());
    let size = data.len();

    Some(AttachmentEntry {
        info: AttachmentInfo {
            name,
            filename,
            description,
            mime,
            size,
        },
        data,
    })
}

/// Add or replace an embedded file attachment and return new PDF bytes.
pub fn add_attachment(
    doc: &Document,
    name: &str,
    data: &[u8],
    mime: Option<&str>,
    description: Option<&str>,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    if name.is_empty() {
        return Err(EngineError::InvalidArgument(
            "attachment name must not be empty".to_string(),
        ));
    }
    let mut entries = collect_all_entries(doc.pdf());
    entries.retain(|e| e.info.name != name);
    entries.push(AttachmentEntry {
        info: AttachmentInfo {
            name: name.to_string(),
            filename: name.to_string(),
            description: description.map(ToString::to_string),
            mime: mime.map(ToString::to_string),
            size: data.len(),
        },
        data: data.to_vec(),
    });
    rewrite_with_attachments(doc, entries, opts)
}

/// Remove an embedded file attachment by name and return new PDF bytes.
pub fn remove_attachment(
    doc: &Document,
    name: &str,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    let mut entries = collect_all_entries(doc.pdf());
    let before = entries.len();
    entries.retain(|e| e.info.name != name);
    if entries.len() == before {
        return Err(EngineError::InvalidArgument(format!(
            "attachment {name:?} not found"
        )));
    }
    rewrite_with_attachments(doc, entries, opts)
}

fn rewrite_with_attachments(
    doc: &Document,
    mut entries: Vec<AttachmentEntry>,
    opts: SaveOptions,
) -> Result<Vec<u8>, EngineError> {
    entries.sort_by(|a, b| a.info.name.cmp(&b.info.name));

    let pdf = doc.pdf();
    let pages = pdf.pages();
    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut page_ids = Vec::with_capacity(pages.len());
    for page in pages.iter() {
        page_ids.push(graft_page(&mut builder, pdf.xref(), page, &mut id_map));
    }

    let ef_tree_obj = if entries.is_empty() {
        None
    } else {
        let mut names_arr = Vec::with_capacity(entries.len() * 2);
        for entry in &entries {
            let mut stream_dict = vec![
                (b"Type".to_vec(), PdfObj::name(b"EmbeddedFile")),
                (
                    b"Params".to_vec(),
                    PdfObj::Dict(vec![(
                        b"Size".to_vec(),
                        PdfObj::Int(entry.data.len() as i64),
                    )]),
                ),
            ];
            if let Some(ref mime) = entry.info.mime
                && !mime.is_empty()
            {
                stream_dict.push((b"Subtype".to_vec(), PdfObj::Name(mime.as_bytes().to_vec())));
            }
            let stream_id = builder.add(PdfObj::Stream {
                dict: stream_dict,
                data: entry.data.clone(),
            });

            let encoded_fname = encode_pdf_text(&entry.info.filename);
            let mut fs_dict = vec![
                (b"Type".to_vec(), PdfObj::name(b"Filespec")),
                (b"F".to_vec(), PdfObj::Str(encoded_fname.clone())),
                (b"UF".to_vec(), PdfObj::Str(encoded_fname)),
                (
                    b"EF".to_vec(),
                    PdfObj::Dict(vec![
                        (b"F".to_vec(), PdfObj::Ref(stream_id)),
                        (b"UF".to_vec(), PdfObj::Ref(stream_id)),
                    ]),
                ),
            ];
            if let Some(ref desc) = entry.info.description
                && !desc.is_empty()
            {
                fs_dict.push((b"Desc".to_vec(), PdfObj::Str(encode_pdf_text(desc))));
            }
            let fs_id = builder.add(PdfObj::Dict(fs_dict));

            names_arr.push(PdfObj::Str(encode_pdf_text(&entry.info.name)));
            names_arr.push(PdfObj::Ref(fs_id));
        }
        let tree_id = builder.add(PdfObj::Dict(vec![(
            b"Names".to_vec(),
            PdfObj::Array(names_arr),
        )]));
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
            page_labels_override: None,
            embedded_files_override: Some(ef_tree_obj),
            encrypt: None,
            merge_info: false,
        },
        opts,
    )
}

/// Serialize `AttachmentInfo` slice to JSON for WASM consumers.
pub fn attachments_to_json(items: &[AttachmentInfo]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":\"");
        crate::text::write_json_escaped(&item.name, &mut out);
        out.push_str("\",\"filename\":\"");
        crate::text::write_json_escaped(&item.filename, &mut out);
        out.push_str("\",\"description\":");
        match &item.description {
            Some(d) => {
                out.push('"');
                crate::text::write_json_escaped(d, &mut out);
                out.push('"');
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"mime\":");
        match &item.mime {
            Some(m) => {
                out.push('"');
                crate::text::write_json_escaped(m, &mut out);
                out.push('"');
            }
            None => out.push_str("null"),
        }
        let _ = write!(out, ",\"size\":{}}}", item.size);
    }
    out.push(']');
    out
}
