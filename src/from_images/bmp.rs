//! BMP: uncompressed 8-bit palette, 24-bit and 32-bit images, decoded to raw samples.
//!
//! The alpha byte of 32-bit BMPs is ignored: it is unused in most files in the wild.

use super::{
    MAX_DECODE_PIXELS, ParsedImage, Payload, XObject, check_dimensions, invalid, sane_density,
    unsupported,
};
use crate::EngineError;
use crate::writer::PdfObj;

const FILE_HEADER_LEN: usize = 14;
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn i32_at(data: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// Decode a BMP into an image XObject.
pub(super) fn parse(data: &[u8]) -> Result<ParsedImage, EngineError> {
    let corrupt = || invalid("corrupt BMP header");
    let pixel_offset = u32_at(data, 10).ok_or_else(corrupt)? as usize;
    let dib_len = u32_at(data, FILE_HEADER_LEN).ok_or_else(corrupt)? as usize;

    // Width, signed height, bits per pixel, compression, resolution, palette size.
    let (width, signed_height, bpp, compression, ppm, colors_used, palette_entry) = if dib_len == 12
    {
        let w = i32::from(u16_at(data, 18).ok_or_else(corrupt)?);
        let h = i32::from(u16_at(data, 20).ok_or_else(corrupt)?);
        let bpp = u16_at(data, 24).ok_or_else(corrupt)?;
        (w, h, bpp, BI_RGB, None, 0, 3)
    } else if dib_len >= 40 {
        let w = i32_at(data, 18).ok_or_else(corrupt)?;
        let h = i32_at(data, 22).ok_or_else(corrupt)?;
        let bpp = u16_at(data, 28).ok_or_else(corrupt)?;
        let compression = u32_at(data, 30).ok_or_else(corrupt)?;
        let x = i32_at(data, 38).ok_or_else(corrupt)?;
        let y = i32_at(data, 42).ok_or_else(corrupt)?;
        let used = u32_at(data, 46).ok_or_else(corrupt)?;
        (w, h, bpp, compression, Some((x, y)), used, 4)
    } else {
        return Err(corrupt());
    };

    if width <= 0 || signed_height == 0 {
        return Err(invalid("BMP has a zero or negative width"));
    }
    let top_down = signed_height < 0;
    let (width, height) = (width as u32, signed_height.unsigned_abs());
    check_dimensions(width, height, MAX_DECODE_PIXELS)?;

    match compression {
        BI_RGB => {}
        BI_BITFIELDS if bpp == 32 => {
            // Only the usual BGRA layout (masks 0x00FF0000, 0x0000FF00, 0x000000FF).
            let masks = [
                u32_at(data, FILE_HEADER_LEN + 40),
                u32_at(data, FILE_HEADER_LEN + 44),
                u32_at(data, FILE_HEADER_LEN + 48),
            ];
            if masks != [Some(0x00FF_0000), Some(0x0000_FF00), Some(0x0000_00FF)] {
                return Err(unsupported(
                    "BMP with custom channel masks is not supported",
                ));
            }
        }
        _ => return Err(unsupported("compressed BMP is not supported")),
    }
    if !matches!(bpp, 8 | 24 | 32) {
        return Err(unsupported(format!("{bpp}-bit BMP is not supported")));
    }

    let stride = (u64::from(width) * u64::from(bpp)).div_ceil(32) * 4;
    let pixels = data
        .get(pixel_offset..)
        .ok_or_else(|| invalid("truncated BMP"))?;
    if (pixels.len() as u64) < stride * u64::from(height) {
        return Err(invalid("truncated BMP: pixel data is incomplete"));
    }
    let stride = stride as usize;
    let (w, h) = (width as usize, height as usize);
    let row = |y: usize| -> &[u8] {
        let src = if top_down { y } else { h - 1 - y };
        &pixels[src * stride..src * stride + stride]
    };

    let (color_space, samples) = if bpp == 8 {
        let table_at = FILE_HEADER_LEN + dib_len;
        let count = if colors_used == 0 || colors_used > 256 {
            256
        } else {
            colors_used as usize
        };
        let table = data
            .get(table_at..)
            .ok_or_else(|| invalid("truncated BMP: no palette"))?;
        let mut palette = Vec::with_capacity(256 * 3);
        for entry in table.chunks_exact(palette_entry).take(count) {
            palette.extend_from_slice(&[entry[2], entry[1], entry[0]]);
        }
        if palette.is_empty() {
            return Err(invalid("truncated BMP: no palette"));
        }
        palette.resize(256 * 3, 0);
        let mut indices = Vec::with_capacity(w * h);
        for y in 0..h {
            indices.extend_from_slice(&row(y)[..w]);
        }
        (
            PdfObj::Array(vec![
                PdfObj::name(b"Indexed"),
                PdfObj::name(b"DeviceRGB"),
                PdfObj::Int(255),
                PdfObj::Str(palette),
            ]),
            indices,
        )
    } else {
        let step = usize::from(bpp / 8);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for px in row(y)[..w * step].chunks_exact(step) {
                rgb.extend_from_slice(&[px[2], px[1], px[0]]);
            }
        }
        (PdfObj::name(b"DeviceRGB"), rgb)
    };

    let density = ppm.and_then(|(x, y)| {
        (x > 0 && y > 0)
            .then(|| sane_density(f64::from(x) * 0.0254, f64::from(y) * 0.0254))
            .flatten()
    });
    Ok(ParsedImage {
        width,
        height,
        orientation: 1,
        density,
        xobject: XObject {
            entries: vec![
                (b"ColorSpace".to_vec(), color_space),
                (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
            ],
            payload: Payload::Raw(samples),
            alpha: None,
        },
    })
}
