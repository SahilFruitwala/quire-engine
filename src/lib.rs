#![forbid(unsafe_code)]

//! Minimal hayro-backed PDF engine: `open`, `pageCount`/`pageSize`, `render`, `text`.

pub mod text;
#[cfg(target_arch = "wasm32")]
mod wasm;

use std::fmt;
use std::sync::Arc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::DecryptionError;
use hayro::hayro_syntax::LoadPdfError;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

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
        }
    }
}

impl std::error::Error for EngineError {}

/// An opened PDF document backed by `hayro`.
pub struct Document {
    pdf: Pdf,
}

impl Document {
    /// Open a PDF from raw bytes, optionally supplying a user/owner password.
    pub fn open(data: Vec<u8>, password: Option<&str>) -> Result<Self, EngineError> {
        let shared = Arc::new(data);
        let res = match password {
            Some(pw) => Pdf::new_with_password(shared, pw),
            None => Pdf::new(shared),
        };
        match res {
            Ok(pdf) => Ok(Self { pdf }),
            Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) => {
                Err(EngineError::Password)
            }
            Err(LoadPdfError::Decryption(err)) => Err(EngineError::Encrypted(err.to_string())),
            Err(LoadPdfError::Invalid) => {
                Err(EngineError::InvalidPdf("failed to parse PDF".to_string()))
            }
        }
    }

    /// Number of pages in the document.
    pub fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    /// Upright page size in PDF points (72 DPI), accounting for `/CropBox` and `/Rotate`.
    pub fn page_size(&self, page_index: usize) -> Result<PageSize, EngineError> {
        let page = self.get_page(page_index)?;
        let (width, height) = page.render_dimensions();
        Ok(PageSize { width, height })
    }

    /// Render a single 0-based page to an unpremultiplied RGBA8 bitmap at the requested DPI.
    pub fn render(&self, page_index: usize, dpi: f32) -> Result<RenderedPage, EngineError> {
        if !dpi.is_finite() || dpi <= 0.0 {
            return Err(EngineError::InvalidArgument(format!(
                "dpi must be finite and > 0, got {dpi}"
            )));
        }

        let page = self.get_page(page_index)?;
        let scale = dpi / 72.0;
        let (base_w, base_h) = page.render_dimensions();
        let target_w = (base_w * scale) as u32;
        let target_h = (base_h * scale) as u32;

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

        let cache = RenderCache::new();
        let interpreter_settings = InterpreterSettings::default();
        let render_settings = RenderSettings::default();
        let pixmap_settings = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };

        let pixmap = hayro::render(
            page,
            &cache,
            &interpreter_settings,
            &render_settings,
            &pixmap_settings,
        );

        let width = u32::from(pixmap.width());
        let height = u32::from(pixmap.height());
        let rgba = pixmap.take_rgba8(ImageAlphaType::Alpha);

        Ok(RenderedPage {
            width,
            height,
            rgba,
        })
    }

    /// Extract positioned text runs (`{ str, x, y, w, h }`) in upright page points (top-left origin).
    pub fn text(&self, page_index: usize) -> Result<Vec<TextItem>, EngineError> {
        let page = self.get_page(page_index)?;
        Ok(text::extract_page_text(page))
    }

    fn get_page(&self, page_index: usize) -> Result<&hayro::hayro_syntax::page::Page<'_>, EngineError> {
        let pages = self.pdf.pages();
        pages.get(page_index).ok_or(EngineError::PageOutOfRange {
            page: page_index,
            count: pages.len(),
        })
    }
}
