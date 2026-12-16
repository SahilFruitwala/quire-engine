#![no_main]
#[path = "common.rs"]
mod common;

use libfuzzer_sys::fuzz_target;
use quire_engine::Document;

fuzz_target!(|data: &[u8]| {
    if let Ok(doc) = Document::open(data.to_vec(), None) {
        common::exercise(&doc);
        let _ = doc.search("e", false);
    }
});
