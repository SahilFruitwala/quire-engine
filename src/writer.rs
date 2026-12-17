//! Mutable PDF object model, `hayro-syntax` importer, and deterministic PDF 1.4/1.5 writer.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write as IoWrite;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Object, ObjectIdentifier, Stream};
use hayro::hayro_syntax::xref::XRef;

use crate::EngineError;

/// A mutable PDF object suitable for editing, grafting, and serialization.
#[derive(Debug, Clone, PartialEq)]
pub enum PdfObj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(Vec<u8>),
    Str(Vec<u8>),
    Array(Vec<PdfObj>),
    Dict(Vec<(Vec<u8>, PdfObj)>),
    Stream {
        dict: Vec<(Vec<u8>, PdfObj)>,
        data: Vec<u8>,
    },
    Ref(u32),
}

impl PdfObj {
    pub fn name(s: &[u8]) -> Self {
        Self::Name(s.to_vec())
    }

    pub fn string(s: &[u8]) -> Self {
        Self::Str(s.to_vec())
    }

    pub fn as_dict(&self) -> Option<&[(Vec<u8>, PdfObj)]> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }

    pub fn as_dict_mut(&mut self) -> Option<&mut Vec<(Vec<u8>, PdfObj)>> {
        match self {
            Self::Dict(d) | Self::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }

    pub fn dict_get(&self, key: &[u8]) -> Option<&PdfObj> {
        self.as_dict()?
            .iter()
            .find(|(k, _)| k.as_slice() == key)
            .map(|(_, v)| v)
    }

    pub fn dict_set(&mut self, key: &[u8], val: PdfObj) {
        if let Some(d) = self.as_dict_mut() {
            if let Some(slot) = d.iter_mut().find(|(k, _)| k.as_slice() == key) {
                slot.1 = val;
            } else {
                d.push((key.to_vec(), val));
            }
        }
    }

    pub fn dict_remove(&mut self, key: &[u8]) {
        if let Some(d) = self.as_dict_mut() {
            d.retain(|(k, _)| k.as_slice() != key);
        }
    }

    pub fn as_ref(&self) -> Option<u32> {
        match self {
            Self::Ref(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Real(f) => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Real(f) => Some(*f),
            Self::Int(n) => Some(*n as f64),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PdfObj]> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<PdfObj>> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }
}

/// Arena of numbered PDF indirect objects (1-based IDs) for building or modifying PDFs.
#[derive(Default)]
pub struct PdfBuilder {
    /// 1-based object table (`objects[id - 1]`).
    objects: Vec<Option<PdfObj>>,
}

impl PdfBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserve a new 1-based indirect object number.
    pub fn alloc(&mut self) -> u32 {
        self.objects.push(Some(PdfObj::Null));
        self.objects.len() as u32
    }

    /// Insert an object and return its 1-based ID.
    pub fn add(&mut self, obj: PdfObj) -> u32 {
        self.objects.push(Some(obj));
        self.objects.len() as u32
    }

    pub fn set(&mut self, id: u32, obj: PdfObj) {
        if let Some(slot) = self.objects.get_mut(id.saturating_sub(1) as usize) {
            *slot = Some(obj);
        }
    }

    pub fn get(&self, id: u32) -> Option<&PdfObj> {
        self.objects
            .get(id.saturating_sub(1) as usize)
            .and_then(|o| o.as_ref())
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut PdfObj> {
        self.objects
            .get_mut(id.saturating_sub(1) as usize)
            .and_then(|o| o.as_mut())
    }

    /// Resolve a `PdfObj::Ref` one level if it is a reference, otherwise return it directly.
    pub fn resolve<'a>(&'a self, obj: &'a PdfObj) -> Option<&'a PdfObj> {
        match obj {
            PdfObj::Ref(id) => self.get(*id),
            other => Some(other),
        }
    }

    /// Deep-import an indirect object from a `hayro-syntax` `XRef` into this builder.
    ///
    /// `id_map` maps source `ObjectIdentifier` -> destination 1-based object ID so shared
    /// objects (fonts, images, color spaces) are imported only once per source document.
    /// If `skip_parent` is true, `/Parent` keys in dictionaries are omitted (used when grafting pages).
    pub fn import_ref(
        &mut self,
        xref: &XRef,
        src_id: ObjectIdentifier,
        id_map: &mut HashMap<ObjectIdentifier, u32>,
        skip_parent: bool,
    ) -> u32 {
        if let Some(&dst_id) = id_map.get(&src_id) {
            return dst_id;
        }
        let dst_id = self.alloc();
        id_map.insert(src_id, dst_id);

        let converted = match xref.get::<Object<'_>>(src_id) {
            Some(obj) => self.import_object(xref, obj, id_map, skip_parent, 0),
            None => PdfObj::Null,
        };
        self.set(dst_id, converted);
        dst_id
    }

    /// Import a `hayro-syntax` `Dict` directly as a `PdfObj::Dict`.
    pub fn import_dict(
        &mut self,
        xref: &XRef,
        dict: &Dict<'_>,
        id_map: &mut HashMap<ObjectIdentifier, u32>,
        skip_parent: bool,
    ) -> PdfObj {
        self.import_dict_inner(xref, dict, id_map, skip_parent, 0)
    }

    /// Import an arbitrary parsed object (dict, array, stream, scalar) as a `PdfObj`.
    pub(crate) fn import_hayro_object(
        &mut self,
        xref: &XRef,
        obj: Object<'_>,
        id_map: &mut HashMap<ObjectIdentifier, u32>,
    ) -> PdfObj {
        self.import_object(xref, obj, id_map, false, 0)
    }

    fn import_object(
        &mut self,
        xref: &XRef,
        obj: Object<'_>,
        id_map: &mut HashMap<ObjectIdentifier, u32>,
        skip_parent: bool,
        depth: usize,
    ) -> PdfObj {
        if depth > 64 {
            return PdfObj::Null;
        }
        match obj {
            Object::Null(_) => PdfObj::Null,
            Object::Boolean(b) => PdfObj::Bool(b),
            Object::Number(n) => {
                let f = n.as_f64();
                let i = n.as_i64();
                if f.fract() == 0.0 && (i as f64) == f {
                    PdfObj::Int(i)
                } else {
                    PdfObj::Real(f)
                }
            }
            Object::String(s) => PdfObj::Str(s.as_bytes().to_vec()),
            Object::Name(n) => PdfObj::Name(n.as_ref().to_vec()),
            Object::Array(arr) => self.import_array(xref, &arr, id_map, skip_parent, depth + 1),
            Object::Dict(dict) => {
                self.import_dict_inner(xref, &dict, id_map, skip_parent, depth + 1)
            }
            Object::Stream(stream) => {
                self.import_stream(xref, &stream, id_map, skip_parent, depth + 1)
            }
        }
    }

    fn import_array(
        &mut self,
        xref: &XRef,
        arr: &Array<'_>,
        id_map: &mut HashMap<ObjectIdentifier, u32>,
        skip_parent: bool,
        depth: usize,
    ) -> PdfObj {
        let mut out = Vec::new();
        for item in arr.raw_iter() {
            match item {
                MaybeRef::Ref(r) => {
                    let dst = self.import_ref(xref, r.into(), id_map, skip_parent);
                    out.push(PdfObj::Ref(dst));
                }
                MaybeRef::NotRef(obj) => {
                    out.push(self.import_object(xref, obj, id_map, skip_parent, depth + 1));
                }
            }
        }
        PdfObj::Array(out)
    }

    fn import_dict_inner(
        &mut self,
        xref: &XRef,
        dict: &Dict<'_>,
        id_map: &mut HashMap<ObjectIdentifier, u32>,
        skip_parent: bool,
        depth: usize,
    ) -> PdfObj {
        let mut pairs = Vec::new();
        for key in dict.keys() {
            let key_bytes: &[u8] = key.as_ref();
            if skip_parent && key_bytes == b"Parent" {
                continue;
            }
            // Never carry encryption-specific crypt filters into unencrypted output.
            if key_bytes == b"Encrypt" {
                continue;
            }
            let Some(val) = dict.get_raw::<Object<'_>>(key_bytes) else {
                continue;
            };
            let converted = match val {
                MaybeRef::Ref(r) => {
                    let dst = self.import_ref(xref, r.into(), id_map, skip_parent);
                    PdfObj::Ref(dst)
                }
                MaybeRef::NotRef(obj) => {
                    self.import_object(xref, obj, id_map, skip_parent, depth + 1)
                }
            };
            pairs.push((key_bytes.to_vec(), converted));
        }
        PdfObj::Dict(pairs)
    }

    fn import_stream(
        &mut self,
        xref: &XRef,
        stream: &Stream<'_>,
        id_map: &mut HashMap<ObjectIdentifier, u32>,
        skip_parent: bool,
        depth: usize,
    ) -> PdfObj {
        let mut dict_pairs =
            match self.import_dict_inner(xref, stream.dict(), id_map, skip_parent, depth + 1) {
                PdfObj::Dict(d) => d,
                _ => Vec::new(),
            };
        // Drop stale /Length (writer recomputes exact length) and /Crypt filters (raw_data is decrypted).
        dict_pairs.retain(|(k, _)| k.as_slice() != b"Length");
        let data = stream.raw_data().into_owned();
        PdfObj::Stream {
            dict: dict_pairs,
            data,
        }
    }

    /// Build a clean balanced `/Pages` tree for `page_ids`, setting `/Parent` on every page.
    pub fn build_page_tree(&mut self, page_ids: &[u32]) -> u32 {
        let pages_root = self.alloc();
        let kids: Vec<PdfObj> = page_ids.iter().map(|&id| PdfObj::Ref(id)).collect();
        for &pid in page_ids {
            if let Some(page_obj) = self.get_mut(pid) {
                page_obj.dict_set(b"Parent", PdfObj::Ref(pages_root));
            }
        }
        let pages_dict = PdfObj::Dict(vec![
            (b"Type".to_vec(), PdfObj::name(b"Pages")),
            (b"Kids".to_vec(), PdfObj::Array(kids)),
            (b"Count".to_vec(), PdfObj::Int(page_ids.len() as i64)),
        ]);
        self.set(pages_root, pages_dict);
        pages_root
    }

    /// Create a Flate-compressed PDF stream object.
    pub fn add_flate_stream(&mut self, mut extra_dict: Vec<(Vec<u8>, PdfObj)>, raw: &[u8]) -> u32 {
        let compressed = flate_compress(raw);
        if compressed.len() + 24 < raw.len() {
            extra_dict.push((b"Filter".to_vec(), PdfObj::name(b"FlateDecode")));
            self.add(PdfObj::Stream {
                dict: extra_dict,
                data: compressed,
            })
        } else {
            self.add(PdfObj::Stream {
                dict: extra_dict,
                data: raw.to_vec(),
            })
        }
    }

    /// Serialize reachable objects starting from `root_id` (and optional `info_id`) into a valid PDF.
    ///
    /// Performs unreachable-object garbage collection, dense renumbering from `1..=N`,
    /// optional lossless Flate compression of unfiltered streams, and writes a clean classic xref.
    pub fn write_pdf(
        &self,
        root_id: u32,
        info_id: Option<u32>,
        compress: bool,
    ) -> Result<Vec<u8>, EngineError> {
        self.write_pdf_encrypted(root_id, info_id, compress, None)
    }

    /// Serialize reachable objects into a valid PDF, optionally encrypting with AES-128 (V=4/R=4).
    pub fn write_pdf_encrypted(
        &self,
        root_id: u32,
        info_id: Option<u32>,
        compress: bool,
        encrypt: Option<&crate::encrypt::EncryptOptions>,
    ) -> Result<Vec<u8>, EngineError> {
        // 1. Collect reachable objects in deterministic DFS order.
        let mut order = Vec::with_capacity(self.objects.len());
        let mut visited = HashSet::with_capacity(self.objects.len());
        let mut stack = Vec::new();
        let mut refs = Vec::new();
        if let Some(info) = info_id {
            stack.push(info);
        }
        stack.push(root_id);

        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            order.push(id);
            if let Some(obj) = self.get(id) {
                refs.clear();
                collect_refs(obj, &mut refs);
                for &r in refs.iter().rev() {
                    if !visited.contains(&r) {
                        stack.push(r);
                    }
                }
            }
        }

        // 2. Dense renumbering map (old_id -> new_id 1..=N).
        let mut remap = HashMap::with_capacity(order.len());
        for (idx, &old_id) in order.iter().enumerate() {
            remap.insert(old_id, (idx + 1) as u32);
        }

        let new_root = *remap
            .get(&root_id)
            .ok_or_else(|| EngineError::InvalidPdf("missing root catalog".to_string()))?;
        let new_info = info_id.and_then(|id| remap.get(&id).copied());

        let enc_ctx = encrypt.map(|opts| {
            let mut seed = Vec::with_capacity(24);
            seed.extend_from_slice(&(order.len() as u64).to_le_bytes());
            seed.extend_from_slice(&new_root.to_le_bytes());
            seed.extend_from_slice(&new_info.unwrap_or(0).to_le_bytes());
            crate::encrypt::EncryptContext::new(opts, &seed)
        });

        // 3. Serialize header + body.
        let mut out = Vec::with_capacity((order.len() * 128).max(4096));
        if enc_ctx.is_some() {
            out.extend_from_slice(b"%PDF-1.6\n%\xE2\xE3\xCF\xD3\n");
        } else {
            out.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");
        }

        let mut scratch = String::with_capacity(32);
        let mut offsets = Vec::with_capacity(order.len() + usize::from(enc_ctx.is_some()));
        for &old_id in &order {
            let new_id = remap[&old_id];
            offsets.push(out.len());
            write_usize(new_id as usize, &mut out);
            out.extend_from_slice(b" 0 obj\n");
            let obj = self.get(old_id).unwrap_or(&PdfObj::Null);
            let obj_enc = enc_ctx.as_ref().map(|c| (c, new_id));
            write_obj(obj, &remap, compress, obj_enc, &mut scratch, &mut out);
            out.extend_from_slice(b"\nendobj\n");
        }

        let encrypt_new_id = if let Some(ref ctx) = enc_ctx {
            let eid = (order.len() + 1) as u32;
            offsets.push(out.len());
            write_usize(eid as usize, &mut out);
            out.extend_from_slice(b" 0 obj\n");
            let enc_dict = ctx.build_encrypt_dict();
            write_obj(&enc_dict, &remap, false, None, &mut scratch, &mut out);
            out.extend_from_slice(b"\nendobj\n");
            Some(eid)
        } else {
            None
        };

        // 4. Write classic xref table (universally accepted by qpdf, pdf.js, Acrobat, hayro).
        let xref_offset = out.len();
        let total = offsets.len() + 1;
        out.extend_from_slice(b"xref\n0 ");
        write_usize(total, &mut out);
        out.extend_from_slice(b"\n0000000000 65535 f \n");
        for off in offsets {
            write_xref_offset(off, &mut out);
        }

        // 5. Trailer with /ID (matching encryption key derivation when encrypted).
        let id_hex = match enc_ctx {
            Some(ref ctx) => bytes_to_hex(ctx.file_id()),
            None => fnv1a_hex(&out),
        };
        let _ = write!(out, "trailer\n<< /Size {total} /Root {new_root} 0 R");
        if let Some(info) = new_info {
            let _ = write!(out, " /Info {info} 0 R");
        }
        if let Some(eid) = encrypt_new_id {
            let _ = write!(out, " /Encrypt {eid} 0 R");
        }
        let _ = write!(
            out,
            " /ID [<{id_hex}> <{id_hex}>] >>\nstartxref\n{xref_offset}\n%%EOF\n"
        );

        Ok(out)
    }
}

fn collect_refs(obj: &PdfObj, out: &mut Vec<u32>) {
    match obj {
        PdfObj::Ref(id) => out.push(*id),
        PdfObj::Array(arr) => {
            for item in arr {
                collect_refs(item, out);
            }
        }
        PdfObj::Dict(pairs) | PdfObj::Stream { dict: pairs, .. } => {
            for (_, v) in pairs {
                collect_refs(v, out);
            }
        }
        _ => {}
    }
}

fn write_obj(
    obj: &PdfObj,
    remap: &HashMap<u32, u32>,
    compress: bool,
    enc: Option<(&crate::encrypt::EncryptContext, u32)>,
    scratch: &mut String,
    out: &mut Vec<u8>,
) {
    match obj {
        PdfObj::Null => out.extend_from_slice(b"null"),
        PdfObj::Bool(true) => out.extend_from_slice(b"true"),
        PdfObj::Bool(false) => out.extend_from_slice(b"false"),
        PdfObj::Int(n) => write_i64(*n, out),
        PdfObj::Real(f) => {
            if !f.is_finite() {
                out.extend_from_slice(b"0");
            } else {
                scratch.clear();
                let _ = std::fmt::Write::write_fmt(scratch, format_args!("{f:.4}"));
                let trimmed = scratch.trim_end_matches('0').trim_end_matches('.');
                if trimmed.is_empty() || trimmed == "-0" {
                    out.extend_from_slice(b"0");
                } else {
                    out.extend_from_slice(trimmed.as_bytes());
                }
            }
        }
        PdfObj::Name(bytes) => write_name(bytes, out),
        PdfObj::Str(bytes) => match enc {
            Some((ctx, obj_num)) => {
                let encrypted = ctx.encrypt_bytes(obj_num, 0, bytes);
                write_string(&encrypted, out);
            }
            None => write_string(bytes, out),
        },
        PdfObj::Array(arr) => {
            out.push(b'[');
            for (idx, item) in arr.iter().enumerate() {
                if idx > 0 {
                    out.push(b' ');
                }
                write_obj(item, remap, compress, enc, scratch, out);
            }
            out.push(b']');
        }
        PdfObj::Dict(pairs) => write_dict(pairs, remap, compress, enc, None, false, scratch, out),
        PdfObj::Stream { dict, data } => {
            let has_filter = dict
                .iter()
                .any(|(k, _)| k.as_slice() == b"Filter" || k.as_slice() == b"F");
            let (mut final_data, added_flate): (Cow<'_, [u8]>, bool) =
                if compress && !has_filter && data.len() > 64 {
                    let deflated = flate_compress(data);
                    if deflated.len() + 24 < data.len() {
                        (Cow::Owned(deflated), true)
                    } else {
                        (Cow::Borrowed(data.as_slice()), false)
                    }
                } else {
                    (Cow::Borrowed(data.as_slice()), false)
                };

            if let Some((ctx, obj_num)) = enc {
                final_data = Cow::Owned(ctx.encrypt_bytes(obj_num, 0, &final_data));
            }

            write_dict(
                dict,
                remap,
                compress,
                enc,
                Some(final_data.len()),
                added_flate,
                scratch,
                out,
            );
            out.extend_from_slice(b"\nstream\n");
            out.extend_from_slice(&final_data);
            out.extend_from_slice(b"\nendstream");
        }
        PdfObj::Ref(old_id) => {
            if let Some(&new_id) = remap.get(old_id) {
                write_usize(new_id as usize, out);
                out.extend_from_slice(b" 0 R");
            } else {
                out.extend_from_slice(b"null");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_dict(
    pairs: &[(Vec<u8>, PdfObj)],
    remap: &HashMap<u32, u32>,
    compress: bool,
    enc: Option<(&crate::encrypt::EncryptContext, u32)>,
    stream_len: Option<usize>,
    added_flate: bool,
    scratch: &mut String,
    out: &mut Vec<u8>,
) {
    out.extend_from_slice(b"<<");
    for (k, v) in pairs {
        if stream_len.is_some() && k.as_slice() == b"Length" {
            continue;
        }
        out.push(b' ');
        write_name(k, out);
        out.push(b' ');
        write_obj(v, remap, compress, enc, scratch, out);
    }
    if added_flate {
        out.extend_from_slice(b" /Filter /FlateDecode");
    }
    if let Some(len) = stream_len {
        out.extend_from_slice(b" /Length ");
        write_usize(len, out);
    }
    out.extend_from_slice(b" >>");
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn write_usize(mut v: usize, out: &mut Vec<u8>) {
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    loop {
        idx -= 1;
        buf[idx] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[idx..]);
}

fn write_i64(v: i64, out: &mut Vec<u8>) {
    if v < 0 {
        out.push(b'-');
    }
    write_usize(v.unsigned_abs() as usize, out);
}

fn write_xref_offset(mut v: usize, out: &mut Vec<u8>) {
    let mut buf = *b"0000000000 00000 n \n";
    let mut pos = 10;
    while pos > 0 && v > 0 {
        pos -= 1;
        buf[pos] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    out.extend_from_slice(&buf);
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX_UPPER[(b >> 4) as usize] as char);
        s.push(HEX_UPPER[(b & 0x0F) as usize] as char);
    }
    s
}

fn write_name(bytes: &[u8], out: &mut Vec<u8>) {
    out.push(b'/');
    for &b in bytes {
        if b <= 0x20
            || b >= 0x7F
            || matches!(
                b,
                b'#' | b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'%'
            )
        {
            out.push(b'#');
            out.push(HEX_UPPER[(b >> 4) as usize]);
            out.push(HEX_UPPER[(b & 0x0F) as usize]);
        } else {
            out.push(b);
        }
    }
}

fn write_string(bytes: &[u8], out: &mut Vec<u8>) {
    let all_printable = bytes
        .iter()
        .all(|&b| (0x20..=0x7E).contains(&b) || matches!(b, b'\n' | b'\r' | b'\t'));
    if all_printable {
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
            out.push(HEX_UPPER[(b >> 4) as usize]);
            out.push(HEX_UPPER[(b & 0x0F) as usize]);
        }
        out.push(b'>');
    }
}

pub fn flate_compress(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_else(|_| data.to_vec())
}

fn fnv1a_hex(data: &[u8]) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for &b in data {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x100000001b3);
        h2 ^= u64::from(b);
    }
    format!("{h1:016x}{h2:016x}")
}
