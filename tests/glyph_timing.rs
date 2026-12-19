//! Timing probe for embedded-font text. Run with:
//! `cargo test --release --test glyph_timing -- --ignored --nocapture`
//! Fonts come from macOS system directories; the probe skips what is absent.

use quire_engine::Document;
use std::time::Instant;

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

/// One page of embedded-font text. `color` is the fill operator, `sizes` the font sizes used.
fn font_pdf(font: &[u8], file_key: &str, subtype: &str, color: &str, sizes: &[f32]) -> Vec<u8> {
    let mut c = format!("{color}\n");
    let mut y = 760.0;
    for (i, s) in sizes.iter().enumerate() {
        for l in 0..(46.0 / (s / 10.0).max(1.0)) as usize {
            c += &format!(
                "BT /F1 {s} Tf 30 {y:.2} Td (Line {i}.{l}: Sphinx of black quartz, judge my vow 0123456789 and more text) Tj ET\n"
            );
            y -= s * 1.2;
            if y < 20.0 {
                break;
            }
        }
    }
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream("", c.as_bytes()),
        format!(
            "<< /Type /Font /Subtype /{subtype} /BaseFont /Embedded /FirstChar 32 /LastChar 126 \
             /Encoding /WinAnsiEncoding /FontDescriptor 6 0 R >>"
        )
        .into_bytes(),
        format!(
            "<< /Type /FontDescriptor /FontName /Embedded /Flags 32 /FontBBox [-200 -300 1200 1000] \
             /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /{file_key} 7 0 R >>"
        )
        .into_bytes(),
        stream(
            &format!(
                "/Length1 {}{}",
                font.len(),
                if file_key == "FontFile3" { " /Subtype /OpenType" } else { "" }
            ),
            font,
        ),
    ];
    write_pdf(&objs)
}

fn time(name: &str, data: &[u8], dpi: f32) {
    let doc = Document::open(data.to_vec(), None).unwrap();
    let mut buf = Vec::new();
    for _ in 0..2 {
        doc.render_into(0, dpi, &mut buf).unwrap();
    }
    let mut best = f64::MAX;
    for _ in 0..15 {
        let t = Instant::now();
        doc.render_into(0, dpi, &mut buf).unwrap();
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    // Cold: fresh document each time (glyph cache empty).
    let mut cold = f64::MAX;
    for _ in 0..8 {
        let d = Document::open(data.to_vec(), None).unwrap();
        let t = Instant::now();
        d.render_into(0, dpi, &mut buf).unwrap();
        cold = cold.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    println!("{name:<34} {dpi:>5} dpi  warm {best:8.3} ms  cold {cold:8.3} ms");
}

fn cases() -> Vec<(String, Vec<u8>)> {
    let mut v = Vec::new();
    let tt = std::fs::read("/System/Library/Fonts/Supplemental/Arial.ttf").ok();
    let cff = std::fs::read("/System/Library/Fonts/Supplemental/STIXGeneralItalic.otf").ok();
    let sizeset: [(&str, &[f32]); 3] = [
        ("10pt", &[10.0]),
        ("mixed", &[8.0, 9.0, 10.0, 11.0, 12.0, 14.0, 18.0, 24.0]),
        ("large", &[36.0, 48.0, 72.0]),
    ];
    for (sn, sizes) in sizeset {
        for (cn, col) in [("black", "0 g"), ("color", "0.8 0.1 0.1 rg")] {
            if let Some(f) = &tt {
                v.push((
                    format!("truetype {sn} {cn}"),
                    font_pdf(f, "FontFile2", "TrueType", col, sizes),
                ));
            }
            if let Some(f) = &cff {
                v.push((
                    format!("opentype-cff {sn} {cn}"),
                    font_pdf(f, "FontFile3", "TrueType", col, sizes),
                ));
            }
        }
    }
    v
}

#[test]
#[ignore]
fn timing() {
    for (name, pdf) in cases() {
        for dpi in [72.0, 150.0] {
            time(&name, &pdf, dpi);
        }
    }
}

/// Cold renders in a loop for `sample`: `cargo test --release --test glyph_timing spin_cold -- --ignored`.
#[test]
#[ignore]
fn spin_cold() {
    let (_, pdf) = cases().remove(0);
    let mut buf = Vec::new();
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while Instant::now() < end {
        let d = Document::open(pdf.clone(), None).unwrap();
        d.render_into(0, 150.0, &mut buf).unwrap();
    }
}
