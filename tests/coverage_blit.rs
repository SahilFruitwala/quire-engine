//! Glyph bitmaps are drawn from one-byte coverage maps (`ImageSource::Coverage` in the vendored
//! vello_common / vello_cpu, see `vendor/README.md`) instead of RGBA pixmaps of `(0, 0, 0, a)`
//! pixels, through a fused paint, tint and composite kernel. The output must stay byte-identical,
//! so these tests draw the same coverage both ways, through the whole vello_cpu pipeline, and
//! compare every byte:
//!
//! - every coverage value 0..=255 against every destination of a list that holds every opaque
//!   grey, a ramp of opaque colours and random premultiplied (also translucent) pixels;
//! - black (untinted, as hayro draws it) and black, white, the primaries, greys, random and
//!   translucent colours as an alpha-mask tint, plus an image alpha below one (multiply tint);
//! - a rectangle on whole pixels (compositing without per-pixel alphas, except at tile edges), a
//!   fractional rectangle (per-pixel alphas), a rectangle larger than the map that is partly off
//!   the target (pad extend, clamping) and a sub-rectangle of the map;
//! - the u8 pipeline (the one hayro uses, which takes the new kernel) and the f32 pipeline (which
//!   falls back to the general painter).

use hayro::vello_cpu::color::{AlphaColor, Srgb};
use hayro::vello_cpu::kurbo::{Affine, Rect};
use hayro::vello_cpu::peniko::{self, ImageAlphaType, ImageQuality, ImageSampler};
use hayro::vello_cpu::{
    Image, ImageSource, Mask, PixelMetadata, Pixmap, RasterizerSettings, RenderContext, RenderMode,
    Resources, TargetInit, Tint, TintMode,
};
use std::sync::Arc;

const MAP_WIDTH: u16 = 256;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u8
    }
}

/// One destination pixel per row (premultiplied RGBA).
fn destinations() -> Vec<[u8; 4]> {
    let mut rows = Vec::new();
    for v in 0..=255_u8 {
        rows.push([v, v, v, 255]);
    }
    for v in 0..=255_u8 {
        rows.push([v, 255 - v, v.wrapping_mul(37), 255]);
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..200 {
        let a = rng.next();
        let channel = |rng: &mut Rng| {
            if a == 0 {
                0
            } else {
                rng.next() % (a.saturating_add(1)).max(1)
            }
        };
        let a = if a == 0 { 0 } else { a };
        rows.push([channel(&mut rng), channel(&mut rng), channel(&mut rng), a]);
    }
    for a in [0_u8, 1, 2, 64, 127, 128, 200, 254, 255] {
        rows.push([a, a / 2, 0, a]);
        rows.push([0, 0, 0, a]);
    }
    rows
}

fn colors() -> Vec<AlphaColor<Srgb>> {
    let mut colors = vec![
        AlphaColor::new([0.0, 0.0, 0.0, 1.0]),
        AlphaColor::new([1.0, 1.0, 1.0, 1.0]),
        AlphaColor::new([1.0, 0.0, 0.0, 1.0]),
        AlphaColor::new([0.0, 1.0, 0.0, 1.0]),
        AlphaColor::new([0.0, 0.0, 1.0, 1.0]),
        AlphaColor::new([0.5, 0.5, 0.5, 1.0]),
        AlphaColor::new([0.8, 0.1, 0.2, 1.0]),
        AlphaColor::new([0.13, 0.57, 0.91, 1.0]),
        AlphaColor::new([0.0, 0.0, 0.0, 0.5]),
        AlphaColor::new([0.8, 0.1, 0.2, 0.5]),
        AlphaColor::new([0.2, 0.9, 0.4, 0.2]),
    ];
    let mut rng = Rng(42);
    for _ in 0..8 {
        let mut c = || f32::from(rng.next()) / 255.0;
        colors.push(AlphaColor::new([c(), c(), c(), 1.0]));
    }
    colors
}

#[derive(Clone, Copy)]
enum Source {
    /// The RGBA pixmap of `(0, 0, 0, a)` pixels hayro used before.
    Pixmap,
    /// The one-byte coverage map.
    Coverage,
}

struct Case {
    origin: (f64, f64),
    rect: Rect,
}

fn cases(height: f64) -> Vec<Case> {
    let w = f64::from(MAP_WIDTH);
    vec![
        // As hayro draws a glyph: the whole map at a whole-pixel offset.
        Case {
            origin: (3.0, 2.0),
            rect: Rect::new(0.0, 0.0, w, height),
        },
        // Tile-aligned, so that whole spans lie inside the map (no clamped column).
        Case {
            origin: (8.0, 4.0),
            rect: Rect::new(0.0, 0.0, w, height),
        },
        // Per-pixel alphas from fractional edges.
        Case {
            origin: (5.0, 1.0),
            rect: Rect::new(0.5, 0.3, w - 0.7, height - 0.2),
        },
        // Larger than the map (pad extend) and partly off the target.
        Case {
            origin: (-7.0, -3.0),
            rect: Rect::new(-2.0, -5.0, w + 9.0, height + 6.0),
        },
        // A sub-rectangle of the map, as for the merged bitmap of a run.
        Case {
            origin: (4.0, 0.0),
            rect: Rect::new(13.0, 7.0, w - 21.0, height - 3.0),
        },
    ]
}

#[allow(clippy::too_many_arguments)]
fn render(
    coverage: &[u8],
    height: u16,
    dest: &[u8],
    source: Source,
    case: &Case,
    color: Option<AlphaColor<Srgb>>,
    alpha: f32,
    mode: RenderMode,
) -> Vec<u8> {
    let (tw, th) = (MAP_WIDTH + 16, height + 8);
    let mut ctx = RenderContext::new(tw, th);
    let image = match source {
        Source::Coverage => {
            ImageSource::Coverage(Mask::from_parts(coverage.to_vec(), MAP_WIDTH, height))
        }
        Source::Pixmap => {
            let mut data = vec![0_u8; coverage.len() * 4];
            for (i, &a) in coverage.iter().enumerate() {
                data[i * 4 + 3] = a;
            }
            ImageSource::Pixmap(Arc::new(Pixmap::from_parts(
                data,
                MAP_WIDTH,
                height,
                PixelMetadata {
                    may_have_transparency: true,
                    alpha_type: ImageAlphaType::AlphaPremultiplied,
                },
            )))
        }
    };
    ctx.set_transform(Affine::translate(case.origin));
    ctx.set_paint_transform(Affine::IDENTITY);
    ctx.set_paint(Image {
        image,
        sampler: ImageSampler {
            x_extend: peniko::Extend::Pad,
            y_extend: peniko::Extend::Pad,
            quality: ImageQuality::Low,
            alpha,
        },
    });
    ctx.set_tint(color.map(|color| Tint {
        color,
        mode: TintMode::AlphaMask,
    }));
    ctx.fill_rect(&case.rect);
    ctx.flush();

    let mut target = Pixmap::new(tw, th);
    target.data_as_u8_slice_mut().copy_from_slice(dest);
    ctx.render_with(
        &mut target,
        &mut Resources::default(),
        RasterizerSettings {
            render_mode: mode,
            target_init: TargetInit::SrcOver,
            ..Default::default()
        },
    );
    target.data_as_u8_slice().to_vec()
}

/// Draw `coverage` both ways over `dests` (one destination per target row) and compare.
fn check(coverage: &[u8], height: u16, colors: &[AlphaColor<Srgb>], modes: &[RenderMode]) -> usize {
    let dests = destinations();
    let (tw, th) = (usize::from(MAP_WIDTH) + 16, usize::from(height) + 8);
    let mut dest = vec![0_u8; tw * th * 4];
    for y in 0..th {
        let d = dests[y % dests.len()];
        for x in 0..tw {
            dest[(y * tw + x) * 4..][..4].copy_from_slice(&d);
        }
    }

    let mut tints: Vec<Option<AlphaColor<Srgb>>> = vec![None];
    tints.extend(colors.iter().copied().map(Some));

    let mut compared = 0;
    for &mode in modes {
        for case in cases(f64::from(height)) {
            for &tint in &tints {
                for alpha in [1.0, 0.6] {
                    let old = render(
                        coverage,
                        height,
                        &dest,
                        Source::Pixmap,
                        &case,
                        tint,
                        alpha,
                        mode,
                    );
                    let new = render(
                        coverage,
                        height,
                        &dest,
                        Source::Coverage,
                        &case,
                        tint,
                        alpha,
                        mode,
                    );
                    if old != new {
                        let i = old.iter().zip(&new).position(|(a, b)| a != b).unwrap();
                        let (px, c) = (i / 4, i % 4);
                        panic!(
                            "differs: mode {mode:?}, origin {:?}, rect {:?}, tint {tint:?}, alpha \
                             {alpha}, pixel ({}, {}) channel {c}: {} vs {}",
                            case.origin,
                            case.rect,
                            px % tw,
                            px / tw,
                            old[i],
                            new[i]
                        );
                    }
                    compared += old.len();
                }
            }
        }
    }
    compared
}

/// Every coverage value (the column) against every destination (the row).
#[test]
fn coverage_blit_matches_pixmap_path_for_every_coverage_and_destination() {
    let height = destinations().len() as u16;
    let coverage: Vec<u8> = (0..usize::from(height)).flat_map(|_| 0..=255_u8).collect();
    let compared = check(&coverage, height, &colors(), &[RenderMode::OptimizeSpeed]);
    assert!(compared > 0);
}

/// Sparse coverage with runs of zeros (whole skipped blocks) and the f32 pipeline.
#[test]
fn coverage_blit_matches_pixmap_path_for_sparse_coverage_and_both_pipelines() {
    let height = 96_u16;
    let mut rng = Rng(7);
    let coverage: Vec<u8> = (0..usize::from(height) * usize::from(MAP_WIDTH))
        .map(|i| {
            let (x, y) = (i % 256, i / 256);
            if (x / 8 + y / 4) % 3 == 0 {
                0
            } else {
                match rng.next() % 4 {
                    0 => 0,
                    1 => 255,
                    _ => rng.next(),
                }
            }
        })
        .collect();
    let colors = colors();
    check(
        &coverage,
        height,
        &colors[..8],
        &[RenderMode::OptimizeSpeed, RenderMode::OptimizeQuality],
    );
}
