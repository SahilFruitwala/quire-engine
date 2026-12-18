/*
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */

//! Memory access helpers for the wasm32 `simd128` kernels.
//!
//! All the arithmetic intrinsics in `core::arch::wasm32` are safe to call when `simd128` is
//! enabled for the whole compilation. Only the raw-pointer loads and stores are `unsafe`. They
//! are wrapped here so that each takes a fixed-size array reference, which makes the bounds
//! obvious at the type level: this is the only `unsafe` in the wasm kernels.
//!
//! `v128_load` / `v128_store` have no alignment requirement.

#![cfg(all(target_arch = "wasm32", target_feature = "simd128"))]

use core::arch::wasm32::{v128, v128_load, v128_store};

#[inline(always)]
pub(crate) fn load_i16x8(src: &[i16; 8]) -> v128 {
    // SAFETY: `src` is 8 * 2 = 16 readable bytes and v128_load does not need alignment.
    unsafe { v128_load(src.as_ptr().cast()) }
}

#[inline(always)]
pub(crate) fn load_i32x4(src: &[i32; 4]) -> v128 {
    // SAFETY: `src` is 4 * 4 = 16 readable bytes and v128_load does not need alignment.
    unsafe { v128_load(src.as_ptr().cast()) }
}

#[inline(always)]
pub(crate) fn store_i16x8(dst: &mut [i16; 8], v: v128) {
    // SAFETY: `dst` is 16 writable bytes and v128_store does not need alignment.
    unsafe { v128_store(dst.as_mut_ptr().cast(), v) }
}

#[inline(always)]
pub(crate) fn store_u8x16(dst: &mut [u8; 16], v: v128) {
    // SAFETY: `dst` is 16 writable bytes and v128_store does not need alignment.
    unsafe { v128_store(dst.as_mut_ptr().cast(), v) }
}
