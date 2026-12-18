/*
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */

//! WebAssembly `simd128` YCbCr -> RGB/RGBA/BGR/BGRA conversion of 16 pixels.
//!
//! Same fixed point arithmetic as `scalar.rs` (and the NEON code): i16 level shift, exact 16x16
//! -> 32 bit products, the same constants and rounding, `>> 14`, and a saturating narrow to u8,
//! which equals clamping the i32 to 0..=255. The result is bit identical to the scalar code.

#![cfg(all(target_arch = "wasm32", target_feature = "simd128"))]

use core::arch::wasm32::*;

use crate::color_convert::scalar::{CB_CF, CR_CF, C_G_CB_COEF_2, C_G_CR_COEF_1, YUV_RND, Y_CF};
use crate::unsafe_utils_wasm::{load_i16x8, store_u8x16};

/// Convert 8 pixels to the (clamped) r, g, b values as i16 lanes in 0..=255 range
/// (before narrowing the result is not yet clamped to u8, see `narrow`).
#[inline(always)]
fn convert8(y: v128, cb: v128, cr: v128) -> (v128, v128, v128) {
    let bias = i16x8_splat(128);
    let cb = i16x8_sub(cb, bias);
    let cr = i16x8_sub(cr, bias);

    let y_cf = i16x8_splat(Y_CF);
    let cr_cf = i16x8_splat(CR_CF);
    let cb_cf = i16x8_splat(CB_CF);
    let g_cr = i16x8_splat(C_G_CR_COEF_1);
    let g_cb = i16x8_splat(C_G_CB_COEF_2);
    let rnd = i32x4_splat(i32::from(YUV_RND));

    // y * Y_CF + rounding, low and high four lanes
    let y_lo = i32x4_add(i32x4_extmul_low_i16x8(y, y_cf), rnd);
    let y_hi = i32x4_add(i32x4_extmul_high_i16x8(y, y_cf), rnd);

    let r_lo = i32x4_shr(i32x4_add(y_lo, i32x4_extmul_low_i16x8(cr, cr_cf)), 14);
    let r_hi = i32x4_shr(i32x4_add(y_hi, i32x4_extmul_high_i16x8(cr, cr_cf)), 14);

    let b_lo = i32x4_shr(i32x4_add(y_lo, i32x4_extmul_low_i16x8(cb, cb_cf)), 14);
    let b_hi = i32x4_shr(i32x4_add(y_hi, i32x4_extmul_high_i16x8(cb, cb_cf)), 14);

    let g_lo = i32x4_add(
        i32x4_add(y_lo, i32x4_extmul_low_i16x8(cr, g_cr)),
        i32x4_extmul_low_i16x8(cb, g_cb)
    );
    let g_hi = i32x4_add(
        i32x4_add(y_hi, i32x4_extmul_high_i16x8(cr, g_cr)),
        i32x4_extmul_high_i16x8(cb, g_cb)
    );
    let g_lo = i32x4_shr(g_lo, 14);
    let g_hi = i32x4_shr(g_hi, 14);

    // Saturate to i16 (monotonic, keeps the sign and anything > 255 above 255).
    (
        i16x8_narrow_i32x4(r_lo, r_hi),
        i16x8_narrow_i32x4(g_lo, g_hi),
        i16x8_narrow_i32x4(b_lo, b_hi)
    )
}

/// Returns the r, g, b of 16 pixels as u8 lanes.
#[inline(always)]
fn convert16(y: &[i16; 16], cb: &[i16; 16], cr: &[i16; 16]) -> (v128, v128, v128) {
    let y0 = load_i16x8(y[..8].try_into().unwrap());
    let y1 = load_i16x8(y[8..].try_into().unwrap());
    let cb0 = load_i16x8(cb[..8].try_into().unwrap());
    let cb1 = load_i16x8(cb[8..].try_into().unwrap());
    let cr0 = load_i16x8(cr[..8].try_into().unwrap());
    let cr1 = load_i16x8(cr[8..].try_into().unwrap());

    let (r0, g0, b0) = convert8(y0, cb0, cr0);
    let (r1, g1, b1) = convert8(y1, cb1, cr1);

    // i16 -> u8 with unsigned saturation: clamp to 0..=255
    (
        u8x16_narrow_i16x8(r0, r1),
        u8x16_narrow_i16x8(g0, g1),
        u8x16_narrow_i16x8(b0, b1)
    )
}

/// 16 pixels YCbCr -> RGB (or BGR when `BGRA`), 48 output bytes.
pub fn ycbcr_to_rgb_wasm<const BGRA: bool>(
    y: &[i16; 16], cb: &[i16; 16], cr: &[i16; 16], output: &mut [u8], pos: &mut usize
) {
    let (_, output_position) = output.split_at_mut(*pos);
    let opt: &mut [u8; 48] = output_position
        .get_mut(0..48)
        .expect("Slice to small cannot write")
        .try_into()
        .unwrap();

    let (mut r, g, mut b) = convert16(y, cb, cr);
    if BGRA {
        core::mem::swap(&mut r, &mut b);
    }

    // Interleave r, g, b into 48 bytes. For each 16 byte output chunk, the first shuffle places
    // the r and g bytes (don't-care 0 in the b slots), the second fills the b slots.
    let c0 = i8x16_shuffle::<0, 1, 16, 3, 4, 17, 6, 7, 18, 9, 10, 19, 12, 13, 20, 15>(
        i8x16_shuffle::<0, 16, 0, 1, 17, 0, 2, 18, 0, 3, 19, 0, 4, 20, 0, 5>(r, g),
        b
    );
    let c1 = i8x16_shuffle::<0, 21, 2, 3, 22, 5, 6, 23, 8, 9, 24, 11, 12, 25, 14, 15>(
        i8x16_shuffle::<21, 0, 6, 22, 0, 7, 23, 0, 8, 24, 0, 9, 25, 0, 10, 26>(r, g),
        b
    );
    let c2 = i8x16_shuffle::<26, 1, 2, 27, 4, 5, 28, 7, 8, 29, 10, 11, 30, 13, 14, 31>(
        i8x16_shuffle::<0, 11, 27, 0, 12, 28, 0, 13, 29, 0, 14, 30, 0, 15, 31, 0>(r, g),
        b
    );

    let (o0, rest) = opt.split_at_mut(16);
    let (o1, o2) = rest.split_at_mut(16);
    store_u8x16(o0.try_into().unwrap(), c0);
    store_u8x16(o1.try_into().unwrap(), c1);
    store_u8x16(o2.try_into().unwrap(), c2);

    *pos += 48;
}

/// 16 pixels YCbCr -> RGBA (or BGRA when `BGRA`), 64 output bytes, alpha 255.
pub fn ycbcr_to_rgba_wasm<const BGRA: bool>(
    y: &[i16; 16], cb: &[i16; 16], cr: &[i16; 16], output: &mut [u8], pos: &mut usize
) {
    let (_, output_position) = output.split_at_mut(*pos);
    let opt: &mut [u8; 64] = output_position
        .get_mut(0..64)
        .expect("Slice to small cannot write")
        .try_into()
        .unwrap();

    let (mut r, g, mut b) = convert16(y, cb, cr);
    if BGRA {
        core::mem::swap(&mut r, &mut b);
    }
    let a = u8x16_splat(255);

    let rg_lo = i8x16_shuffle::<0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23>(r, g);
    let rg_hi = i8x16_shuffle::<8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31>(r, g);
    let ba_lo = i8x16_shuffle::<0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23>(b, a);
    let ba_hi = i8x16_shuffle::<8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31>(b, a);

    let px = [
        i16x8_shuffle::<0, 8, 1, 9, 2, 10, 3, 11>(rg_lo, ba_lo),
        i16x8_shuffle::<4, 12, 5, 13, 6, 14, 7, 15>(rg_lo, ba_lo),
        i16x8_shuffle::<0, 8, 1, 9, 2, 10, 3, 11>(rg_hi, ba_hi),
        i16x8_shuffle::<4, 12, 5, 13, 6, 14, 7, 15>(rg_hi, ba_hi)
    ];
    for (chunk, v) in opt.chunks_exact_mut(16).zip(px) {
        store_u8x16(chunk.try_into().unwrap(), v);
    }

    *pos += 64;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color_convert::scalar::{ycbcr_to_rgb_inner_16_scalar, ycbcr_to_rgba_inner_16_scalar};

    fn compare(y: &[i16; 16], cb: &[i16; 16], cr: &[i16; 16]) {
        macro_rules! check {
            ($scalar:ident, $wasm:ident, $bgr:literal, $n:expr) => {{
                let mut out_s = [0xAAu8; $n + 7];
                let mut out_w = [0xAAu8; $n + 7];
                let (mut ps, mut pw) = (3usize, 3usize);
                $scalar::<$bgr>(y, cb, cr, &mut out_s, &mut ps);
                $wasm::<$bgr>(y, cb, cr, &mut out_w, &mut pw);
                assert_eq!(out_s, out_w, "{y:?} {cb:?} {cr:?}");
                assert_eq!(ps, pw);
            }};
        }
        check!(ycbcr_to_rgb_inner_16_scalar, ycbcr_to_rgb_wasm, false, 48 + 3);
        check!(ycbcr_to_rgb_inner_16_scalar, ycbcr_to_rgb_wasm, true, 48 + 3);
        check!(ycbcr_to_rgba_inner_16_scalar, ycbcr_to_rgba_wasm, false, 64 + 3);
        check!(ycbcr_to_rgba_inner_16_scalar, ycbcr_to_rgba_wasm, true, 64 + 3);
    }

    /// Every (Y, Cb, Cr) in 0..=255, 16 pixels at a time.
    #[test]
    fn exhaustive_u8_range() {
        for y in 0..256i16 {
            for cb in 0..256i16 {
                for cr_base in (0..256i16).step_by(16) {
                    let ys = [y; 16];
                    let cbs = [cb; 16];
                    let crs: [i16; 16] = core::array::from_fn(|i| cr_base + i as i16);
                    compare(&ys, &cbs, &crs);
                }
            }
        }
    }

    /// Random values over the whole i16 range that cannot overflow the scalar i16 `- 128`
    /// level shift (the decoder only ever produces 0..=255 here), including extremes.
    #[test]
    fn random_wide_range() {
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let specials = [i16::MIN + 128, -1000, -128, -1, 0, 1, 127, 128, 255, 256, 1000, i16::MAX];
        for iter in 0..300_000 {
            let mut gen = || -> [i16; 16] {
                core::array::from_fn(|_| {
                    let r = next();
                    if iter % 3 == 0 {
                        specials[(r % specials.len() as u64) as usize]
                    } else if iter % 3 == 1 {
                        (r % 256) as i16
                    } else {
                        ((r >> 8) as i16).max(i16::MIN + 128)
                    }
                })
            };
            let (y, cb, cr) = (gen(), gen(), gen());
            compare(&y, &cb, &cr);
        }
    }
}
