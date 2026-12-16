#![no_main]
#[path = "common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use quire_engine::{Document, Metadata, SaveOptions};

fuzz_target!(|data: &[u8]| {
    let Ok(doc) = Document::open(data.to_vec(), None) else { return };
    let opts = SaveOptions { compress: true };
    let mut outputs = Vec::new();
    outputs.extend(doc.save(opts).ok());
    outputs.extend(doc.save(SaveOptions { compress: false }).ok());
    outputs.extend(doc.rotate_pages(&[(0, 90)], opts).ok());
    let meta = Metadata { title: Some("fuzz".into()), ..Default::default() };
    outputs.extend(doc.set_metadata(&meta, opts).ok());
    for out in outputs {
        if let Ok(again) = Document::open(out, None) {
            common::exercise(&again);
            let _ = again.save(opts);
        }
    }
});
