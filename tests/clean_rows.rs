//! Rendering into a reused `RenderBuffer` skips clearing rows that were already the white
//! background and that the new page does not draw on. The output must be byte for byte what a
//! fresh render of the same page gives, whatever was rendered into the buffer before.

use quire_engine::{Document, RenderBuffer};

/// (media box, rotate, content, resources)
const PAGES: &[(&str, u32, &str, &str)] = &[
    // 0: a little text near the top, mostly blank
    (
        "0 0 612 792",
        0,
        "BT /F1 12 Tf 72 700 Td (Hello blank rows) Tj ET",
        "/Font << /F1 5 0 R >>",
    ),
    // 1: completely blank
    ("0 0 612 792", 0, "", ""),
    // 2: draws everywhere
    (
        "0 0 612 792",
        0,
        "0.2 0.4 0.9 rg 0 0 612 792 re f 1 g BT /F1 40 Tf 50 400 Td (Full) Tj ET",
        "/Font << /F1 5 0 R >>",
    ),
    // 3: small page
    (
        "0 0 200 100",
        0,
        "1 0 0 rg 10 10 50 30 re f BT /F1 10 Tf 5 80 Td (small) Tj ET",
        "/Font << /F1 5 0 R >>",
    ),
    // 4: rotated page with a stroke and text at the bottom
    (
        "0 0 612 792",
        90,
        "0 G 4 w 20 20 m 300 40 l S BT /F1 18 Tf 30 30 Td (rot) Tj ET",
        "/Font << /F1 5 0 R >>",
    ),
    // 5: text only in the middle band, a clip, and a white rect
    (
        "0 0 612 792",
        0,
        "q 100 300 300 100 re W n BT /F1 30 Tf 90 340 Td (clipped text) Tj ET Q 1 g 0 0 50 50 re f",
        "/Font << /F1 5 0 R >>",
    ),
    // 6: transparency and a blend mode (hayro redoes the page without the direct shortcuts)
    (
        "0 0 612 792",
        0,
        "BT /F1 12 Tf 72 700 Td (blend) Tj ET /GS1 gs 1 0 0 rg 100 100 200 200 re f",
        "/Font << /F1 5 0 R >> /ExtGState << /GS1 << /BM /Multiply /ca 0.5 >> >>",
    ),
    // 7: text on the bottom rows only
    (
        "0 0 612 792",
        0,
        "BT /F1 9 Tf 10 3 Td (bottom edge) Tj ET",
        "/Font << /F1 5 0 R >>",
    ),
    // 8: odd height (not a multiple of the 4 pixel tile height), shading-free thin lines
    (
        "0 0 301 203",
        0,
        "0 G 0.1 w 0 0 m 301 203 l S BT /F1 11 Tf 3 190 Td (odd) Tj ET",
        "/Font << /F1 5 0 R >>",
    ),
    // 9: white-on-white content (draws, but leaves the page white)
    (
        "0 0 612 792",
        0,
        "1 g 100 100 300 300 re f BT /F1 20 Tf 120 200 Td (white) Tj ET",
        "/Font << /F1 5 0 R >>",
    ),
];

fn build() -> Vec<u8> {
    // objects: 1 catalog, 2 pages, 3..4 unused padding, 5 font, then page/content pairs
    let mut objs: Vec<String> = vec![String::new(); 6];
    objs[1] = "<< /Type /Catalog /Pages 2 0 R >>".into();
    objs[3] = "<< >>".into();
    objs[4] = "<< >>".into();
    objs[5] = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into();
    let mut kids = Vec::new();
    for (media, rotate, content, resources) in PAGES {
        let content_id = objs.len() + 1;
        let page_id = objs.len();
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [{media}] /Rotate {rotate} \
             /Resources << {resources} >> /Contents {content_id} 0 R >>"
        ));
        objs.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
        kids.push(format!("{page_id} 0 R"));
    }
    objs[2] = format!(
        "<< /Type /Pages /Count {} /Kids [{}] >>",
        PAGES.len(),
        kids.join(" ")
    );
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (i, body) in objs.iter().enumerate().skip(1) {
        offsets.push(out.len());
        out.extend_from_slice(format!("{i} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len()).as_bytes());
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len()
        )
        .as_bytes(),
    );
    out
}

fn check(doc: &Document, buf: &mut RenderBuffer, page: usize, dpi: f32, what: &str) {
    let (w, h) = doc.render_into_buffer(page, dpi, buf).unwrap();
    let fresh = doc.render(page, dpi).unwrap();
    assert_eq!((w, h), (fresh.width, fresh.height), "{what}: size");
    assert!(
        buf.data == fresh.rgba,
        "{what}: page {page} at {dpi} dpi differs from a fresh render"
    );
}

#[test]
fn every_page_after_every_page_matches_a_fresh_render() {
    let doc = Document::open(build(), None).unwrap();
    for dpi in [72.0, 150.0] {
        for a in 0..PAGES.len() {
            for b in 0..PAGES.len() {
                let mut buf = RenderBuffer::new();
                check(&doc, &mut buf, a, dpi, "first");
                check(&doc, &mut buf, b, dpi, &format!("after page {a}"));
                // And the same page twice (everything it left white is skipped).
                check(&doc, &mut buf, b, dpi, &format!("repeat after page {a}"));
            }
        }
    }
}

#[test]
fn a_long_mixed_sequence_with_changing_dpi_matches() {
    let doc = Document::open(build(), None).unwrap();
    let mut buf = RenderBuffer::new();
    let mut seed = 12345u32;
    for i in 0..200 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let page = (seed >> 16) as usize % PAGES.len();
        let dpi = [72.0, 100.0, 150.0][(seed >> 8) as usize % 3];
        check(&doc, &mut buf, page, dpi, &format!("step {i}"));
    }
}

#[test]
fn invalidate_and_release_recover_from_modified_pixels() {
    let doc = Document::open(build(), None).unwrap();
    let mut buf = RenderBuffer::new();
    check(&doc, &mut buf, 1, 72.0, "blank");
    // Scribble over the buffer, as a caller might, then tell the buffer.
    buf.data.iter_mut().for_each(|b| *b = 7);
    buf.invalidate();
    check(&doc, &mut buf, 1, 72.0, "after invalidate");
    buf.data.iter_mut().for_each(|b| *b = 9);
    buf.release();
    check(&doc, &mut buf, 0, 72.0, "after release");
}

#[test]
fn render_into_plain_vec_is_unaffected_by_stale_pixels() {
    let doc = Document::open(build(), None).unwrap();
    let mut v = vec![3u8; 5000];
    for page in 0..PAGES.len() {
        let fresh = doc.render(page, 72.0).unwrap();
        doc.render_into(page, 72.0, &mut v).unwrap();
        assert!(v == fresh.rgba, "page {page}");
    }
}

#[test]
fn a_failed_render_leaves_the_buffer_usable() {
    let doc = Document::open(build(), None).unwrap();
    let mut buf = RenderBuffer::new();
    check(&doc, &mut buf, 0, 72.0, "first");
    assert!(doc.render_into_buffer(99, 72.0, &mut buf).is_err());
    assert!(doc.render_into_buffer(0, f32::NAN, &mut buf).is_err());
    check(&doc, &mut buf, 1, 72.0, "after errors");
}
