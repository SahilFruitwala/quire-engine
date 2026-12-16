//! `render_into` (reusable buffer) must match the original `hayro::render` + `take_rgba8` path
//! byte for byte, including when the buffer holds stale pixels from an earlier render.

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use quire_engine::Document;
use std::sync::Arc;

/// Two pages of different sizes. Page 1 has text, strokes and a semi-transparent fill; page 2 is
/// small and mostly empty.
fn two_page_pdf() -> Vec<u8> {
    let content1: &[u8] = b"BT /F1 20 Tf 20 150 Td (Render buffer) Tj ET\n\
        1 0 0 rg 20 20 120 80 re f\n\
        /GS1 gs 0 0 1 rg 80 40 150 90 re f\n\
        0 G 3 w 10 10 m 280 190 l S\n";
    let content2: &[u8] = b"0 0.6 0 rg 5 5 40 20 re f\n";
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    let mut push = |pdf: &mut Vec<u8>, obj: Vec<u8>| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(&obj);
    };
    push(
        &mut pdf,
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
    );
    push(
        &mut pdf,
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>\nendobj\n".to_vec(),
    );
    push(
        &mut pdf,
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> /ExtGState << /GS1 << /ca 0.5 >> >> >> /Contents 5 0 R >>\nendobj\n".to_vec(),
    );
    push(
        &mut pdf,
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_vec(),
    );
    let mut o5 = format!("5 0 obj\n<< /Length {} >>\nstream\n", content1.len()).into_bytes();
    o5.extend_from_slice(content1);
    o5.extend_from_slice(b"\nendstream\nendobj\n");
    push(&mut pdf, o5);
    push(
        &mut pdf,
        b"6 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 90 60] /Contents 7 0 R >>\nendobj\n"
            .to_vec(),
    );
    let mut o7 = format!("7 0 obj\n<< /Length {} >>\nstream\n", content2.len()).into_bytes();
    o7.extend_from_slice(content2);
    o7.extend_from_slice(b"\nendstream\nendobj\n");
    push(&mut pdf, o7);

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

/// The pre-change render path: fresh pixmap, white background, unpremultiplied copy-out.
fn reference_render(data: &[u8], page: usize, dpi: f32) -> (u32, u32, Vec<u8>) {
    let pdf = Pdf::new(Arc::new(data.to_vec())).expect("parse");
    let page = &pdf.pages()[page];
    let scale = dpi / 72.0;
    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    (w, h, pixmap.take_rgba8(ImageAlphaType::Alpha))
}

#[test]
fn render_into_matches_reference_path() {
    let data = two_page_pdf();
    let doc = Document::open(data.clone(), None).expect("open");
    for page in 0..2 {
        for dpi in [36.0_f32, 72.0, 96.0, 150.0] {
            let (rw, rh, reference) = reference_render(&data, page, dpi);
            let rendered = doc.render(page, dpi).expect("render");
            assert_eq!((rendered.width, rendered.height), (rw, rh));
            assert!(
                rendered.rgba == reference,
                "render() differs, page {page} dpi {dpi}"
            );
            assert!(
                rendered
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| px[3] == 255),
                "every pixel is opaque over a white background"
            );
        }
    }
}

#[test]
fn render_into_reuses_buffer_and_ignores_stale_pixels() {
    let data = two_page_pdf();
    let doc = Document::open(data.clone(), None).expect("open");

    // Stale, non-white, wrong-length content must not leak into the result.
    let mut buf = vec![0xAB_u8; 1234];
    let mut high_water = 0;
    for (page, dpi) in [(0, 150.0_f32), (1, 72.0), (0, 72.0), (1, 150.0), (0, 150.0)] {
        let (w, h) = doc.render_into(page, dpi, &mut buf).expect("render_into");
        let (rw, rh, reference) = reference_render(&data, page, dpi);
        assert_eq!((w, h), (rw, rh));
        assert_eq!(buf.len(), (w * h * 4) as usize);
        assert!(
            buf == reference,
            "render_into differs, page {page} dpi {dpi}"
        );
        high_water = high_water.max(buf.capacity());
    }
    assert_eq!(
        buf.capacity(),
        high_water,
        "capacity never shrinks across calls"
    );
}

#[test]
fn render_into_errors_leave_buffer_untouched() {
    let doc = Document::open(two_page_pdf(), None).expect("open");
    let mut buf = vec![7_u8; 16];
    assert!(doc.render_into(5, 72.0, &mut buf).is_err());
    assert!(doc.render_into(0, 0.0, &mut buf).is_err());
    assert!(doc.render_into(0, f32::NAN, &mut buf).is_err());
    assert_eq!(buf, vec![7_u8; 16]);
    assert_eq!(doc.render_size(0, 72.0).unwrap(), (300, 200));
    assert_eq!(doc.render_size(1, 144.0).unwrap(), (180, 120));
}
