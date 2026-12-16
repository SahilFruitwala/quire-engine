use quire_engine::{Document, ImageStamp, Metadata, NewAnnotation, SaveOptions, TextStamp};

fn two_line_pdf() -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let stream = b"BT /F1 16 Tf 36 240 Td (Public Line) Tj ET\nBT /F1 16 Tf 36 180 Td (SECRET-SSN-999) Tj ET\n";
    let obj5 = format!("5 0 obj\n<< /Length {} >>\nstream\n", stream.len());
    let mut obj5_bytes = obj5.into_bytes();
    obj5_bytes.extend_from_slice(stream);
    obj5_bytes.extend_from_slice(b"\nendstream\nendobj\n");

    let objects: Vec<&[u8]> = vec![
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        &obj5_bytes,
    ];

    let mut offsets = Vec::new();
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj);
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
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
fn merge_rotate_crop_blank_metadata_search() {
    let doc = Document::open(two_line_pdf(), None).expect("open");

    // Merge doc with itself -> 2 pages
    let merged_bytes = Document::merge(
        &[(&doc, None), (&doc, Some(&[0]))],
        SaveOptions { compress: true },
    )
    .expect("merge");
    let merged = Document::open(merged_bytes, None).expect("reopen merged");
    assert_eq!(merged.page_count(), 2);

    // Search across both pages
    let hits = merged.search("secret", false).expect("search");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].page, 0);
    assert_eq!(hits[1].page, 1);

    // Rotate page 1 by 90 degrees -> width/height swap (400x300 -> 300x400)
    let rot_bytes = merged
        .rotate_pages(&[(1, 90)], SaveOptions::default())
        .expect("rotate");
    let rotated = Document::open(rot_bytes, None).expect("reopen rotated");
    let s0 = rotated.page_size(0).expect("s0");
    let s1 = rotated.page_size(1).expect("s1");
    assert!((s0.width - 400.0).abs() < 0.1 && (s0.height - 300.0).abs() < 0.1);
    assert!((s1.width - 300.0).abs() < 0.1 && (s1.height - 400.0).abs() < 0.1);

    // Crop page 0 to 200x150
    let crop_bytes = rotated
        .crop_page(0, [20.0, 20.0, 200.0, 150.0], SaveOptions::default())
        .expect("crop");
    let cropped = Document::open(crop_bytes, None).expect("reopen cropped");
    let sc0 = cropped.page_size(0).expect("sc0");
    assert!((sc0.width - 200.0).abs() < 0.1 && (sc0.height - 150.0).abs() < 0.1);

    // Insert blank page at index 1
    let blank_bytes = cropped
        .insert_blank_page(1, 612.0, 792.0, SaveOptions::default())
        .expect("blank");
    let with_blank = Document::open(blank_bytes, None).expect("reopen blank");
    assert_eq!(with_blank.page_count(), 3);
    let sb = with_blank.page_size(1).expect("sb");
    assert!((sb.width - 612.0).abs() < 0.1 && (sb.height - 792.0).abs() < 0.1);

    // Set metadata and read it back
    let meta = Metadata {
        title: Some("Quire Engine Test".to_string()),
        author: Some("Quire".to_string()),
        ..Default::default()
    };
    let meta_bytes = with_blank
        .set_metadata(&meta, SaveOptions { compress: true })
        .expect("set metadata");
    let with_meta = Document::open(meta_bytes, None).expect("reopen meta");
    let read_meta = with_meta.metadata();
    assert_eq!(read_meta.title.as_deref(), Some("Quire Engine Test"));
    assert_eq!(read_meta.author.as_deref(), Some("Quire"));
}

#[test]
fn annotations_stamps_and_true_redaction() {
    let doc = Document::open(two_line_pdf(), None).expect("open");

    // Add highlight + note + freetext + ink
    let ann_bytes = doc
        .add_annotations(
            0,
            &[
                NewAnnotation::Highlight {
                    rect: [30.0, 40.0, 120.0, 20.0],
                    color: [1.0, 0.9, 0.0],
                    contents: Some("Important".to_string()),
                },
                NewAnnotation::Note {
                    x: 200.0,
                    y: 50.0,
                    contents: "Review this".to_string(),
                    color: [1.0, 0.8, 0.0],
                },
                NewAnnotation::Ink {
                    strokes: vec![vec![[10.0, 10.0], [50.0, 30.0], [80.0, 20.0]]],
                    color: [0.1, 0.2, 0.8],
                    width: 2.0,
                },
            ],
            SaveOptions::default(),
        )
        .expect("add annotations");
    let with_ann = Document::open(ann_bytes, None).expect("reopen ann");
    let annots = with_ann.annotations(0).expect("read annots");
    assert_eq!(annots.len(), 3);
    assert_eq!(annots[0].kind, "Highlight");
    assert_eq!(annots[1].kind, "Text");
    assert_eq!(annots[2].kind, "Ink");

    // Delete middle annotation
    let del_bytes = with_ann
        .delete_annotation(0, 1, SaveOptions::default())
        .expect("delete annot");
    let after_del = Document::open(del_bytes, None).expect("reopen del");
    assert_eq!(after_del.annotations(0).expect("annots").len(), 2);

    // Stamp text
    let stamp_bytes = doc
        .stamp_text(
            0,
            &TextStamp {
                text: "APPROVED".to_string(),
                x: 200.0,
                y: 40.0,
                size: 18.0,
                color: [0.0, 0.6, 0.0],
            },
            SaveOptions::default(),
        )
        .expect("stamp text");
    let stamped = Document::open(stamp_bytes, None).expect("reopen stamped");
    assert!(!stamped.search("APPROVED", true).expect("search").is_empty());

    // Stamp a minimal valid 1x1 red PNG
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(&[255, 0, 0, 255]).expect("png data");
    }
    let img_bytes = doc
        .stamp_image(
            0,
            &ImageStamp {
                bytes: png_bytes,
                x: 10.0,
                y: 10.0,
                w: 50.0,
                h: 50.0,
            },
            SaveOptions::default(),
        )
        .expect("stamp image");
    let with_img = Document::open(img_bytes, None).expect("reopen img");
    let rendered = with_img.render(0, 72.0).expect("render img");
    // Pixel around (25, 25) should be red.
    let idx = (25 * rendered.width as usize + 25) * 4;
    assert!(rendered.rgba[idx] > 200 && rendered.rgba[idx + 1] < 30 && rendered.rgba[idx + 2] < 30);

    // True redaction: find "SECRET-SSN-999" bbox and redact it
    let hits = doc.search("SECRET-SSN", true).expect("find secret");
    assert_eq!(hits.len(), 1);
    let h = &hits[0];
    let redacted_bytes = doc
        .redact(
            &[(0, vec![[h.x - 2.0, h.y - 2.0, h.w + 4.0, h.h + 4.0]])],
            [0.0, 0.0, 0.0],
            SaveOptions { compress: false },
        )
        .expect("redact");
    let redacted = Document::open(redacted_bytes.clone(), None).expect("reopen redacted");
    // "SECRET-SSN-999" must be completely gone from extracted text AND raw bytes!
    assert!(redacted.search("SECRET", false).expect("search secret").is_empty());
    assert!(
        !redacted_bytes.windows(6).any(|w| w == b"SECRET"),
        "SECRET bytes still present in redacted PDF"
    );
    // "Public Line" must remain intact!
    assert_eq!(redacted.search("Public", true).expect("search public").len(), 1);
}
