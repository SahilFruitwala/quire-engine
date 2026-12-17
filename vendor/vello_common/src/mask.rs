// Copyright 2025 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Alpha and luminance masks.

use crate::pixmap::Pixmap;
use crate::util::{f32_to_u8, widen};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use fearless_simd::{Level, Simd, dispatch, f32x16, prelude::*, u8x16};
use peniko::color::PremulRgba8;

#[derive(Debug, PartialEq, Eq)]
struct MaskRepr {
    data: Vec<u8>,
    width: u16,
    height: u16,
}

// Note that we are on purpose storing width and height inside the `Arc`
// to reduce the memory footprint of the struct.
/// A mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mask(Arc<MaskRepr>);

impl Mask {
    /// Create a new alpha mask from the pixmap.
    pub fn new_alpha(pixmap: &Pixmap) -> Self {
        Self::new_with(pixmap, true)
    }

    /// Create a new luminance mask from the pixmap.
    pub fn new_luminance(pixmap: &Pixmap) -> Self {
        Self::new_with(pixmap, false)
    }

    /// Create a new mask from the given alpha data.
    ///
    /// The `data` vector must be of length `width * height` exactly.
    ///
    /// The pixels are in row-major order.
    ///
    /// # Panics
    ///
    /// Panics if the `data` vector is not of length `width * height`.
    pub fn from_parts(data: Vec<u8>, width: u16, height: u16) -> Self {
        assert_eq!(
            data.len(),
            usize::from(width) * usize::from(height),
            "`data` should have `width * height` length"
        );

        Self(Arc::new(MaskRepr {
            data,
            width,
            height,
        }))
    }

    /// Create a new alpha or luminance mask of the given `size` from a `window` of it.
    ///
    /// `window` holds the pixels of the part of the mask that starts at `origin` (the top-left
    /// corner); it is clipped to `size`. Every mask pixel outside of the window is assumed to come
    /// from a pixel that is equal to `outside` and is not read. This is much cheaper than
    /// [`Mask::new_alpha`] and [`Mask::new_luminance`] when only a small part of a large scene
    /// was drawn to, since the full-size pixmap never has to be created, rendered or converted.
    ///
    /// If `lut` is given, every mask value (including the ones outside of the window) is mapped
    /// through it, i.e. `value = lut[value]`, as for a PDF transfer function.
    ///
    /// If the window covers the whole mask, the result is identical to the one of
    /// [`Mask::new_alpha`] (`alpha_mask == true`) or [`Mask::new_luminance`]
    /// (`alpha_mask == false`) followed by applying `lut`. Otherwise it is so, too, as long as all
    /// pixels outside of the window are in fact equal to `outside`.
    pub fn from_pixmap_window(
        window: &Pixmap,
        alpha_mask: bool,
        origin: (u16, u16),
        size: (u16, u16),
        outside: PremulRgba8,
        lut: Option<&[u8; 256]>,
    ) -> Self {
        let (width, height) = (usize::from(size.0), usize::from(size.1));
        let (x0, y0) = (
            usize::from(origin.0).min(width),
            usize::from(origin.1).min(height),
        );
        let window_width = usize::from(window.width());
        let columns = window_width.min(width - x0);
        let rows = usize::from(window.height()).min(height - y0);

        let level = Level::try_detect().unwrap_or(Level::baseline());
        let map = |value: u8| lut.map_or(value, |lut| lut[usize::from(value)]);

        let mut outside_value = [0_u8];
        convert_to_mask(level, &[outside], &mut outside_value, alpha_mask);
        let mut data = vec![map(outside_value[0]); width * height];

        for y in 0..rows {
            let src = &window.data()[y * window_width..][..columns];
            let dst = &mut data[(y0 + y) * width + x0..][..columns];
            convert_to_mask(level, src, dst, alpha_mask);
            if let Some(lut) = lut {
                // Masks are mostly made of runs of one value, so look the value up only when it
                // changes.
                let mut last_in = dst.first().copied().unwrap_or(0);
                let mut last_out = lut[usize::from(last_in)];
                for value in dst {
                    if *value != last_in {
                        last_in = *value;
                        last_out = lut[usize::from(last_in)];
                    }
                    *value = last_out;
                }
            }
        }

        Self(Arc::new(MaskRepr {
            data,
            width: size.0,
            height: size.1,
        }))
    }

    fn new_with(pixmap: &Pixmap, alpha_mask: bool) -> Self {
        let mut data = vec![0_u8; pixmap.data().len()];
        let level = Level::try_detect().unwrap_or(Level::baseline());
        convert_to_mask(level, pixmap.data(), &mut data, alpha_mask);

        Self(Arc::new(MaskRepr {
            data,
            width: pixmap.width(),
            height: pixmap.height(),
        }))
    }

    /// Return the width of the mask.
    #[inline(always)]
    pub fn width(&self) -> u16 {
        self.0.width
    }

    /// Return the height of the mask.
    #[inline(always)]
    pub fn height(&self) -> u16 {
        self.0.height
    }

    /// The mask values, row by row (`width * height` bytes).
    #[inline(always)]
    pub fn data(&self) -> &[u8] {
        &self.0.data
    }

    /// The values of the four pixels in column `x`, rows `y` to `y + 3`. Pixels outside of the
    /// mask have the value `outside`.
    #[inline(always)]
    pub fn column4(&self, x: u16, y: u16, outside: u8) -> [u8; 4] {
        let repr = &*self.0;
        let (width, height) = (usize::from(repr.width), usize::from(repr.height));
        let (x, y) = (usize::from(x), usize::from(y));
        if x < width && y + 3 < height {
            let base = y * width + x;
            let data = &repr.data;
            [
                data[base],
                data[base + width],
                data[base + 2 * width],
                data[base + 3 * width],
            ]
        } else {
            let get = |dy: usize| {
                if x < width && y + dy < height {
                    repr.data[(y + dy) * width + x]
                } else {
                    outside
                }
            };
            [get(0), get(1), get(2), get(3)]
        }
    }

    /// The pixels of columns `x..x + 16` in rows `y` to `y + 3`, one slice per row, or `None` if
    /// any of them is outside of the mask.
    #[inline(always)]
    pub fn rows16(&self, x: u16, y: u16) -> Option<[&[u8; 16]; 4]> {
        let repr = &*self.0;
        let (width, height) = (usize::from(repr.width), usize::from(repr.height));
        let (x, y) = (usize::from(x), usize::from(y));
        if x + 16 > width || y + 3 >= height {
            return None;
        }
        let row = |r: usize| {
            let at = (y + r) * width + x;
            repr.data[at..at + 16].try_into().unwrap()
        };
        Some([row(0), row(1), row(2), row(3)])
    }

    /// The value shared by every pixel in columns `x..x + width`, rows `y` to `y + 3`, if they
    /// all have the same one and lie inside of the mask.
    #[inline]
    pub fn uniform4(&self, x: u16, width: u16, y: u16) -> Option<u8> {
        let repr = &*self.0;
        let (mask_width, height) = (usize::from(repr.width), usize::from(repr.height));
        let (x, width, y) = (usize::from(x), usize::from(width), usize::from(y));
        if width == 0 || x + width > mask_width || y + 3 >= height {
            return None;
        }
        let first = repr.data[y * mask_width + x];
        for row in 0..4 {
            let at = (y + row) * mask_width + x;
            if repr.data[at..at + width].iter().any(|&v| v != first) {
                return None;
            }
        }
        Some(first)
    }

    /// Sample the value at a specific location.
    ///
    /// This function might panic or yield a wrong result if the location
    /// is out-of-bounds.
    #[inline(always)]
    pub fn sample(&self, x: u16, y: u16) -> u8 {
        let repr = &*self.0;
        debug_assert!(
            x < repr.width && y < repr.height,
            "cannot sample mask outside of its range"
        );

        repr.data[y as usize * repr.width as usize + x as usize]
    }
}

/// Convert premultiplied pixels into mask values, one `u8` per pixel.
///
/// `pixels` and `out` must have the same length.
fn convert_to_mask(level: Level, pixels: &[PremulRgba8], out: &mut [u8], alpha_mask: bool) {
    debug_assert_eq!(pixels.len(), out.len());

    if alpha_mask {
        for (value, pixel) in out.iter_mut().zip(pixels) {
            *value = pixel.a;
        }
    } else {
        dispatch!(level, simd => luminance_impl(simd, pixels, out));
    }
}

/// The luminance of a single premultiplied pixel, as a mask value.
///
/// See CSS Masking Module Level 1 § 7.10.1 <https://www.w3.org/TR/css-masking-1/#MaskValues>
/// and Filter Effects Module Level 1 § 9.6
/// <https://www.w3.org/TR/filter-effects-1/#elementdef-fecolormatrix>.
/// Note that r, g and b are premultiplied by alpha, so alpha does not take part.
///
/// The SIMD code in [`luminance_impl`] performs exactly these IEEE-754 single precision operations
/// in exactly this order, so both produce the same value for every pixel.
#[inline(always)]
fn luminance(pixel: PremulRgba8) -> u8 {
    let r = f32::from(pixel.r) / 255.;
    let g = f32::from(pixel.g) / 255.;
    let b = f32::from(pixel.b) / 255.;

    let luma = r * 0.2126 + g * 0.7152 + b * 0.0722;
    #[expect(clippy::cast_possible_truncation, reason = "This cannot overflow")]
    {
        (luma * 255.0 + 0.5) as u8
    }
}

/// The SIMD version of [`luminance`], 16 pixels at a time.
#[inline(always)]
fn luminance_impl<S: Simd>(simd: S, pixels: &[PremulRgba8], out: &mut [u8]) {
    let (body, tail) = bytemuck::cast_slice::<PremulRgba8, u8>(pixels).as_chunks::<64>();
    let (out_body, out_tail) = out.as_chunks_mut::<16>();

    // Masks are mostly made of flat areas, so remember the previous result and reuse it if the
    // next 16 pixels are exactly the same (the result only depends on the pixels).
    let mut previous: Option<(&[u8; 64], u8x16<S>)> = None;
    for (chunk, out_chunk) in body.iter().zip(out_body) {
        let value = match previous {
            Some((previous_chunk, value)) if previous_chunk == chunk => value,
            _ => {
                let [r, g, b, _] = simd.load_four_interleaved_u8x16(chunk);
                // Same operations, in the same order, as `luminance`.
                let to_unit = |c: u8x16<S>| widen(widen(c)).to_float::<f32x16<S>>() / 255.;
                let luma = to_unit(r) * 0.2126 + to_unit(g) * 0.7152 + to_unit(b) * 0.0722;
                f32_to_u8(luma * 255.0 + 0.5)
            }
        };
        value.store_slice(out_chunk);
        previous = Some((chunk, value));
    }

    let (tail_pixels, _) = tail.as_chunks::<4>();
    for (value, pixel) in out_tail.iter_mut().zip(tail_pixels) {
        *value = luminance(PremulRgba8 {
            r: pixel[0],
            g: pixel[1],
            b: pixel[2],
            a: pixel[3],
        });
    }
}
