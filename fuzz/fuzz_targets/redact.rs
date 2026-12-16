#![no_main]
#[path = "common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use quire_engine::{Document, RedactOptions, SaveOptions};

fuzz_target!(|data: &[u8]| {
    let Ok(doc) = Document::open(data.to_vec(), None) else { return };
    let mut redactions = Vec::new();
    for page in 0..doc.page_count().min(2) {
        let Ok(size) = doc.page_size(page) else { continue };
        // One box over the middle of the page, one over the whole page.
        let (w, h) = (size.width, size.height);
        redactions.push((page, vec![[w * 0.25, h * 0.25, w * 0.5, h * 0.5], [0.0, 0.0, w, h]]));
    }
    let opts = RedactOptions { images: true, vectors: true };
    if let Ok(out) = doc.redact_with(&redactions, [0.0, 0.0, 0.0], SaveOptions { compress: true }, opts)
        && let Ok(again) = Document::open(out, None)
    {
        common::exercise(&again);
    }
});
