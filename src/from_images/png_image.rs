//! PNG: pass the compressed pixel data straight through where PDF can express it, otherwise
//! decode to 8-bit.
//!
//! Non-interlaced grayscale, RGB and palette images without an alpha channel keep their
//! `IDAT` bytes as the `/FlateDecode` stream; PNG's scanline filters are exactly PDF's
//! `/Predictor 15`. The deflate stream is inflated once, capped at the expected size, so a
//! truncated or corrupt file is rejected here instead of producing a broken PDF.

use std::io::{Cursor, Read};
use std::ops::Range;

use flate2::Crc;
use flate2::read::ZlibDecoder;

use super::{
    MAX_DECODE_PIXELS, MAX_PIXELS, ParsedImage, Payload, XObject, check_dimensions, exif, invalid,
    sane_density, unsupported,
};
use crate::EngineError;
use crate::writer::PdfObj;

const SIGNATURE_LEN: usize = 8;

#[derive(Clone, Copy)]
struct Header {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    interlaced: bool,
}

impl Header {
    fn channels(self) -> u64 {
        match self.color {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        }
    }

    /// Bytes in one unfiltered scanline.
    fn row_bytes(self) -> u64 {
        (u64::from(self.width) * self.channels() * u64::from(self.depth)).div_ceil(8)
    }
}

/// What a scan of the chunk list finds.
struct Chunks {
    header: Header,
    palette: Option<Vec<u8>>,
    transparency: Option<Vec<u8>>,
    /// Pixels per metre along x and y, from `pHYs`.
    pixels_per_metre: Option<(u32, u32)>,
    orientation: Option<u8>,
    idat: Vec<Range<usize>>,
}

fn crc_ok(chunk_type_and_data: &[u8], stored: &[u8]) -> bool {
    let mut crc = Crc::new();
    crc.update(chunk_type_and_data);
    stored == crc.sum().to_be_bytes()
}

fn read_header(body: &[u8]) -> Result<Header, EngineError> {
    if body.len() != 13 {
        return Err(invalid("corrupt PNG header"));
    }
    let header = Header {
        width: u32::from_be_bytes([body[0], body[1], body[2], body[3]]),
        height: u32::from_be_bytes([body[4], body[5], body[6], body[7]]),
        depth: body[8],
        color: body[9],
        interlaced: match body[12] {
            0 => false,
            1 => true,
            _ => return Err(invalid("corrupt PNG header: bad interlace method")),
        },
    };
    let depth_ok = match header.color {
        0 => matches!(header.depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(header.depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(header.depth, 8 | 16),
        _ => false,
    };
    if !depth_ok || body[10] != 0 || body[11] != 0 {
        return Err(invalid("corrupt PNG header: bad colour type or bit depth"));
    }
    check_dimensions(header.width, header.height, MAX_PIXELS)?;
    Ok(header)
}

/// Walk the chunks, checking the CRC of every chunk that is used.
fn scan(data: &[u8]) -> Result<Chunks, EngineError> {
    let mut header = None;
    let mut chunks = Chunks {
        header: Header {
            width: 0,
            height: 0,
            depth: 8,
            color: 0,
            interlaced: false,
        },
        palette: None,
        transparency: None,
        pixels_per_metre: None,
        orientation: None,
        idat: Vec::new(),
    };

    let mut pos = SIGNATURE_LEN;
    while let Some(head) = data.get(pos..pos + 8) {
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        let body_start = pos + 8;
        let Some(body_end) = body_start.checked_add(len) else {
            break;
        };
        let (Some(body), Some(stored)) = (
            data.get(body_start..body_end),
            body_end
                .checked_add(4)
                .and_then(|end| data.get(body_end..end)),
        ) else {
            break; // truncated chunk
        };
        let checked = &data[pos + 4..body_end];
        pos = body_end + 4;

        match &kind {
            b"IHDR" if header.is_none() => {
                if !crc_ok(checked, stored) {
                    return Err(invalid("corrupt PNG: bad header checksum"));
                }
                header = Some(read_header(body)?);
            }
            _ if header.is_none() => return Err(invalid("corrupt PNG: missing header")),
            b"PLTE" => {
                if !crc_ok(checked, stored) {
                    return Err(invalid("corrupt PNG: bad palette checksum"));
                }
                chunks.palette.get_or_insert_with(|| body.to_vec());
            }
            b"tRNS" => {
                if !crc_ok(checked, stored) {
                    return Err(invalid("corrupt PNG: bad transparency checksum"));
                }
                chunks.transparency.get_or_insert_with(|| body.to_vec());
            }
            b"IDAT" => {
                if !crc_ok(checked, stored) {
                    return Err(invalid("corrupt PNG: bad image data checksum"));
                }
                chunks.idat.push(body_start..body_end);
            }
            b"pHYs" if chunks.pixels_per_metre.is_none() && crc_ok(checked, stored) => {
                if let [x0, x1, x2, x3, y0, y1, y2, y3, 1] = *body {
                    chunks.pixels_per_metre = Some((
                        u32::from_be_bytes([x0, x1, x2, x3]),
                        u32::from_be_bytes([y0, y1, y2, y3]),
                    ));
                }
            }
            b"eXIf" if chunks.orientation.is_none() && crc_ok(checked, stored) => {
                chunks.orientation = exif::orientation_from_tiff(body);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    chunks.header = header.ok_or_else(|| invalid("corrupt PNG: missing header"))?;
    if chunks.idat.is_empty() {
        return Err(invalid("truncated PNG: no image data"));
    }
    Ok(chunks)
}

/// Parse a PNG and build its image XObject.
pub(super) fn parse(data: &[u8]) -> Result<ParsedImage, EngineError> {
    let chunks = scan(data)?;
    let header = chunks.header;
    let density = chunks
        .pixels_per_metre
        .and_then(|(x, y)| sane_density(f64::from(x) * 0.0254, f64::from(y) * 0.0254));
    let xobject = match passthrough(data, &chunks)? {
        Some(xobject) => xobject,
        None => decode(data, header)?,
    };
    Ok(ParsedImage {
        width: header.width,
        height: header.height,
        orientation: chunks.orientation.unwrap_or(1),
        density,
        xobject,
    })
}

/// Samples of a `tRNS` colour key as `/Mask` ranges, for gray and RGB images.
fn colour_key(header: Header, trns: &[u8]) -> Option<PdfObj> {
    let wanted = if header.color == 0 { 2 } else { 6 };
    if trns.len() < wanted {
        return None;
    }
    let mask = if header.depth == 16 {
        u16::MAX
    } else {
        (1u16 << header.depth) - 1
    };
    let values = trns[..wanted]
        .as_chunks::<2>()
        .0
        .iter()
        .flat_map(|&pair| {
            let v = i64::from(u16::from_be_bytes(pair) & mask);
            [PdfObj::Int(v), PdfObj::Int(v)]
        })
        .collect();
    Some(PdfObj::Array(values))
}

/// The pass-through XObject, or `None` when the image has to be decoded.
fn passthrough(data: &[u8], chunks: &Chunks) -> Result<Option<XObject>, EngineError> {
    let header = chunks.header;
    if header.interlaced || !matches!(header.color, 0 | 2 | 3) {
        return Ok(None);
    }
    let mut entries = Vec::new();
    match header.color {
        3 => {
            if chunks
                .transparency
                .as_ref()
                .is_some_and(|t| t.iter().any(|&a| a != 255))
            {
                return Ok(None);
            }
            let plte = chunks
                .palette
                .as_deref()
                .filter(|p| !p.is_empty() && p.len() % 3 == 0 && p.len() <= 768)
                .ok_or_else(|| invalid("corrupt PNG: missing or bad palette"))?;
            // Pad to the full range so that every index is valid.
            let entries_n = 1usize << header.depth;
            let mut palette = plte.to_vec();
            palette.resize(entries_n * 3, 0);
            entries.push((
                b"ColorSpace".to_vec(),
                PdfObj::Array(vec![
                    PdfObj::name(b"Indexed"),
                    PdfObj::name(b"DeviceRGB"),
                    PdfObj::Int(entries_n as i64 - 1),
                    PdfObj::Str(palette),
                ]),
            ));
        }
        2 => entries.push((b"ColorSpace".to_vec(), PdfObj::name(b"DeviceRGB"))),
        _ => entries.push((b"ColorSpace".to_vec(), PdfObj::name(b"DeviceGray"))),
    }
    if header.color != 3
        && let Some(mask) = chunks
            .transparency
            .as_deref()
            .and_then(|t| colour_key(header, t))
    {
        entries.push((b"Mask".to_vec(), mask));
    }

    let mut idat = Vec::with_capacity(chunks.idat.iter().map(Range::len).sum());
    for range in &chunks.idat {
        idat.extend_from_slice(&data[range.clone()]);
    }
    validate_idat(&idat, header)?;

    let colors = if header.color == 2 { 3 } else { 1 };
    entries.push((
        b"BitsPerComponent".to_vec(),
        PdfObj::Int(i64::from(header.depth)),
    ));
    entries.push((b"Filter".to_vec(), PdfObj::name(b"FlateDecode")));
    entries.push((
        b"DecodeParms".to_vec(),
        PdfObj::Dict(vec![
            (b"Predictor".to_vec(), PdfObj::Int(15)),
            (b"Colors".to_vec(), PdfObj::Int(colors)),
            (
                b"BitsPerComponent".to_vec(),
                PdfObj::Int(i64::from(header.depth)),
            ),
            (b"Columns".to_vec(), PdfObj::Int(i64::from(header.width))),
        ]),
    ));
    Ok(Some(XObject {
        entries,
        payload: Payload::Encoded(idat),
        alpha: None,
    }))
}

/// Inflate the pixel data once, up to the expected size, checking the scanline filter bytes.
fn validate_idat(idat: &[u8], header: Header) -> Result<(), EngineError> {
    let row_len = header.row_bytes() + 1;
    let expected = row_len * u64::from(header.height);
    let mut decoder = ZlibDecoder::new(idat).take(expected);
    let mut buf = [0u8; 16 * 1024];
    let mut seen = 0u64;
    loop {
        let n = decoder
            .read(&mut buf)
            .map_err(|_| invalid("corrupt PNG: image data does not decompress"))?;
        if n == 0 {
            break;
        }
        // Each row starts with a filter type, 0 to 4.
        let first_row_start = (row_len - seen % row_len) % row_len;
        let mut at = first_row_start as usize;
        while at < n {
            if buf[at] > 4 {
                return Err(invalid("corrupt PNG: bad scanline filter"));
            }
            at += row_len as usize;
        }
        seen += n as u64;
    }
    if seen < expected {
        return Err(invalid("truncated PNG: image data is incomplete"));
    }
    Ok(())
}

/// Decode to 8-bit with the `png` crate, splitting out alpha.
fn decode(data: &[u8], header: Header) -> Result<XObject, EngineError> {
    check_dimensions(header.width, header.height, MAX_DECODE_PIXELS)?;
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.set_limits(png::Limits {
        bytes: (MAX_DECODE_PIXELS as usize) * 4 + (1 << 20),
    });
    let mut reader = decoder
        .read_info()
        .map_err(|e| invalid(format!("invalid PNG: {e}")))?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| unsupported("image is too large"))?;
    let mut buf = vec![0u8; size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| invalid(format!("invalid PNG: {e}")))?;
    buf.truncate(info.buffer_size());

    let (color_space, samples, alpha): (&[u8], Vec<u8>, Option<Vec<u8>>) = match info.color_type {
        png::ColorType::Grayscale => (b"DeviceGray", buf, None),
        png::ColorType::Rgb => (b"DeviceRGB", buf, None),
        png::ColorType::GrayscaleAlpha => {
            let (color, alpha) = split_alpha(&buf, 1);
            (b"DeviceGray", color, Some(alpha))
        }
        png::ColorType::Rgba => {
            let (color, alpha) = split_alpha(&buf, 3);
            (b"DeviceRGB", color, Some(alpha))
        }
        png::ColorType::Indexed => return Err(unsupported("unexpected indexed PNG output")),
    };
    // A soft mask only when something is actually see-through.
    let alpha = alpha.filter(|a| a.iter().any(|&v| v != 255));
    Ok(XObject {
        entries: vec![
            (b"ColorSpace".to_vec(), PdfObj::name(color_space)),
            (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
        ],
        payload: Payload::Raw(samples),
        alpha,
    })
}

/// Split interleaved `color_channels + 1` samples into colour and alpha planes.
pub(super) fn split_alpha(pixels: &[u8], color_channels: usize) -> (Vec<u8>, Vec<u8>) {
    let stride = color_channels + 1;
    let count = pixels.len() / stride;
    let mut color = Vec::with_capacity(count * color_channels);
    let mut alpha = Vec::with_capacity(count);
    for px in pixels.chunks_exact(stride) {
        color.extend_from_slice(&px[..color_channels]);
        alpha.push(px[color_channels]);
    }
    (color, alpha)
}
