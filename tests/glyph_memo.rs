//! Text pages on which the same glyphs are drawn with many different transforms: every sub-pixel
//! offset, several sizes, horizontal scaling, rise, rotation and skew, glyphs too large for the
//! glyph cache, colors and render modes. They exercise the per-page glyph memo of the vendored
//! hayro (which must give exactly what the outline and glyph caches give) and the integer-step
//! image painter of the vendored vello_cpu. The hashes were recorded from the engine before
//! either change, so any difference in output fails.
//!
//! Set `QUIRE_GLYPH_MEMO_PRINT=1` to print the hashes instead of checking them.

use quire_engine::Document;

const DPIS: [f32; 3] = [72.0, 100.0, 150.0];

fn build_pdf(contents: &[String]) -> Vec<u8> {
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>".into(),
    ];
    let resources = "<< /Font << /F1 3 0 R /F2 4 0 R >> >>";
    let first_page = objs.len() + 1;
    for (i, content) in contents.iter().enumerate() {
        let page = first_page + i * 2;
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources {resources} \
             /Contents {} 0 R >>",
            page + 1
        ));
        objs.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let kids: Vec<String> = (0..contents.len())
        .map(|i| format!("{} 0 R", first_page + i * 2))
        .collect();
    objs[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        contents.len()
    );

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// The same short word at every few hundredths of a point, so that each glyph is drawn at every
/// sub-pixel offset, in several sizes and with horizontal scaling and rise.
fn subpixel_page() -> String {
    let mut s = String::new();
    for row in 0..40 {
        let size = [7.0, 9.5, 11.0, 13.25, 17.0][row % 5];
        let font = if row % 3 == 0 { "/F2" } else { "/F1" };
        let scale = [100, 80, 125, 100][row % 4];
        s.push_str(&format!(
            "BT {font} {size} Tf {scale} Tz {} Ts 0 g\n",
            (row % 3) as f32 * 0.37
        ));
        for col in 0..9 {
            let x = 20.0 + col as f32 * 64.0 + row as f32 * 0.07 + col as f32 * 0.013;
            let y = 770.0 - row as f32 * 18.7;
            s.push_str(&format!("1 0 0 1 {x:.3} {y:.3} Tm (aAg) Tj\n"));
        }
        s.push_str("ET\n");
    }
    s
}

/// Rotated, skewed, mirrored and very large text, colored text and other render modes.
fn transform_page() -> String {
    let mut s = String::new();
    // Rotated and skewed lines: the linear part of the transform changes per line.
    for i in 0..12 {
        let angle = i as f64 * 0.31;
        let (sin, cos) = angle.sin_cos();
        let skew = (i % 3) as f64 * 0.2;
        s.push_str(&format!(
            "BT /F1 10 Tf {cos:.4} {sin:.4} {:.4} {cos:.4} 300 400 Tm (rotated text AVAVA) Tj ET\n",
            -sin + skew
        ));
    }
    // Mirrored text.
    s.push_str("BT /F2 14 Tf -1 0 0 1 580 60 Tm (mirrored) Tj ET\n");
    // Glyphs too large for the glyph cache, between normal ones.
    s.push_str("BT /F2 12 Tf 40 700 Td (small ) Tj /F2 180 Tf (Ag) Tj /F2 12 Tf ( small) Tj ET\n");
    // Colored text, drawn without combining bitmaps.
    s.push_str("BT /F1 12 Tf 0.8 0.1 0.2 rg 40 120 Td (colored text, the same glyphs) Tj ET\n");
    // The same glyphs in black again.
    s.push_str("BT /F1 12 Tf 0 g 40 100 Td (colored text, the same glyphs) Tj ET\n");
    // Fill and stroke, and stroke only.
    s.push_str("BT /F1 20 Tf 2 Tr 0 0 1 RG 0.5 w 40 160 Td (fill and stroke) Tj ET\n");
    s.push_str("BT /F1 20 Tf 1 Tr 40 190 Td (stroke only) Tj ET\n");
    s
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in data {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `(page, dpi, fnv1a(rgba))`, recorded from the engine before the glyph memo.
const EXPECTED: &[(usize, u32, u64)] = &[
    (0, 72, 0xf0238d2681543a6c),
    (0, 100, 0xce251c4ad6131da6),
    (0, 150, 0xd6d2f8f97d16780e),
    (1, 72, 0x8aa7c9964d850c1a),
    (1, 100, 0x50b20513cf486312),
    (1, 150, 0x2601ef6a605c0b9f),
];

#[test]
fn glyphs_with_many_transforms_are_unchanged() {
    let print = std::env::var_os("QUIRE_GLYPH_MEMO_PRINT").is_some();
    let pdf = build_pdf(&[subpixel_page(), transform_page()]);
    let doc = Document::open(pdf, None).expect("test pdf parses");
    let mut mismatches = Vec::new();
    for page in 0..2 {
        for dpi in DPIS {
            let hash = fnv1a(&doc.render(page, dpi).expect("render").rgba);
            let row = format!("    ({page}, {}, 0x{hash:016x}),", dpi as u32);
            if print {
                println!("{row}");
            }
            let found = EXPECTED
                .iter()
                .any(|e| e.0 == page && e.1 == dpi as u32 && e.2 == hash);
            if !found {
                mismatches.push(row);
            }
        }
    }
    assert!(
        print || mismatches.is_empty(),
        "text output changed for:\n{}",
        mismatches.join("\n")
    );
}

/// A page rendered after other pages (whose glyphs are memoized per page) gives what a fresh
/// document gives.
#[test]
fn glyph_memo_does_not_leak_between_pages() {
    let pdf = build_pdf(&[subpixel_page(), transform_page()]);
    let fresh = |page: usize, dpi: f32| {
        let doc = Document::open(pdf.clone(), None).expect("test pdf parses");
        fnv1a(&doc.render(page, dpi).expect("render").rgba)
    };
    let doc = Document::open(pdf.clone(), None).expect("test pdf parses");
    for (page, dpi) in [(0, 100.0), (1, 100.0), (0, 72.0), (1, 150.0), (0, 100.0)] {
        let hash = fnv1a(&doc.render(page, dpi).expect("render").rgba);
        assert_eq!(hash, fresh(page, dpi), "page {page} at {dpi} dpi");
    }
}
