//! The document-lifetime render and text caches must never change output: repeated and
//! out-of-order calls, calls across the page-count reset, and calls after `clear_cache` all match a
//! freshly opened document byte for byte, and an edited document is a new document with new caches.

use quire_engine::{Document, SaveOptions, TextStamp};

/// More pages than twice the cache's reset interval (64), so a sequential pass crosses it twice.
const PAGES: usize = 140;

/// `PAGES` small pages that share two font objects (Helvetica, Times) and differ in text, fills
/// and a stroked line, so a stale or conflated cache entry would change pixels or boxes.
fn shared_font_pdf() -> Vec<u8> {
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {PAGES} >>",
            (0..PAGES)
                .map(|i| format!("{} 0 R", 5 + 2 * i))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>".to_string(),
    ];
    for i in 0..PAGES {
        let content_id = 6 + 2 * i;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 220 160] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {content_id} 0 R >>"
        ));
        let content = format!(
            "{} 0.4 0.8 rg {} 100 60 30 re f 0 G 2 w 10 {} m 200 20 l S\n\
             BT /F1 14 Tf 12 130 Td (Page {i} SECRET Helv) Tj ET\n\
             BT /F2 {} Tf 12 100 Td (Times quick brown fox {}) Tj ET",
            i as f32 / 140.0,
            (i * 7) % 120,
            (i * 3) % 150,
            10 + i % 9,
            i * 31
        );
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    serialize(&objects)
}

fn serialize(objects: &[String]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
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

fn fresh_render(bytes: &[u8], page: usize, dpi: f32) -> (u32, u32, Vec<u8>) {
    let doc = Document::open(bytes.to_vec(), None).expect("open");
    let r = doc.render(page, dpi).expect("render");
    (r.width, r.height, r.rgba)
}

fn assert_render_matches_fresh(doc: &Document, bytes: &[u8], page: usize, dpi: f32, what: &str) {
    let got = doc.render(page, dpi).expect("render");
    let (w, h, rgba) = fresh_render(bytes, page, dpi);
    assert_eq!((got.width, got.height), (w, h), "{what}: page {page} size");
    assert!(
        got.rgba == rgba,
        "{what}: page {page} @ {dpi} dpi pixels differ from a fresh document"
    );
}

#[test]
fn render_is_identical_to_a_fresh_document_across_the_reset() {
    let bytes = shared_font_pdf();
    let doc = Document::open(bytes.clone(), None).expect("open");
    assert_eq!(doc.page_count(), PAGES);

    // Sequential pass over every page: crosses the page-count reset twice.
    for page in 0..PAGES {
        assert_render_matches_fresh(&doc, &bytes, page, 72.0, "sequential");
    }
    // Same page repeatedly, out-of-order pages and a different dpi on a warm cache.
    for _ in 0..3 {
        assert_render_matches_fresh(&doc, &bytes, 5, 72.0, "repeat");
    }
    for page in [99, 3, 130, 3, 64, 63, 65, 0, 139] {
        assert_render_matches_fresh(&doc, &bytes, page, 110.0, "scattered");
    }
}

#[test]
fn render_into_reuses_the_cache_and_matches_render() {
    let bytes = shared_font_pdf();
    let doc = Document::open(bytes.clone(), None).expect("open");
    let mut buf = Vec::new();
    for page in [0, 1, 2, 1, 0, 70] {
        let (w, h) = doc.render_into(page, 96.0, &mut buf).expect("render_into");
        let (fw, fh, rgba) = fresh_render(&bytes, page, 96.0);
        assert_eq!((w, h), (fw, fh));
        assert!(
            buf == rgba,
            "render_into page {page} differs from a fresh document"
        );
    }
}

#[test]
fn text_and_search_are_identical_to_a_fresh_document() {
    let bytes = shared_font_pdf();
    let doc = Document::open(bytes.clone(), None).expect("open");

    // Two passes over all pages (crossing the reset), then scattered repeats.
    for pass in 0..2 {
        for page in 0..PAGES {
            let fresh = Document::open(bytes.clone(), None)
                .unwrap()
                .text(page)
                .unwrap();
            assert!(!fresh.is_empty());
            assert_eq!(doc.text(page).unwrap(), fresh, "page {page} pass {pass}");
        }
    }
    let search_cached = doc.search("secret", false).unwrap();
    let search_fresh = Document::open(bytes.clone(), None)
        .unwrap()
        .search("secret", false)
        .unwrap();
    assert_eq!(search_cached.len(), PAGES);
    assert_eq!(search_cached, search_fresh);

    // Search then text on the now-warm cache, and rendering in between must not interfere.
    assert_render_matches_fresh(&doc, &bytes, 10, 72.0, "between text calls");
    assert_eq!(
        doc.text(70).unwrap(),
        Document::open(bytes, None).unwrap().text(70).unwrap()
    );
}

#[test]
fn clear_cache_changes_nothing_but_memory() {
    let bytes = shared_font_pdf();
    let doc = Document::open(bytes.clone(), None).expect("open");
    let before_text = doc.text(7).unwrap();
    let before_px = doc.render(7, 72.0).unwrap().rgba;

    doc.clear_cache();
    doc.clear_cache(); // idempotent, also on an empty cache

    assert_eq!(doc.text(7).unwrap(), before_text);
    assert!(doc.render(7, 72.0).unwrap().rgba == before_px);
    assert_render_matches_fresh(&doc, &bytes, 8, 72.0, "after clear");
}

#[test]
fn edits_are_new_documents_with_their_own_caches() {
    let bytes = shared_font_pdf();
    let doc = Document::open(bytes.clone(), None).expect("open");
    // Warm both caches on page 0.
    let text_before = doc.text(0).unwrap();
    let px_before = doc.render(0, 72.0).unwrap().rgba;

    let stamp = TextStamp {
        text: "STAMPED-NEW".to_string(),
        x: 10.0,
        y: 20.0,
        size: 12.0,
        ..TextStamp::default()
    };
    let edited_bytes = doc.stamp_text(0, &stamp, SaveOptions::default()).unwrap();
    let edited = Document::open(edited_bytes.clone(), None).unwrap();

    let edited_text = edited.text(0).unwrap();
    assert!(edited_text.iter().any(|t| t.str.contains("STAMPED-NEW")));
    assert!(!text_before.iter().any(|t| t.str.contains("STAMPED-NEW")));
    assert!(
        edited.render(0, 72.0).unwrap().rgba != px_before,
        "edit must change pixels"
    );
    assert_render_matches_fresh(&edited, &edited_bytes, 0, 72.0, "edited");
    assert!(!edited.search("STAMPED-NEW", true).unwrap().is_empty());

    // The original is untouched, and still correct on its warm cache.
    assert_eq!(doc.text(0).unwrap(), text_before);
    assert!(doc.render(0, 72.0).unwrap().rgba == px_before);

    // Redaction reads through its own pass cache and reflects the document's current content.
    let redacted_bytes = doc
        .redact(
            &[(0, vec![[0.0, 0.0, 220.0, 160.0]])],
            [0.0, 0.0, 0.0],
            SaveOptions::default(),
        )
        .unwrap();
    let redacted = Document::open(redacted_bytes, None).unwrap();
    assert!(
        redacted.text(0).unwrap().is_empty(),
        "redacted page keeps no text"
    );
    assert!(!doc.text(0).unwrap().is_empty());
}

/// A TrueType font embedded once per page (stamped, then merged), as in a long scanned-and-OCR'd
/// or generated document. Skipped when no system font is available.
#[test]
fn embedded_font_shared_across_pages_matches_fresh_document() {
    let Some(font) = [
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ]
    .iter()
    .find_map(|p| std::fs::read(p).ok()) else {
        eprintln!("no system TrueType font; skipping");
        return;
    };

    let blank = Document::create_blank(300.0, 200.0).unwrap();
    let one = Document::open(blank, None)
        .unwrap()
        .stamp_text_with_font(
            0,
            &TextStamp {
                text: "Embedded font quick brown fox".to_string(),
                x: 20.0,
                y: 40.0,
                size: 16.0,
                ..TextStamp::default()
            },
            Some(&font),
            SaveOptions::default(),
        )
        .unwrap();
    let one_doc = Document::open(one, None).unwrap();
    let inputs: Vec<(&Document, Option<&[usize]>)> = (0..70).map(|_| (&one_doc, None)).collect();
    let bytes = Document::merge(&inputs, SaveOptions::default()).unwrap();

    let doc = Document::open(bytes.clone(), None).unwrap();
    assert_eq!(doc.page_count(), 70);
    for page in 0..70 {
        assert_render_matches_fresh(&doc, &bytes, page, 100.0, "embedded");
    }
    let fresh = Document::open(bytes, None).unwrap();
    for page in 0..70 {
        assert_eq!(doc.text(page).unwrap(), fresh.text(page).unwrap());
    }
}
