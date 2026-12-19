//! Timing probe: 40 pages sharing one embedded font. Run with:
//! `cargo test --release --test shared_font_timing -- --ignored --nocapture`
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

fn multi_pdf(font: &[u8], file_key: &str, pages: usize, lines: usize) -> Vec<u8> {
    multi_pdf_text(font, file_key, pages, lines, false)
}

/// Like `multi_pdf`; with `short` every line is just "Hi".
fn multi_pdf_text(font: &[u8], file_key: &str, pages: usize, lines: usize, short: bool) -> Vec<u8> {
    // objs: 1 catalog, 2 pages, 3 font, 4 descriptor, 5 fontfile, then page/content pairs.
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        Vec::new(),
        {
            // `/Widths` as every generator writes it; `SPIN_NOWIDTHS` leaves it out, which makes
            // the engine read each advance from the font program.
            let widths = if std::env::var("SPIN_NOWIDTHS").is_ok() {
                String::new()
            } else {
                format!("/Widths [{}]", vec!["556"; 95].join(" "))
            };
            format!("<< /Type /Font /Subtype /TrueType /BaseFont /Embedded /FirstChar 32 /LastChar 126 {widths} /Encoding /WinAnsiEncoding /FontDescriptor 4 0 R >>").into_bytes()
        },
        format!("<< /Type /FontDescriptor /FontName /Embedded /Flags 32 /FontBBox [-200 -300 1200 1000] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /{file_key} 5 0 R >>").into_bytes(),
        stream(&format!("/Length1 {}{}", font.len(), if file_key == "FontFile3" { " /Subtype /OpenType" } else { "" }), font),
    ];
    let mut kids = String::new();
    for p in 0..pages {
        let mut c = String::from("0 g\n");
        for l in 0..lines {
            if short {
                c += &format!("BT /F1 11 Tf 40 {} Td (Hi) Tj ET\n", 760 - l * 18);
            } else {
                c += &format!(
                    "BT /F1 11 Tf 40 {} Td (Page {p} line {l}: Sphinx of black quartz, judge my vow 0123456789) Tj ET\n",
                    760 - l * 18
                );
            }
        }
        let page_id = 6 + p * 2;
        kids += &format!("{page_id} 0 R ");
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", page_id + 1).into_bytes());
        objs.push(stream("", c.as_bytes()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>").into_bytes();
    write_pdf(&objs)
}

fn run(name: &str, pdf: &[u8], dpi: f32) {
    let mut buf = Vec::new();
    let mut best_total = f64::MAX;
    let mut first = 0.0;
    let mut later = 0.0;
    for _ in 0..8 {
        let t0 = Instant::now();
        let doc = Document::open(pdf.to_vec(), None).unwrap();
        doc.render_into(0, dpi, &mut buf).unwrap();
        let f = t0.elapsed().as_secs_f64() * 1000.0;
        for p in 1..40 {
            doc.render_into(p, dpi, &mut buf).unwrap();
        }
        let total = t0.elapsed().as_secs_f64() * 1000.0;
        if total < best_total {
            best_total = total;
            first = f;
            later = (total - f) / 39.0;
        }
    }
    println!(
        "{name:<12} {dpi:>5} dpi  total {best_total:8.3} ms  first {first:7.3} ms  later/page {later:7.3} ms"
    );
}

#[test]
#[ignore]
fn timing() {
    let tt = std::fs::read("/System/Library/Fonts/Supplemental/Arial.ttf").unwrap();
    let pdf = multi_pdf(&tt, "FontFile2", 40, 40);
    let empty = multi_pdf(&tt, "FontFile2", 40, 0);
    let light = multi_pdf(&tt, "FontFile2", 40, 4);
    for dpi in [72.0, 150.0] {
        run("tt 40 lines", &pdf, dpi);
        run("tt 4 lines", &light, dpi);
        run("tt 0 lines", &empty, dpi);
    }
}

#[test]
#[ignore]
fn spin() {
    let tt = std::fs::read("/System/Library/Fonts/Supplemental/Arial.ttf").unwrap();
    let pdf = multi_pdf(&tt, "FontFile2", 40, 4);
    let mut buf = Vec::new();
    let end = Instant::now() + std::time::Duration::from_secs(10);
    while Instant::now() < end {
        let d = Document::open(pdf.clone(), None).unwrap();
        for p in 0..40 {
            d.render_into(p, 150.0, &mut buf).unwrap();
        }
    }
}

/// Steady-state renders of an already-warm document, for a profiler.
/// `SPIN_LINES` (default 4) lines per page and `SPIN_DPI` (default 150) pick the workload.
#[test]
#[ignore]
fn spin_warm() {
    let lines: usize = std::env::var("SPIN_LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    let dpi: f32 = std::env::var("SPIN_DPI")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150.0);
    let tt = std::fs::read("/System/Library/Fonts/Supplemental/Arial.ttf").unwrap();
    let pdf = multi_pdf(&tt, "FontFile2", 40, lines);
    let mut buf = Vec::new();
    let d = Document::open(pdf, None).unwrap();
    for p in 0..40 {
        d.render_into(p, dpi, &mut buf).unwrap();
    }
    let end = Instant::now() + std::time::Duration::from_secs(4);
    while Instant::now() < end {
        for p in 0..40 {
            d.render_into(p, dpi, &mut buf).unwrap();
        }
    }
}

/// The benchmark's shape, for a profiler: open the document, render its 40 pages into a
/// `RenderBuffer` (as the WASM `renderView` does), repeat. `SPIN_LINES` and `SPIN_DPI` as above.
#[test]
#[ignore]
fn spin_cold() {
    let lines: usize = std::env::var("SPIN_LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    let dpi: f32 = std::env::var("SPIN_DPI")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(72.0);
    let tt = std::fs::read("/System/Library/Fonts/Supplemental/Arial.ttf").unwrap();
    let short = std::env::var("SPIN_SHORT").is_ok();
    let pdf = multi_pdf_text(&tt, "FontFile2", 40, lines, short);
    let mut buf = quire_engine::RenderBuffer::new();
    let (mut passes, t0) = (0u32, Instant::now());
    let end = t0 + std::time::Duration::from_secs(4);
    while Instant::now() < end {
        let d = Document::open(pdf.clone(), None).unwrap();
        for p in 0..40 {
            d.render_into_buffer(p, dpi, &mut buf).unwrap();
        }
        passes += 1;
    }
    println!(
        "cold {lines} lines {dpi} dpi: {:.3} ms per pass",
        t0.elapsed().as_secs_f64() * 1000.0 / f64::from(passes)
    );
}

/// Per-page fixed cost: 40-page documents with no text, one two-glyph line, and a full line,
/// opened and rendered cold into a `RenderBuffer`. Prints the first page and the mean of the rest.
#[test]
#[ignore]
fn fixed_cost() {
    let tt = std::fs::read("/System/Library/Fonts/Supplemental/Arial.ttf").unwrap();
    for dpi in [72.0, 150.0] {
        for (name, lines, short) in [
            ("blank", 0, false),
            ("1 x \"Hi\"", 1, true),
            ("1 full line", 1, false),
        ] {
            let pdf = multi_pdf_text(&tt, "FontFile2", 40, lines, short);
            let (mut first, mut rest) = (f64::MAX, f64::MAX);
            let mut buf = quire_engine::RenderBuffer::new();
            for _ in 0..200 {
                let d = Document::open(pdf.clone(), None).unwrap();
                let t0 = Instant::now();
                d.render_into_buffer(0, dpi, &mut buf).unwrap();
                let f = t0.elapsed().as_secs_f64() * 1e6;
                let t1 = Instant::now();
                for p in 1..40 {
                    d.render_into_buffer(p, dpi, &mut buf).unwrap();
                }
                let r = t1.elapsed().as_secs_f64() * 1e6 / 39.0;
                first = first.min(f);
                rest = rest.min(r);
            }
            println!(
                "{name:<12} {dpi:>5} dpi  first page {first:7.1} us   later pages {rest:7.1} us each"
            );
        }
    }
}
