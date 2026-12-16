use quire_engine::{
    Document, ImageStamp, Metadata, NewAnnotation, OutlineItem, SaveOptions, TextStamp,
};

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
                ..Default::default()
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
        writer
            .write_image_data(&[255, 0, 0, 255])
            .expect("png data");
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
    assert!(
        redacted
            .search("SECRET", false)
            .expect("search secret")
            .is_empty()
    );
    assert!(
        !redacted_bytes.windows(6).any(|w| w == b"SECRET"),
        "SECRET bytes still present in redacted PDF"
    );
    // "Public Line" must remain intact!
    assert_eq!(
        redacted
            .search("Public", true)
            .expect("search public")
            .len(),
        1
    );
}

fn build_pdf_from_objects(objects: &[Vec<u8>], root_id: usize) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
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
            "trailer\n<< /Size {} /Root {root_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn minimal_red_png() -> Vec<u8> {
    let mut png_bytes = Vec::new();
    let mut enc = png::Encoder::new(&mut png_bytes, 1, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer
        .write_image_data(&[255, 0, 0, 255])
        .expect("png data");
    drop(writer);
    png_bytes
}

#[test]
fn forms_read_fill_and_flatten() {
    // 1: Catalog (with inline /AcroForm to verify inline dict support!)
    // 2: Pages
    // 3: Page (400x300) with /Annots [4 5 7 8]
    // 4: Text field widget "full_name"
    // 5: Checkbox widget "agree"
    // 6: Radio parent field "choice" (/Kids [7 8])
    // 7: Radio kid widget /OptA
    // 8: Radio kid widget /OptB
    // 9: Dummy AP stream for OptA/OptB
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R] >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> /Annots [4 0 R 5 0 R 7 0 R 8 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (full_name) /Rect [20 220 200 250] /P 3 0 R >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree) /Rect [20 160 50 190] /P 3 0 R /AS /Off >>".to_vec(),
        b"<< /Type /Annot /FT /Btn /Ff 32768 /T (choice) /Kids [7 0 R 8 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /Parent 6 0 R /Rect [20 100 40 120] /P 3 0 R /AS /Off /AP << /N << /OptA 9 0 R /Off 9 0 R >> >> >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /Parent 6 0 R /Rect [60 100 80 120] /P 3 0 R /AS /Off /AP << /N << /OptB 9 0 R /Off 9 0 R >> >> >>".to_vec(),
        b"<< /Type /XObject /Subtype /Form /BBox [0 0 20 20] /Length 0 >>\nstream\n\nendstream".to_vec(),
    ];
    let pdf = build_pdf_from_objects(&objects, 1);
    let doc = Document::open(pdf, None).expect("open form pdf");

    let fields = doc.form_fields();
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0].name, "full_name");
    assert_eq!(fields[0].kind, "text");
    assert_eq!(fields[1].name, "agree");
    assert_eq!(fields[1].kind, "checkbox");
    assert_eq!(fields[2].name, "choice");
    assert_eq!(fields[2].kind, "radio");
    // Radio parent has widgets in /Kids — page & rect must still resolve!
    assert_eq!(fields[2].page, Some(0));
    assert!(fields[2].rect.is_some());

    // Interactive fill
    let filled_bytes = doc
        .fill_form(
            &[
                ("full_name".to_string(), "Alice Smith".to_string()),
                ("agree".to_string(), "true".to_string()),
                ("choice".to_string(), "OptB".to_string()),
            ],
            false,
            SaveOptions::default(),
        )
        .expect("fill form");
    let filled = Document::open(filled_bytes, None).expect("reopen filled");
    let filled_fields = filled.form_fields();
    assert_eq!(filled_fields[0].value, "Alice Smith");
    assert_eq!(filled_fields[1].value, "Yes");
    assert_eq!(filled_fields[2].value, "OptB");

    // Flattened fill: text + checkbox checkmark baked into page content, /AcroForm & widgets removed
    let flat_bytes = doc
        .fill_form(
            &[
                ("full_name".to_string(), "Alice Smith".to_string()),
                ("agree".to_string(), "true".to_string()),
            ],
            true,
            SaveOptions { compress: true },
        )
        .expect("flatten form");
    let flat = Document::open(flat_bytes, None).expect("reopen flattened");
    assert!(flat.form_fields().is_empty());
    assert!(flat.annotations(0).expect("annots").is_empty());
    assert!(!flat.search("Alice Smith", true).expect("search").is_empty());

    // Render flattened page at 72 DPI and verify dark checkmark pixels exist inside checkbox rect
    // Checkbox PDF rect [20, 160, 50, 190] -> upright top-left [20, 110, 30, 30]
    let rendered = flat.render(0, 72.0).expect("render flat");
    let mut dark_pixels = 0usize;
    for py in 110..140 {
        for px in 20..50 {
            let idx = (py * rendered.width as usize + px) * 4;
            if rendered.rgba[idx] < 100
                && rendered.rgba[idx + 1] < 100
                && rendered.rgba[idx + 2] < 100
            {
                dark_pixels += 1;
            }
        }
    }
    assert!(
        dark_pixels > 10,
        "expected flattened checkbox checkmark to render dark pixels, got {dark_pixels}"
    );
}

#[test]
fn outline_set_read_named_dests_and_preservation() {
    let doc = Document::open(two_line_pdf(), None).expect("open");
    let two_page_bytes =
        Document::merge(&[(&doc, None), (&doc, None)], SaveOptions::default()).expect("merge");
    let two_page = Document::open(two_page_bytes, None).expect("reopen 2p");

    let outline = vec![
        OutlineItem {
            title: "Chapter 1".to_string(),
            page: Some(0),
            children: vec![OutlineItem {
                title: "Section 1.1".to_string(),
                page: Some(0),
                children: Vec::new(),
            }],
        },
        OutlineItem {
            title: "Chapter 2".to_string(),
            page: Some(1),
            children: Vec::new(),
        },
    ];
    let with_outline_bytes = two_page
        .set_outline(&outline, SaveOptions::default())
        .expect("set outline");
    let with_outline = Document::open(with_outline_bytes, None).expect("reopen outline");
    assert_eq!(with_outline.outline(), outline);

    // Outlines must survive set_metadata and rotate_pages
    let meta_bytes = with_outline
        .set_metadata(
            &Metadata {
                title: Some("With Bookmarks".to_string()),
                ..Default::default()
            },
            SaveOptions::default(),
        )
        .expect("set metadata");
    let after_meta = Document::open(meta_bytes, None).expect("reopen meta");
    assert_eq!(after_meta.outline(), outline);

    // Inserting a blank page at index 1 must shift Chapter 2 from page 1 -> page 2
    let inserted_bytes = after_meta
        .insert_blank_page(1, 400.0, 300.0, SaveOptions::default())
        .expect("insert blank");
    let after_insert = Document::open(inserted_bytes, None).expect("reopen insert");
    let shifted = after_insert.outline();
    assert_eq!(shifted[0].page, Some(0));
    assert_eq!(shifted[1].page, Some(2));

    // Named destinations in /Catalog /Names /Dests must resolve in read_outline
    let named_dest_pdf = build_pdf_from_objects(
        &[
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R /Names << /Dests << /Names [(ch2) [4 0 R /Fit]] >> >> >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> >>".to_vec(),
            b"<< /Type /Outlines /First 6 0 R /Last 6 0 R /Count 1 >>".to_vec(),
            b"<< /Title (Named Target) /Parent 5 0 R /Dest (ch2) >>".to_vec(),
        ],
        1,
    );
    let named_doc = Document::open(named_dest_pdf, None).expect("open named dest");
    let named_outline = named_doc.outline();
    assert_eq!(named_outline.len(), 1);
    assert_eq!(named_outline[0].title, "Named Target");
    assert_eq!(named_outline[0].page, Some(1));
}

#[test]
fn links_uri_and_dest_page() {
    let link_pdf = build_pdf_from_objects(
        &[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> /Annots [5 0 R 6 0 R] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> >>".to_vec(),
            b"<< /Type /Annot /Subtype /Link /Rect [10 250 150 270] /A << /S /URI /URI (https://example.com) >> >>".to_vec(),
            b"<< /Type /Annot /Subtype /Link /Rect [10 210 150 230] /A << /S /GoTo /D [4 0 R /Fit] >> >>".to_vec(),
        ],
        1,
    );
    let doc = Document::open(link_pdf, None).expect("open link pdf");
    let annots = doc.annotations(0).expect("annots");
    assert_eq!(annots.len(), 2);
    assert_eq!(annots[0].kind, "Link");
    assert_eq!(annots[0].uri.as_deref(), Some("https://example.com"));
    assert_eq!(annots[0].dest_page, None);
    assert_eq!(annots[1].kind, "Link");
    assert_eq!(annots[1].uri, None);
    assert_eq!(annots[1].dest_page, Some(1));
}

#[test]
fn partial_line_redaction_and_annotation_stripping() {
    // Single Tj line containing both public and secret text!
    let stream = b"BT /F1 16 Tf 36 200 Td (Public SECRET Safe) Tj ET\n";
    let obj5 = format!(
        "<< /Length {} >>\nstream\n{}\nendstream",
        stream.len(),
        std::str::from_utf8(stream).expect("utf8")
    );
    let pdf = build_pdf_from_objects(
        &[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            obj5.into_bytes(),
        ],
        1,
    );
    let doc = Document::open(pdf, None).expect("open");

    // Tight search hit on "SECRET" inside the single line
    let secret_hits = doc.search("SECRET", true).expect("search SECRET");
    assert_eq!(secret_hits.len(), 1);
    let sh = &secret_hits[0];
    assert_eq!(sh.str, "SECRET");

    // Add a sticky note right over SECRET
    let with_note_bytes = doc
        .add_annotations(
            0,
            &[NewAnnotation::Note {
                x: sh.x,
                y: sh.y,
                contents: "SECRET-NOTE".to_string(),
                color: [1.0, 1.0, 0.0],
            }],
            SaveOptions::default(),
        )
        .expect("add note");
    let with_note = Document::open(with_note_bytes, None).expect("reopen note");
    assert_eq!(with_note.annotations(0).expect("annots").len(), 1);

    // Redact ONLY SECRET's tight box
    let redacted_bytes = with_note
        .redact(
            &[(0, vec![[sh.x, sh.y, sh.w, sh.h]])],
            [0.0, 0.0, 0.0],
            SaveOptions { compress: false },
        )
        .expect("partial redact");
    let redacted = Document::open(redacted_bytes.clone(), None).expect("reopen redacted");

    // SECRET text AND overlapping note must be completely gone from text & raw bytes!
    assert!(
        redacted
            .search("SECRET", false)
            .expect("search secret")
            .is_empty()
    );
    assert!(redacted.annotations(0).expect("annots").is_empty());
    assert!(
        !redacted_bytes.windows(6).any(|w| w == b"SECRET"),
        "SECRET bytes leaked in redacted PDF"
    );
    // "Public" and "Safe" on the SAME Tj line must survive!
    assert_eq!(
        redacted
            .search("Public", true)
            .expect("search Public")
            .len(),
        1
    );
    assert_eq!(redacted.search("Safe", true).expect("search Safe").len(), 1);
}

#[test]
fn rotated_page_stamps_watermarks_and_create_blank() {
    let blank_bytes = Document::create_blank(400.0, 300.0).expect("create blank");
    let blank = Document::open(blank_bytes, None).expect("open blank");
    assert_eq!(blank.page_count(), 1);

    // Rotate 90 degrees -> upright size is 300x400
    let rot_bytes = blank
        .rotate_pages(&[(0, 90)], SaveOptions::default())
        .expect("rotate 90");
    let rot = Document::open(rot_bytes, None).expect("open rotated");
    let sz = rot.page_size(0).expect("size");
    assert!((sz.width - 300.0).abs() < 0.1 && (sz.height - 400.0).abs() < 0.1);

    // Stamp a red PNG at upright (20, 20, 40, 40) on the 90-degree rotated page
    let img_bytes = rot
        .stamp_image(
            0,
            &ImageStamp {
                bytes: minimal_red_png(),
                x: 20.0,
                y: 20.0,
                w: 40.0,
                h: 40.0,
            },
            SaveOptions::default(),
        )
        .expect("stamp image on rotated page");
    let with_img = Document::open(img_bytes, None).expect("open img");
    let rendered = with_img.render(0, 72.0).expect("render rotated img");
    let idx = (35 * rendered.width as usize + 35) * 4;
    assert!(
        rendered.rgba[idx] > 200 && rendered.rgba[idx + 1] < 30 && rendered.rgba[idx + 2] < 30,
        "expected red pixel at upright (35, 35) on rotated page"
    );

    // Stamp a semi-transparent diagonal watermark on the rotated page
    let wm_bytes = with_img
        .stamp_text(
            0,
            &TextStamp {
                text: "CONFIDENTIAL".to_string(),
                x: 60.0,
                y: 200.0,
                size: 24.0,
                color: [0.8, 0.0, 0.0],
                opacity: 0.35,
                rotation: 35.0,
            },
            SaveOptions::default(),
        )
        .expect("stamp watermark");
    let with_wm = Document::open(wm_bytes, None).expect("open wm");
    assert!(
        !with_wm
            .search("CONFIDENTIAL", true)
            .expect("search wm")
            .is_empty()
    );
}

#[test]
fn multi_hit_search_tight_boxes() {
    let stream = b"BT /F1 14 Tf 20 200 Td (foo bar foo) Tj ET\n";
    let obj5 = format!(
        "<< /Length {} >>\nstream\n{}\nendstream",
        stream.len(),
        std::str::from_utf8(stream).expect("utf8")
    );
    let pdf = build_pdf_from_objects(
        &[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            obj5.into_bytes(),
        ],
        1,
    );
    let doc = Document::open(pdf, None).expect("open");
    let hits = doc.search("foo", false).expect("search foo");
    assert_eq!(hits.len(), 2);
    assert!(
        hits[0].x + hits[0].w < hits[1].x,
        "expected tight non-overlapping boxes: {:?} vs {:?}",
        hits[0],
        hits[1]
    );
}

#[test]
fn user_unit_scales_page_size_and_render() {
    let pdf = build_pdf_from_objects(
        &[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 50] /UserUnit 3 >>".to_vec(),
        ],
        1,
    );
    let doc = Document::open(pdf, None).expect("open");
    let size = doc.page_size(0).expect("page_size");
    assert!((size.width - 300.0).abs() < 0.01, "got {}", size.width);
    assert!((size.height - 150.0).abs() < 0.01, "got {}", size.height);

    let rendered = doc.render(0, 72.0).expect("render");
    assert_eq!(rendered.width, 300);
    assert_eq!(rendered.height, 150);
}

#[test]
fn negative_font_size_rtl_search_and_redaction() {
    let stream = b"BT /F1 -20 Tf 350 200 Td (Alpha Beta) Tj ET\n";
    let obj5 = format!(
        "<< /Length {} >>\nstream\n{}\nendstream",
        stream.len(),
        std::str::from_utf8(stream).expect("utf8")
    );
    let pdf = build_pdf_from_objects(
        &[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            obj5.into_bytes(),
        ],
        1,
    );
    let doc = Document::open(pdf, None).expect("open");
    let hits = doc.search("Beta", true).expect("search Beta");
    assert_eq!(hits.len(), 1);
    let rects: Vec<[f32; 4]> = hits
        .iter()
        .map(|h| [h.x - 1.0, h.y - 1.0, h.w + 2.0, h.h + 2.0])
        .collect();
    let redacted_bytes = doc
        .redact(&[(0, rects)], [0.0, 0.0, 0.0], SaveOptions::default())
        .expect("redact");
    let redacted = Document::open(redacted_bytes, None).expect("reopen");
    assert!(
        redacted.search("Beta", true).expect("search").is_empty(),
        "expected Beta to be redacted"
    );
    assert!(
        !redacted.search("Alpha", true).expect("search").is_empty(),
        "expected Alpha to survive partial RTL redaction"
    );
}

#[test]
fn page_labels_read_write_and_preservation() {
    use quire_engine::{PageLabelRange, PageLabelStyle};

    let b1 = Document::create_blank(200.0, 200.0).expect("blank");
    let d1 = Document::open(b1, None).expect("open");
    let multi = Document::merge(
        &[(&d1, None), (&d1, None), (&d1, None), (&d1, None)],
        SaveOptions::default(),
    )
    .expect("merge");
    let doc = Document::open(multi, None).expect("open multi");
    assert!(doc.page_labels().is_empty());
    assert_eq!(doc.page_label(0).expect("label 0"), "1");
    assert_eq!(doc.page_label(3).expect("label 3"), "4");

    let ranges = vec![
        PageLabelRange {
            page: 0,
            style: PageLabelStyle::LowerRoman,
            prefix: None,
            start: 1,
        },
        PageLabelRange {
            page: 2,
            style: PageLabelStyle::Decimal,
            prefix: Some("§".to_string()),
            start: 7,
        },
        PageLabelRange {
            page: 3,
            style: PageLabelStyle::UpperAlpha,
            prefix: None,
            start: 27,
        },
    ];
    let labeled_bytes = doc
        .set_page_labels(&ranges, SaveOptions { compress: true })
        .expect("set_page_labels");
    let labeled = Document::open(labeled_bytes, None).expect("open labeled");
    assert_eq!(labeled.page_labels(), ranges);
    assert_eq!(labeled.page_label(0).expect("p0"), "i");
    assert_eq!(labeled.page_label(1).expect("p1"), "ii");
    assert_eq!(labeled.page_label(2).expect("p2"), "§7");
    assert_eq!(labeled.page_label(3).expect("p3"), "AA");

    // Page labels must survive save()
    let resaved_bytes = labeled.save(SaveOptions::default()).expect("save");
    let resaved = Document::open(resaved_bytes, None).expect("open resaved");
    assert_eq!(resaved.page_labels(), ranges);
}

#[test]
fn embedded_file_attachments_round_trip() {
    let blank = Document::create_blank(200.0, 200.0).expect("blank");
    let doc = Document::open(blank, None).expect("open");
    assert!(doc.attachments().is_empty());

    let payload = b"hello quire attachment\n";
    let with_one = doc
        .add_attachment(
            "notes.txt",
            payload,
            Some("text/plain"),
            Some("Test notes"),
            SaveOptions { compress: true },
        )
        .expect("add notes.txt");
    let d1 = Document::open(with_one, None).expect("open d1");
    let list = d1.attachments();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "notes.txt");
    assert_eq!(list[0].description.as_deref(), Some("Test notes"));
    assert_eq!(list[0].mime.as_deref(), Some("text/plain"));
    assert_eq!(list[0].size, payload.len());
    assert_eq!(d1.attachment_bytes("notes.txt").expect("extract"), payload);

    // Add a second attachment and verify preservation across save()
    let with_two = d1
        .add_attachment(
            "a.bin",
            &[0u8, 1, 2, 255],
            Some("application/octet-stream"),
            None,
            SaveOptions::default(),
        )
        .expect("add a.bin");
    let d2 = Document::open(with_two, None).expect("open d2");
    assert_eq!(d2.attachments().len(), 2);
    assert_eq!(
        d2.attachment_bytes("a.bin").expect("extract a.bin"),
        &[0, 1, 2, 255]
    );

    let resaved =
        Document::open(d2.save(SaveOptions::default()).expect("save"), None).expect("reopen");
    assert_eq!(resaved.attachments().len(), 2);

    // Remove the first attachment
    let removed = resaved
        .remove_attachment("notes.txt", SaveOptions::default())
        .expect("remove");
    let d3 = Document::open(removed, None).expect("open d3");
    assert_eq!(d3.attachments().len(), 1);
    assert_eq!(d3.attachments()[0].name, "a.bin");
    assert!(d3.attachment_bytes("notes.txt").is_err());
}

#[test]
fn encrypt_aes128_user_and_owner_passwords() {
    use quire_engine::{EncryptOptions, EngineError, Permissions};

    let blank = Document::create_blank(300.0, 200.0).expect("blank");
    let d0 = Document::open(blank, None).expect("open");
    let stamped = d0
        .stamp_text(
            0,
            &TextStamp {
                text: "Secret Encrypted Payload".to_string(),
                x: 36.0,
                y: 80.0,
                size: 16.0,
                color: [0.0, 0.0, 0.0],
                opacity: 1.0,
                rotation: 0.0,
            },
            SaveOptions::default(),
        )
        .expect("stamp");
    let d1 = Document::open(stamped, None).expect("open stamped");
    let with_meta = d1
        .set_metadata(
            &Metadata {
                title: Some("Top Secret".to_string()),
                ..Default::default()
            },
            SaveOptions::default(),
        )
        .expect("set_metadata");
    let d2 = Document::open(with_meta, None).expect("open with_meta");

    let enc_bytes = d2
        .encrypt(
            &EncryptOptions {
                user_password: "user123".to_string(),
                owner_password: "owner456".to_string(),
                permissions: Permissions {
                    print: false,
                    modify: false,
                    copy: false,
                    annotate: true,
                },
            },
            SaveOptions { compress: true },
        )
        .expect("encrypt");

    // Plaintext must not appear in encrypted bytes
    assert!(
        !String::from_utf8_lossy(&enc_bytes).contains("Secret Encrypted Payload"),
        "encrypted PDF must not contain plaintext content"
    );

    // No password and wrong password must fail with EngineError::Password
    assert!(matches!(
        Document::open(enc_bytes.clone(), None),
        Err(EngineError::Password)
    ));
    assert!(matches!(
        Document::open(enc_bytes.clone(), Some("wrong")),
        Err(EngineError::Password)
    ));

    // User password opens and decrypts text + metadata
    let opened_user = Document::open(enc_bytes.clone(), Some("user123")).expect("open user");
    assert_eq!(opened_user.page_count(), 1);
    assert_eq!(opened_user.metadata().title.as_deref(), Some("Top Secret"));
    assert_eq!(
        opened_user
            .search("Secret Encrypted Payload", true)
            .expect("search")
            .len(),
        1
    );

    // Owner password also opens and decrypts text + metadata
    let opened_owner = Document::open(enc_bytes, Some("owner456")).expect("open owner");
    assert_eq!(opened_owner.metadata().title.as_deref(), Some("Top Secret"));
    assert_eq!(
        opened_owner
            .search("Secret Encrypted Payload", true)
            .expect("search")
            .len(),
        1
    );
}

#[test]
fn inspect_digital_signature_fields() {
    let pdf = build_pdf_from_objects(
        &[
            b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] >> >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>".to_vec(),
            b"<< /FT /Sig /T (Signature1) /V 6 0 R >>".to_vec(),
            b"<< /FT /Sig /T (UnsignedPlaceholder) >>".to_vec(),
            b"<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /Name (Alice) /Reason (Approved) /Location (NYC) /M (D:20260101120000Z) /ByteRange [0 10 20 30] /Contents <DEADBEEF> >>".to_vec(),
        ],
        1,
    );
    let doc = Document::open(pdf, None).expect("open");
    let sigs = doc.signatures();
    assert_eq!(sigs.len(), 2);
    assert_eq!(sigs[0].field_name, "Signature1");
    assert!(sigs[0].signed);
    assert_eq!(sigs[0].filter.as_deref(), Some("Adobe.PPKLite"));
    assert_eq!(sigs[0].sub_filter.as_deref(), Some("adbe.pkcs7.detached"));
    assert_eq!(sigs[0].signer_name.as_deref(), Some("Alice"));
    assert_eq!(sigs[0].reason.as_deref(), Some("Approved"));
    assert_eq!(sigs[0].location.as_deref(), Some("NYC"));
    assert_eq!(sigs[0].byte_range, Some([0, 10, 20, 30]));
    assert_eq!(sigs[0].contents_len, 4);
    assert!(!sigs[0].covers_whole_document);

    assert_eq!(sigs[1].field_name, "UnsignedPlaceholder");
    assert!(!sigs[1].signed);
    assert_eq!(sigs[1].contents_len, 0);
}

const DEJAVU_PATH: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
const UNICODE_SAMPLE: &str = "Héllo Привет Ωμέγα";

/// Load DejaVu Sans, or `None` (skip the test) when the font is not installed.
fn dejavu_font() -> Option<Vec<u8>> {
    match std::fs::read(DEJAVU_PATH) {
        Ok(bytes) => Some(bytes),
        Err(_) => {
            eprintln!("skipping: {DEJAVU_PATH} not found");
            None
        }
    }
}

fn assert_unicode_searchable(doc: &Document) {
    for needle in [UNICODE_SAMPLE, "Héllo", "Привет", "Ωμέγα"] {
        assert!(
            !doc.search(needle, true).expect("search").is_empty(),
            "expected to find {needle:?} via text extraction"
        );
    }
}

fn count_dark_pixels(doc: &Document, x: u32, y: u32, w: u32, h: u32) -> usize {
    let page = doc.render(0, 72.0).expect("render");
    let mut dark = 0;
    for py in y..(y + h).min(page.height) {
        for px in x..(x + w).min(page.width) {
            let i = (py as usize * page.width as usize + px as usize) * 4;
            if page.rgba[i] < 100 && page.rgba[i + 1] < 100 && page.rgba[i + 2] < 100 {
                dark += 1;
            }
        }
    }
    dark
}

#[test]
fn unicode_text_stamp_with_embedded_font() {
    let Some(font) = dejavu_font() else { return };
    let doc = Document::open(two_line_pdf(), None).expect("open");
    let stamp = TextStamp {
        text: UNICODE_SAMPLE.to_string(),
        x: 20.0,
        y: 100.0,
        size: 20.0,
        ..Default::default()
    };
    let bytes = doc
        .stamp_text_with_font(0, &stamp, Some(&font), SaveOptions::default())
        .expect("stamp with font");
    // Subsetting keeps the file far smaller than the ~750 KB font.
    assert!(bytes.len() < font.len() / 2, "font should be subsetted");
    let reopened = Document::open(bytes.clone(), None).expect("reopen");
    assert_unicode_searchable(&reopened);
    // The glyphs actually paint (stamp box at upright y 100..125).
    assert!(count_dark_pixels(&reopened, 20, 100, 260, 30) > 100);

    // Compressed save keeps the font intact.
    let compressed = doc
        .stamp_text_with_font(0, &stamp, Some(&font), SaveOptions { compress: true })
        .expect("stamp compressed");
    assert_unicode_searchable(&Document::open(compressed, None).expect("reopen compressed"));

    // Characters missing from the font fall back to .notdef without failing.
    let missing = TextStamp {
        text: "日本語 ok".to_string(),
        x: 20.0,
        y: 100.0,
        ..Default::default()
    };
    let bytes = doc
        .stamp_text_with_font(0, &missing, Some(&font), SaveOptions::default())
        .expect("stamp missing glyphs");
    let reopened = Document::open(bytes, None).expect("reopen");
    assert!(!reopened.search("ok", true).expect("search").is_empty());

    // Without a font the Helvetica path is unchanged.
    let plain = doc
        .stamp_text_with_font(0, &stamp, None, SaveOptions::default())
        .expect("plain");
    assert_eq!(
        plain,
        doc.stamp_text(0, &stamp, SaveOptions::default())
            .expect("plain 2")
    );
}

#[test]
fn invalid_font_bytes_return_typed_error() {
    let doc = Document::open(two_line_pdf(), None).expect("open");
    let stamp = TextStamp {
        text: "hi".to_string(),
        ..Default::default()
    };
    for bad in [&b""[..], &b"not a font at all"[..]] {
        let err = doc
            .stamp_text_with_font(0, &stamp, Some(bad), SaveOptions::default())
            .expect_err("invalid font must fail");
        assert_eq!(err.code(), "invalid-font");
    }
    let err = doc
        .add_annotations_with_font(0, &[], Some(b"garbage"), SaveOptions::default())
        .expect_err("invalid font must fail");
    assert_eq!(err.code(), "invalid-font");
}

#[test]
fn unicode_freetext_annotation_with_embedded_font() {
    let Some(font) = dejavu_font() else { return };
    let doc = Document::open(two_line_pdf(), None).expect("open");
    let annots = [NewAnnotation::FreeText {
        rect: [20.0, 100.0, 300.0, 30.0],
        text: UNICODE_SAMPLE.to_string(),
        font_size: 16.0,
        color: [0.0, 0.0, 0.0],
    }];
    let bytes = doc
        .add_annotations_with_font(0, &annots, Some(&font), SaveOptions::default())
        .expect("freetext with font");
    let reopened = Document::open(bytes, None).expect("reopen");
    let infos = reopened.annotations(0).expect("annotations");
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].kind, "FreeText");
    assert_eq!(infos[0].contents, UNICODE_SAMPLE);
    // The appearance stream draws glyphs inside the annotation rect.
    assert!(count_dark_pixels(&reopened, 20, 100, 300, 30) > 60);
}

#[test]
fn unicode_form_fill_with_embedded_font() {
    let Some(font) = dejavu_font() else { return };
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> /Annots [4 0 R] >>"
            .to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [20 220 380 250] /P 3 0 R >>"
            .to_vec(),
    ];
    let doc = Document::open(build_pdf_from_objects(&objects, 1), None).expect("open form pdf");
    let values = [("name".to_string(), UNICODE_SAMPLE.to_string())];

    // Interactive: value round-trips and the appearance paints glyphs in the field rect.
    let filled = doc
        .fill_form_with_font(&values, false, Some(&font), SaveOptions::default())
        .expect("fill with font");
    let filled = Document::open(filled, None).expect("reopen filled");
    assert_eq!(filled.form_fields()[0].value, UNICODE_SAMPLE);
    // Field rect [20 220 380 250] -> upright top-left [20, 50, 360, 30].
    assert!(count_dark_pixels(&filled, 20, 50, 360, 30) > 60);

    // Flattened: text is baked into page content and extractable.
    let flat = doc
        .fill_form_with_font(&values, true, Some(&font), SaveOptions { compress: true })
        .expect("flatten with font");
    let flat = Document::open(flat, None).expect("reopen flattened");
    assert!(flat.form_fields().is_empty());
    assert_unicode_searchable(&flat);
    assert!(count_dark_pixels(&flat, 20, 50, 360, 30) > 60);

    // A very long value shrinks to fit instead of overflowing the field.
    let long = [("name".to_string(), "Привет ".repeat(40))];
    let bytes = doc
        .fill_form_with_font(&long, true, Some(&font), SaveOptions::default())
        .expect("long value");
    let long_doc = Document::open(bytes, None).expect("reopen long");
    assert!(!long_doc.search("Привет", true).expect("search").is_empty());
}
