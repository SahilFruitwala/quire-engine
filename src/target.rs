//! Saving to fit a target size: tries lossless compress, then increasingly lossy image
//! settings, and keeps the gentlest result that fits.
//!
//! Not implemented (unlike the reference design): vector-precision trimming in the stronger
//! steps, so only image recompression gets the file smaller than lossless compress.

use crate::images::ImageOptions;
use crate::ops::SaveOptions;
use crate::{Document, EngineError};

const fn step(
    max_dpi: u32,
    min_ssim: u16,
    min_quality: u8,
    quality: u8,
    bilevel: u32,
) -> ImageOptions {
    ImageOptions {
        quality,
        max_dpi: Some(max_dpi),
        grayscale: false,
        bilevel: if bilevel == 0 { None } else { Some(bilevel) },
        min_ssim: Some(min_ssim),
        min_quality,
    }
}

/// The lossy steps tried after lossless compress, gentlest first (SSIM in thousandths).
/// `TargetResult::step` is the 1-based position in this ladder.
pub const TARGET_LADDER: [ImageOptions; 5] = [
    step(200, 975, 60, 92, 0),
    step(150, 955, 45, 85, 300),
    step(100, 930, 35, 75, 200),
    step(72, 910, 30, 65, 200),
    step(50, 880, 25, 55, 150),
];

/// Options for [`Document::save_to_target`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TargetOptions {
    /// The largest output wanted, in bytes.
    pub target: u64,
    /// Convert colour images to gray in every try (which skips the lossless step, as it cannot
    /// convert images).
    pub grayscale: bool,
}

/// The result of [`Document::save_to_target`].
#[derive(Debug, Clone)]
pub struct TargetResult {
    /// The saved file: the gentlest try that fits, or the smallest try when none does.
    pub bytes: Vec<u8>,
    /// The step `bytes` came from: `None` is lossless compress, `Some(n)` is
    /// `TARGET_LADDER[n - 1]`.
    pub step: Option<usize>,
    /// Whether `bytes` fits the target.
    pub fits: bool,
}

/// Find the gentlest step whose output is at most `target` bytes. Lossless compress (step 0) is
/// tried first, unless `grayscale`; then the lossy steps are bisected, assuming each is no
/// larger than the one before. At most four saves. `save(0)` is lossless, `save(n)` is
/// `TARGET_LADDER[n - 1]`.
fn fit(
    target: u64,
    grayscale: bool,
    mut save: impl FnMut(usize) -> Result<Vec<u8>, EngineError>,
) -> Result<TargetResult, EngineError> {
    let fits = |b: &[u8]| u64::try_from(b.len()).is_ok_and(|n| n <= target);
    let as_step = |s: usize| (s > 0).then_some(s);
    let mut smallest: Option<(usize, Vec<u8>)> = None;
    let keep_smallest = |smallest: &mut Option<(usize, Vec<u8>)>, step: usize, bytes: Vec<u8>| {
        if smallest.as_ref().is_none_or(|(_, b)| bytes.len() < b.len()) {
            *smallest = Some((step, bytes));
        }
    };
    if !grayscale {
        let bytes = save(0)?;
        if fits(&bytes) {
            return Ok(TargetResult {
                bytes,
                step: None,
                fits: true,
            });
        }
        keep_smallest(&mut smallest, 0, bytes);
    }
    let (mut lo, mut hi) = (1usize, TARGET_LADDER.len());
    let mut best: Option<(usize, Vec<u8>)> = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let bytes = save(mid)?;
        if fits(&bytes) {
            best = Some((mid, bytes));
            hi = mid - 1;
        } else {
            keep_smallest(&mut smallest, mid, bytes);
            lo = mid + 1;
        }
    }
    let (step, bytes, fits) = match (best, smallest) {
        (Some((s, b)), _) => (s, b, true),
        (None, Some((s, b))) => (s, b, false),
        (None, None) => {
            return Err(EngineError::InvalidArgument(
                "no step was tried".to_string(),
            ));
        }
    };
    Ok(TargetResult {
        bytes,
        step: as_step(step),
        fits,
    })
}

pub(crate) fn save_to_target(
    doc: &Document,
    opts: &TargetOptions,
) -> Result<TargetResult, EngineError> {
    let base = SaveOptions { compress: true };
    fit(opts.target, opts.grayscale, |step| {
        match step.checked_sub(1).and_then(|i| TARGET_LADDER.get(i)) {
            None => doc.save(base),
            Some(images) => doc.save_with_images(
                base,
                &ImageOptions {
                    grayscale: opts.grayscale,
                    ..*images
                },
            ),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A save whose output for each step is `sizes[step]` bytes; records the steps tried.
    fn run(target: u64, grayscale: bool, sizes: [usize; 6]) -> (TargetResult, Vec<usize>) {
        let mut tried = Vec::new();
        let r = fit(target, grayscale, |s| {
            tried.push(s);
            Ok(vec![0u8; sizes[s]])
        })
        .unwrap();
        (r, tried)
    }

    const SIZES: [usize; 6] = [1000, 800, 600, 400, 300, 200];

    #[test]
    fn lossless_first_then_the_gentlest_step_that_fits() {
        let (r, tried) = run(1000, false, SIZES);
        assert_eq!((r.step, r.fits, tried), (None, true, vec![0]));
        for (target, want) in [(800, 1), (700, 2), (600, 2), (450, 3), (300, 4), (250, 5)] {
            let (r, tried) = run(target, false, SIZES);
            assert_eq!(
                (r.step, r.fits, r.bytes.len()),
                (Some(want), true, SIZES[want]),
                "{target}"
            );
            assert!(tried.len() <= 4 && tried[0] == 0, "{tried:?}");
        }
    }

    #[test]
    fn nothing_fits_gives_the_smallest_output() {
        let (r, tried) = run(100, false, SIZES);
        assert_eq!((r.step, r.fits, r.bytes.len()), (Some(5), false, 200));
        assert_eq!(tried, vec![0, 3, 4, 5]);
        // Not monotone: the smallest output wins, wherever it was.
        let (r, _) = run(100, false, [1000, 900, 900, 150, 900, 900]);
        assert_eq!((r.step, r.fits, r.bytes.len()), (Some(3), false, 150));
    }

    #[test]
    fn grayscale_skips_lossless() {
        let (r, tried) = run(10_000, true, SIZES);
        assert_eq!((r.step, r.fits), (Some(1), true));
        assert_eq!(tried, vec![3, 1]);
    }
}
