//! The luminance mask conversion (vello_common `Mask::new_luminance`) is vectorized in the vendored
//! copy of vello_common (see `vendor/README.md`). It must stay bit-identical to the original scalar
//! float formula, so these tests compare against that formula for the whole input domain.
//!
//! The conversion reads only r, g and b and ignores alpha, so checking all 2^24 (r, g, b)
//! combinations covers every premultiplied pixel (r, g, b <= a) that can occur.

use hayro::vello_cpu::color::PremulRgba8;
use hayro::vello_cpu::{Mask, Pixmap};

/// The conversion vello_common 0.4.0 shipped, copied verbatim.
fn reference_luminance(pixel: PremulRgba8) -> u8 {
    let r = f32::from(pixel.r) / 255.;
    let g = f32::from(pixel.g) / 255.;
    let b = f32::from(pixel.b) / 255.;
    let luma = r * 0.2126 + g * 0.7152 + b * 0.0722;
    (luma * 255.0 + 0.5) as u8
}

#[test]
fn luminance_matches_scalar_formula_for_every_color() {
    const WIDTH: u16 = 4096;
    const ROWS: u16 = 64;
    let mut pixmap = Pixmap::new(WIDTH, ROWS);
    let per_batch = usize::from(WIDTH) * usize::from(ROWS);
    for batch in 0..(1_usize << 24) / per_batch {
        for (i, pixel) in pixmap.data_mut().iter_mut().enumerate() {
            let rgb = (batch * per_batch + i) as u32;
            let (r, g, b) = ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
            *pixel = PremulRgba8 {
                r,
                g,
                b,
                a: r.max(g).max(b),
            };
        }
        let mask = Mask::new_luminance(&pixmap);
        for y in 0..ROWS {
            for x in 0..WIDTH {
                let pixel = pixmap.sample(x, y);
                assert_eq!(mask.sample(x, y), reference_luminance(pixel), "{pixel:?}");
            }
        }
    }
}

/// Alpha does not take part in the luminance, and the alpha mask copies it.
#[test]
fn alpha_is_ignored_by_luminance_and_copied_by_alpha_masks() {
    let colors = [(0, 0, 0), (255, 255, 255), (10, 200, 30), (128, 128, 128)];
    let mut pixmap = Pixmap::new(colors.len() as u16, 256);
    for y in 0..256_u16 {
        for (x, &(r, g, b)) in colors.iter().enumerate() {
            pixmap.set_pixel(
                x as u16,
                y,
                PremulRgba8 {
                    r,
                    g,
                    b,
                    a: y as u8,
                },
            );
        }
    }
    let luminosity = Mask::new_luminance(&pixmap);
    let alpha = Mask::new_alpha(&pixmap);
    for y in 0..256_u16 {
        for x in 0..colors.len() as u16 {
            let pixel = pixmap.sample(x, y);
            assert_eq!(luminosity.sample(x, y), reference_luminance(pixel));
            assert_eq!(alpha.sample(x, y), pixel.a);
        }
    }
}

/// Pixmap sizes that are not a multiple of the SIMD width, so the scalar tail is exercised.
#[test]
fn luminance_handles_every_pixmap_length() {
    for width in 1..=70_u16 {
        let mut pixmap = Pixmap::new(width, 1);
        for (i, pixel) in pixmap.data_mut().iter_mut().enumerate() {
            let i = i as u32;
            *pixel = PremulRgba8 {
                r: (i * 7) as u8,
                g: (i * 13 + 5) as u8,
                b: (i * 29 + 1) as u8,
                a: 255,
            };
        }
        let mask = Mask::new_luminance(&pixmap);
        for x in 0..width {
            assert_eq!(
                mask.sample(x, 0),
                reference_luminance(pixmap.sample(x, 0)),
                "width {width}, x {x}"
            );
        }
    }
}

/// Long runs of identical pixels (the vectorized conversion reuses the previous result for them),
/// including runs that start and end in the middle of a SIMD block.
#[test]
fn luminance_of_flat_runs_is_exact() {
    let mut state = 0x2545_f491_u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let mut pixmap = Pixmap::new(997, 40);
    let total = pixmap.data().len();
    let mut i = 0;
    while i < total {
        let value = next();
        let run = 1 + (next() % 150) as usize;
        let pixel = PremulRgba8 {
            r: value as u8,
            g: (value >> 8) as u8,
            b: (value >> 16) as u8,
            a: 255,
        };
        for p in &mut pixmap.data_mut()[i..(i + run).min(total)] {
            *p = pixel;
        }
        i += run;
    }
    let mask = Mask::new_luminance(&pixmap);
    for y in 0..40 {
        for x in 0..997 {
            assert_eq!(mask.sample(x, y), reference_luminance(pixmap.sample(x, y)));
        }
    }
}

/// `Mask::from_pixmap_window` builds the same mask as converting the whole pixmap and applying the
/// lookup table, as long as everything outside of the window equals the `outside` pixel.
#[test]
fn window_mask_matches_full_conversion() {
    let outside = PremulRgba8 {
        r: 90,
        g: 120,
        b: 30,
        a: 200,
    };
    let (width, height) = (83_u16, 37_u16);
    let lut: [u8; 256] = std::array::from_fn(|i| 255 - (i as u8) / 2);
    for (x0, y0, w, h) in [
        (0, 0, 83, 37),
        (10, 5, 40, 20),
        (0, 30, 83, 7),
        (70, 0, 13, 37),
        (40, 20, 1, 1),
    ] {
        let mut full = Pixmap::new(width, height);
        let mut window = Pixmap::new(w, h);
        for y in 0..height {
            for x in 0..width {
                let inside = (x0..x0 + w).contains(&x) && (y0..y0 + h).contains(&y);
                let pixel = if inside {
                    let v = (u32::from(x) * 7 + u32::from(y) * 31) as u8;
                    PremulRgba8 {
                        r: v,
                        g: v.wrapping_mul(3),
                        b: v.wrapping_add(50),
                        a: 255,
                    }
                } else {
                    outside
                };
                full.set_pixel(x, y, pixel);
                if inside {
                    window.set_pixel(x - x0, y - y0, pixel);
                }
            }
        }
        for alpha_mask in [false, true] {
            let expected = if alpha_mask {
                Mask::new_alpha(&full)
            } else {
                Mask::new_luminance(&full)
            };
            for lut in [None, Some(&lut)] {
                let mask = Mask::from_pixmap_window(
                    &window,
                    alpha_mask,
                    (x0, y0),
                    (width, height),
                    outside,
                    lut,
                );
                assert_eq!((mask.width(), mask.height()), (width, height));
                for y in 0..height {
                    for x in 0..width {
                        let want = expected.sample(x, y);
                        let want = lut.map_or(want, |lut| lut[usize::from(want)]);
                        assert_eq!(
                            mask.sample(x, y),
                            want,
                            "window {x0},{y0} {w}x{h} at ({x}, {y})"
                        );
                    }
                }
            }
        }
    }
}

/// A window that extends past the mask is clipped instead of panicking.
#[test]
fn window_larger_than_mask_is_clipped() {
    let mut window = Pixmap::new(20, 20);
    for pixel in window.data_mut() {
        *pixel = PremulRgba8 {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
    }
    let mask = Mask::from_pixmap_window(
        &window,
        false,
        (5, 5),
        (10, 10),
        PremulRgba8::from_u32(0),
        None,
    );
    assert_eq!(mask.sample(0, 0), 0);
    assert_eq!(mask.sample(4, 9), 0);
    assert_eq!(mask.sample(5, 5), 255);
    assert_eq!(mask.sample(9, 9), 255);
}
