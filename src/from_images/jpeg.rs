//! JPEG: read the header, embed the file unchanged as a `/DCTDecode` stream.

use super::{
    MAX_PIXELS, ParsedImage, Payload, XObject, check_dimensions, exif, invalid, sane_density,
    unsupported,
};
use crate::EngineError;
use crate::writer::PdfObj;

/// What the SOF segment says.
struct Frame {
    width: u32,
    height: u32,
    components: u8,
}

/// Parse a JPEG's header and wrap its bytes as an image XObject.
pub(super) fn parse(data: &[u8]) -> Result<ParsedImage, EngineError> {
    let mut frame = None;
    let mut adobe = false;
    let mut density = None;
    let mut orientation = None;
    let mut saw_scan = false;

    let mut pos = 2; // after SOI
    while pos < data.len() {
        if data[pos] != 0xFF {
            // Tolerate stray bytes between segments, as decoders do.
            pos += 1;
            continue;
        }
        while data.get(pos) == Some(&0xFF) {
            pos += 1; // fill bytes
        }
        let Some(&marker) = data.get(pos) else { break };
        pos += 1;
        match marker {
            0x00 | 0x01 | 0xD0..=0xD8 => continue, // no length
            0xD9 => break,                         // EOI
            _ => {}
        }
        let len = data
            .get(pos..pos + 2)
            .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
            .ok_or_else(|| invalid("truncated JPEG"))?;
        if len < 2 {
            return Err(invalid("corrupt JPEG segment"));
        }
        let body = data
            .get(pos + 2..pos + len)
            .ok_or_else(|| invalid("truncated JPEG"))?;
        pos += len;

        match marker {
            0xC0..=0xC2 if frame.is_none() => frame = Some(read_frame(body)?),
            0xC3 => return Err(unsupported("lossless JPEG is not supported")),
            0xC5..=0xC7 | 0xCD..=0xCF => {
                return Err(unsupported("hierarchical JPEG is not supported"));
            }
            0xC9..=0xCB => return Err(unsupported("arithmetic-coded JPEG is not supported")),
            0xE0 if density.is_none() => density = jfif_density(body),
            0xE1 if orientation.is_none() => orientation = exif::orientation_from_app1(body),
            0xEE if body.starts_with(b"Adobe") => adobe = true,
            0xDA => {
                saw_scan = true;
                break;
            }
            _ => {}
        }
    }

    let frame = frame.ok_or_else(|| invalid("JPEG has no frame header"))?;
    if !saw_scan {
        return Err(invalid("truncated JPEG: no image data"));
    }
    check_dimensions(frame.width, frame.height, MAX_PIXELS)?;

    let color_space: &[u8] = match frame.components {
        1 => b"DeviceGray",
        3 => b"DeviceRGB",
        _ => b"DeviceCMYK",
    };
    let mut entries = vec![
        (b"ColorSpace".to_vec(), PdfObj::name(color_space)),
        (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
        (b"Filter".to_vec(), PdfObj::name(b"DCTDecode")),
    ];
    if frame.components == 4 && adobe {
        // Adobe writes CMYK (and YCCK) JPEGs with inverted samples.
        let decode = (0..4)
            .flat_map(|_| [PdfObj::Int(1), PdfObj::Int(0)])
            .collect();
        entries.push((b"Decode".to_vec(), PdfObj::Array(decode)));
    }

    Ok(ParsedImage {
        width: frame.width,
        height: frame.height,
        orientation: orientation.unwrap_or(1),
        density,
        xobject: XObject {
            entries,
            payload: Payload::Encoded(data.to_vec()),
            alpha: None,
        },
    })
}

/// Read a baseline, extended-sequential or progressive SOF segment body.
fn read_frame(body: &[u8]) -> Result<Frame, EngineError> {
    let (&precision, rest) = body
        .split_first()
        .ok_or_else(|| invalid("corrupt JPEG frame header"))?;
    if rest.len() < 5 {
        return Err(invalid("corrupt JPEG frame header"));
    }
    let height = u32::from(u16::from_be_bytes([rest[0], rest[1]]));
    let width = u32::from(u16::from_be_bytes([rest[2], rest[3]]));
    let components = rest[4];
    if rest.len() < 5 + 3 * usize::from(components) {
        return Err(invalid("corrupt JPEG frame header"));
    }
    if precision != 8 {
        return Err(unsupported(format!(
            "{precision}-bit JPEG is not supported (only 8-bit)"
        )));
    }
    if !matches!(components, 1 | 3 | 4) {
        return Err(unsupported(format!(
            "JPEG with {components} components is not supported"
        )));
    }
    if height == 0 {
        return Err(unsupported(
            "JPEG with a deferred height (DNL) is not supported",
        ));
    }
    Ok(Frame {
        width,
        height,
        components,
    })
}

/// Resolution from a JFIF `APP0` segment, in pixels per inch, if it states one.
fn jfif_density(body: &[u8]) -> Option<(f64, f64)> {
    let rest = body.strip_prefix(b"JFIF\0")?;
    let units = *rest.get(2)?;
    let x = f64::from(u16::from_be_bytes([*rest.get(3)?, *rest.get(4)?]));
    let y = f64::from(u16::from_be_bytes([*rest.get(5)?, *rest.get(6)?]));
    match units {
        1 => sane_density(x, y),
        2 => sane_density(x * 2.54, y * 2.54),
        _ => None, // 0: only an aspect ratio
    }
}
