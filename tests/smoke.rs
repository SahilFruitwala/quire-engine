use quire_engine::{Document, EngineError};

/// Minimal valid 1-page PDF containing "Hello Quire" in Helvetica at 24pt.
fn minimal_pdf() -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let mut offsets = Vec::new();
    let objects: &[&[u8]] = &[
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        b"5 0 obj\n<< /Length 49 >>\nstream\nBT /F1 24 Tf 36 120 Td (Hello Quire) Tj ET\nendstream\nendobj\n",
    ];

    for obj in objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj);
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

#[test]
fn open_size_render_text_smoke() {
    let doc = Document::open(minimal_pdf(), None).expect("open minimal pdf");
    assert_eq!(doc.page_count(), 1);

    let size = doc.page_size(0).expect("page size");
    assert!((size.width - 300.0).abs() < 0.01);
    assert!((size.height - 200.0).abs() < 0.01);

    let rendered = doc.render(0, 72.0).expect("render at 72 dpi");
    assert_eq!(rendered.width, 300);
    assert_eq!(rendered.height, 200);
    assert_eq!(rendered.rgba.len(), 300 * 200 * 4);
    // Must contain some non-white pixels from the rendered text.
    let non_white = rendered
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
        .count();
    assert!(
        non_white > 50,
        "expected rendered text pixels, got {non_white}"
    );

    let items = doc.text(0).expect("extract text");
    let joined: String = items
        .iter()
        .map(|i| i.str.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        joined.contains("Hello") && joined.contains("Quire"),
        "expected 'Hello Quire', got {joined:?} ({items:?})"
    );
    for item in &items {
        assert!(
            item.w > 0.0 && item.h > 0.0,
            "expected positive bbox: {item:?}"
        );
        assert!(
            item.x >= 0.0 && item.y >= 0.0,
            "expected in-page coords: {item:?}"
        );
    }
}

#[test]
fn invalid_inputs_return_errors() {
    assert!(matches!(
        Document::open(b"not a pdf".to_vec(), None),
        Err(EngineError::InvalidPdf(_))
    ));

    let doc = Document::open(minimal_pdf(), None).expect("open minimal pdf");
    assert!(matches!(
        doc.page_size(1),
        Err(EngineError::PageOutOfRange { page: 1, count: 1 })
    ));
    assert!(matches!(
        doc.render(0, 0.0),
        Err(EngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        doc.render(0, f32::NAN),
        Err(EngineError::InvalidArgument(_))
    ));
}

#[test]
fn cropped_out_text_is_excluded() {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::new();
    let stream = b"BT /F1 12 Tf 10 10 Td (Outside) Tj 120 120 Td (Inside) Tj ET";
    let obj5 = format!("5 0 obj\n<< /Length {} >>\nstream\n", stream.len());
    let mut obj5_bytes = obj5.into_bytes();
    obj5_bytes.extend_from_slice(stream);
    obj5_bytes.extend_from_slice(b"\nendstream\nendobj\n");

    let objects: Vec<&[u8]> = vec![
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /CropBox [100 100 250 250] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        &obj5_bytes,
    ];

    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj);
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

    let doc = Document::open(pdf, None).expect("open cropped pdf");
    let size = doc.page_size(0).expect("page size");
    assert!((size.width - 150.0).abs() < 0.01);
    assert!((size.height - 150.0).abs() < 0.01);

    let items = doc.text(0).expect("extract text");
    let joined: String = items
        .iter()
        .map(|i| i.str.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(joined.contains("Inside"), "expected Inside, got {joined:?}");
    assert!(
        !joined.contains("Outside"),
        "cropped-out text leaked: {joined:?}"
    );
}
