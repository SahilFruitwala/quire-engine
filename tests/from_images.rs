//! `images_to_pdf`: image to PDF. Images are generated in the test, the output is re-opened and
//! rendered with the engine, and pixels are checked.

use flate2::Compression;
use flate2::Crc;
use flate2::write::ZlibEncoder;
use jpeg_encoder::{ColorType, Encoder, PixelDensity, PixelDensityUnit};
use quire_engine::{
    Document, EngineError, ImagesOptions, PageSizeSpec, PaperSize, RenderedPage, SaveOptions,
    images_to_pdf,
};
use std::io::Write;

// ---------------------------------------------------------------------------------------------
// Test image
// ---------------------------------------------------------------------------------------------

/// Width and height of the test image. Each corner has a 4x4 block of its own colour.
const W: usize = 16;
const H: usize = 12;
const BLOCK: usize = 4;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
const GRAY: [u8; 3] = [128, 128, 128];
const WHITE: [u8; 3] = [255, 255, 255];

/// Stored colours: top-left, top-right, bottom-left, bottom-right.
const CORNERS: [[u8; 3]; 4] = [RED, GREEN, BLUE, YELLOW];

/// Which corner (0 = TL, 1 = TR, 2 = BL, 3 = BR) of a `w x h` image holds pixel `(x, y)`.
fn corner_at(x: usize, y: usize, w: usize, h: usize) -> Option<usize> {
    let right = x >= w - BLOCK;
    let bottom = y >= h - BLOCK;
    let left = x < BLOCK;
    let top = y < BLOCK;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(0),
        (_, true, true, _) => Some(1),
        (true, _, _, true) => Some(2),
        (_, true, _, true) => Some(3),
        _ => None,
    }
}

/// RGB samples of the test image, `W x H`.
fn rgb_pixels() -> Vec<u8> {
    let mut out = Vec::with_capacity(W * H * 3);
    for y in 0..H {
        for x in 0..W {
            let px = corner_at(x, y, W, H).map_or(GRAY, |c| CORNERS[c]);
            out.extend_from_slice(&px);
        }
    }
    out
}

/// Gray levels used for the corners of the gray test image.
const GRAY_LEVELS: [u8; 4] = [20, 90, 160, 230];

fn gray_pixels() -> Vec<u8> {
    let mut out = Vec::with_capacity(W * H);
    for y in 0..H {
        for x in 0..W {
            out.push(corner_at(x, y, W, H).map_or(128, |c| GRAY_LEVELS[c]));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Encoders
// ---------------------------------------------------------------------------------------------

fn jpeg_with(
    data: &[u8],
    w: usize,
    h: usize,
    color: ColorType,
    setup: impl FnOnce(&mut Encoder<&mut Vec<u8>>),
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 100);
    setup(&mut enc);
    enc.encode(data, w as u16, h as u16, color)
        .expect("jpeg encode");
    out
}

fn jpeg_rgb() -> Vec<u8> {
    jpeg_with(&rgb_pixels(), W, H, ColorType::Rgb, |_| {})
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn png_chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    let mut tail = kind.to_vec();
    tail.extend_from_slice(body);
    out.extend_from_slice(&tail);
    out.extend_from_slice(&crc32(&tail).to_be_bytes());
    out
}

fn zlib(raw: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).expect("deflate");
    enc.finish().expect("deflate")
}

/// A hand-built PNG. `rows` holds unfiltered, packed scanlines (no filter bytes).
#[derive(Default, Clone)]
struct PngSpec {
    w: usize,
    h: usize,
    depth: u8,
    color: u8,
    rows: Vec<u8>,
    plte: Option<Vec<u8>>,
    trns: Option<Vec<u8>>,
    /// `(x, y, unit)` for `pHYs`.
    phys: Option<(u32, u32, u8)>,
    exif: Option<Vec<u8>>,
    /// Use PNG filter 1 (Sub) on every row instead of 0.
    sub_filter: bool,
    interlaced: bool,
    /// Split the compressed data over several IDAT chunks.
    split_idat: bool,
}

fn channels(color: u8) -> usize {
    match color {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        _ => 4,
    }
}

fn sub_filter(rows: &[u8], row_bytes: usize, bpp: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for row in rows.chunks(row_bytes) {
        out.push(1);
        for (i, &b) in row.iter().enumerate() {
            let left = if i >= bpp { row[i - bpp] } else { 0 };
            out.push(b.wrapping_sub(left));
        }
    }
    out
}

/// The Adam7 passes of a byte-aligned image: `(x0, y0, dx, dy)`.
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

fn build_png(spec: &PngSpec) -> Vec<u8> {
    let bits = channels(spec.color) * usize::from(spec.depth);
    let bpp = bits.div_ceil(8);
    let row_bytes = (spec.w * bits).div_ceil(8);

    let filtered = if spec.interlaced {
        assert!(
            bits.is_multiple_of(8),
            "test interlacing needs byte-aligned pixels"
        );
        let mut out = Vec::new();
        for (x0, y0, dx, dy) in ADAM7 {
            let mut pass_rows = Vec::new();
            let mut pass_w = 0;
            for y in (y0..spec.h).step_by(dy) {
                pass_w = 0;
                for x in (x0..spec.w).step_by(dx) {
                    let at = y * row_bytes + x * bpp;
                    pass_rows.extend_from_slice(&spec.rows[at..at + bpp]);
                    pass_w += 1;
                }
            }
            if pass_w == 0 {
                continue;
            }
            for row in pass_rows.chunks(pass_w * bpp) {
                out.push(0);
                out.extend_from_slice(row);
            }
        }
        out
    } else if spec.sub_filter {
        sub_filter(&spec.rows, row_bytes, bpp)
    } else {
        let mut out = Vec::new();
        for row in spec.rows.chunks(row_bytes) {
            out.push(0);
            out.extend_from_slice(row);
        }
        out
    };

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = (spec.w as u32).to_be_bytes().to_vec();
    ihdr.extend_from_slice(&(spec.h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[spec.depth, spec.color, 0, 0, u8::from(spec.interlaced)]);
    png.extend(png_chunk(b"IHDR", &ihdr));
    if let Some(plte) = &spec.plte {
        png.extend(png_chunk(b"PLTE", plte));
    }
    if let Some(trns) = &spec.trns {
        png.extend(png_chunk(b"tRNS", trns));
    }
    if let Some((x, y, unit)) = spec.phys {
        let mut body = x.to_be_bytes().to_vec();
        body.extend_from_slice(&y.to_be_bytes());
        body.push(unit);
        png.extend(png_chunk(b"pHYs", &body));
    }
    if let Some(exif) = &spec.exif {
        png.extend(png_chunk(b"eXIf", exif));
    }
    let data = zlib(&filtered);
    if spec.split_idat {
        for part in data.chunks(7) {
            png.extend(png_chunk(b"IDAT", part));
        }
    } else {
        png.extend(png_chunk(b"IDAT", &data));
    }
    png.extend(png_chunk(b"IEND", &[]));
    png
}

fn png_rgb() -> PngSpec {
    PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 2,
        rows: rgb_pixels(),
        ..PngSpec::default()
    }
}

/// A big-endian or little-endian TIFF header with an IFD0 holding only `Orientation`.
fn exif_tiff(orientation: u16, little: bool) -> Vec<u8> {
    let u16b = |v: u16| {
        if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let u32b = |v: u32| {
        if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let mut t = if little {
        b"II*\0".to_vec()
    } else {
        b"MM\0*".to_vec()
    };
    t.extend_from_slice(&u32b(8));
    t.extend_from_slice(&u16b(1));
    t.extend_from_slice(&u16b(0x0112));
    t.extend_from_slice(&u16b(3));
    t.extend_from_slice(&u32b(1));
    t.extend_from_slice(&u16b(orientation));
    t.extend_from_slice(&[0, 0]);
    t.extend_from_slice(&u32b(0));
    t
}

/// Insert an APP1 EXIF segment right after the JPEG's SOI.
fn jpeg_with_exif(jpeg: &[u8], tiff: &[u8]) -> Vec<u8> {
    let mut body = b"Exif\0\0".to_vec();
    body.extend_from_slice(tiff);
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&body);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// A 24-bit bottom-up BMP of the test image.
fn bmp_rgb24(pixels_per_metre: Option<u32>) -> Vec<u8> {
    let stride = (W * 3).div_ceil(4) * 4;
    let mut data = Vec::new();
    let rgb = rgb_pixels();
    for y in (0..H).rev() {
        let mut row = Vec::new();
        for x in 0..W {
            let p = &rgb[(y * W + x) * 3..][..3];
            row.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        row.resize(stride, 0);
        data.extend(row);
    }
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&((54 + data.len()) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(W as i32).to_le_bytes());
    out.extend_from_slice(&(H as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    let ppm = pixels_per_metre.unwrap_or(0);
    out.extend_from_slice(&ppm.to_le_bytes());
    out.extend_from_slice(&ppm.to_le_bytes());
    out.extend_from_slice(&[0; 8]);
    out.extend(data);
    out
}

/// GIF LZW compression with a fixed 8-bit minimum code size (clear code after every 200 codes
/// keeps the code size at most 9 bits... simple, uncompressed-style stream).
fn gif_lzw_literal(indices: &[u8]) -> Vec<u8> {
    // Min code size 8: clear = 256, end = 257, codes are 9 bits wide. Emitting a clear code
    // every 200 literals keeps the dictionary from ever reaching 512 entries.
    let mut bits: Vec<bool> = Vec::new();
    let mut push = |code: u16| {
        for i in 0..9 {
            bits.push((code >> i) & 1 == 1);
        }
    };
    push(256);
    for (i, &v) in indices.iter().enumerate() {
        if i > 0 && i % 200 == 0 {
            push(256);
        }
        push(u16::from(v));
    }
    push(257);
    let mut out = Vec::new();
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for (i, &b) in chunk.iter().enumerate() {
            byte |= u8::from(b) << i;
        }
        out.push(byte);
    }
    out
}

/// A one-frame GIF of the test image with a 256-entry palette (index 0..3 corners, 4 gray).
fn gif_image(transparent_index: Option<u8>) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&(W as u16).to_le_bytes());
    out.extend_from_slice(&(H as u16).to_le_bytes());
    out.extend_from_slice(&[0b1111_0111, 0, 0]); // global table, 256 entries
    let mut palette = Vec::new();
    for c in CORNERS {
        palette.extend_from_slice(&c);
    }
    palette.extend_from_slice(&GRAY);
    palette.resize(256 * 3, 0);
    out.extend(palette);
    if let Some(t) = transparent_index {
        out.extend_from_slice(&[0x21, 0xF9, 4, 1, 0, 0, t, 0]);
    }
    out.push(0x2C);
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(W as u16).to_le_bytes());
    out.extend_from_slice(&(H as u16).to_le_bytes());
    out.push(0);
    out.push(8);
    let mut indices = Vec::new();
    for y in 0..H {
        for x in 0..W {
            indices.push(corner_at(x, y, W, H).map_or(4, |c| c as u8));
        }
    }
    for chunk in gif_lzw_literal(&indices).chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0);
    out.push(0x3B);
    out
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

/// Options with `dpi = 72`, so one image pixel is one point.
fn px_opts() -> ImagesOptions {
    ImagesOptions {
        dpi: 72.0,
        ..ImagesOptions::default()
    }
}

fn build(images: &[&[u8]], opts: &ImagesOptions) -> Vec<u8> {
    images_to_pdf(images, opts).expect("images_to_pdf")
}

fn one(image: &[u8], opts: &ImagesOptions) -> Document {
    Document::open(build(&[image], opts), None).expect("reopen output")
}

fn render72(doc: &Document, page: usize) -> RenderedPage {
    doc.render(page, 72.0).expect("render")
}

fn px(img: &RenderedPage, x: usize, y: usize) -> [u8; 3] {
    let at = (y * img.width as usize + x) * 4;
    [img.rgba[at], img.rgba[at + 1], img.rgba[at + 2]]
}

#[track_caller]
fn assert_near(actual: [u8; 3], expected: [u8; 3], tol: i32, what: &str) {
    for i in 0..3 {
        assert!(
            (i32::from(actual[i]) - i32::from(expected[i])).abs() <= tol,
            "{what}: got {actual:?}, expected {expected:?}"
        );
    }
}

fn near_page(doc: &Document, page: usize, w: f32, h: f32) {
    let size = doc.page_size(page).expect("page size");
    assert!(
        (size.width - w).abs() < 0.02 && (size.height - h).abs() < 0.02,
        "page {page} is {}x{}, expected {w}x{h}",
        size.width,
        size.height
    );
}

/// Check the four displayed corner blocks of a render of a `w x h` page.
#[track_caller]
fn assert_corners(img: &RenderedPage, expected: [[u8; 3]; 4], tol: i32) {
    let (w, h) = (img.width as usize, img.height as usize);
    assert_near(px(img, 2, 2), expected[0], tol, "top-left");
    assert_near(px(img, w - 3, 2), expected[1], tol, "top-right");
    assert_near(px(img, 2, h - 3), expected[2], tol, "bottom-left");
    assert_near(px(img, w - 3, h - 3), expected[3], tol, "bottom-right");
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[track_caller]
fn expect_err(images: &[&[u8]], opts: &ImagesOptions) -> EngineError {
    images_to_pdf(images, opts).expect_err("expected an error")
}

// ---------------------------------------------------------------------------------------------
// JPEG
// ---------------------------------------------------------------------------------------------

#[test]
fn jpeg_rgb_is_embedded_unchanged_and_renders() {
    let jpeg = jpeg_rgb();
    let pdf = build(&[&jpeg], &px_opts());
    assert!(contains(&pdf, &jpeg), "JPEG bytes must be embedded as is");
    assert!(contains(&pdf, b"/DCTDecode"));
    let doc = Document::open(pdf, None).unwrap();
    assert_eq!(doc.page_count(), 1);
    near_page(&doc, 0, W as f32, H as f32);
    assert_corners(&render72(&doc, 0), CORNERS, 40);
}

#[test]
fn jpeg_embedding_is_unchanged_with_compress() {
    let jpeg = jpeg_rgb();
    let opts = ImagesOptions {
        save: SaveOptions { compress: true },
        ..px_opts()
    };
    assert!(contains(&build(&[&jpeg], &opts), &jpeg));
}

#[test]
fn jpeg_gray_uses_device_gray() {
    let jpeg = jpeg_with(&gray_pixels(), W, H, ColorType::Luma, |_| {});
    let pdf = build(&[&jpeg], &px_opts());
    assert!(contains(&pdf, b"/DeviceGray"));
    let doc = Document::open(pdf, None).unwrap();
    let img = render72(&doc, 0);
    for (i, (x, y)) in [(2, 2), (W - 3, 2), (2, H - 3), (W - 3, H - 3)]
        .into_iter()
        .enumerate()
    {
        let g = GRAY_LEVELS[i];
        assert_near(px(&img, x, y), [g, g, g], 12, "gray corner");
    }
}

#[test]
fn jpeg_progressive_renders() {
    let jpeg = jpeg_with(&rgb_pixels(), W, H, ColorType::Rgb, |e| {
        e.set_progressive(true)
    });
    let pdf = build(&[&jpeg], &px_opts());
    assert!(contains(&pdf, &jpeg));
    assert_corners(
        &render72(&Document::open(pdf, None).unwrap(), 0),
        CORNERS,
        40,
    );
}

#[test]
fn jpeg_adobe_cmyk_is_inverted_and_renders() {
    // Ink amounts: red = no cyan, full magenta and yellow.
    let mut cmyk = Vec::new();
    let inks: [[u8; 4]; 4] = [
        [0, 255, 255, 0],
        [255, 0, 255, 0],
        [255, 255, 0, 0],
        [0, 0, 255, 0],
    ];
    for y in 0..H {
        for x in 0..W {
            cmyk.extend_from_slice(&corner_at(x, y, W, H).map_or([0, 0, 0, 128], |c| inks[c]));
        }
    }
    let jpeg = jpeg_with(&cmyk, W, H, ColorType::Cmyk, |_| {});
    assert!(contains(&jpeg, b"Adobe"));
    let pdf = build(&[&jpeg], &px_opts());
    assert!(contains(&pdf, b"/DeviceCMYK"));
    assert!(
        contains(&pdf, b"/Decode[1 0 1 0 1 0 1 0]") || contains(&pdf, b"/Decode [1 0 1 0 1 0 1 0]")
    );
    let img = render72(&Document::open(pdf, None).unwrap(), 0);
    let tl = px(&img, 2, 2);
    let tr = px(&img, W - 3, 2);
    let bl = px(&img, 2, H - 3);
    assert!(
        tl[0] > 150 && tl[1] < 100 && tl[2] < 100,
        "red-ish, got {tl:?}"
    );
    assert!(
        tr[1] > 150 && tr[0] < 100 && tr[2] < 100,
        "green-ish, got {tr:?}"
    );
    assert!(
        bl[2] > 120 && bl[0] < 100 && bl[1] < 100,
        "blue-ish, got {bl:?}"
    );
}

#[test]
fn jpeg_cmyk_without_adobe_marker_is_not_inverted() {
    let cmyk = jpeg_with(&vec![0u8; W * H * 4], W, H, ColorType::Cmyk, |_| {});
    // Rename the Adobe marker so that it is no longer one.
    let mut stripped = cmyk.clone();
    let at = stripped.windows(5).position(|w| w == b"Adobe").unwrap();
    stripped[at..at + 5].copy_from_slice(b"Adoxx");
    let pdf = build(&[&stripped], &px_opts());
    assert!(!contains(&pdf, b"/Decode"));
}

#[test]
fn jpeg_unsupported_variants_are_rejected() {
    let base = jpeg_rgb();
    let sof = base
        .windows(2)
        .position(|w| w == [0xFF, 0xC0])
        .expect("baseline SOF");
    for (patch, what) in [
        (0xC3u8, "lossless"),
        (0xC9, "arithmetic"),
        (0xC5, "hierarchical"),
    ] {
        let mut data = base.clone();
        data[sof + 1] = patch;
        let err = expect_err(&[&data], &px_opts());
        assert!(
            matches!(err, EngineError::Unsupported(_)),
            "{what}: {err:?}"
        );
        assert_eq!(err.code(), "unsupported");
    }
    // 12-bit precision.
    let mut data = base.clone();
    data[sof + 4] = 12;
    assert!(matches!(
        expect_err(&[&data], &px_opts()),
        EngineError::Unsupported(_)
    ));
    // Two components.
    let mut data = base;
    data[sof + 9] = 2;
    assert!(matches!(
        expect_err(&[&data], &px_opts()),
        EngineError::Unsupported(_)
    ));
}

#[test]
fn jpeg_without_scan_data_is_rejected() {
    let jpeg = jpeg_rgb();
    let sos = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let err = expect_err(&[&jpeg[..sos]], &px_opts());
    assert!(matches!(err, EngineError::InvalidArgument(_)), "{err:?}");
    assert!(err.to_string().contains("image 0:"));
}

// ---------------------------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------------------------

#[test]
fn png_rgb_passes_idat_through_with_predictor() {
    let png = build_png(&PngSpec {
        sub_filter: true,
        split_idat: true,
        ..png_rgb()
    });
    let pdf = build(&[&png], &px_opts());
    assert!(contains(&pdf, b"/Predictor 15"));
    assert!(contains(&pdf, b"/FlateDecode"));
    assert!(!contains(&pdf, b"/SMask"));
    // The compressed data is the concatenated IDAT payload, untouched.
    let mut idat = Vec::new();
    let mut pos = 8;
    while pos + 8 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        if &png[pos + 4..pos + 8] == b"IDAT" {
            idat.extend_from_slice(&png[pos + 8..pos + 8 + len]);
        }
        pos += 12 + len;
    }
    assert!(contains(&pdf, &idat));
    let doc = Document::open(pdf, None).unwrap();
    near_page(&doc, 0, W as f32, H as f32);
    assert_corners(&render72(&doc, 0), CORNERS, 2);
}

#[test]
fn png_gray_8_and_16_bit() {
    let g8 = PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 0,
        rows: gray_pixels(),
        ..PngSpec::default()
    };
    let g16 = PngSpec {
        depth: 16,
        rows: gray_pixels().iter().flat_map(|&v| [v, v]).collect(),
        ..g8.clone()
    };
    for spec in [g8, g16] {
        let pdf = build(&[&build_png(&spec)], &px_opts());
        let img = render72(&Document::open(pdf, None).unwrap(), 0);
        for (i, (x, y)) in [(2, 2), (W - 3, 2), (2, H - 3), (W - 3, H - 3)]
            .into_iter()
            .enumerate()
        {
            let g = GRAY_LEVELS[i];
            assert_near(px(&img, x, y), [g, g, g], 3, "gray corner");
        }
    }
}

#[test]
fn png_rgb_16_bit() {
    let spec = PngSpec {
        depth: 16,
        rows: rgb_pixels().iter().flat_map(|&v| [v, v]).collect(),
        ..png_rgb()
    };
    let doc = one(&build_png(&spec), &px_opts());
    assert_corners(&render72(&doc, 0), CORNERS, 3);
}

#[test]
fn png_palette_depths() {
    for depth in [8u8, 4, 2] {
        // Indices 0..3 are the corner colours; the background uses index 3 for depth 2 (only
        // four entries), else a gray entry 4.
        let bg = if depth == 2 { 3 } else { 4 };
        let mut indices = Vec::new();
        for y in 0..H {
            for x in 0..W {
                indices.push(corner_at(x, y, W, H).map_or(bg, |c| c as u8));
            }
        }
        let per_byte = 8 / usize::from(depth);
        let mut rows = Vec::new();
        for row in indices.chunks(W) {
            for group in row.chunks(per_byte) {
                let mut byte = 0u8;
                for (i, &v) in group.iter().enumerate() {
                    byte |= v << (8 - usize::from(depth) * (i + 1));
                }
                rows.push(byte);
            }
        }
        let mut plte: Vec<u8> = CORNERS.iter().flatten().copied().collect();
        if depth != 2 {
            plte.extend_from_slice(&GRAY);
        }
        let png = build_png(&PngSpec {
            w: W,
            h: H,
            depth,
            color: 3,
            rows,
            plte: Some(plte),
            ..PngSpec::default()
        });
        let pdf = build(&[&png], &px_opts());
        assert!(contains(&pdf, b"/Indexed"), "depth {depth}");
        assert!(contains(&pdf, b"/Predictor 15"), "depth {depth}");
        let img = render72(&Document::open(pdf, None).unwrap(), 0);
        let expected = if depth == 2 {
            [RED, GREEN, BLUE, YELLOW]
        } else {
            CORNERS
        };
        assert_corners(&img, expected, 2);
        if depth != 2 {
            assert_near(px(&img, W / 2, H / 2), GRAY, 2, "palette background");
        }
    }
}

#[test]
fn png_rgb_color_key_transparency() {
    // Make the gray background the colour key: it must render white (the page).
    let mut spec = png_rgb();
    spec.trns = Some(vec![0, 128, 0, 128, 0, 128]);
    let pdf = build(&[&build_png(&spec)], &px_opts());
    assert!(contains(&pdf, b"/Mask"));
    assert!(
        contains(&pdf, b"/Predictor 15"),
        "colour key still passes through"
    );
    let img = render72(&Document::open(pdf, None).unwrap(), 0);
    assert_near(
        px(&img, W / 2, H / 2),
        WHITE,
        2,
        "keyed pixel is transparent",
    );
    assert_near(px(&img, 2, 2), RED, 2, "other pixels stay");
}

#[test]
fn png_gray_color_key_transparency() {
    let mut spec = PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 0,
        rows: gray_pixels(),
        ..PngSpec::default()
    };
    spec.trns = Some(vec![0, 128]);
    let img = render72(&one(&build_png(&spec), &px_opts()), 0);
    assert_near(
        px(&img, W / 2, H / 2),
        WHITE,
        2,
        "keyed pixel is transparent",
    );
    assert_near(px(&img, 2, 2), [20, 20, 20], 3, "other pixels stay");
}

#[test]
fn png_rgba_gets_soft_mask() {
    let mut rows = Vec::new();
    for y in 0..H {
        for x in 0..W {
            let [r, g, b] = corner_at(x, y, W, H).map_or(GRAY, |c| CORNERS[c]);
            // The right half is fully transparent, the bottom-left corner half transparent.
            let alpha = if x >= W / 2 {
                0
            } else if y >= H - BLOCK && x < BLOCK {
                128
            } else {
                255
            };
            rows.extend_from_slice(&[r, g, b, alpha]);
        }
    }
    let png = build_png(&PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 6,
        rows,
        ..PngSpec::default()
    });
    let pdf = build(&[&png], &px_opts());
    assert!(contains(&pdf, b"/SMask"));
    let img = render72(&Document::open(pdf, None).unwrap(), 0);
    assert_near(px(&img, 2, 2), RED, 2, "opaque");
    assert_near(px(&img, W - 3, 2), WHITE, 2, "transparent");
    assert_near(
        px(&img, 2, H - 3),
        [128, 128, 255],
        4,
        "half transparent blue over white",
    );
}

#[test]
fn png_rgba_all_opaque_has_no_soft_mask() {
    let rows: Vec<u8> = rgb_pixels()
        .chunks(3)
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    let png = build_png(&PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 6,
        rows,
        ..PngSpec::default()
    });
    let pdf = build(&[&png], &px_opts());
    assert!(!contains(&pdf, b"/SMask"));
    assert_corners(
        &render72(&Document::open(pdf, None).unwrap(), 0),
        CORNERS,
        2,
    );
}

#[test]
fn png_gray_alpha_and_16_bit_rgba() {
    let ga: Vec<u8> = gray_pixels().iter().flat_map(|&g| [g, 255]).collect();
    let gray_alpha = build_png(&PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 4,
        rows: ga,
        ..PngSpec::default()
    });
    let img = render72(&one(&gray_alpha, &px_opts()), 0);
    assert_near(px(&img, 2, 2), [20, 20, 20], 3, "gray+alpha");

    let rgba16: Vec<u8> = rgb_pixels()
        .chunks(3)
        .flat_map(|p| [p[0], p[0], p[1], p[1], p[2], p[2], 255, 255])
        .collect();
    let png16 = build_png(&PngSpec {
        w: W,
        h: H,
        depth: 16,
        color: 6,
        rows: rgba16,
        ..PngSpec::default()
    });
    assert_corners(&render72(&one(&png16, &px_opts()), 0), CORNERS, 2);
}

#[test]
fn png_palette_with_transparency_is_decoded_with_soft_mask() {
    // Palette entry 4 (the gray background) is fully transparent.
    let mut indices = Vec::new();
    for y in 0..H {
        for x in 0..W {
            indices.push(corner_at(x, y, W, H).map_or(4u8, |c| c as u8));
        }
    }
    let mut plte: Vec<u8> = CORNERS.iter().flatten().copied().collect();
    plte.extend_from_slice(&GRAY);
    let png = build_png(&PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 3,
        rows: indices,
        plte: Some(plte),
        trns: Some(vec![255, 255, 255, 255, 0]),
        ..PngSpec::default()
    });
    let pdf = build(&[&png], &px_opts());
    assert!(contains(&pdf, b"/SMask"));
    assert!(!contains(&pdf, b"/Indexed"));
    let img = render72(&Document::open(pdf, None).unwrap(), 0);
    assert_near(px(&img, 2, 2), RED, 2, "opaque entry");
    assert_near(px(&img, W / 2, H / 2), WHITE, 2, "transparent entry");
}

#[test]
fn png_palette_with_opaque_trns_still_passes_through() {
    let mut plte: Vec<u8> = CORNERS.iter().flatten().copied().collect();
    plte.extend_from_slice(&GRAY);
    let indices: Vec<u8> = (0..W * H).map(|i| (i % 4) as u8).collect();
    let png = build_png(&PngSpec {
        w: W,
        h: H,
        depth: 8,
        color: 3,
        rows: indices,
        plte: Some(plte),
        trns: Some(vec![255; 5]),
        ..PngSpec::default()
    });
    let pdf = build(&[&png], &px_opts());
    assert!(contains(&pdf, b"/Indexed") && !contains(&pdf, b"/SMask"));
}

#[test]
fn png_interlaced_is_decoded() {
    let png = build_png(&PngSpec {
        interlaced: true,
        ..png_rgb()
    });
    let pdf = build(&[&png], &px_opts());
    assert!(
        !contains(&pdf, b"/Predictor"),
        "interlaced data cannot pass through"
    );
    let doc = Document::open(pdf, None).unwrap();
    near_page(&doc, 0, W as f32, H as f32);
    assert_corners(&render72(&doc, 0), CORNERS, 2);
}

#[test]
fn png_from_the_png_crate_encoder() {
    // Adaptive filtering, a different zlib stream and a real encoder's chunk layout.
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, W as u32, H as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_filter(png::Filter::Adaptive);
        enc.set_pixel_dims(Some(png::PixelDimensions {
            xppu: 2835,
            yppu: 2835,
            unit: png::Unit::Meter,
        }));
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&rgb_pixels()).unwrap();
    }
    let pdf = build(&[&out], &ImagesOptions::default());
    assert!(contains(&pdf, b"/Predictor 15"));
    let doc = Document::open(pdf, None).unwrap();
    // 2835 pixels per metre is 72.009 dpi.
    near_page(&doc, 0, 16.0, 12.0);
    assert_corners(&render72(&doc, 0), CORNERS, 2);
}

#[test]
fn png_corruption_is_rejected_up_front() {
    let good = build_png(&png_rgb());
    // Truncated in the middle of the compressed data.
    let idat = good.windows(4).position(|w| w == b"IDAT").unwrap();
    let cut = &good[..idat + 12];
    let err = expect_err(&[&good, cut], &px_opts());
    assert_eq!(err.code(), "invalid-argument");
    assert!(err.to_string().contains("image 1:"), "{err}");

    // Bad IDAT checksum.
    let mut bad_crc = good.clone();
    let end = good.windows(4).position(|w| w == b"IEND").unwrap();
    bad_crc[end - 5] ^= 0xFF; // last byte of the IDAT payload's CRC
    assert_eq!(
        expect_err(&[&bad_crc], &px_opts()).code(),
        "invalid-argument"
    );

    // Valid checksum but the deflate stream is garbage.
    let mut garbage = good[..33].to_vec();
    garbage.extend(png_chunk(
        b"IDAT",
        &[0x78, 0x9C, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
    ));
    garbage.extend(png_chunk(b"IEND", &[]));
    assert_eq!(
        expect_err(&[&garbage], &px_opts()).code(),
        "invalid-argument"
    );

    // Too little pixel data for the declared height.
    let short = build_png(&PngSpec {
        h: H,
        rows: rgb_pixels()[..W * 3 * (H - 2)].to_vec(),
        ..png_rgb()
    });
    let err = expect_err(&[&short], &px_opts());
    assert!(err.to_string().contains("truncated"), "{err}");

    // A scanline filter byte outside 0..=4.
    let mut bad_filter = Vec::new();
    for row in rgb_pixels().chunks(W * 3) {
        bad_filter.push(9);
        bad_filter.extend_from_slice(row);
    }
    let mut png = good[..33].to_vec();
    png.extend(png_chunk(b"IDAT", &zlib(&bad_filter)));
    png.extend(png_chunk(b"IEND", &[]));
    assert!(
        expect_err(&[&png], &px_opts())
            .to_string()
            .contains("filter")
    );
}

#[test]
fn png_oversized_dimensions_are_rejected_without_allocating() {
    for interlaced in [false, true] {
        let mut ihdr = 0x7FFF_FFFFu32.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, u8::from(interlaced)]);
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend(png_chunk(b"IHDR", &ihdr));
        png.extend(png_chunk(b"IDAT", &zlib(&[0; 16])));
        png.extend(png_chunk(b"IEND", &[]));
        let err = expect_err(&[&png], &px_opts());
        assert!(matches!(err, EngineError::Unsupported(_)), "{err:?}");
    }
    // Within the pass-through cap but far more data than the file has.
    let mut ihdr = 16_384u32.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&16_384u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend(png_chunk(b"IHDR", &ihdr));
    png.extend(png_chunk(b"IDAT", &zlib(&[0; 16])));
    png.extend(png_chunk(b"IEND", &[]));
    assert_eq!(expect_err(&[&png], &px_opts()).code(), "invalid-argument");
    // And interlaced at that size is refused instead of decoded.
    let mut ihdr = 16_384u32.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&16_384u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 1]);
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend(png_chunk(b"IHDR", &ihdr));
    png.extend(png_chunk(b"IDAT", &zlib(&[0; 16])));
    assert_eq!(expect_err(&[&png], &px_opts()).code(), "unsupported");
}

// ---------------------------------------------------------------------------------------------
// BMP and GIF
// ---------------------------------------------------------------------------------------------

#[test]
fn bmp_24_bit_renders_upright() {
    let doc = one(&bmp_rgb24(None), &px_opts());
    near_page(&doc, 0, W as f32, H as f32);
    assert_corners(&render72(&doc, 0), CORNERS, 2);
}

#[test]
fn bmp_resolution_sets_the_page_size() {
    // 11811 pixels per metre is 300 dpi.
    let doc = one(&bmp_rgb24(Some(11811)), &ImagesOptions::default());
    near_page(&doc, 0, 16.0 * 72.0 / 300.0, 12.0 * 72.0 / 300.0);
}

#[test]
fn gif_first_frame_renders() {
    let doc = one(&gif_image(None), &px_opts());
    near_page(&doc, 0, W as f32, H as f32);
    let img = render72(&doc, 0);
    assert_corners(&img, CORNERS, 2);
    assert_near(px(&img, W / 2, H / 2), GRAY, 2, "background");
}

#[test]
fn gif_transparent_index_is_see_through() {
    let img = render72(&one(&gif_image(Some(4)), &px_opts()), 0);
    assert_near(px(&img, W / 2, H / 2), WHITE, 2, "transparent background");
    assert_near(px(&img, 2, 2), RED, 2, "opaque corner");
}

#[test]
fn bmp_and_gif_errors() {
    let bmp = bmp_rgb24(None);
    // Compressed BMPs are not supported.
    let mut rle = bmp.clone();
    rle[30..34].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(expect_err(&[&rle], &px_opts()).code(), "unsupported");
    // Pixel data cut short.
    let err = expect_err(&[&bmp[..bmp.len() - 20]], &px_opts());
    assert_eq!(err.code(), "invalid-argument");
    // A GIF cut inside the image data.
    let gif = gif_image(None);
    let err = expect_err(&[&gif[..gif.len() - 30]], &px_opts());
    assert_eq!(err.code(), "invalid-argument");
}

// ---------------------------------------------------------------------------------------------
// Page sizes
// ---------------------------------------------------------------------------------------------

#[test]
fn default_dpi_is_96() {
    let doc = one(&jpeg_rgb(), &ImagesOptions::default());
    near_page(&doc, 0, 12.0, 9.0);
}

#[test]
fn explicit_dpi_sets_the_page_size() {
    let opts = ImagesOptions {
        dpi: 144.0,
        ..ImagesOptions::default()
    };
    near_page(&one(&jpeg_rgb(), &opts), 0, 8.0, 6.0);
}

#[test]
fn jfif_density_overrides_dpi() {
    let jpeg = jpeg_with(&rgb_pixels(), W, H, ColorType::Rgb, |e| {
        e.set_density(PixelDensity {
            density: (150, 150),
            unit: PixelDensityUnit::Inches,
        })
    });
    // 16 px at 150 dpi = 7.68 pt, whatever `dpi` says.
    near_page(&one(&jpeg, &ImagesOptions::default()), 0, 7.68, 5.76);
    near_page(&one(&jpeg, &px_opts()), 0, 7.68, 5.76);

    let metric = jpeg_with(&rgb_pixels(), W, H, ColorType::Rgb, |e| {
        e.set_density(PixelDensity {
            density: (118, 118),
            unit: PixelDensityUnit::Centimeters,
        })
    });
    // 118 dots per cm is 299.72 dpi.
    near_page(
        &one(&metric, &px_opts()),
        0,
        16.0 * 72.0 / 299.72,
        12.0 * 72.0 / 299.72,
    );

    // An aspect ratio is not a resolution.
    let aspect = jpeg_with(&rgb_pixels(), W, H, ColorType::Rgb, |e| {
        e.set_density(PixelDensity {
            density: (1, 1),
            unit: PixelDensityUnit::PixelAspectRatio,
        })
    });
    near_page(&one(&aspect, &px_opts()), 0, 16.0, 12.0);
}

#[test]
fn phys_chunk_overrides_dpi() {
    let spec = PngSpec {
        phys: Some((11811, 11811, 1)),
        ..png_rgb()
    };
    near_page(&one(&build_png(&spec), &px_opts()), 0, 3.84, 2.88);
    // Unit 0 (unknown) is ignored.
    let spec = PngSpec {
        phys: Some((11811, 11811, 0)),
        ..png_rgb()
    };
    near_page(&one(&build_png(&spec), &px_opts()), 0, 16.0, 12.0);
}

#[test]
fn margin_grows_the_image_page() {
    let opts = ImagesOptions {
        margin: 10.0,
        ..px_opts()
    };
    let doc = one(&jpeg_rgb(), &opts);
    near_page(&doc, 0, 36.0, 32.0);
    let img = render72(&doc, 0);
    assert_near(px(&img, 3, 3), WHITE, 2, "margin is blank");
    assert_near(px(&img, 12, 12), RED, 40, "image starts after the margin");
    assert_near(
        px(&img, 36 - 12, 32 - 12),
        YELLOW,
        40,
        "image ends before the margin",
    );
}

#[test]
fn huge_pages_are_scaled_down_uniformly() {
    let png = build_png(&PngSpec {
        w: 20_000,
        h: 10,
        depth: 8,
        color: 0,
        rows: vec![200; 20_000 * 10],
        ..PngSpec::default()
    });
    let doc = one(&png, &px_opts());
    // 20000 x 10 pt scaled by 0.72.
    near_page(&doc, 0, 14_400.0, 7.2);
    // The margin scales with the page.
    let opts = ImagesOptions {
        margin: 100.0,
        ..px_opts()
    };
    let doc = one(&png, &opts);
    let scale = 14_400.0 / 20_200.0;
    near_page(&doc, 0, 14_400.0, 210.0 * scale);
}

#[test]
fn named_paper_sizes_and_orientation() {
    let landscape = jpeg_rgb(); // 16 x 12
    let portrait = jpeg_with(&rgb_pixels()[..12 * 16 * 3], 12, 16, ColorType::Rgb, |_| {});
    let square = jpeg_with(&vec![200u8; 10 * 10 * 3], 10, 10, ColorType::Rgb, |_| {});
    let cases = [
        (PaperSize::A4, 595.28, 841.89),
        (PaperSize::A3, 841.89, 1190.55),
        (PaperSize::A5, 419.53, 595.28),
        (PaperSize::Letter, 612.0, 792.0),
        (PaperSize::Legal, 612.0, 1008.0),
    ];
    for (paper, w, h) in cases {
        let opts = ImagesOptions {
            page_size: PageSizeSpec::Named(paper),
            ..ImagesOptions::default()
        };
        near_page(&one(&portrait, &opts), 0, w, h);
        near_page(&one(&landscape, &opts), 0, h, w);
        near_page(&one(&square, &opts), 0, w, h);
    }
    // Custom sizes turn too.
    let opts = ImagesOptions {
        page_size: PageSizeSpec::Custom(200.0, 100.0),
        ..ImagesOptions::default()
    };
    near_page(&one(&portrait, &opts), 0, 100.0, 200.0);
    near_page(&one(&landscape, &opts), 0, 200.0, 100.0);
}

#[test]
fn fixed_paper_scales_and_centres() {
    let opts = ImagesOptions {
        page_size: PageSizeSpec::Named(PaperSize::Letter),
        ..ImagesOptions::default()
    };
    // 16x12 on a 792x612 landscape page: width-limited, 49.5x scale, 594 pt tall.
    let doc = one(&jpeg_rgb(), &opts);
    near_page(&doc, 0, 792.0, 612.0);
    let img = render72(&doc, 0);
    assert_near(px(&img, 396, 4), WHITE, 2, "letterbox above");
    assert_near(px(&img, 396, 612 - 5), WHITE, 2, "letterbox below");
    assert_near(px(&img, 396, 306), GRAY, 40, "image in the middle");
    assert_near(px(&img, 10, 12), RED, 40, "image touches the left edge");
    assert_near(
        px(&img, 792 - 10, 612 - 12),
        YELLOW,
        40,
        "image touches the right edge",
    );

    // A margin of 36 leaves 720x540: the image fills it exactly.
    let opts = ImagesOptions {
        margin: 36.0,
        ..opts
    };
    let img = render72(&one(&jpeg_rgb(), &opts), 0);
    assert_near(px(&img, 20, 20), WHITE, 2, "margin");
    assert_near(px(&img, 40, 40), RED, 40, "image corner");
    assert_near(px(&img, 792 - 40, 612 - 40), YELLOW, 40, "image corner");
}

#[test]
fn fixed_paper_scales_small_images_up_and_big_ones_down() {
    let big = png_with_size(3000, 2000);
    let opts = ImagesOptions {
        page_size: PageSizeSpec::Named(PaperSize::A4),
        margin: 20.0,
        ..ImagesOptions::default()
    };
    let doc = one(&big, &opts);
    near_page(&doc, 0, 841.89, 595.28);
    let img = doc.render(0, 72.0).unwrap();
    // 801.89 x 555.28 available, 3:2 image: height-limited, 832.92 wide? No: width-limited.
    assert_near(px(&img, 5, 5), WHITE, 2, "margin");
    assert_near(
        px(&img, 25, 300),
        [200, 200, 200],
        3,
        "image reaches the margin",
    );
}

fn png_with_size(w: usize, h: usize) -> Vec<u8> {
    build_png(&PngSpec {
        w,
        h,
        depth: 8,
        color: 0,
        rows: vec![200; w * h],
        ..PngSpec::default()
    })
}

// ---------------------------------------------------------------------------------------------
// EXIF orientation
// ---------------------------------------------------------------------------------------------

/// Displayed corners (TL, TR, BL, BR) of the stored test image for each EXIF orientation.
fn displayed(orientation: u16) -> [[u8; 3]; 4] {
    let [tl, tr, bl, br] = CORNERS;
    match orientation {
        1 => [tl, tr, bl, br],
        2 => [tr, tl, br, bl],
        3 => [br, bl, tr, tl],
        4 => [bl, br, tl, tr],
        5 => [tl, bl, tr, br],
        6 => [bl, tl, br, tr],
        7 => [br, tr, bl, tl],
        8 => [tr, br, tl, bl],
        _ => unreachable!(),
    }
}

#[test]
fn exif_orientation_in_jpegs_all_eight_both_byte_orders() {
    for little in [true, false] {
        for orientation in 1..=8u16 {
            let jpeg = jpeg_with_exif(&jpeg_rgb(), &exif_tiff(orientation, little));
            let pdf = build(&[&jpeg], &px_opts());
            assert!(contains(&pdf, &jpeg), "pixels are never re-encoded");
            let doc = Document::open(pdf, None).unwrap();
            if orientation >= 5 {
                near_page(&doc, 0, H as f32, W as f32);
            } else {
                near_page(&doc, 0, W as f32, H as f32);
            }
            assert_corners(&render72(&doc, 0), displayed(orientation), 45);
        }
    }
}

#[test]
fn exif_orientation_in_pngs_all_eight_both_byte_orders() {
    for little in [true, false] {
        for orientation in 1..=8u16 {
            let spec = PngSpec {
                exif: Some(exif_tiff(orientation, little)),
                ..png_rgb()
            };
            let doc = one(&build_png(&spec), &px_opts());
            if orientation >= 5 {
                near_page(&doc, 0, H as f32, W as f32);
            } else {
                near_page(&doc, 0, W as f32, H as f32);
            }
            assert_corners(&render72(&doc, 0), displayed(orientation), 2);
        }
    }
}

#[test]
fn exif_orientation_applies_to_decoded_images_too() {
    let spec = PngSpec {
        interlaced: true,
        exif: Some(exif_tiff(6, true)),
        ..png_rgb()
    };
    let doc = one(&build_png(&spec), &px_opts());
    near_page(&doc, 0, H as f32, W as f32);
    assert_corners(&render72(&doc, 0), displayed(6), 2);
}

#[test]
fn exif_orientation_on_fixed_paper_uses_the_displayed_shape() {
    // Stored landscape, displayed portrait: the A4 page is portrait.
    let jpeg = jpeg_with_exif(&jpeg_rgb(), &exif_tiff(6, false));
    let opts = ImagesOptions {
        page_size: PageSizeSpec::Named(PaperSize::A4),
        ..ImagesOptions::default()
    };
    let doc = one(&jpeg, &opts);
    near_page(&doc, 0, 595.28, 841.89);
    let img = render72(&doc, 0);
    // 12x16 displayed on 595x842: width-limited, about 595 x 794 centred, so no side bars.
    assert_near(px(&img, 5, 10), WHITE, 2, "bar above");
    assert_near(px(&img, 5, 30), displayed(6)[0], 45, "top-left");
}

#[test]
fn malformed_exif_is_ignored() {
    let good = exif_tiff(6, true);
    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"II*\0".to_vec(),
        b"II*\0\xFF\xFF\xFF\xFF".to_vec(),
        // IFD offset pointing outside the data.
        {
            let mut t = good.clone();
            t[4..8].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
            t
        },
        // Entry count far larger than the data.
        {
            let mut t = good.clone();
            t[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
            t
        },
        // Orientation value out of range.
        exif_tiff(0, true),
        exif_tiff(9, true),
        exif_tiff(0xFFFF, false),
        // Wrong type.
        {
            let mut t = good.clone();
            t[12] = 2;
            t
        },
        b"XX*\0\x08\0\0\0".to_vec(),
    ];
    // Every truncation of a good one.
    for n in 0..good.len() {
        cases.push(good[..n].to_vec());
    }
    for tiff in cases {
        // Damaged EXIF may or may not still yield a valid orientation; it must never fail.
        let jpeg = jpeg_with_exif(&jpeg_rgb(), &tiff);
        let spec = PngSpec {
            exif: Some(tiff),
            ..png_rgb()
        };
        for doc in [one(&jpeg, &px_opts()), one(&build_png(&spec), &px_opts())] {
            let size = doc.page_size(0).unwrap();
            let (w, h) = (size.width.round() as usize, size.height.round() as usize);
            assert!((w, h) == (W, H) || (w, h) == (H, W), "{w}x{h}");
        }
    }
}

#[test]
fn exif_orientation_loops_cannot_run_away() {
    // A 64 KiB blob of 0x12 0x01 pairs: entry counts and offsets are all plausible.
    let mut tiff = b"MM\0*\0\0\0\x08\xFF\xFF".to_vec();
    tiff.extend((0..60_000).map(|i| if i % 2 == 0 { 0x01 } else { 0x12 }));
    let jpeg = jpeg_with_exif(&jpeg_rgb(), &tiff);
    let _ = images_to_pdf(&[&jpeg], &px_opts());
}

// ---------------------------------------------------------------------------------------------
// Multiple images, errors, robustness
// ---------------------------------------------------------------------------------------------

#[test]
fn one_page_per_image_in_order() {
    let a = jpeg_rgb(); // 16 x 12
    let b = build_png(&png_rgb());
    let c = png_with_size(30, 20);
    let d = bmp_rgb24(None);
    let e = gif_image(None);
    let pdf = build(&[&c, &a, &b, &d, &e], &px_opts());
    let doc = Document::open(pdf, None).unwrap();
    assert_eq!(doc.page_count(), 5);
    near_page(&doc, 0, 30.0, 20.0);
    near_page(&doc, 1, 16.0, 12.0);
    assert_corners(&render72(&doc, 1), CORNERS, 40);
    assert_corners(&render72(&doc, 2), CORNERS, 2);
    assert_corners(&render72(&doc, 3), CORNERS, 2);
    assert_corners(&render72(&doc, 4), CORNERS, 2);
}

#[test]
fn each_image_gets_its_own_page_size_on_fixed_paper() {
    let landscape = jpeg_rgb();
    let portrait = jpeg_with(&rgb_pixels()[..12 * 16 * 3], 12, 16, ColorType::Rgb, |_| {});
    let opts = ImagesOptions {
        page_size: PageSizeSpec::Named(PaperSize::A4),
        ..ImagesOptions::default()
    };
    let doc = Document::open(build(&[&portrait, &landscape, &portrait], &opts), None).unwrap();
    near_page(&doc, 0, 595.28, 841.89);
    near_page(&doc, 1, 841.89, 595.28);
    near_page(&doc, 2, 595.28, 841.89);
}

#[test]
fn compress_option_produces_a_valid_smaller_or_equal_file() {
    let png = build_png(&PngSpec {
        interlaced: true,
        ..png_rgb()
    });
    let plain = build(&[&png], &px_opts());
    let packed = build(
        &[&png],
        &ImagesOptions {
            save: SaveOptions { compress: true },
            ..px_opts()
        },
    );
    assert!(packed.len() <= plain.len());
    assert_corners(
        &render72(&Document::open(packed, None).unwrap(), 0),
        CORNERS,
        2,
    );
}

#[test]
fn empty_list_is_an_error() {
    let err = expect_err(&[], &ImagesOptions::default());
    assert_eq!(err.code(), "invalid-argument");
}

#[test]
fn unrecognised_and_unsupported_formats_name_the_image() {
    let jpeg = jpeg_rgb();
    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&[8, 0, 0, 0, 0, 0]);
    let mut webp = b"RIFF\x10\0\0\0WEBPVP8 ".to_vec();
    webp.extend_from_slice(&[0; 8]);
    let mut heic = vec![0, 0, 0, 24];
    heic.extend_from_slice(b"ftypheic");
    heic.extend_from_slice(&[0; 12]);
    let pdf = b"%PDF-1.4\n";
    let samples: [(&[u8], &str); 5] = [
        (b"definitely not an image", "unrecognised"),
        (&tiff, "TIFF"),
        (&webp, "WebP"),
        (&heic, "HEIC"),
        (pdf, "unrecognised"),
    ];
    for (data, what) in samples {
        let err = expect_err(&[&jpeg, &jpeg, data], &px_opts());
        assert_eq!(err.code(), "unsupported", "{what}");
        assert!(err.to_string().contains("image 2: "), "{what}: {err}");
    }
    let err = expect_err(&[b"" as &[u8]], &px_opts());
    assert_eq!(err.code(), "invalid-argument");
    assert!(err.to_string().contains("image 0: "));
}

#[test]
fn image_signature_beats_anything_else() {
    // A PNG is a PNG whatever the caller thinks it is, and a JPEG renamed from nothing is one.
    let png = build_png(&png_rgb());
    near_page(&one(&png, &px_opts()), 0, W as f32, H as f32);
}

#[test]
fn invalid_options_are_rejected() {
    let jpeg = jpeg_rgb();
    let bad: Vec<ImagesOptions> = vec![
        ImagesOptions {
            margin: -1.0,
            ..ImagesOptions::default()
        },
        ImagesOptions {
            margin: f32::NAN,
            ..ImagesOptions::default()
        },
        ImagesOptions {
            margin: f32::INFINITY,
            ..ImagesOptions::default()
        },
        ImagesOptions {
            dpi: 0.0,
            ..ImagesOptions::default()
        },
        ImagesOptions {
            dpi: -72.0,
            ..ImagesOptions::default()
        },
        ImagesOptions {
            dpi: f32::NAN,
            ..ImagesOptions::default()
        },
        ImagesOptions {
            page_size: PageSizeSpec::Custom(0.0, 100.0),
            ..ImagesOptions::default()
        },
        ImagesOptions {
            page_size: PageSizeSpec::Custom(100.0, -5.0),
            ..ImagesOptions::default()
        },
        ImagesOptions {
            page_size: PageSizeSpec::Custom(f32::NAN, 100.0),
            ..ImagesOptions::default()
        },
        ImagesOptions {
            page_size: PageSizeSpec::Custom(f32::INFINITY, 100.0),
            ..ImagesOptions::default()
        },
        ImagesOptions {
            page_size: PageSizeSpec::Custom(20_000.0, 100.0),
            ..ImagesOptions::default()
        },
        // Margins that leave no room.
        ImagesOptions {
            page_size: PageSizeSpec::Custom(100.0, 200.0),
            margin: 50.0,
            ..ImagesOptions::default()
        },
        ImagesOptions {
            page_size: PageSizeSpec::Named(PaperSize::A4),
            margin: 400.0,
            ..ImagesOptions::default()
        },
    ];
    for opts in bad {
        let err = expect_err(&[&jpeg], &opts);
        assert_eq!(err.code(), "invalid-argument", "{opts:?}: {err}");
    }
}

#[test]
fn absurd_resolutions_do_not_produce_degenerate_pages() {
    let jpeg = jpeg_rgb();
    let opts = ImagesOptions {
        dpi: 1.0e12,
        ..ImagesOptions::default()
    };
    assert_eq!(expect_err(&[&jpeg], &opts).code(), "invalid-argument");
    // A tiny dpi gives a huge page that is scaled down to fit.
    let opts = ImagesOptions {
        dpi: 0.001,
        ..ImagesOptions::default()
    };
    near_page(&one(&jpeg, &opts), 0, 14_400.0, 10_800.0);
}

fn lcg(seed: &mut u64) -> u8 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*seed >> 33) as u8
}

#[test]
fn truncated_and_mangled_inputs_never_panic() {
    let samples: Vec<Vec<u8>> = vec![
        jpeg_rgb(),
        jpeg_with(&gray_pixels(), W, H, ColorType::Luma, |_| {}),
        jpeg_with(&rgb_pixels(), W, H, ColorType::Rgb, |e| {
            e.set_progressive(true)
        }),
        jpeg_with_exif(&jpeg_rgb(), &exif_tiff(6, true)),
        build_png(&png_rgb()),
        build_png(&PngSpec {
            interlaced: true,
            ..png_rgb()
        }),
        build_png(&PngSpec {
            exif: Some(exif_tiff(3, false)),
            phys: Some((2835, 2835, 1)),
            ..png_rgb()
        }),
        build_png(&PngSpec {
            depth: 16,
            rows: rgb_pixels().iter().flat_map(|&v| [v, v]).collect(),
            ..png_rgb()
        }),
        bmp_rgb24(Some(3000)),
        gif_image(Some(4)),
    ];
    let mut seed = 7u64;
    for sample in &samples {
        // Every prefix.
        for n in 0..sample.len() {
            let _ = images_to_pdf(&[&sample[..n]], &px_opts());
        }
        // Flip single bytes across the first part of the file, where the headers are.
        for at in 0..sample.len().min(120) {
            let mut data = sample.clone();
            data[at] ^= 0xFF;
            let _ = images_to_pdf(&[&data], &px_opts());
            data[at] = lcg(&mut seed);
            let _ = images_to_pdf(&[&data], &px_opts());
        }
        // Valid signature followed by noise.
        for len in [0usize, 1, 7, 40, 300] {
            let mut data = sample[..sample.len().min(8)].to_vec();
            data.extend((0..len).map(|_| lcg(&mut seed)));
            let _ = images_to_pdf(&[&data], &px_opts());
        }
    }
    // Pure noise of every small size.
    for len in 0..64 {
        let data: Vec<u8> = (0..len).map(|_| lcg(&mut seed)).collect();
        let _ = images_to_pdf(&[&data], &px_opts());
    }
}

#[test]
fn output_reopens_and_survives_a_save() {
    let jpeg = jpeg_rgb();
    let png = build_png(&png_rgb());
    let doc = Document::open(build(&[&jpeg, &png], &px_opts()), None).unwrap();
    let saved = doc.save(SaveOptions { compress: true }).unwrap();
    let again = Document::open(saved, None).unwrap();
    assert_eq!(again.page_count(), 2);
    assert_corners(&render72(&again, 1), CORNERS, 2);
}
