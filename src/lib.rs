#![forbid(unsafe_code)]

//! Minimal hayro-backed PDF engine: `open`, `pageCount`/`pageSize`, `render`, `text`.

pub mod annots;
pub mod attachments;
mod doc_cache;
pub mod encrypt;
pub mod fonts;
pub mod forms;
pub mod images;
pub mod labels;
pub mod ops;
pub mod redact;
mod redact_image;
mod redact_vector;
pub mod signatures;
pub mod target;
pub mod text;
#[cfg(target_arch = "wasm32")]
mod wasm;
pub mod writer;
mod xmp;

use std::cell::RefCell;
use std::fmt;
use std::sync::Arc;

use hayro::RenderSettings;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::DecryptionError;
use hayro::hayro_syntax::LoadPdfError;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{PixmapMut, RasterizerSettings, RenderContext, Resources, TargetInit};

use crate::doc_cache::PdfCell;

pub use annots::{AnnotationInfo, ImageStamp, NewAnnotation, TextStamp};
pub use attachments::AttachmentInfo;
pub use encrypt::{EncryptOptions, Permissions};
pub use forms::FormField;
pub use images::ImageOptions;
pub use labels::{PageLabelRange, PageLabelStyle};
pub use ops::{Metadata, OutlineItem, SaveOptions, SearchMatch};
pub use redact::RedactOptions;
pub use signatures::SignatureInfo;
pub use target::{TARGET_LADDER, TargetOptions, TargetResult};
pub use text::TextItem;

/// Maximum rendered dimension in pixels per axis to prevent OOM in WASM linear memory.
const MAX_RENDER_DIM: u32 = 16_384;

/// Dimensions of a page in PDF points (1 pt = 1/72 in), upright after applying `/Rotate`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
}

/// Straight (unpremultiplied) RGBA8 bitmap rendered from a single PDF page.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes in RGBA8 order.
    pub rgba: Vec<u8>,
}

/// Errors returned by `quire-engine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// Missing or incorrect password for an encrypted PDF.
    Password,
    /// Unsupported or invalid PDF encryption handler.
    Encrypted(String),
    /// The input bytes could not be parsed as a valid PDF.
    InvalidPdf(String),
    /// Page index is out of range (`0..page_count`).
    PageOutOfRange { page: usize, count: usize },
    /// Invalid render parameters (e.g., non-positive DPI or target dimensions overflow).
    InvalidArgument(String),
    /// Supplied font bytes are not a usable TrueType (`glyf`) font.
    InvalidFont(String),
}

impl EngineError {
    /// Stable machine-readable error code for JS/Worker consumers.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Encrypted(_) => "encrypted",
            Self::InvalidPdf(_) => "invalid-pdf",
            Self::PageOutOfRange { .. } => "page-out-of-range",
            Self::InvalidArgument(_) => "invalid-argument",
            Self::InvalidFont(_) => "invalid-font",
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password => write!(f, "missing or incorrect password"),
            Self::Encrypted(msg) => write!(f, "encrypted PDF: {msg}"),
            Self::InvalidPdf(msg) => write!(f, "invalid PDF: {msg}"),
            Self::PageOutOfRange { page, count } => {
                write!(f, "page index {page} out of range (page count: {count})")
            }
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::InvalidFont(msg) => write!(f, "invalid font: {msg}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// An opened PDF document backed by `hayro`.
///
/// A document owns one render cache and one text cache (parsed fonts, rasterized glyphs, glyph
/// boxes) that are reused across [`render`](Document::render), [`text`](Document::text) and
/// [`search`](Document::search) calls, so a font embedded in every page is parsed once. The
/// caches are rebuilt after a fixed number of pages and by [`Document::clear_cache`]; they never
/// change output. Because they hold `Rc`s, `Document` is neither `Send` nor `Sync`.
pub struct Document {
    cell: PdfCell,
    byte_len: usize,
    /// The rasterizer's scene and scratch buffers from the last render, reused by the next one so
    /// they are not grown again from empty for every page.
    raster: RefCell<Option<Raster>>,
}

struct Raster {
    ctx: RenderContext,
    resources: Resources,
}

impl Document {
    /// Open a PDF from raw bytes, optionally supplying a user/owner password.
    pub fn open(data: Vec<u8>, password: Option<&str>) -> Result<Self, EngineError> {
        let byte_len = data.len();
        let shared = Arc::new(data);
        let res = match password {
            Some(pw) => Pdf::new_with_password(shared, pw),
            None => Pdf::new(shared),
        };
        match res {
            Ok(pdf) => Ok(Self {
                cell: PdfCell::open(pdf),
                byte_len,
                raster: RefCell::new(None),
            }),
            Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) => {
                Err(EngineError::Password)
            }
            Err(LoadPdfError::Decryption(err)) => Err(EngineError::Encrypted(err.to_string())),
            Err(LoadPdfError::Invalid) => {
                Err(EngineError::InvalidPdf("failed to parse PDF".to_string()))
            }
        }
    }

    /// Create a brand-new single-page blank PDF of `width x height` points.
    pub fn create_blank(width: f32, height: f32) -> Result<Vec<u8>, EngineError> {
        ops::create_blank_pdf(width, height)
    }

    /// Number of pages in the document.
    pub fn page_count(&self) -> usize {
        self.pdf().pages().len()
    }

    /// Upright page size in PDF points (72 DPI), accounting for `/CropBox`, `/Rotate`, and `/UserUnit`.
    pub fn page_size(&self, page_index: usize) -> Result<PageSize, EngineError> {
        let page = self.get_page(page_index)?;
        let (width, height) = page.render_dimensions();
        let user_unit = page_user_unit(page);
        Ok(PageSize {
            width: width * user_unit,
            height: height * user_unit,
        })
    }

    /// Render a single 0-based page to an RGBA8 bitmap at the requested DPI.
    ///
    /// The page is composited over an opaque white background, so every pixel has alpha 255 and the
    /// premultiplied and straight (unpremultiplied) representations are identical.
    pub fn render(&self, page_index: usize, dpi: f32) -> Result<RenderedPage, EngineError> {
        let mut rgba = Vec::new();
        let (width, height) = self.render_into(page_index, dpi, &mut rgba)?;
        Ok(RenderedPage {
            width,
            height,
            rgba,
        })
    }

    /// Pixel dimensions `(width, height)` that [`Document::render`] produces for `page_index` at `dpi`.
    pub fn render_size(&self, page_index: usize, dpi: f32) -> Result<(u32, u32), EngineError> {
        if !dpi.is_finite() || dpi <= 0.0 {
            return Err(EngineError::InvalidArgument(format!(
                "dpi must be finite and > 0, got {dpi}"
            )));
        }

        let page = self.get_page(page_index)?;
        let user_unit = page_user_unit(page);
        let (base_w, base_h) = page.render_dimensions();
        let target_w = pixel_extent(base_w, user_unit, dpi);
        let target_h = pixel_extent(base_h, user_unit, dpi);

        if target_w == 0 || target_h == 0 {
            return Err(EngineError::InvalidArgument(format!(
                "rendered dimensions would be empty ({target_w}x{target_h}) at {dpi} dpi"
            )));
        }
        if target_w > MAX_RENDER_DIM || target_h > MAX_RENDER_DIM {
            return Err(EngineError::InvalidArgument(format!(
                "rendered dimensions {target_w}x{target_h} exceed limit {MAX_RENDER_DIM}"
            )));
        }
        Ok((target_w, target_h))
    }

    /// Render a page into a caller-owned buffer, reusing its allocation.
    ///
    /// `buf` is resized to `width * height * 4` bytes (its capacity is kept, so a viewer that renders
    /// many similarly sized pages allocates once) and filled with RGBA8 pixels over an opaque white
    /// background. The previous contents of `buf` are irrelevant: every pixel is overwritten.
    /// Returns `(width, height)`; on error `buf` is left untouched.
    pub fn render_into(
        &self,
        page_index: usize,
        dpi: f32,
        buf: &mut Vec<u8>,
    ) -> Result<(u32, u32), EngineError> {
        let (target_w, target_h) = self.render_size(page_index, dpi)?;
        self.cell.with_dependent(|pdf, caches| {
            let pages = pdf.pages();
            let page = pages.get(page_index).ok_or(EngineError::PageOutOfRange {
                page: page_index,
                count: pages.len(),
            })?;
            let scale = (dpi / 72.0) * page_user_unit(page);

            let interpreter_settings = InterpreterSettings::default();
            // The target is cleared to opaque white below, which lets hayro use faster drawing
            // paths that are only exact on an opaque target.
            let render_settings = RenderSettings {
                opaque_target: true,
                ..RenderSettings::default()
            };

            // Mirrors `hayro::render`, but rasterizes straight into `buf` instead of allocating a
            // fresh pixmap (which would be zero-filled, then overwritten by the background, then
            // handed over). The dimensions fit in u16 because of MAX_RENDER_DIM.
            let (w16, h16) = (target_w as u16, target_h as u16);
            let mut raster = match self.raster.borrow_mut().take() {
                Some(mut raster) => {
                    raster.ctx.reset_and_resize(w16, h16);
                    raster
                }
                None => Raster {
                    ctx: RenderContext::new(w16, h16),
                    resources: Resources::default(),
                },
            };
            let ctx = &mut raster.ctx;
            let transform = Affine::scale_non_uniform(f64::from(scale), f64::from(scale))
                * page.initial_transform(true).to_kurbo();
            caches.render.with_page(|cache| {
                hayro::render_into(
                    page,
                    cache,
                    &interpreter_settings,
                    &render_settings,
                    ctx,
                    transform,
                );
            });
            ctx.flush();

            let len = target_w as usize * target_h as usize * 4;
            // `resize` only writes the bytes beyond the old length; the rasterizer overwrites the rest.
            buf.resize(len, 0);
            let target = PixmapMut::new(ctx.width(), ctx.height(), buf)
                .expect("buffer length equals width * height * 4");
            ctx.render_with(
                target,
                &mut raster.resources,
                RasterizerSettings {
                    target_init: TargetInit::Clear(WHITE),
                    ..Default::default()
                },
            );
            *self.raster.borrow_mut() = Some(raster);
            Ok((target_w, target_h))
        })
    }

    /// Extract positioned text runs (`{ str, x, y, w, h }`) in upright page points (top-left origin).
    pub fn text(&self, page_index: usize) -> Result<Vec<TextItem>, EngineError> {
        Ok(self
            .positioned_text(page_index)?
            .into_iter()
            .map(|p| p.item)
            .collect())
    }

    /// Read `/Info` metadata.
    pub fn metadata(&self) -> Metadata {
        ops::read_metadata(self.pdf())
    }

    /// Read `/Outlines` bookmark tree with resolved 0-based page indices.
    pub fn outline(&self) -> Vec<OutlineItem> {
        ops::read_outline(self.pdf())
    }

    /// Search across all pages for `query`.
    pub fn search(
        &self,
        query: &str,
        case_sensitive: bool,
    ) -> Result<Vec<SearchMatch>, EngineError> {
        ops::search_document(self, query, case_sensitive)
    }

    /// Save / rewrite document cleanly (optionally with lossless Flate compression & GC).
    pub fn save(&self, opts: SaveOptions) -> Result<Vec<u8>, EngineError> {
        ops::save_document(self, opts)
    }

    /// Like [`Document::save`], additionally recompressing the document's images (downsampling,
    /// JPEG re-encoding, gray conversion, 1-bit scans) as described by `images`.
    pub fn save_with_images(
        &self,
        opts: SaveOptions,
        images: &ImageOptions,
    ) -> Result<Vec<u8>, EngineError> {
        ops::save_document_with_images(self, opts, Some(images))
    }

    /// Save with the gentlest settings whose output fits `opts.target` bytes: lossless compress
    /// first, then the increasingly lossy steps of [`TARGET_LADDER`]. When nothing fits, the
    /// smallest output is returned with `fits` false.
    pub fn save_to_target(&self, opts: &TargetOptions) -> Result<TargetResult, EngineError> {
        target::save_to_target(self, opts)
    }

    /// Save / rewrite document encrypted with AES-128 (Standard Security Handler V=4/R=4).
    pub fn encrypt(
        &self,
        encrypt: &EncryptOptions,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        ops::encrypt_document(self, encrypt, opts)
    }

    /// Merge, split, extract, reorder, or delete pages from one or more documents.
    pub fn merge(
        inputs: &[(&Document, Option<&[usize]>)],
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        ops::merge_documents(inputs, opts)
    }

    /// Rotate selected 0-based pages by multiples of 90 degrees.
    pub fn rotate_pages(
        &self,
        rotations: &[(usize, i32)],
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        ops::rotate_pages(self, rotations, opts)
    }

    /// Crop a single 0-based page using upright top-left `[x, y, w, h]` points.
    pub fn crop_page(
        &self,
        page_index: usize,
        rect: [f32; 4],
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        ops::crop_page(self, page_index, rect, opts)
    }

    /// Insert a blank page at 0-based index `at` (`0..=page_count`).
    pub fn insert_blank_page(
        &self,
        at: usize,
        width: f32,
        height: f32,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        ops::insert_blank_page(self, at, width, height, opts)
    }

    /// Update `/Info` metadata and return new PDF bytes.
    pub fn set_metadata(&self, meta: &Metadata, opts: SaveOptions) -> Result<Vec<u8>, EngineError> {
        ops::set_metadata(self, meta, opts)
    }

    /// Replace the `/Outlines` bookmark tree and return new PDF bytes.
    pub fn set_outline(
        &self,
        items: &[OutlineItem],
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        ops::set_outline(self, items, opts)
    }

    /// Read AcroForm fields.
    pub fn form_fields(&self) -> Vec<FormField> {
        forms::read_form_fields(self.pdf())
    }

    /// Fill AcroForm fields (optionally flattening them into page content).
    pub fn fill_form(
        &self,
        values: &[(String, String)],
        flatten: bool,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        forms::fill_form(self, values, flatten, None, opts)
    }

    /// Like [`fill_form`](Self::fill_form), but regenerated text appearances use the supplied
    /// TrueType font (embedded as a subset) so non-Latin values render and extract correctly.
    pub fn fill_form_with_font(
        &self,
        values: &[(String, String)],
        flatten: bool,
        font: Option<&[u8]>,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        forms::fill_form(self, values, flatten, font, opts)
    }

    /// Read annotations on a 0-based page.
    pub fn annotations(&self, page_index: usize) -> Result<Vec<AnnotationInfo>, EngineError> {
        annots::read_annotations(self, page_index)
    }

    /// Add annotations to a 0-based page.
    pub fn add_annotations(
        &self,
        page_index: usize,
        new_annots: &[NewAnnotation],
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        annots::add_annotations(self, page_index, new_annots, None, opts)
    }

    /// Like [`add_annotations`](Self::add_annotations), but `FreeText` appearances use the supplied
    /// TrueType font (embedded as a subset) for full-Unicode text.
    pub fn add_annotations_with_font(
        &self,
        page_index: usize,
        new_annots: &[NewAnnotation],
        font: Option<&[u8]>,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        annots::add_annotations(self, page_index, new_annots, font, opts)
    }

    /// Delete annotation at `annot_index` on a 0-based page.
    pub fn delete_annotation(
        &self,
        page_index: usize,
        annot_index: usize,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        annots::delete_annotation(self, page_index, annot_index, opts)
    }

    /// Draw a text stamp directly onto a 0-based page.
    pub fn stamp_text(
        &self,
        page_index: usize,
        stamp: &TextStamp,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        annots::stamp_text(self, page_index, stamp, None, opts)
    }

    /// Like [`stamp_text`](Self::stamp_text), but draws with the supplied TrueType font (embedded
    /// as a subset) so non-Latin text renders and extracts correctly.
    pub fn stamp_text_with_font(
        &self,
        page_index: usize,
        stamp: &TextStamp,
        font: Option<&[u8]>,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        annots::stamp_text(self, page_index, stamp, font, opts)
    }

    /// Embed a JPEG or PNG image onto a 0-based page.
    pub fn stamp_image(
        &self,
        page_index: usize,
        stamp: &ImageStamp,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        annots::stamp_image(self, page_index, stamp, opts)
    }

    /// Truly redact rectangular regions on one or more pages (strips underlying text, images and
    /// vector paths, then paints boxes).
    pub fn redact(
        &self,
        redactions: &[(usize, Vec<[f32; 4]>)],
        color: [f32; 3],
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        redact::redact_pages(self, redactions, color, opts, RedactOptions::default())
    }

    /// Like [`Document::redact`], with control over image and vector redaction.
    pub fn redact_with(
        &self,
        redactions: &[(usize, Vec<[f32; 4]>)],
        color: [f32; 3],
        opts: SaveOptions,
        redact_opts: RedactOptions,
    ) -> Result<Vec<u8>, EngineError> {
        redact::redact_pages(self, redactions, color, opts, redact_opts)
    }

    /// Read `/PageLabels` ranges sorted by starting 0-based page index.
    pub fn page_labels(&self) -> Vec<PageLabelRange> {
        labels::read_page_labels(self.pdf())
    }

    /// Format the display page label for a 0-based page index (defaults to `"1"`, `"2"`, ...).
    pub fn page_label(&self, page_index: usize) -> Result<String, EngineError> {
        let count = self.page_count();
        if page_index >= count {
            return Err(EngineError::PageOutOfRange {
                page: page_index,
                count,
            });
        }
        let ranges = labels::read_page_labels(self.pdf());
        Ok(labels::format_page_label(&ranges, page_index))
    }

    /// Replace `/PageLabels` ranges and return new PDF bytes.
    pub fn set_page_labels(
        &self,
        ranges: &[PageLabelRange],
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        labels::set_page_labels(self, ranges, opts)
    }

    /// List embedded file attachments from `/Names /EmbeddedFiles`.
    pub fn attachments(&self) -> Vec<AttachmentInfo> {
        attachments::read_attachments(self.pdf())
    }

    /// Extract the raw bytes of the named embedded file attachment.
    pub fn attachment_bytes(&self, name: &str) -> Result<Vec<u8>, EngineError> {
        attachments::read_attachment_bytes(self.pdf(), name)
    }

    /// Add or replace an embedded file attachment and return new PDF bytes.
    pub fn add_attachment(
        &self,
        name: &str,
        data: &[u8],
        mime: Option<&str>,
        description: Option<&str>,
        opts: SaveOptions,
    ) -> Result<Vec<u8>, EngineError> {
        attachments::add_attachment(self, name, data, mime, description, opts)
    }

    /// Remove a named embedded file attachment and return new PDF bytes.
    pub fn remove_attachment(&self, name: &str, opts: SaveOptions) -> Result<Vec<u8>, EngineError> {
        attachments::remove_attachment(self, name, opts)
    }

    /// Inspect digital signature fields (`/FT /Sig`) in the document.
    pub fn signatures(&self) -> Vec<SignatureInfo> {
        signatures::read_signatures(self.pdf(), self.byte_len)
    }

    pub(crate) fn pdf(&self) -> &Pdf {
        self.cell.pdf()
    }

    /// Drop the document's render and text caches (parsed fonts, rasterized glyphs, glyph boxes),
    /// freeing their memory for reuse. Output is unaffected; the next call rebuilds what it needs.
    pub fn clear_cache(&self) {
        self.cell.with_dependent(|_, caches| caches.clear());
        *self.raster.borrow_mut() = None;
    }

    /// Positioned text of one page with per-character boxes, through the document's text cache.
    pub(crate) fn positioned_text(
        &self,
        page_index: usize,
    ) -> Result<Vec<text::PositionedTextItem>, EngineError> {
        self.cell.with_dependent(|pdf, caches| {
            let pages = pdf.pages();
            let page = pages.get(page_index).ok_or(EngineError::PageOutOfRange {
                page: page_index,
                count: pages.len(),
            })?;
            Ok(caches
                .text
                .with_page(|cache| text::extract_page_text_with_boxes_cached(page, cache)))
        })
    }

    fn get_page(
        &self,
        page_index: usize,
    ) -> Result<&hayro::hayro_syntax::page::Page<'_>, EngineError> {
        let pages = self.pdf().pages();
        pages.get(page_index).ok_or(EngineError::PageOutOfRange {
            page: page_index,
            count: pages.len(),
        })
    }
}

/// Pixel count for a page extent of `points` (already rotated) at `dpi`.
///
/// Computed in f64 as `points * user_unit * dpi / 72` (multiply before dividing, so exact products
/// such as 792 * 150 / 72 = 1650 stay exact), then floored after a tiny tolerance. Flooring keeps the
/// rule of earlier versions (a partial pixel at the edge is cropped, never stretched; the drawing
/// transform is still exactly `dpi / 72`), and the tolerance stops float error from turning an
/// exact integer such as 1649.99999 into 1649. Saturates at `u32::MAX` for absurd inputs.
pub(crate) fn pixel_extent(points: f32, user_unit: f32, dpi: f32) -> u32 {
    let exact = f64::from(points) * f64::from(user_unit) * f64::from(dpi) / 72.0;
    if !exact.is_finite() || exact <= 0.0 {
        return 0;
    }
    (exact + 1e-6 * exact.max(1.0)).floor() as u32
}

/// Read a page's `/UserUnit` scale factor (default `1.0` per PDF 1.6+).
pub(crate) fn page_user_unit(page: &hayro::hayro_syntax::page::Page<'_>) -> f32 {
    page.raw()
        .get::<f32>(b"UserUnit")
        .filter(|u| u.is_finite() && *u > 0.0)
        .unwrap_or(1.0)
}
