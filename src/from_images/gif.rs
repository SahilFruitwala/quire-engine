//! GIF: the first frame, decoded to palette indices.
//!
//! The frame's own rectangle is the image; its offset inside the logical screen is ignored.
//! A transparent colour (graphic control extension) becomes a colour-key `/Mask`.

use super::{MAX_DECODE_PIXELS, ParsedImage, Payload, XObject, check_dimensions, invalid};
use crate::EngineError;
use crate::writer::PdfObj;

const MAX_CODE_BITS: u32 = 12;
const MAX_CODES: usize = 1 << MAX_CODE_BITS;

/// A cursor over the file with checked reads.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], EngineError> {
        let end = self.pos.checked_add(n).ok_or_else(truncated)?;
        let out = self.data.get(self.pos..end).ok_or_else(truncated)?;
        self.pos = end;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, EngineError> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, EngineError> {
        let b = self.bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    /// Concatenate a chain of length-prefixed sub-blocks.
    fn sub_blocks(&mut self) -> Result<Vec<u8>, EngineError> {
        let mut out = Vec::new();
        loop {
            let len = usize::from(self.u8()?);
            if len == 0 {
                return Ok(out);
            }
            out.extend_from_slice(self.bytes(len)?);
        }
    }
}

fn truncated() -> EngineError {
    invalid("truncated GIF")
}

fn color_table(r: &mut Reader<'_>, flags: u8) -> Result<Option<Vec<u8>>, EngineError> {
    if flags & 0x80 == 0 {
        return Ok(None);
    }
    let entries = 1usize << (usize::from(flags & 7) + 1);
    Ok(Some(r.bytes(entries * 3)?.to_vec()))
}

/// Decode the first frame of a GIF.
pub(super) fn parse(data: &[u8]) -> Result<ParsedImage, EngineError> {
    let mut r = Reader { data, pos: 6 };
    r.u16()?; // logical screen width
    r.u16()?; // logical screen height
    let flags = r.u8()?;
    r.bytes(2)?; // background colour index, pixel aspect ratio
    let global = color_table(&mut r, flags)?;

    let mut transparent = None;
    loop {
        match r.u8()? {
            0x21 => {
                let label = r.u8()?;
                let block = r.sub_blocks()?;
                if label == 0xF9 && block.len() >= 4 && block[0] & 1 == 1 {
                    transparent = Some(block[3]);
                }
            }
            0x2C => break,
            0x3B => return Err(invalid("GIF has no image")),
            _ => return Err(invalid("corrupt GIF block")),
        }
    }

    r.bytes(4)?; // frame offset
    let width = u32::from(r.u16()?);
    let height = u32::from(r.u16()?);
    let frame_flags = r.u8()?;
    check_dimensions(width, height, MAX_DECODE_PIXELS)?;
    let interlaced = frame_flags & 0x40 != 0;
    let palette = color_table(&mut r, frame_flags)?
        .or(global)
        .ok_or_else(|| invalid("GIF has no colour table"))?;
    let min_code_size = r.u8()?;
    let compressed = r.sub_blocks()?;

    let expected = width as usize * height as usize;
    let mut indices = lzw_decode(&compressed, min_code_size, expected)?;
    if indices.len() < expected {
        return Err(invalid("truncated GIF: image data is incomplete"));
    }
    if interlaced {
        indices = deinterlace(&indices, width as usize, height as usize);
    }

    let mut palette = palette;
    palette.resize(256 * 3, 0);
    let mut entries = vec![
        (
            b"ColorSpace".to_vec(),
            PdfObj::Array(vec![
                PdfObj::name(b"Indexed"),
                PdfObj::name(b"DeviceRGB"),
                PdfObj::Int(255),
                PdfObj::Str(palette),
            ]),
        ),
        (b"BitsPerComponent".to_vec(), PdfObj::Int(8)),
    ];
    if let Some(index) = transparent {
        let index = PdfObj::Int(i64::from(index));
        entries.push((b"Mask".to_vec(), PdfObj::Array(vec![index.clone(), index])));
    }
    Ok(ParsedImage {
        width,
        height,
        orientation: 1,
        density: None,
        xobject: XObject {
            entries,
            payload: Payload::Raw(indices),
            alpha: None,
        },
    })
}

/// Undo GIF's four-pass row interlacing.
fn deinterlace(rows: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; rows.len()];
    let order = [(0, 8), (4, 8), (2, 4), (1, 2)]
        .into_iter()
        .flat_map(|(start, step)| (start..height).step_by(step));
    for (src, dst) in order.enumerate() {
        out[dst * width..(dst + 1) * width].copy_from_slice(&rows[src * width..(src + 1) * width]);
    }
    out
}

/// GIF-flavoured LZW (LSB-first codes of 3 to 12 bits). Stops after `limit` indices.
fn lzw_decode(data: &[u8], min_code_size: u8, limit: usize) -> Result<Vec<u8>, EngineError> {
    if !(2..=8).contains(&min_code_size) {
        return Err(invalid("corrupt GIF: bad LZW code size"));
    }
    let clear = 1u16 << min_code_size;
    let end = clear + 1;
    let mut prefix = vec![0u16; MAX_CODES];
    let mut suffix = vec![0u8; MAX_CODES];
    let mut next = usize::from(end) + 1;
    let mut code_size = u32::from(min_code_size) + 1;
    let mut previous: Option<u16> = None;
    let mut first = 0u8;

    let mut out = Vec::with_capacity(limit);
    let mut stack: Vec<u8> = Vec::new();
    let mut bits = 0u32;
    let mut bit_count = 0u32;
    let mut bytes = data.iter();

    while out.len() < limit {
        while bit_count < code_size {
            let Some(&b) = bytes.next() else {
                return Ok(out);
            };
            bits |= u32::from(b) << bit_count;
            bit_count += 8;
        }
        let code = (bits & ((1 << code_size) - 1)) as u16;
        bits >>= code_size;
        bit_count -= code_size;

        if code == clear {
            next = usize::from(end) + 1;
            code_size = u32::from(min_code_size) + 1;
            previous = None;
            continue;
        }
        if code == end {
            break;
        }
        let Some(prev) = previous else {
            if code >= clear {
                return Err(invalid("corrupt GIF: bad LZW code"));
            }
            out.push(code as u8);
            first = code as u8;
            previous = Some(code);
            continue;
        };

        stack.clear();
        let mut cursor = if usize::from(code) < next {
            code
        } else if usize::from(code) == next {
            stack.push(first); // KwKwK: previous string plus its own first character
            prev
        } else {
            return Err(invalid("corrupt GIF: bad LZW code"));
        };
        while cursor >= clear {
            stack.push(suffix[usize::from(cursor)]);
            cursor = prefix[usize::from(cursor)];
        }
        stack.push(cursor as u8);
        first = cursor as u8;
        out.extend(stack.iter().rev());

        if next < MAX_CODES {
            prefix[next] = prev;
            suffix[next] = first;
            next += 1;
            if next == (1 << code_size) && code_size < MAX_CODE_BITS {
                code_size += 1;
            }
        }
        previous = Some(code);
    }
    out.truncate(limit);
    Ok(out)
}
