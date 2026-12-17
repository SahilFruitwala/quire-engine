//! A text cache shared across pages must not change what extraction, search or redaction see.

use std::sync::Arc;

use hayro::hayro_syntax::Pdf;
use quire_engine::text::{
    TextCache, extract_page_text_with_boxes, extract_page_text_with_boxes_cached,
};
use quire_engine::{Document, SaveOptions};

/// One page per entry of `pages`: `(base font, content stream)`. Pages deliberately use different
/// fonts that share glyph names, so a cache that conflated fonts would hand out the wrong boxes.
fn multi_page_pdf(pages: &[(&str, &str)]) -> Vec<u8> {
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            (0..pages.len())
                .map(|i| format!("{} 0 R", 3 + 3 * i))
                .collect::<Vec<_>>()
                .join(" "),
            pages.len()
        ),
    ];
    for (i, (font, content)) in pages.iter().enumerate() {
        let (font_id, content_id) = (4 + 3 * i, 5 + 3 * i);
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
        ));
        objects.push(format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /{font} >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }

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

fn sample_pdf() -> Vec<u8> {
    multi_page_pdf(&[
        (
            "Helvetica",
            "BT /F1 18 Tf 30 240 Td (alpha SECRET beta WWW iii) Tj 0 -40 Td (Hello, Quire 2024) Tj ET",
        ),
        (
            "Times-Roman",
            "BT /F1 18 Tf 30 240 Td (SECRET gamma delta WWW iii) Tj 0 -40 Td (Hello, Quire 2024) Tj ET",
        ),
        (
            "Courier",
            "BT /F1 18 Tf 30 240 Td (delta SECRET epsilon WWW iii) Tj 0 -40 Td (Hello, Quire 2024) Tj ET",
        ),
        (
            "Helvetica-Bold",
            "BT /F1 12 Tf 30 240 Td [(SEC) -50 (RET) 120 ( tail)] TJ ET",
        ),
    ])
}

#[test]
fn shared_cache_gives_identical_items_and_boxes() {
    let bytes = sample_pdf();
    let pdf = Pdf::new(Arc::new(bytes)).expect("parse");
    let pages = pdf.pages();
    assert_eq!(pages.len(), 4);

    let shared = TextCache::new();
    // Two passes: the second runs entirely on a warm cache.
    for pass in 0..2 {
        for (idx, page) in pages.iter().enumerate() {
            let fresh = extract_page_text_with_boxes(page);
            let cached = extract_page_text_with_boxes_cached(page, &shared);
            assert!(!fresh.is_empty(), "page {idx} has text");
            assert_eq!(fresh.len(), cached.len(), "page {idx} pass {pass}");
            for (f, c) in fresh.iter().zip(&cached) {
                assert_eq!(f.item, c.item, "page {idx} pass {pass}");
                assert_eq!(f.char_boxes, c.char_boxes, "page {idx} pass {pass}");
            }
        }
    }
}

#[test]
fn cache_does_not_conflate_fonts_with_shared_glyph_names() {
    let bytes = sample_pdf();
    let pdf = Pdf::new(Arc::new(bytes)).expect("parse");
    let pages = pdf.pages();

    // "WWW iii" has very different widths in Helvetica, Times and Courier.
    let shared = TextCache::new();
    let widths: Vec<f32> = pages
        .iter()
        .take(3)
        .map(|p| {
            let items = extract_page_text_with_boxes_cached(p, &shared);
            let it = items
                .iter()
                .find(|i| i.item.str.contains("WWW"))
                .expect("WWW item");
            it.item.w
        })
        .collect();
    assert!(
        widths[0] != widths[1] && widths[1] != widths[2] && widths[0] != widths[2],
        "per-font boxes must differ: {widths:?}"
    );
}

#[test]
fn search_across_pages_matches_per_page_extraction() {
    let doc = Document::open(sample_pdf(), None).expect("open");
    let hits = doc.search("SECRET", true).expect("search");
    let pages: Vec<usize> = hits.iter().map(|h| h.page).collect();
    assert_eq!(pages, vec![0, 1, 2, 3], "one hit per page");

    // Each hit must equal the union of the matching characters' boxes from an uncached extraction.
    let pdf = Pdf::new(Arc::new(sample_pdf())).expect("parse");
    for (hit, page) in hits.iter().zip(pdf.pages().iter()) {
        let items = extract_page_text_with_boxes(page);
        let (item, start) = items
            .iter()
            .find_map(|i| i.item.str.find("SECRET").map(|p| (i, p)))
            .expect("match in item");
        let boxes: Vec<_> = item.char_boxes[start..start + 6].iter().flatten().collect();
        let x0 = boxes.iter().map(|b| b.x0).fold(f64::INFINITY, f64::min);
        let x1 = boxes.iter().map(|b| b.x1).fold(f64::NEG_INFINITY, f64::max);
        let y0 = boxes.iter().map(|b| b.y0).fold(f64::INFINITY, f64::min);
        let y1 = boxes.iter().map(|b| b.y1).fold(f64::NEG_INFINITY, f64::max);
        assert_eq!(hit.x, x0 as f32, "page {}", hit.page);
        assert_eq!(hit.y, y0 as f32, "page {}", hit.page);
        assert_eq!(hit.w, (x1 - x0) as f32, "page {}", hit.page);
        assert_eq!(hit.h, (y1 - y0) as f32, "page {}", hit.page);
    }
}

#[test]
fn redaction_across_pages_still_removes_every_hit() {
    let doc = Document::open(sample_pdf(), None).expect("open");
    let hits = doc.search("SECRET", true).expect("search");
    assert_eq!(hits.len(), 4);

    let mut by_page: Vec<(usize, Vec<[f32; 4]>)> = Vec::new();
    for h in &hits {
        by_page.push((h.page, vec![[h.x, h.y, h.w, h.h]]));
    }
    let out = doc
        .redact(&by_page, [0.0, 0.0, 0.0], SaveOptions { compress: true })
        .expect("redact");
    let redacted = Document::open(out, None).expect("reopen");
    assert!(
        redacted.search("SECRET", false).expect("search").is_empty(),
        "no SECRET may survive on any page"
    );
    // Unredacted neighbours on every page are untouched.
    assert_eq!(redacted.search("Hello", true).expect("search").len(), 3);
    assert_eq!(redacted.search("gamma", true).expect("search").len(), 1);
}
