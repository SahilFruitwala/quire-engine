//! An embedded TrueType font whose dictionary gives no `/Widths` takes every advance from the font
//! program, which the font memoizes per code. Pages drawn after others (with the memo filled)
//! must be exactly what a fresh document draws, whatever codes the earlier pages used. Skipped
//! when no system TrueType font is available.

use quire_engine::Document;

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn write_pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< /Length {} {dict} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

/// Three pages with different strings in the same font; `widths` is the `/Widths` entry (or
/// nothing).
fn pdf(font: &[u8], widths: &str) -> Vec<u8> {
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        Vec::new(),
        format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /Embedded /FirstChar 32 /LastChar 126 \
             {widths} /Encoding /WinAnsiEncoding /FontDescriptor 4 0 R >>"
        )
        .into_bytes(),
        b"<< /Type /FontDescriptor /FontName /Embedded /Flags 32 /FontBBox [-200 -300 1200 1000] \
          /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 5 0 R >>"
            .to_vec(),
        stream(&format!("/Length1 {}", font.len()), font),
    ];
    let texts = [
        "Sphinx of black quartz, judge my vow 0123456789",
        "Pack my box with five dozen liquor jugs. WAVE iiii mmmm",
        "How vexingly quick daft zebras jump! (parentheses) [brackets]",
    ];
    let mut kids = String::new();
    for text in texts {
        let page = objs.len() + 1;
        kids += &format!("{page} 0 R ");
        let content = format!(
            "BT /F1 13 Tf 30 700 Td ({}) Tj 0 -30 Td (second line, {text}) Tj ET",
            text.replace('(', "\\(").replace(')', "\\)")
        );
        objs.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                page + 1
            )
            .into_bytes(),
        );
        objs.push(stream("", content.as_bytes()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{kids}] /Count 3 >>").into_bytes();
    write_pdf(&objs)
}

fn system_font() -> Option<Vec<u8>> {
    [
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ]
    .iter()
    .find_map(|p| std::fs::read(p).ok())
}

#[test]
fn advances_read_from_the_font_program_are_memoized_exactly() {
    let Some(font) = system_font() else {
        eprintln!("no system TrueType font; skipping");
        return;
    };
    let bytes = pdf(&font, "");
    let render =
        |doc: &Document, page: usize, dpi: f32| fnv1a(&doc.render(page, dpi).unwrap().rgba);
    for dpi in [72.0, 150.0] {
        let fresh = |page: usize| {
            let doc = Document::open(bytes.clone(), None).unwrap();
            render(&doc, page, dpi)
        };
        // Pages in an order that reuses codes across pages and renders a page twice.
        let doc = Document::open(bytes.clone(), None).unwrap();
        for page in [2, 0, 1, 0, 2, 1] {
            assert_eq!(
                render(&doc, page, dpi),
                fresh(page),
                "page {page} at {dpi} dpi"
            );
        }
    }
}
