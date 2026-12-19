//! Batched vector drawing: paths, text and images appended to many pages in one saved document.
//!
//! [`draw`] validates every item first, then grafts the pages once, appends ONE content stream to
//! each touched page (the page's original content is wrapped in `q ... Q` so its graphics state
//! cannot leak into the overlay) and saves once. Items on a page are painted in array order.
//!
//! Coordinates are upright, top-left-origin page points, exactly like `stamp_text`/`stamp_image`.
//! The page rotation and crop-box origin are handled by the same matrix those use.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

use crate::annots::{
    TextStamp, add_helvetica_font, build_image_xobject, image_stamp_ops, page_stamp_cm,
    text_stamp_ops, validate_image_size, validate_text_stamp,
};
use crate::fonts::FontEmbedder;
use crate::forms::{append_content_stream_closing, escape_pdf_literal};
use crate::ops::{SaveOptions, finalize_single_doc, graft_page, read_metadata};
use crate::writer::{PdfBuilder, PdfObj};
use crate::{Document, EngineError};

/// Bezier circle approximation constant used for `ellipse` ops.
const KAPPA: f32 = 0.552_284_7;

/// One path command, in upright top-left-origin page points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathOp {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    /// Cubic Bezier: two control points, then the end point.
    CurveTo(f32, f32, f32, f32, f32, f32),
    /// Close the current subpath.
    Close,
    /// Rectangle `x, y, w, h` (a complete closed subpath).
    Rect(f32, f32, f32, f32),
    /// Ellipse inscribed in the bounding box `x, y, w, h` (four Bezier curves, closed).
    Ellipse(f32, f32, f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// A stroked and/or filled vector path.
#[derive(Debug, Clone, PartialEq)]
pub struct PathItem {
    /// 0-based page index.
    pub page: usize,
    pub ops: Vec<PathOp>,
    /// Stroke colour (RGB, `0..=1`). Stroked only when set and `width > 0`.
    pub stroke: Option<[f32; 3]>,
    /// Fill colour (RGB, `0..=1`).
    pub fill: Option<[f32; 3]>,
    /// Stroke width in points (default `1.0`).
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    /// Opacity in `0.0..=1.0`, applied to both stroke and fill (default `1.0`).
    pub opacity: f32,
    pub blend: BlendMode,
    pub fill_rule: FillRule,
}

impl PathItem {
    /// A path with no paint set yet; set `stroke` and/or `fill` before drawing.
    pub fn new(page: usize, ops: Vec<PathOp>) -> Self {
        Self {
            page,
            ops,
            stroke: None,
            fill: None,
            width: 1.0,
            cap: LineCap::default(),
            join: LineJoin::default(),
            opacity: 1.0,
            blend: BlendMode::default(),
            fill_rule: FillRule::default(),
        }
    }
}

/// One thing to draw. See [`Document::draw`](crate::Document::draw).
#[derive(Debug, Clone)]
pub enum DrawItem {
    Path(PathItem),
    /// Text, drawn exactly like [`Document::stamp_text`](crate::Document::stamp_text).
    Text {
        page: usize,
        stamp: TextStamp,
        /// Optional TrueType font bytes (embedded as a subset). `None` uses Helvetica.
        font: Option<Arc<[u8]>>,
    },
    /// A JPEG or PNG scaled into the upright box `[x, y, w, h]`.
    Image {
        page: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        bytes: Arc<[u8]>,
    },
}

impl DrawItem {
    pub fn page(&self) -> usize {
        match self {
            Self::Path(p) => p.page,
            Self::Text { page, .. } | Self::Image { page, .. } => *page,
        }
    }
}

fn bad(index: usize, msg: impl std::fmt::Display) -> EngineError {
    EngineError::InvalidArgument(format!("draw item {index}: {msg}"))
}

fn finite(index: usize, what: &str, values: &[f32]) -> Result<(), EngineError> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(bad(index, format!("{what} must be finite numbers")))
    }
}

fn check_color(index: usize, what: &str, c: [f32; 3]) -> Result<(), EngineError> {
    if c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
        Ok(())
    } else {
        Err(bad(index, format!("{what} components must be in 0..=1")))
    }
}

fn validate_path(index: usize, item: &PathItem) -> Result<(), EngineError> {
    if item.ops.is_empty() {
        return Err(bad(index, "path ops must not be empty"));
    }
    if !matches!(
        item.ops[0],
        PathOp::MoveTo(..) | PathOp::Rect(..) | PathOp::Ellipse(..)
    ) {
        return Err(bad(
            index,
            "path ops must start with \"M\" (or be \"rect\"/\"ellipse\")",
        ));
    }
    for op in &item.ops {
        match *op {
            PathOp::MoveTo(x, y) | PathOp::LineTo(x, y) => {
                finite(index, "path coordinates", &[x, y])?
            }
            PathOp::CurveTo(a, b, c, d, e, f) => {
                finite(index, "path coordinates", &[a, b, c, d, e, f])?;
            }
            PathOp::Close => {}
            PathOp::Rect(x, y, w, h) | PathOp::Ellipse(x, y, w, h) => {
                finite(index, "path coordinates", &[x, y, w, h])?;
            }
        }
    }
    if let Some(c) = item.stroke {
        check_color(index, "stroke", c)?;
    }
    if let Some(c) = item.fill {
        check_color(index, "fill", c)?;
    }
    if !item.width.is_finite() || item.width < 0.0 {
        return Err(bad(index, "width must be finite and >= 0"));
    }
    if !item.opacity.is_finite() || !(0.0..=1.0).contains(&item.opacity) {
        return Err(bad(index, "opacity must be finite and in 0..=1"));
    }
    let strokes = item.stroke.is_some() && item.width > 0.0;
    if !strokes && item.fill.is_none() {
        return Err(bad(
            index,
            "path needs a visible paint: set fill, or stroke with width > 0",
        ));
    }
    Ok(())
}

fn validate_item(index: usize, item: &DrawItem, page_count: usize) -> Result<(), EngineError> {
    let page = item.page();
    if page >= page_count {
        return Err(EngineError::PageOutOfRange {
            page,
            count: page_count,
        });
    }
    match item {
        DrawItem::Path(p) => validate_path(index, p),
        DrawItem::Text { stamp, .. } => {
            finite(index, "x and y", &[stamp.x, stamp.y])?;
            check_color(index, "color", stamp.color)?;
            validate_text_stamp(stamp).map_err(|e| match e {
                EngineError::InvalidArgument(m) => bad(index, m),
                other => other,
            })
        }
        DrawItem::Image { x, y, w, h, .. } => {
            finite(index, "x and y", &[*x, *y])?;
            validate_image_size(*w, *h).map_err(|e| match e {
                EngineError::InvalidArgument(m) => bad(index, m),
                other => other,
            })
        }
    }
}

/// Compact decimal formatting without trailing zeros (`1.5`, `-3`, `0`).
fn num(v: f32) -> String {
    let mut s = format!("{:.4}", f64::from(v));
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_string() } else { s }
}

fn write_path_ops(out: &mut String, ops: &[PathOp]) {
    for op in ops {
        match *op {
            PathOp::MoveTo(x, y) => {
                let _ = writeln!(out, "{} {} m", num(x), num(y));
            }
            PathOp::LineTo(x, y) => {
                let _ = writeln!(out, "{} {} l", num(x), num(y));
            }
            PathOp::CurveTo(x1, y1, x2, y2, x, y) => {
                let _ = writeln!(
                    out,
                    "{} {} {} {} {} {} c",
                    num(x1),
                    num(y1),
                    num(x2),
                    num(y2),
                    num(x),
                    num(y)
                );
            }
            PathOp::Close => out.push_str("h\n"),
            PathOp::Rect(x, y, w, h) => {
                let _ = writeln!(out, "{} {} {} {} re", num(x), num(y), num(w), num(h));
            }
            PathOp::Ellipse(x, y, w, h) => {
                let (rx, ry) = (w / 2.0, h / 2.0);
                let (cx, cy) = (x + rx, y + ry);
                let (kx, ky) = (KAPPA * rx, KAPPA * ry);
                let _ = writeln!(out, "{} {} m", num(cx + rx), num(cy));
                let curves = [
                    (cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry),
                    (cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy),
                    (cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry),
                    (cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy),
                ];
                for (a, b, c, d, e, f) in curves {
                    let _ = writeln!(
                        out,
                        "{} {} {} {} {} {} c",
                        num(a),
                        num(b),
                        num(c),
                        num(d),
                        num(e),
                        num(f)
                    );
                }
                out.push_str("h\n");
            }
        }
    }
}

/// The `q ... Q` block for one path. The local frame is the upright page with Y pointing down.
fn path_ops(item: &PathItem, cm: &[f64; 6], gs_name: Option<&str>) -> String {
    let mut out = format!(
        "q\n{:.4} {:.4} {:.4} {:.4} {:.2} {:.2} cm\n1 0 0 -1 0 0 cm\n",
        cm[0], cm[1], cm[2], cm[3], cm[4], cm[5]
    );
    if let Some(gs) = gs_name {
        let _ = writeln!(out, "/{gs} gs");
    }
    let strokes = item.stroke.is_some() && item.width > 0.0;
    if let (true, Some([r, g, b])) = (strokes, item.stroke) {
        let _ = writeln!(out, "{} {} {} RG", num(r), num(g), num(b));
        let cap = match item.cap {
            LineCap::Butt => 0,
            LineCap::Round => 1,
            LineCap::Square => 2,
        };
        let join = match item.join {
            LineJoin::Miter => 0,
            LineJoin::Round => 1,
            LineJoin::Bevel => 2,
        };
        let _ = writeln!(out, "{} w\n{cap} J\n{join} j", num(item.width));
    }
    if let Some([r, g, b]) = item.fill {
        let _ = writeln!(out, "{} {} {} rg", num(r), num(g), num(b));
    }
    write_path_ops(&mut out, &item.ops);
    let evenodd = item.fill_rule == FillRule::EvenOdd;
    out.push_str(match (strokes, item.fill.is_some(), evenodd) {
        (true, true, false) => "B\n",
        (true, true, true) => "B*\n",
        (true, false, _) => "S\n",
        (false, _, false) => "f\n",
        (false, _, true) => "f*\n",
    });
    out.push_str("Q\n");
    out
}

/// How many `q` operators the page's original content leaves open at its end.
///
/// Wrapping the content in a single `q ... Q` is not enough when it ends with more than one
/// unclosed `q` (the single `Q` then only pops the innermost one and the content's CTM/clip stays
/// in effect for whatever is appended).
fn unbalanced_q(page: &hayro::hayro_syntax::page::Page<'_>) -> usize {
    let mut depth = 0usize;
    let mut ops = page.operations();
    while let Some(instr) = ops.next() {
        match instr.operator.as_ref() {
            b"q" => depth += 1,
            b"Q" => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth
}

type ResourceEntries = Vec<(Vec<u8>, PdfObj)>;

/// Resource names for one category (`ExtGState`, `Font`, `XObject`) of one page. New names never
/// collide with names already in the page's resources.
struct Names {
    prefix: &'static str,
    taken: HashSet<Vec<u8>>,
    next: usize,
    by_key: HashMap<(u32, u32), String>,
    added: ResourceEntries,
}

impl Names {
    fn new(prefix: &'static str, taken: HashSet<Vec<u8>>) -> Self {
        Self {
            prefix,
            taken,
            next: 0,
            by_key: HashMap::new(),
            added: Vec::new(),
        }
    }

    /// The page-local name for the shared object identified by `key` (`id` is its object id).
    fn name_for(&mut self, key: (u32, u32), id: u32) -> String {
        if let Some(name) = self.by_key.get(&key) {
            return name.clone();
        }
        let name = loop {
            let candidate = format!("{}{}", self.prefix, self.next);
            self.next += 1;
            if !self.taken.contains(candidate.as_bytes()) {
                break candidate;
            }
        };
        self.taken.insert(name.clone().into_bytes());
        self.added
            .push((name.clone().into_bytes(), PdfObj::Ref(id)));
        self.by_key.insert(key, name.clone());
        name
    }
}

fn existing_names(builder: &PdfBuilder, page_id: u32, category: &[u8]) -> HashSet<Vec<u8>> {
    builder
        .get(page_id)
        .and_then(|p| p.dict_get(b"Resources"))
        .and_then(|r| builder.resolve(r))
        .and_then(|r| r.dict_get(category))
        .and_then(|c| builder.resolve(c))
        .and_then(PdfObj::as_dict)
        .map(|d| d.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default()
}

/// Add entries to the page's resource categories. The page gets its own copy of the resource
/// dictionary (and of each touched category), so pages that shared one dictionary in the source
/// do not see each other's additions.
fn merge_page_resources(
    builder: &mut PdfBuilder,
    page_id: u32,
    categories: Vec<(&[u8], ResourceEntries)>,
) {
    let mut res = builder
        .get(page_id)
        .and_then(|p| p.dict_get(b"Resources"))
        .and_then(|r| builder.resolve(r))
        .cloned()
        .filter(|r| matches!(r, PdfObj::Dict(_)))
        .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
    for (category, entries) in categories {
        if entries.is_empty() {
            continue;
        }
        let mut dict = res
            .dict_get(category)
            .and_then(|c| builder.resolve(c))
            .cloned()
            .filter(|c| matches!(c, PdfObj::Dict(_)))
            .unwrap_or_else(|| PdfObj::Dict(Vec::new()));
        for (name, obj) in entries {
            dict.dict_set(&name, obj);
        }
        res.dict_set(category, dict);
    }
    if let Some(page) = builder.get_mut(page_id) {
        page.dict_set(b"Resources", res);
    }
}

/// Shared objects created once per call and referenced from every page that uses them.
#[derive(Default)]
struct Shared {
    /// `(opacity bits, blend)` -> ExtGState object.
    gstates: HashMap<(u32, u32), u32>,
    helvetica: Option<u32>,
    /// Embedded fonts, in first-use order.
    fonts: Vec<FontEmbedder>,
    font_by_bytes: HashMap<Arc<[u8]>, usize>,
    /// Image XObjects by allocation, then by content.
    images_by_ptr: HashMap<(usize, usize), u32>,
    images_by_bytes: HashMap<Arc<[u8]>, u32>,
}

/// Per-item references into [`Shared`], resolved before the page loop.
#[derive(Default, Clone, Copy)]
struct Prepared {
    gstate: Option<u32>,
    gstate_key: (u32, u32),
    font: Option<usize>,
    image: Option<u32>,
}

fn blend_code(b: BlendMode) -> u32 {
    match b {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
    }
}

fn gstate_for(
    builder: &mut PdfBuilder,
    shared: &mut Shared,
    opacity: f32,
    blend: BlendMode,
) -> ((u32, u32), u32) {
    let key = (opacity.to_bits(), blend_code(blend));
    let id = *shared.gstates.entry(key).or_insert_with(|| {
        let mut d = vec![(b"Type".to_vec(), PdfObj::name(b"ExtGState"))];
        if opacity < 1.0 {
            d.push((b"ca".to_vec(), PdfObj::Real(f64::from(opacity))));
            d.push((b"CA".to_vec(), PdfObj::Real(f64::from(opacity))));
        }
        if blend == BlendMode::Multiply {
            d.push((b"BM".to_vec(), PdfObj::name(b"Multiply")));
        }
        builder.add(PdfObj::Dict(d))
    });
    (key, id)
}

/// Draw `items` onto their pages and save once. See the module docs.
pub fn draw(doc: &Document, items: &[DrawItem], opts: SaveOptions) -> Result<Vec<u8>, EngineError> {
    if items.is_empty() {
        return Err(EngineError::InvalidArgument(
            "draw requires at least one item".to_string(),
        ));
    }
    let pdf = doc.pdf();
    let pages = pdf.pages();
    for (i, item) in items.iter().enumerate() {
        validate_item(i, item, pages.len())?;
    }

    let mut builder = PdfBuilder::new();
    let mut id_map = HashMap::new();
    let mut shared = Shared::default();
    let mut prepared = vec![Prepared::default(); items.len()];

    for (i, item) in items.iter().enumerate() {
        let p = &mut prepared[i];
        match item {
            DrawItem::Path(path) => {
                if path.opacity < 1.0 || path.blend != BlendMode::Normal {
                    let (key, id) = gstate_for(&mut builder, &mut shared, path.opacity, path.blend);
                    (p.gstate_key, p.gstate) = (key, Some(id));
                }
            }
            DrawItem::Text { stamp, font, .. } => {
                if stamp.opacity < 0.999 {
                    let (key, id) =
                        gstate_for(&mut builder, &mut shared, stamp.opacity, BlendMode::Normal);
                    (p.gstate_key, p.gstate) = (key, Some(id));
                }
                match font {
                    Some(bytes) => {
                        let idx = match shared.font_by_bytes.get(bytes) {
                            Some(&idx) => idx,
                            None => {
                                shared.fonts.push(FontEmbedder::new(&mut builder, bytes)?);
                                shared
                                    .font_by_bytes
                                    .insert(bytes.clone(), shared.fonts.len() - 1);
                                shared.fonts.len() - 1
                            }
                        };
                        p.font = Some(idx);
                    }
                    None => {
                        shared
                            .helvetica
                            .get_or_insert_with(|| add_helvetica_font(&mut builder));
                    }
                }
            }
            DrawItem::Image { bytes, .. } => {
                let ptr_key = (bytes.as_ptr() as usize, bytes.len());
                let id = if let Some(&id) = shared.images_by_ptr.get(&ptr_key) {
                    id
                } else if let Some(&id) = shared.images_by_bytes.get(bytes) {
                    id
                } else {
                    let id = build_image_xobject(&mut builder, bytes)?;
                    shared.images_by_bytes.insert(bytes.clone(), id);
                    id
                };
                shared.images_by_ptr.insert(ptr_key, id);
                p.image = Some(id);
            }
        }
    }

    let mut by_page: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, item) in items.iter().enumerate() {
        by_page.entry(item.page()).or_default().push(i);
    }

    let mut page_ids = Vec::with_capacity(pages.len());
    for (idx, page) in pages.iter().enumerate() {
        let pid = graft_page(&mut builder, pdf.xref(), page, &mut id_map);
        if let Some(indices) = by_page.get(&idx) {
            let mut gs_names = Names::new("QDrawGS", existing_names(&builder, pid, b"ExtGState"));
            let mut font_names = Names::new("QDrawF", existing_names(&builder, pid, b"Font"));
            let mut xobj_names = Names::new("QDrawIm", existing_names(&builder, pid, b"XObject"));
            let mut content = String::new();

            for &i in indices {
                let prep = prepared[i];
                let gs_name = prep.gstate.map(|id| gs_names.name_for(prep.gstate_key, id));
                match &items[i] {
                    DrawItem::Path(path) => {
                        let cm = page_stamp_cm(page, 0.0, 0.0, 0.0);
                        content.push_str(&path_ops(path, &cm, gs_name.as_deref()));
                    }
                    DrawItem::Text { stamp, .. } => {
                        let cm = page_stamp_cm(page, stamp.x, stamp.y, stamp.size);
                        let (shown, font_id, font_key) = match prep.font {
                            Some(fi) => {
                                let e = &mut shared.fonts[fi];
                                (e.encode(&stamp.text), e.font_id(), (fi as u32, 1))
                            }
                            None => (
                                format!("({})", escape_pdf_literal(&stamp.text)),
                                shared.helvetica.unwrap_or_default(),
                                (0, 0),
                            ),
                        };
                        let font_name = font_names.name_for(font_key, font_id);
                        content.push_str(&text_stamp_ops(
                            stamp,
                            &cm,
                            &shown,
                            &font_name,
                            gs_name.as_deref(),
                        ));
                    }
                    DrawItem::Image { x, y, w, h, .. } => {
                        let image_id = prep.image.unwrap_or_default();
                        let cm = page_stamp_cm(page, *x, *y, *h);
                        let name = xobj_names.name_for((image_id, 0), image_id);
                        content.push_str(&image_stamp_ops(*w, *h, &cm, &name));
                    }
                }
            }

            let stream_id = builder.add_flate_stream(Vec::new(), content.as_bytes());
            append_content_stream_closing(&mut builder, pid, stream_id, unbalanced_q(page));
            merge_page_resources(
                &mut builder,
                pid,
                vec![
                    (b"ExtGState", gs_names.added),
                    (b"Font", font_names.added),
                    (b"XObject", xobj_names.added),
                ],
            );
        }
        page_ids.push(pid);
    }
    for font in std::mem::take(&mut shared.fonts) {
        if font.is_used() {
            font.finish(&mut builder)?;
        }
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

// ---------------------------------------------------------------------------------------------
// JSON boundary (used by the WASM binding; no serde dependency)
// ---------------------------------------------------------------------------------------------

enum Json {
    Null,
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct JsonParser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn err<T>(&self, msg: &str) -> Result<T, EngineError> {
        Err(EngineError::InvalidArgument(format!(
            "draw items JSON: {msg} at byte {}",
            self.pos
        )))
    }

    fn ws(&mut self) {
        while matches!(self.s.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, EngineError> {
        if depth > 64 {
            return self.err("nesting too deep");
        }
        self.ws();
        match self.s.get(self.pos) {
            None => self.err("unexpected end"),
            Some(b'{') => {
                self.pos += 1;
                let mut fields = Vec::new();
                self.ws();
                if self.s.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                    return Ok(Json::Obj(fields));
                }
                loop {
                    self.ws();
                    let key = self.string()?;
                    self.ws();
                    if self.s.get(self.pos) != Some(&b':') {
                        return self.err("expected ':'");
                    }
                    self.pos += 1;
                    fields.push((key, self.value(depth + 1)?));
                    self.ws();
                    match self.s.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(Json::Obj(fields));
                        }
                        _ => return self.err("expected ',' or '}'"),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.s.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(Json::Arr(items));
                        }
                        _ => return self.err("expected ',' or ']'"),
                    }
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(_) => {
                let start = self.pos;
                while matches!(
                    self.s.get(self.pos),
                    Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                ) {
                    self.pos += 1;
                }
                std::str::from_utf8(&self.s[start..self.pos])
                    .ok()
                    .and_then(|t| t.parse::<f64>().ok())
                    .map(Json::Num)
                    .map_or_else(|| self.err("invalid number"), Ok)
            }
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, EngineError> {
        if self.s[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            self.err("invalid literal")
        }
    }

    fn hex4(&mut self) -> Result<u32, EngineError> {
        let end = self.pos + 4;
        let v = self
            .s
            .get(self.pos..end)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u32::from_str_radix(h, 16).ok());
        match v {
            Some(v) => {
                self.pos = end;
                Ok(v)
            }
            None => self.err("invalid \\u escape"),
        }
    }

    fn string(&mut self) -> Result<String, EngineError> {
        if self.s.get(self.pos) != Some(&b'"') {
            return self.err("expected string");
        }
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&c) = self.s.get(self.pos) else {
                return self.err("unterminated string");
            };
            self.pos += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.s.get(self.pos) else {
                        return self.err("unterminated escape");
                    };
                    self.pos += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi)
                                && self.s[self.pos..].starts_with(b"\\u")
                            {
                                self.pos += 2;
                                let lo = self.hex4()?;
                                0x10000 + ((hi - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF)
                            } else {
                                hi
                            };
                            char::from_u32(code).unwrap_or('\u{FFFD}')
                        }
                        _ => return self.err("invalid escape"),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                _ => out.push(c),
            }
        }
        String::from_utf8(out).or_else(|_| self.err("invalid UTF-8 in string"))
    }
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
                .filter(|v| !matches!(v, Json::Null)),
            _ => None,
        }
    }
}

struct Ctx<'a> {
    index: usize,
    blob: &'a [u8],
}

impl Ctx<'_> {
    fn num(&self, v: &Json, what: &str) -> Result<f32, EngineError> {
        match v {
            Json::Num(n) if n.is_finite() => Ok(*n as f32),
            _ => Err(bad(self.index, format!("{what} must be a finite number"))),
        }
    }

    fn req_num(&self, item: &Json, key: &str) -> Result<f32, EngineError> {
        match item.get(key) {
            Some(v) => self.num(v, key),
            None => Err(bad(self.index, format!("missing \"{key}\""))),
        }
    }

    fn opt_num(&self, item: &Json, key: &str) -> Result<Option<f32>, EngineError> {
        item.get(key).map(|v| self.num(v, key)).transpose()
    }

    fn color(&self, item: &Json, key: &str) -> Result<Option<[f32; 3]>, EngineError> {
        let Some(v) = item.get(key) else {
            return Ok(None);
        };
        match v {
            Json::Arr(a) if a.len() == 3 => Ok(Some([
                self.num(&a[0], key)?,
                self.num(&a[1], key)?,
                self.num(&a[2], key)?,
            ])),
            _ => Err(bad(self.index, format!("{key} must be an array [r, g, b]"))),
        }
    }

    fn opt_str<'j>(&self, item: &'j Json, key: &str) -> Result<Option<&'j str>, EngineError> {
        match item.get(key) {
            None => Ok(None),
            Some(Json::Str(s)) => Ok(Some(s)),
            Some(_) => Err(bad(self.index, format!("{key} must be a string"))),
        }
    }

    fn page(&self, item: &Json) -> Result<usize, EngineError> {
        match item.get("page") {
            Some(Json::Num(n)) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 => Ok(*n as usize),
            _ => Err(bad(self.index, "page must be a non-negative integer")),
        }
    }

    /// `[offset, length]` into the shared byte blob.
    fn blob_range(
        &self,
        item: &Json,
        key: &str,
        cache: &mut HashMap<(usize, usize), Arc<[u8]>>,
    ) -> Result<Option<Arc<[u8]>>, EngineError> {
        let Some(v) = item.get(key) else {
            return Ok(None);
        };
        let range = match v {
            Json::Arr(a) if a.len() == 2 => match (&a[0], &a[1]) {
                (Json::Num(o), Json::Num(l)) if *o >= 0.0 && *l >= 0.0 => {
                    let (o, l) = (*o as usize, *l as usize);
                    o.checked_add(l)
                        .filter(|e| *e <= self.blob.len())
                        .map(|_| (o, l))
                }
                _ => None,
            },
            _ => None,
        };
        let Some((o, l)) = range else {
            return Err(bad(
                self.index,
                format!("{key} must be a valid [offset, length]"),
            ));
        };
        Ok(Some(
            cache
                .entry((o, l))
                .or_insert_with(|| Arc::from(&self.blob[o..o + l]))
                .clone(),
        ))
    }

    fn path_op(&self, op: &Json) -> Result<PathOp, EngineError> {
        let Json::Arr(a) = op else {
            return Err(bad(self.index, "each path op must be an array"));
        };
        let Some(Json::Str(code)) = a.first() else {
            return Err(bad(self.index, "each path op must start with its name"));
        };
        let arity = match code.as_str() {
            "M" | "L" => 2,
            "C" => 6,
            "Z" => 0,
            "rect" | "ellipse" => 4,
            other => {
                return Err(bad(
                    self.index,
                    format!("unknown path op \"{other}\" (expected M, L, C, Z, rect, ellipse)"),
                ));
            }
        };
        if a.len() != arity + 1 {
            return Err(bad(
                self.index,
                format!(
                    "path op \"{code}\" takes {arity} numbers, got {}",
                    a.len() - 1
                ),
            ));
        }
        let mut n = [0f32; 6];
        for (slot, v) in n.iter_mut().zip(&a[1..]) {
            *slot = self.num(v, &format!("path op \"{code}\" argument"))?;
        }
        Ok(match code.as_str() {
            "M" => PathOp::MoveTo(n[0], n[1]),
            "L" => PathOp::LineTo(n[0], n[1]),
            "C" => PathOp::CurveTo(n[0], n[1], n[2], n[3], n[4], n[5]),
            "Z" => PathOp::Close,
            "rect" => PathOp::Rect(n[0], n[1], n[2], n[3]),
            _ => PathOp::Ellipse(n[0], n[1], n[2], n[3]),
        })
    }

    fn item(
        &self,
        item: &Json,
        cache: &mut HashMap<(usize, usize), Arc<[u8]>>,
    ) -> Result<DrawItem, EngineError> {
        let page = self.page(item)?;
        let Some(Json::Str(kind)) = item.get("kind") else {
            return Err(bad(self.index, "missing \"kind\""));
        };
        match kind.as_str() {
            "path" => {
                let Some(Json::Arr(ops)) = item.get("ops") else {
                    return Err(bad(self.index, "path needs an \"ops\" array"));
                };
                let ops = ops
                    .iter()
                    .map(|o| self.path_op(o))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut path = PathItem::new(page, ops);
                path.stroke = self.color(item, "stroke")?;
                path.fill = self.color(item, "fill")?;
                path.width = self.opt_num(item, "width")?.unwrap_or(1.0);
                path.opacity = self.opt_num(item, "opacity")?.unwrap_or(1.0);
                path.cap = match self.opt_str(item, "cap")? {
                    None | Some("butt") => LineCap::Butt,
                    Some("round") => LineCap::Round,
                    Some("square") => LineCap::Square,
                    Some(o) => return Err(bad(self.index, format!("unknown cap \"{o}\""))),
                };
                path.join = match self.opt_str(item, "join")? {
                    None | Some("miter") => LineJoin::Miter,
                    Some("round") => LineJoin::Round,
                    Some("bevel") => LineJoin::Bevel,
                    Some(o) => return Err(bad(self.index, format!("unknown join \"{o}\""))),
                };
                path.blend = match self.opt_str(item, "blend")? {
                    None | Some("normal") => BlendMode::Normal,
                    Some("multiply") => BlendMode::Multiply,
                    Some(o) => return Err(bad(self.index, format!("unknown blend \"{o}\""))),
                };
                path.fill_rule = match self.opt_str(item, "fillRule")? {
                    None | Some("nonzero") => FillRule::NonZero,
                    Some("evenodd") => FillRule::EvenOdd,
                    Some(o) => return Err(bad(self.index, format!("unknown fillRule \"{o}\""))),
                };
                Ok(DrawItem::Path(path))
            }
            "text" => {
                let Some(Json::Str(text)) = item.get("text") else {
                    return Err(bad(self.index, "text needs a \"text\" string"));
                };
                let defaults = TextStamp::default();
                let stamp = TextStamp {
                    text: text.clone(),
                    x: self.req_num(item, "x")?,
                    y: self.req_num(item, "y")?,
                    size: self.opt_num(item, "size")?.unwrap_or(defaults.size),
                    color: self.color(item, "color")?.unwrap_or(defaults.color),
                    opacity: self.opt_num(item, "opacity")?.unwrap_or(defaults.opacity),
                    rotation: self.opt_num(item, "rotation")?.unwrap_or(defaults.rotation),
                };
                Ok(DrawItem::Text {
                    page,
                    stamp,
                    font: self.blob_range(item, "fontBlob", cache)?,
                })
            }
            "image" => {
                let Some(bytes) = self.blob_range(item, "blob", cache)? else {
                    return Err(bad(self.index, "image needs image bytes"));
                };
                Ok(DrawItem::Image {
                    page,
                    x: self.req_num(item, "x")?,
                    y: self.req_num(item, "y")?,
                    w: self.req_num(item, "w")?,
                    h: self.req_num(item, "h")?,
                    bytes,
                })
            }
            other => Err(bad(
                self.index,
                format!("unknown kind \"{other}\" (expected path, text, image)"),
            )),
        }
    }
}

/// Parse the JSON item list produced by the JS wrapper. Image and font bytes are not inlined:
/// items reference them as `"blob": [offset, length]` / `"fontBlob": [offset, length]` ranges
/// into `blob`, so one byte range used by many items is copied once.
pub fn parse_draw_items_json(json: &str, blob: &[u8]) -> Result<Vec<DrawItem>, EngineError> {
    let mut parser = JsonParser {
        s: json.as_bytes(),
        pos: 0,
    };
    let root = parser.value(0)?;
    parser.ws();
    if parser.pos != parser.s.len() {
        return parser.err("trailing characters");
    }
    let Json::Arr(entries) = root else {
        return Err(EngineError::InvalidArgument(
            "draw items must be an array".to_string(),
        ));
    };
    let mut cache = HashMap::new();
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| Ctx { index, blob }.item(entry, &mut cache))
        .collect()
}
