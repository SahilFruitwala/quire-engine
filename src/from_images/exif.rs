//! A tolerant reader for the EXIF orientation tag.
//!
//! Only IFD0's `Orientation` entry is read. Every offset and count is bounds-checked and the
//! entry loop is capped by the data length, so malformed or truncated EXIF is simply ignored.

/// The tag number of `Orientation` in IFD0.
const TAG_ORIENTATION: u16 = 0x0112;
/// Size of one IFD entry in bytes.
const ENTRY_LEN: usize = 12;

/// Byte order of a TIFF structure.
#[derive(Clone, Copy)]
struct Order {
    little: bool,
}

impl Order {
    fn u16(self, data: &[u8], at: usize) -> Option<u16> {
        let b: [u8; 2] = data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    }

    fn u32(self, data: &[u8], at: usize) -> Option<u32> {
        let b: [u8; 4] = data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }
}

/// Read the orientation (1 to 8) from a TIFF structure (`II*\0` or `MM\0*` header first).
///
/// Returns `None` when there is no orientation entry, it is out of range, or the data is
/// malformed.
pub(super) fn orientation_from_tiff(tiff: &[u8]) -> Option<u8> {
    let order = match tiff.get(..4)? {
        [0x49, 0x49, 0x2A, 0x00] => Order { little: true },
        [0x4D, 0x4D, 0x00, 0x2A] => Order { little: false },
        _ => return None,
    };
    let ifd = usize::try_from(order.u32(tiff, 4)?).ok()?;
    let count = usize::from(order.u16(tiff, ifd)?);
    // The count cannot be trusted: never look at more entries than the data can hold.
    let count = count.min(tiff.len() / ENTRY_LEN);
    for index in 0..count {
        let entry = ifd
            .checked_add(2)?
            .checked_add(index.checked_mul(ENTRY_LEN)?)?;
        if order.u16(tiff, entry)? != TAG_ORIENTATION {
            continue;
        }
        let kind = order.u16(tiff, entry + 2)?;
        let value = match kind {
            // SHORT: the value sits in the first two bytes of the value field.
            3 => u32::from(order.u16(tiff, entry + 8)?),
            // LONG, tolerated for sloppy writers.
            4 => order.u32(tiff, entry + 8)?,
            _ => return None,
        };
        return u8::try_from(value).ok().filter(|v| (1..=8).contains(v));
    }
    None
}

/// Read the orientation from the payload of a JPEG `APP1` segment (`Exif\0\0` first).
pub(super) fn orientation_from_app1(segment: &[u8]) -> Option<u8> {
    orientation_from_tiff(segment.strip_prefix(b"Exif\0\0")?)
}
