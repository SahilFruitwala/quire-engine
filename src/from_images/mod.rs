//! Image to PDF: build a new document with one page per image.
//!
//! Formats are recognised by their signature, never by a file name. JPEG and PNG are embedded
//! without re-encoding wherever the PDF format can express them directly:
//!
//! * JPEG: the file is the `/DCTDecode` stream, byte for byte. Only the header is read.
//! * PNG: the concatenated `IDAT` data is the `/FlateDecode` stream (PNG filtering becomes a
//!   `/Predictor 15`). Interlaced PNGs and PNGs with an alpha channel (or palette transparency)
//!   are decoded to 8-bit and given an `/SMask` when some pixel is not fully opaque.
//! * BMP (uncompressed 8/24/32-bit) and the first frame of a GIF are decoded and deflated.
//!
//! TIFF, WebP, HEIC and everything else is rejected with [`EngineError::Unsupported`].
//!
//! EXIF orientation (JPEG `APP1`, PNG `eXIf`) is applied by the placement matrix in the page's
//! content stream, so the pixels are never touched and the page has the displayed size.
//!
//! Errors about one image are prefixed `image N: ` with a 0-based `N`.

mod bmp;
mod exif;
mod gif;
mod jpeg;
mod png_image;

use crate::writer::{PdfBuilder, PdfObj};
use crate::{EngineError, SaveOptions};

/// Largest page side, in points, that the PDF specification (and common viewers) allow.
const MAX_PAGE_SIDE: f64 = 14_400.0;
/// Pages thinner than this (in points) are rejected rather than written as a degenerate box.
const MIN_PAGE_SIDE: f64 = 0.01;
/// Most pixels an image may have. Larger images are rejected before any buffer is allocated.
const MAX_PIXELS: u64 = 1 << 28;
/// Most pixels an image may have when it has to be decoded into memory.
const MAX_DECODE_PIXELS: u64 = 1 << 26;
/// Resolutions stored in a file outside this range (dpi) are treated as garbage and ignored.
const DENSITY_RANGE: std::ops::RangeInclusive<f64> = 1.0..=100_000.0;

/// A standard paper size. Dimensions are portrait, in points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaperSize {
    /// 595.28 x 841.89 pt (210 x 297 mm).
    A4,
    /// 841.89 x 1190.55 pt (297 x 420 mm).
    A3,
    /// 419.53 x 595.28 pt (148 x 210 mm).
    A5,
    /// 612 x 792 pt (8.5 x 11 in).
    Letter,
    /// 612 x 1008 pt (8.5 x 14 in).
    Legal,
}

impl PaperSize {
    /// Portrait `(width, height)` in points.
    pub fn dimensions(self) -> (f32, f32) {
        match self {
            Self::A4 => (595.28, 841.89),
            Self::A3 => (841.89, 1190.55),
            Self::A5 => (419.53, 595.28),
            Self::Letter => (612.0, 792.0),
            Self::Legal => (612.0, 1008.0),
        }
    }

    /// Parse a case-insensitive name: `a4`, `a3`, `a5`, `letter` or `legal`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "a4" => Some(Self::A4),
            "a3" => Some(Self::A3),
            "a5" => Some(Self::A5),
            "letter" => Some(Self::Letter),
            "legal" => Some(Self::Legal),
            _ => None,
        }
    }
}

/// How the page for each image is sized.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PageSizeSpec {
    /// The page is the image's size (pixels at the file's resolution, or
    /// [`ImagesOptions::dpi`]) plus the margin on every side.
    #[default]
    Image,
    /// A standard paper size, turned to match the image's orientation.
    Named(PaperSize),
    /// A custom `(width, height)` in points, turned to match the image's orientation.
    Custom(f32, f32),
}

/// Options for [`images_to_pdf`].
#[derive(Debug, Clone, Copy)]
pub struct ImagesOptions {
    /// Page size rule. Default [`PageSizeSpec::Image`].
    pub page_size: PageSizeSpec,
    /// Blank border on every side of the page, in points. Default 0.
    pub margin: f32,
    /// Resolution assumed for images that do not carry their own, in pixels per inch.
    /// Only used with [`PageSizeSpec::Image`]. Default 96.
    pub dpi: f32,
    /// Output options.
    pub save: SaveOptions,
}

impl Default for ImagesOptions {
    fn default() -> Self {
        Self {
            page_size: PageSizeSpec::Image,
            margin: 0.0,
            dpi: 96.0,
            save: SaveOptions::default(),
        }
    }
}

/// How the pixel data of an image XObject is stored.
pub(crate) enum Payload {
    /// Already encoded as the dictionary's `/Filter` says; embedded as is.
    Encoded(Vec<u8>),
    /// Raw samples, deflated on the way in.
    Raw(Vec<u8>),
}

/// The image XObject for one input image, minus the page placement.
pub(crate) struct XObject {
    /// Dictionary entries including `/ColorSpace`, `/BitsPerComponent` and any `/Filter`,
    /// but not `/Type`, `/Subtype`, `/Width` or `/Height`.
    pub entries: Vec<(Vec<u8>, PdfObj)>,
    pub payload: Payload,
    /// 8-bit alpha, `width * height` bytes, when some pixel is not fully opaque.
    pub alpha: Option<Vec<u8>>,
}

/// An input image after header parsing.
pub(crate) struct ParsedImage {
    pub width: u32,
    pub height: u32,
    /// EXIF orientation, 1 to 8.
    pub orientation: u8,
    /// Stored resolution `(x, y)` in pixels per inch, if the file has a sane one.
    pub density: Option<(f64, f64)>,
    pub xobject: XObject,
}

pub(crate) fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::InvalidArgument(msg.into())
}

pub(crate) fn unsupported(msg: impl Into<String>) -> EngineError {
    EngineError::Unsupported(msg.into())
}

/// Reject images with no pixels or too many of them.
pub(crate) fn check_dimensions(width: u32, height: u32, limit: u64) -> Result<(), EngineError> {
    if width == 0 || height == 0 {
        return Err(invalid("image has a zero dimension"));
    }
    if u64::from(width) * u64::from(height) > limit {
        return Err(unsupported(format!(
            "image is too large ({width}x{height} pixels)"
        )));
    }
    Ok(())
}

/// Convert a stored resolution to pixels per inch, dropping implausible values.
pub(crate) fn sane_density(x: f64, y: f64) -> Option<(f64, f64)> {
    (DENSITY_RANGE.contains(&x) && DENSITY_RANGE.contains(&y)).then_some((x, y))
}

/// The image's format, from its signature.
fn detect(data: &[u8]) -> Result<ParsedImage, EngineError> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        jpeg::parse(data)
    } else if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        png_image::parse(data)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        gif::parse(data)
    } else if data.starts_with(b"BM") {
        bmp::parse(data)
    } else if data.starts_with(&[0x49, 0x49, 0x2A, 0x00])
        || data.starts_with(&[0x4D, 0x4D, 0x00, 0x2A])
        || data.starts_with(&[0x49, 0x49, 0x2B, 0x00])
        || data.starts_with(&[0x4D, 0x4D, 0x00, 0x2B])
    {
        Err(unsupported("TIFF images are not supported"))
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Err(unsupported("WebP images are not supported"))
    } else if data.len() >= 12
        && &data[4..8] == b"ftyp"
        && matches!(
            &data[8..12],
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1"
        )
    {
        Err(unsupported("HEIC/HEIF images are not supported"))
    } else if data.len() >= 12 && &data[4..8] == b"ftyp" && &data[8..12] == b"avif" {
        Err(unsupported("AVIF images are not supported"))
    } else if data.is_empty() {
        Err(invalid("image is empty"))
    } else {
        Err(unsupported(
            "unrecognised image format (expected JPEG or PNG)",
        ))
    }
}

/// Parse one image, adding the `image N: ` prefix to any error.
fn parse_numbered(index: usize, data: &[u8]) -> Result<ParsedImage, EngineError> {
    detect(data).map_err(|err| match err {
        EngineError::InvalidArgument(msg) => invalid(format!("image {index}: {msg}")),
        EngineError::Unsupported(msg) => unsupported(format!("image {index}: {msg}")),
        other => other,
    })
}

/// Validated options in `f64`.
struct Layout {
    page_size: PageSizeSpec,
    margin: f64,
    dpi: f64,
}

fn validate(opts: &ImagesOptions) -> Result<Layout, EngineError> {
    let margin = f64::from(opts.margin);
    if !margin.is_finite() || margin < 0.0 {
        return Err(invalid("margin must be finite and >= 0"));
    }
    if margin > MAX_PAGE_SIDE {
        return Err(invalid("margin is too large"));
    }
    let dpi = f64::from(opts.dpi);
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(invalid("dpi must be finite and > 0"));
    }
    if let PageSizeSpec::Named(_) | PageSizeSpec::Custom(..) = opts.page_size {
        let (w, h) = match opts.page_size {
            PageSizeSpec::Named(paper) => paper.dimensions(),
            PageSizeSpec::Custom(w, h) => (w, h),
            PageSizeSpec::Image => unreachable!("matched above"),
        };
        let (w, h) = (f64::from(w), f64::from(h));
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err(invalid("page size must be finite and > 0"));
        }
        if w > MAX_PAGE_SIDE || h > MAX_PAGE_SIDE {
            return Err(invalid(format!(
                "page size must not exceed {MAX_PAGE_SIDE} points"
            )));
        }
        if 2.0 * margin >= w.min(h) {
            return Err(invalid("margin leaves no room for the image"));
        }
    }
    Ok(Layout {
        page_size: opts.page_size,
        margin,
        dpi,
    })
}

/// Page size and the image's placement matrix.
struct Placement {
    page_w: f64,
    page_h: f64,
    /// `[a b c d e f]` mapping the unit square to the page.
    matrix: [f64; 6],
}

/// Rows `[a, b, c, d, e, f]` such that, with `(px, py)` a point of the PDF unit image square
/// (`py` up) and `(X, Y')` its position in the displayed rectangle (both 0..1, `Y'` up):
/// `X = a*px + b*py + c`, `Y' = d*px + e*py + f`. Index 0 is orientation 1.
const ORIENTATIONS: [[f64; 6]; 8] = [
    [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],   // 1: as stored
    [-1.0, 0.0, 1.0, 0.0, 1.0, 0.0],  // 2: mirrored horizontally
    [-1.0, 0.0, 1.0, 0.0, -1.0, 1.0], // 3: rotated 180
    [1.0, 0.0, 0.0, 0.0, -1.0, 1.0],  // 4: mirrored vertically
    [0.0, -1.0, 1.0, -1.0, 0.0, 1.0], // 5: transposed
    [0.0, 1.0, 0.0, -1.0, 0.0, 1.0],  // 6: rotated 90 clockwise
    [0.0, 1.0, 0.0, 1.0, 0.0, 0.0],   // 7: transversed
    [0.0, -1.0, 1.0, 1.0, 0.0, 0.0],  // 8: rotated 90 counter-clockwise
];

fn place(img: &ParsedImage, layout: &Layout) -> Result<Placement, EngineError> {
    let orientation = usize::from(img.orientation.clamp(1, 8));
    let swap = orientation >= 5;
    // Displayed size in pixels and the resolution along the displayed axes.
    let (px_w, px_h) = if swap {
        (f64::from(img.height), f64::from(img.width))
    } else {
        (f64::from(img.width), f64::from(img.height))
    };

    let (page_w, page_h, x0, y0, w, h) = match layout.page_size {
        PageSizeSpec::Image => {
            let (dx, dy) = img.density.unwrap_or((layout.dpi, layout.dpi));
            let (dx, dy) = if swap { (dy, dx) } else { (dx, dy) };
            let m = layout.margin;
            let (iw, ih) = (px_w * 72.0 / dx, px_h * 72.0 / dy);
            let (pw, ph) = (iw + 2.0 * m, ih + 2.0 * m);
            let s = (MAX_PAGE_SIDE / pw.max(ph)).min(1.0);
            (pw * s, ph * s, m * s, m * s, iw * s, ih * s)
        }
        PageSizeSpec::Named(_) | PageSizeSpec::Custom(..) => {
            let (pw, ph) = match layout.page_size {
                PageSizeSpec::Named(paper) => paper.dimensions(),
                PageSizeSpec::Custom(w, h) => (w, h),
                PageSizeSpec::Image => unreachable!("matched above"),
            };
            let (mut pw, mut ph) = (f64::from(pw), f64::from(ph));
            if (px_w > px_h) != (pw > ph) && px_w != px_h && pw != ph {
                std::mem::swap(&mut pw, &mut ph);
            }
            let (aw, ah) = (pw - 2.0 * layout.margin, ph - 2.0 * layout.margin);
            let s = (aw / px_w).min(ah / px_h);
            let (w, h) = (px_w * s, px_h * s);
            (pw, ph, (pw - w) / 2.0, (ph - h) / 2.0, w, h)
        }
    };
    if !(page_w >= MIN_PAGE_SIDE && page_h >= MIN_PAGE_SIDE && w > 0.0 && h > 0.0) {
        return Err(invalid("the resulting page is too small"));
    }

    let [a, b, c, d, e, f] = ORIENTATIONS[orientation - 1];
    Ok(Placement {
        page_w,
        page_h,
        matrix: [w * a, h * d, w * b, h * e, x0 + w * c, y0 + h * f],
    })
}

/// Add the image XObject (and its soft mask) to the builder and return its id.
fn add_image(builder: &mut PdfBuilder, img: ParsedImage) -> u32 {
    let mut dict = vec![
        (b"Type".to_vec(), PdfObj::name(b"XObject")),
        (b"Subtype".to_vec(), PdfObj::name(b"Image")),
        (b"Width".to_vec(), PdfObj::Int(i64::from(img.width))),
        (b"Height".to_vec(), PdfObj::Int(i64::from(img.height))),
    ];
    if let Some(alpha) = &img.xobject.alpha {
        let smask = builder.add_flate_stream(
            vec![
                (b"Type".to_vec(), PdfObj::name(b"XObject")),
                (b"Subtype".to_vec(), PdfObj::name(b"Image")),
                (b"Width".to_vec(), PdfObj::Int(i64::from(img.width))),
                (b"Height".to_vec(), PdfObj::Int(i64::from(img.height))),
                (b"ColorSpace".to_vec(), PdfObj::name(b"DeviceGray")),
                (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
            ],
            alpha,
        );
        dict.push((b"SMask".to_vec(), PdfObj::Ref(smask)));
    }
    dict.extend(img.xobject.entries);
    match img.xobject.payload {
        Payload::Encoded(data) => builder.add(PdfObj::Stream { dict, data }),
        Payload::Raw(raw) => builder.add_flate_stream(dict, &raw),
    }
}

/// Build a PDF with one page per image, in input order.
///
/// Each image is a JPEG, PNG, BMP or GIF, recognised by its signature. See the
/// [module documentation](self) for how each is embedded. `opts` chooses the page size, margin
/// and the resolution assumed for images that have none:
///
/// * [`PageSizeSpec::Image`]: the page is the image's size at its own resolution (JFIF density,
///   PNG `pHYs`) or `opts.dpi`, plus `margin` on every side; sides over 14,400 pt are scaled
///   down uniformly.
/// * A paper size or custom size: the page is turned to match the image's orientation and the
///   image is scaled, up or down, to fit inside the margins, centred.
///
/// # Errors
///
/// [`EngineError::InvalidArgument`] for an empty list, bad options or a corrupt image, and
/// [`EngineError::Unsupported`] for an image format or feature that cannot be embedded. Errors
/// about one image start with `image N: `, `N` being its 0-based position.
pub fn images_to_pdf(images: &[&[u8]], opts: &ImagesOptions) -> Result<Vec<u8>, EngineError> {
    let layout = validate(opts)?;
    if images.is_empty() {
        return Err(invalid("at least one image is required"));
    }

    let mut builder = PdfBuilder::new();
    let mut page_ids = Vec::with_capacity(images.len());
    for (index, data) in images.iter().enumerate() {
        let parsed = parse_numbered(index, data)?;
        let placement = place(&parsed, &layout).map_err(|err| match err {
            EngineError::InvalidArgument(msg) => invalid(format!("image {index}: {msg}")),
            other => other,
        })?;
        let image_id = add_image(&mut builder, parsed);

        let [a, b, c, d, e, f] = placement.matrix;
        let content = format!("q\n{a:.5} {b:.5} {c:.5} {d:.5} {e:.5} {f:.5} cm\n/Im0 Do\nQ\n");
        let content_id = builder.add_flate_stream(Vec::new(), content.as_bytes());
        let resources = PdfObj::Dict(vec![(
            b"XObject".to_vec(),
            PdfObj::Dict(vec![(b"Im0".to_vec(), PdfObj::Ref(image_id))]),
        )]);
        page_ids.push(builder.add(PdfObj::Dict(vec![
            (b"Type".to_vec(), PdfObj::name(b"Page")),
            (
                b"MediaBox".to_vec(),
                PdfObj::Array(vec![
                    PdfObj::Int(0),
                    PdfObj::Int(0),
                    PdfObj::Real(placement.page_w),
                    PdfObj::Real(placement.page_h),
                ]),
            ),
            (b"Resources".to_vec(), resources),
            (b"Contents".to_vec(), PdfObj::Ref(content_id)),
        ])));
    }

    let pages_root = builder.build_page_tree(&page_ids);
    let catalog_id = builder.add(PdfObj::Dict(vec![
        (b"Type".to_vec(), PdfObj::name(b"Catalog")),
        (b"Pages".to_vec(), PdfObj::Ref(pages_root)),
    ]));
    builder.write_pdf(catalog_id, None, opts.save.compress)
}
