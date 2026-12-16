//! Redaction must not leave replacement text (`/ActualText`, `/Alt`, `/E`) behind for content it
//! removed, since text extractors prefer it to the glyphs, while leaving the marked content of
//! everything that was not redacted untouched.

use std::io::Read;

use flate2::read::ZlibDecoder;
use quire_engine::{Document, SaveOptions};

fn build_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn stream_object(dict_extra: &str, data: &str) -> Vec<u8> {
    format!(
        "<< {dict_extra} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
    .into_bytes()
}

/// One page (400x300) with Helvetica, `/Properties` resources, a form XObject `/Fm0`, and the
/// given page content.
fn page_pdf(content: &str) -> Vec<u8> {
    build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 5 0 R \
          /Resources << /Font << /F1 4 0 R >> /XObject << /Fm0 6 0 R >> \
          /Properties << /MC0 7 0 R /MC1 << /MCID 5 /ActualText (NAMED-SECRET) /Alt (NAMED-ALT) >> >> >> >>"
            .to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        stream_object("", content),
        stream_object(
            "/Type /XObject /Subtype /Form /BBox [0 0 400 300] /Resources << /Font << /F1 4 0 R >> >>",
            "BT /F1 14 Tf 36 100 Td (form words) Tj ET",
        ),
        b"<< /MCID 3 /ActualText (SHARED-SECRET) /E (SHARED-EXPANSION) >>".to_vec(),
    ])
}

/// Every byte of the file plus the inflated contents of every Flate stream in it.
fn all_bytes(pdf: &[u8]) -> Vec<u8> {
    let mut out = pdf.to_vec();
    let mut from = 0;
    while let Some(pos) = find(&pdf[from..], b"stream\n") {
        let start = from + pos + b"stream\n".len();
        let Some(len) = find(&pdf[start..], b"endstream") else {
            break;
        };
        let mut inflated = Vec::new();
        if ZlibDecoder::new(&pdf[start..start + len])
            .read_to_end(&mut inflated)
            .is_ok()
        {
            out.extend_from_slice(b"\n");
            out.extend_from_slice(&inflated);
        }
        from = start + len;
    }
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    find(haystack, needle.as_bytes()).is_some()
}

fn redact_text(doc: &Document, needle: &str) -> Vec<u8> {
    let hits = doc.search(needle, true).expect("search");
    assert_eq!(hits.len(), 1, "expected one hit for {needle}");
    let h = &hits[0];
    doc.redact(
        &[(0, vec![[h.x, h.y, h.w, h.h]])],
        [0.0, 0.0, 0.0],
        SaveOptions { compress: false },
    )
    .expect("redact")
}

#[test]
fn inline_actualtext_forms_are_removed_with_their_glyphs() {
    // Literal, hex and UTF-16BE-with-BOM strings, plus /Alt and /E on the same dictionary.
    let content = "\
BT /F1 16 Tf 36 270 Td (visible words) Tj ET
/Span << /MCID 1 /ActualText (LITERAL-SECRET) /Alt (LITERAL-ALT) /E (LITERAL-EXP) >> BDC
BT /F1 16 Tf 36 240 Td (alpha secret) Tj ET
EMC
/Span << /ActualText <48455853454352455421> >> BDC
BT /F1 16 Tf 36 210 Td (beta secret) Tj ET
EMC
/Span << /ActualText <FEFF0055004E00490053004500430052> >> BDC
BT /F1 16 Tf 36 180 Td (gamma secret) Tj ET
EMC
";
    let doc = Document::open(page_pdf(content), None).expect("open");
    let rects: Vec<[f32; 4]> = ["alpha secret", "beta secret", "gamma secret"]
        .iter()
        .map(|n| {
            let h = &doc.search(n, true).expect("search")[0];
            [h.x, h.y, h.w, h.h]
        })
        .collect();
    let bytes = doc
        .redact(
            &[(0, rects)],
            [0.0, 0.0, 0.0],
            SaveOptions { compress: false },
        )
        .expect("redact");

    let all = all_bytes(&bytes);
    for leaked in [
        "LITERAL-SECRET",
        "LITERAL-ALT",
        "LITERAL-EXP",
        "HEXSECRET!",
        "UNISECR",
    ] {
        assert!(!contains(&all, leaked), "{leaked} survived redaction");
    }
    // Hex and UTF-16 forms are checked in their encoded spelling too.
    assert!(!contains(&all, "48455853454352455421"));
    assert!(!contains(&all, "FEFF0055004E00490053004500430052"));
    // Other properties of the dictionary are kept, and the visible text is untouched.
    assert!(contains(&all, "/MCID 1"));
    let redacted = Document::open(bytes, None).expect("reopen");
    assert_eq!(
        redacted
            .search("visible words", true)
            .expect("search")
            .len(),
        1
    );
    assert!(redacted.search("secret", false).expect("search").is_empty());
}

#[test]
fn actualtext_of_untouched_marked_content_is_kept() {
    let content = "\
/Span << /ActualText (KEEP-ME) >> BDC
BT /F1 16 Tf 36 270 Td (stays here) Tj ET
EMC
/Span << /ActualText (DROP-ME) >> BDC
BT /F1 16 Tf 36 230 Td (goes away) Tj ET
EMC
";
    let doc = Document::open(page_pdf(content), None).expect("open");
    let bytes = redact_text(&doc, "goes away");
    let all = all_bytes(&bytes);
    assert!(!contains(&all, "DROP-ME"));
    assert!(contains(&all, "/ActualText (KEEP-ME)"));
    let redacted = Document::open(bytes, None).expect("reopen");
    assert_eq!(
        redacted.search("stays here", true).expect("search").len(),
        1
    );
}

#[test]
fn named_property_resources_are_copied_not_mutated() {
    // MC0 (shared with a span that is not redacted) and MC1 (used only by the redacted span).
    let content = "\
/Span /MC0 BDC
BT /F1 16 Tf 36 270 Td (shared kept) Tj ET
EMC
/Span /MC0 BDC
BT /F1 16 Tf 36 230 Td (shared gone) Tj ET
EMC
/Span /MC1 BDC
BT /F1 16 Tf 36 190 Td (solo gone) Tj ET
EMC
";
    let doc = Document::open(page_pdf(content), None).expect("open");
    let hits: Vec<[f32; 4]> = ["shared gone", "solo gone"]
        .iter()
        .map(|n| {
            let h = &doc.search(n, true).expect("search")[0];
            [h.x, h.y, h.w, h.h]
        })
        .collect();
    let bytes = doc
        .redact(
            &[(0, hits)],
            [0.0, 0.0, 0.0],
            SaveOptions { compress: false },
        )
        .expect("redact");
    let all = all_bytes(&bytes);

    // The span left alone still resolves to the original dictionary, replacement text included.
    assert!(contains(&all, "SHARED-SECRET"));
    assert!(contains(&all, "SHARED-EXPANSION"));
    // MC1 was only used by a redacted span: its original is gone from the file.
    assert!(!contains(&all, "NAMED-SECRET"));
    assert!(!contains(&all, "NAMED-ALT"));
    // The copy used by the redacted span keeps the non-text keys.
    assert!(contains(&all, "/MCID 5"));

    let redacted = Document::open(bytes, None).expect("reopen");
    assert_eq!(
        redacted.search("shared kept", true).expect("search").len(),
        1
    );
    assert!(redacted.search("gone", true).expect("search").is_empty());
}

#[test]
fn redacting_one_use_of_a_named_property_scrubs_that_use_only() {
    let content = "\
/Span /MC0 BDC
BT /F1 16 Tf 36 270 Td (keep this) Tj ET
EMC
/Span /MC0 BDC
BT /F1 16 Tf 36 230 Td (drop this) Tj ET
EMC
";
    let doc = Document::open(page_pdf(content), None).expect("open");
    let bytes = redact_text(&doc, "drop this");
    let all = all_bytes(&bytes);
    // Still referenced by the kept span.
    assert!(contains(&all, "SHARED-SECRET"));
    // The redacted span no longer points at MC0.
    let stream_text = String::from_utf8_lossy(&all).into_owned();
    assert_eq!(stream_text.matches("/Span /MC0 BDC").count(), 1);
    assert_eq!(stream_text.matches("/Span /QRedP0 BDC").count(), 1);
}

#[test]
fn nested_sequences_and_spans_across_text_objects() {
    let content = "\
/P << /ActualText (OUTER-SECRET) >> BDC
BT /F1 16 Tf 36 270 Td (outer first) Tj ET
/Span << /ActualText (INNER-KEPT) >> BDC
BT /F1 16 Tf 36 240 Td (inner clean) Tj ET
EMC
/Span /Plain BDC
BT /F1 16 Tf 36 210 Td (inner gone) Tj ET
EMC
EMC
/P << /ActualText (SECOND-KEPT) >> BDC
BT /F1 16 Tf 36 170 Td (second clean) Tj ET
EMC
";
    let doc = Document::open(page_pdf(content), None).expect("open");
    let bytes = redact_text(&doc, "inner gone");
    let all = all_bytes(&bytes);
    // A hit anywhere inside the outer span scrubs it...
    assert!(!contains(&all, "OUTER-SECRET"));
    // ...but siblings and inner spans that had nothing redacted keep theirs.
    assert!(contains(&all, "INNER-KEPT"));
    assert!(contains(&all, "SECOND-KEPT"));
}

#[test]
fn span_around_a_form_xobject_is_scrubbed_when_the_form_text_is_redacted() {
    let content = "\
/Span << /ActualText (FORM-SECRET) >> BDC
/Fm0 Do
EMC
BT /F1 16 Tf 36 270 Td (page words) Tj ET
";
    let doc = Document::open(page_pdf(content), None).expect("open");
    let bytes = redact_text(&doc, "form words");
    let all = all_bytes(&bytes);
    assert!(!contains(&all, "FORM-SECRET"));
    let redacted = Document::open(bytes, None).expect("reopen");
    assert!(
        redacted
            .search("form words", true)
            .expect("search")
            .is_empty()
    );
    assert_eq!(
        redacted.search("page words", true).expect("search").len(),
        1
    );
}

#[test]
fn alt_on_a_redacted_vector_path_is_scrubbed() {
    let content = "\
BT /F1 16 Tf 36 270 Td (visible words) Tj ET
/Figure << /MCID 9 /Alt (PATH-ALT-SECRET) >> BDC
0 0 1 rg 100 100 80 60 re f
EMC
/Figure << /MCID 10 /Alt (KEPT-PATH-ALT) >> BDC
0 1 0 rg 300 20 40 30 re f
EMC
";
    let doc = Document::open(page_pdf(content), None).expect("open");
    // Upright top-left coordinates: the first rectangle spans y 140..200 from the top.
    let bytes = doc
        .redact(
            &[(0, vec![[110.0, 150.0, 20.0, 20.0]])],
            [0.0, 0.0, 0.0],
            SaveOptions { compress: false },
        )
        .expect("redact");
    let all = all_bytes(&bytes);
    assert!(
        !contains(&all, "PATH-ALT-SECRET"),
        "/Alt of the redacted path survived"
    );
    assert!(
        contains(&all, "KEPT-PATH-ALT"),
        "/Alt of untouched content must stay"
    );
}
