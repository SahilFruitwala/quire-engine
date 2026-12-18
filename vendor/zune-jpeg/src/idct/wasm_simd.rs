/*
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */

//! WebAssembly `simd128` integer IDCT.
//!
//! A direct translation of the scalar algorithm (and of the NEON one): every 32 bit
//! intermediate wraps exactly like the `wrapping_*` operations in `scalar.rs`, the passes use the
//! same constants and shifts, and the final i32 -> i16 narrowing saturates before the clamp to
//! 0..=255, which gives the same result as clamping the i32 directly. Output is bit identical to
//! the scalar code for any input.
//!
//! A 128 bit register holds 4 lanes of i32, so a row of 8 coefficients is two registers. The 1D
//! pass is run over 8 registers at a time (one per row), once for columns 0..4 and once for
//! columns 4..8; the 8x8 block is then transposed and the pass is run again.

#![cfg(all(target_arch = "wasm32", target_feature = "simd128"))]

use core::arch::wasm32::*;

use crate::idct::scalar::idct_int_1x1;
use crate::unsafe_utils_wasm::{load_i32x4, store_i16x8};

const SCALE_BITS: i32 = 512 + 65536 + (128 << 17);

/// Rows (one register each) of 4 columns.
type Rows = [v128; 8];

#[inline(always)]
fn mul(a: v128, c: i32) -> v128 {
    i32x4_mul(a, i32x4_splat(c))
}

/// One 1D IDCT pass over 8 rows. `bias` is added before the arithmetic shift by `SHIFT`.
#[inline(always)]
fn pass<const SHIFT: u32>(r: &Rows, bias: i32) -> Rows {
    let bias = i32x4_splat(bias);

    // even part
    let p1 = mul(i32x4_add(r[2], r[6]), 2217);
    let t2 = i32x4_add(p1, mul(r[6], -7567));
    let t3 = i32x4_add(p1, mul(r[2], 3135));
    let t0 = i32x4_shl(i32x4_add(r[0], r[4]), 12);
    let t1 = i32x4_shl(i32x4_sub(r[0], r[4]), 12);

    let x0 = i32x4_add(i32x4_add(t0, t3), bias);
    let x3 = i32x4_add(i32x4_sub(t0, t3), bias);
    let x1 = i32x4_add(i32x4_add(t1, t2), bias);
    let x2 = i32x4_add(i32x4_sub(t1, t2), bias);

    // odd part
    let p3 = i32x4_add(r[7], r[3]);
    let p4 = i32x4_add(r[5], r[1]);
    let p1 = i32x4_add(r[7], r[1]);
    let p2 = i32x4_add(r[5], r[3]);
    let p5 = mul(i32x4_add(p3, p4), 4816);

    let t0 = mul(r[7], 1223);
    let t1 = mul(r[5], 8410);
    let t2 = mul(r[3], 12586);
    let t3 = mul(r[1], 6149);

    let p1 = i32x4_add(p5, mul(p1, -3685));
    let p2 = i32x4_add(p5, mul(p2, -10497));
    let p3 = mul(p3, -8034);
    let p4 = mul(p4, -1597);

    let t3 = i32x4_add(t3, i32x4_add(p1, p4));
    let t2 = i32x4_add(t2, i32x4_add(p2, p3));
    let t1 = i32x4_add(t1, i32x4_add(p2, p4));
    let t0 = i32x4_add(t0, i32x4_add(p1, p3));

    [
        i32x4_shr(i32x4_add(x0, t3), SHIFT),
        i32x4_shr(i32x4_add(x1, t2), SHIFT),
        i32x4_shr(i32x4_add(x2, t1), SHIFT),
        i32x4_shr(i32x4_add(x3, t0), SHIFT),
        i32x4_shr(i32x4_sub(x3, t0), SHIFT),
        i32x4_shr(i32x4_sub(x2, t1), SHIFT),
        i32x4_shr(i32x4_sub(x1, t2), SHIFT),
        i32x4_shr(i32x4_sub(x0, t3), SHIFT)
    ]
}

/// Transpose a 4x4 matrix of i32.
#[inline(always)]
fn transpose4(a: v128, b: v128, c: v128, d: v128) -> [v128; 4] {
    let t0 = i32x4_shuffle::<0, 4, 1, 5>(a, b);
    let t1 = i32x4_shuffle::<2, 6, 3, 7>(a, b);
    let t2 = i32x4_shuffle::<0, 4, 1, 5>(c, d);
    let t3 = i32x4_shuffle::<2, 6, 3, 7>(c, d);
    [
        i64x2_shuffle::<0, 2>(t0, t2),
        i64x2_shuffle::<1, 3>(t0, t2),
        i64x2_shuffle::<0, 2>(t1, t3),
        i64x2_shuffle::<1, 3>(t1, t3)
    ]
}

/// Transpose an 8x8 matrix held as `lo` (columns 0..4 of every row) and `hi` (columns 4..8).
#[inline(always)]
fn transpose8(lo: &Rows, hi: &Rows) -> (Rows, Rows) {
    let a_top = transpose4(lo[0], lo[1], lo[2], lo[3]);
    let a_bot = transpose4(lo[4], lo[5], lo[6], lo[7]);
    let b_top = transpose4(hi[0], hi[1], hi[2], hi[3]);
    let b_bot = transpose4(hi[4], hi[5], hi[6], hi[7]);
    (
        [
            a_top[0], a_top[1], a_top[2], a_top[3], b_top[0], b_top[1], b_top[2], b_top[3]
        ],
        [
            a_bot[0], a_bot[1], a_bot[2], a_bot[3], b_bot[0], b_bot[1], b_bot[2], b_bot[3]
        ]
    )
}

#[inline(always)]
fn load_rows(in_vector: &[i32; 64], col: usize) -> Rows {
    core::array::from_fn(|row| {
        let at = row * 8 + col;
        load_i32x4(in_vector[at..at + 4].try_into().unwrap())
    })
}

/// Shared body. `ONLY_4X4` promises that only the top left 4x4 coefficients can be non zero.
#[inline(always)]
fn idct_core<const ONLY_4X4: bool>(
    in_vector: &[i32; 64], out_vector: &mut [i16], stride: usize
) {
    let lo = load_rows(in_vector, 0);
    // First (vertical) pass. With only 4x4 coefficients, columns 4..8 are all zero and stay
    // zero through the pass (the rounding bias is shifted out), so they are skipped.
    let p_lo = pass::<10>(&lo, 512);
    let p_hi = if ONLY_4X4 {
        [i32x4_splat(0); 8]
    } else {
        pass::<10>(&load_rows(in_vector, 4), 512)
    };

    // Second (horizontal) pass on the transposed block, then transpose back.
    let (t_lo, t_hi) = transpose8(&p_lo, &p_hi);
    let q_lo = pass::<17>(&t_lo, SCALE_BITS);
    let q_hi = pass::<17>(&t_hi, SCALE_BITS);
    let (o_lo, o_hi) = transpose8(&q_lo, &q_hi);

    let zero = i16x8_splat(0);
    let max = i16x8_splat(255);
    let mut pos = 0;
    for row in 0..8 {
        // Saturating narrow, then clamp: identical to clamping the i32 to 0..=255.
        let narrowed = i16x8_narrow_i32x4(o_lo[row], o_hi[row]);
        let clamped = i16x8_min(i16x8_max(narrowed, zero), max);

        // to prevent some bad images from crashing
        let mut tmp = [0; 8];
        let out: &mut [i16; 8] = out_vector
            .get_mut(pos..pos + 8)
            .unwrap_or(&mut tmp)
            .try_into()
            .unwrap();
        store_i16x8(out, clamped);
        pos += stride;
    }
}

/// Same output as `scalar::idct_int`. The input block is left untouched.
pub fn idct_wasm(in_vector: &mut [i32; 64], out_vector: &mut [i16], stride: usize) {
    // Scalar takes the DC-only shortcut with a different formula, so it must be taken here too.
    let mut ac = i32x4_splat(0);
    let first = load_rows(in_vector, 0);
    let second = load_rows(in_vector, 4);
    // lane 0 of row 0 is the DC term
    let dc_mask = i32x4(0, -1, -1, -1);
    ac = v128_or(ac, v128_and(first[0], dc_mask));
    for i in 1..8 {
        ac = v128_or(ac, first[i]);
    }
    for r in &second {
        ac = v128_or(ac, *r);
    }
    if !v128_any_true(ac) {
        return idct_int_1x1(in_vector, out_vector, stride);
    }
    idct_core::<false>(in_vector, out_vector, stride)
}

/// Same output as `scalar::idct4x4`; only the top left 4x4 coefficients may be non zero. The
/// input block is left untouched, which satisfies the "zeroed on return" contract.
pub fn idct4x4_wasm(in_vector: &mut [i32; 64], out_vector: &mut [i16], stride: usize) {
    idct_core::<true>(in_vector, out_vector, stride)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idct::scalar::{idct4x4, idct_int};

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn range(&mut self, lo: i64, hi: i64) -> i32 {
            (lo + (self.next() % ((hi - lo + 1) as u64)) as i64) as i32
        }
    }

    fn check(block: &[i32; 64], only_4x4: bool, stride: usize) {
        let mut a = *block;
        let mut b = *block;
        let mut out_s = vec![0x7777i16; stride * 8];
        let mut out_w = vec![0x7777i16; stride * 8];
        if only_4x4 {
            idct4x4(&mut a, &mut out_s, stride);
            idct4x4_wasm(&mut b, &mut out_w, stride);
        } else {
            idct_int(&mut a, &mut out_s, stride);
            idct_wasm(&mut b, &mut out_w, stride);
        }
        assert_eq!(out_s, out_w, "block {block:?} 4x4={only_4x4}");
    }

    #[test]
    fn idct_matches_scalar_random() {
        let mut rng = Rng(0x1234_5678_9abc_def1);
        for iter in 0..200_000 {
            // Sparse, dense, small, quantized (+-2048 * q up to 255) and full range i32.
            let (lo, hi) = match iter % 5 {
                0 => (-16, 16),
                1 => (-2048, 2047),
                2 => (-2048 * 255, 2047 * 255),
                3 => (-1 << 20, 1 << 20),
                _ => (i32::MIN as i64, i32::MAX as i64)
            };
            let density = (rng.next() % 64) as usize + 1;
            let mut block = [0i32; 64];
            for _ in 0..density {
                let at = (rng.next() % 64) as usize;
                block[at] = rng.range(lo, hi);
            }
            check(&block, false, 8);
            if iter % 4 == 0 {
                check(&block, false, 24);
            }
        }
    }

    #[test]
    fn idct_matches_scalar_extremes() {
        let vals = [
            0,
            1,
            -1,
            2047,
            -2048,
            2048 * 255,
            -2048 * 255,
            i32::MAX,
            i32::MIN,
            i32::MAX / 2,
            i32::MIN / 2
        ];
        let mut rng = Rng(42);
        for &v in &vals {
            // every single coefficient, alone and combined with a DC extreme
            for at in 0..64 {
                for &dc in &[0, 1023, -1024, i32::MAX, i32::MIN] {
                    let mut block = [0i32; 64];
                    block[at] = v;
                    if at != 0 {
                        block[0] = dc;
                    }
                    check(&block, false, 8);
                }
            }
            // all coefficients the same extreme, and random picks among the extremes
            check(&[v; 64], false, 8);
        }
        for _ in 0..100_000 {
            let mut block = [0i32; 64];
            for c in block.iter_mut() {
                *c = vals[(rng.next() % vals.len() as u64) as usize];
            }
            check(&block, false, 8);
        }
    }

    #[test]
    fn idct_dc_only_and_zero() {
        for dc in (-5000..5000).chain([i32::MAX - 5, i32::MIN + 5]) {
            let mut block = [0i32; 64];
            block[0] = dc;
            check(&block, false, 8);
            check(&block, true, 8);
        }
        check(&[0; 64], false, 8);
    }

    #[test]
    fn idct4x4_matches_scalar_random() {
        let mut rng = Rng(0xdead_beef_cafe_f00d);
        for iter in 0..200_000 {
            let (lo, hi) = match iter % 4 {
                0 => (-16, 16),
                1 => (-2048 * 255, 2047 * 255),
                2 => (-2048, 2047),
                _ => (i32::MIN as i64, i32::MAX as i64)
            };
            let mut block = [0i32; 64];
            for row in 0..4 {
                for col in 0..4 {
                    if rng.next() % 3 != 0 {
                        block[row * 8 + col] = rng.range(lo, hi);
                    }
                }
            }
            check(&block, true, 8);
            // also the full path on the same block
            check(&block, false, 8);
        }
    }

    #[test]
    fn idct_leaves_short_output_buffer_alone() {
        // "to prevent some bad images from crashing": rows past the buffer are dropped
        let mut a = [0i32; 64];
        a[0] = 100;
        a[9] = 50;
        let mut b = a;
        let mut out_s = vec![0i16; 20];
        let mut out_w = vec![0i16; 20];
        idct_int(&mut a, &mut out_s, 8);
        idct_wasm(&mut b, &mut out_w, 8);
        assert_eq!(out_s, out_w);
    }
}
