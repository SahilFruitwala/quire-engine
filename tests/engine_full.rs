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

// ---------------------------------------------------------------------------------------------
// Image + vector redaction
// ---------------------------------------------------------------------------------------------

mod media_redaction {
    use std::io::Write as _;
    use std::sync::Arc;

    use hayro::hayro_syntax::Pdf;
    use hayro::hayro_syntax::object::{Object, Stream};
    use quire_engine::{Document, RedactOptions, SaveOptions};

    use super::build_pdf_from_objects;

    const IMG: usize = 40;
    /// Image is drawn at PDF (50,50) with size 100x100 -> upright page box x 50..150, y 150..250.
    /// Each sample is 2.5pt wide. The rect below hits columns 8..=20 and rows 8..=24.
    const REDACT_RECT: [f32; 4] = [71.0, 171.0, 30.0, 40.0];
    const FILL: [u8; 3] = [255, 0, 0];

    fn sample(x: usize, y: usize) -> [u8; 3] {
        [(x * 6) as u8, (y * 6) as u8, 100]
    }

    fn rgb_samples() -> Vec<u8> {
        let mut v = Vec::with_capacity(IMG * IMG * 3);
        for y in 0..IMG {
            for x in 0..IMG {
                v.extend_from_slice(&sample(x, y));
            }
        }
        v
    }

    fn flate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).expect("flate");
        e.finish().expect("flate finish")
    }

    fn stream_obj(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        v.extend_from_slice(data);
        v.extend_from_slice(b"\nendstream");
        v
    }

    const PAGE0_CONTENT: &[u8] = b"q 100 0 0 100 50 50 cm /Im0 Do Q\n\
0 0 1 rg 80 100 40 20 re f\n\
0 110 m 400 110 l S\n\
1 0 0 rg 300 250 50 30 re f\n\
10 10 m 390 10 l S\n";

    /// Two pages sharing one image object (via a shared /Resources object); page 0 also has vectors.
    fn two_page_pdf(image_obj: Vec<u8>, page0: &[u8], page1: &[u8]) -> Vec<u8> {
        build_pdf_from_objects(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources 8 0 R /Contents 6 0 R >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources 8 0 R /Contents 7 0 R >>".to_vec(),
                image_obj,
                stream_obj("", page0),
                stream_obj("", page1),
                b"<< /XObject << /Im0 5 0 R >> >>".to_vec(),
            ],
            1,
        )
    }

    /// One page (image as object 5, resources inline) so nothing else can keep the original alive.
    fn one_page_pdf(image_obj: Vec<u8>, content: &[u8]) -> Vec<u8> {
        build_pdf_from_objects(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 6 0 R >>".to_vec(),
                b"<< >>".to_vec(),
                image_obj,
                stream_obj("", content),
            ],
            1,
        )
    }

    fn flate_rgb_image() -> Vec<u8> {
        stream_obj(
            &format!(
                "/Type /XObject /Subtype /Image /Width {IMG} /Height {IMG} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode"
            ),
            &flate(&rgb_samples()),
        )
    }

    fn open(bytes: &[u8]) -> Pdf {
        Pdf::new(Arc::new(bytes.to_vec())).expect("parse pdf")
    }

    /// `(operator, numeric operands)` list of a page's content stream.
    fn page_ops(pdf: &Pdf, page: usize) -> Vec<(String, Vec<f64>)> {
        let mut it = pdf.pages()[page].operations();
        let mut out = Vec::new();
        while let Some(instr) = it.next() {
            let nums = instr
                .operands()
                .filter_map(|o| match o {
                    Object::Number(n) => Some(n.as_f64()),
                    _ => None,
                })
                .collect();
            out.push((
                String::from_utf8_lossy(instr.operator.as_ref()).into_owned(),
                nums,
            ));
        }
        out
    }

    /// All image XObjects reachable from a page's resources: `(name, object id, w, h, decoded)`.
    fn page_images(pdf: &Pdf, page: usize) -> Vec<(String, (u32, i32), Vec<u8>)> {
        let res = pdf.pages()[page].resources().clone();
        res.x_objects
            .keys()
            .filter_map(|k| {
                let name = String::from_utf8_lossy(k.as_ref()).into_owned();
                let s = res.x_objects.get::<Stream<'_>>(k.as_ref())?;
                let id = s.obj_id();
                Some((
                    name,
                    (id.obj_number, id.gen_number),
                    s.decoded().ok()?.to_vec(),
                ))
            })
            .collect()
    }

    fn has_op(ops: &[(String, Vec<f64>)], name: &str, first: &[f64]) -> bool {
        ops.iter()
            .any(|(o, n)| o == name && n.len() >= first.len() && n[..first.len()] == *first)
    }

    fn redact(doc: &Document, opts: RedactOptions) -> Vec<u8> {
        doc.redact_with(
            &[(0, vec![REDACT_RECT])],
            [1.0, 0.0, 0.0],
            SaveOptions::default(),
            opts,
        )
        .expect("redact")
    }

    fn in_hit(x: usize, y: usize) -> bool {
        (8..=20).contains(&x) && (8..=24).contains(&y)
    }

    #[test]
    fn flate_image_and_vectors_are_removed_and_shared_image_survives() {
        let doc = Document::open(
            two_page_pdf(
                flate_rgb_image(),
                PAGE0_CONTENT,
                b"q 100 0 0 100 50 50 cm /Im0 Do Q\n",
            ),
            None,
        )
        .expect("open");
        let out = redact(&doc, RedactOptions::default());
        let pdf = open(&out);

        // (a) page 0 image: hit samples blanked, the rest untouched.
        let imgs0 = page_images(&pdf, 0);
        assert_eq!(
            imgs0.len(),
            1,
            "unredacted original must not stay reachable"
        );
        let data = &imgs0[0].2;
        assert_eq!(data.len(), IMG * IMG * 3);
        for y in 0..IMG {
            for x in 0..IMG {
                let px = &data[(y * IMG + x) * 3..(y * IMG + x) * 3 + 3];
                let want = if in_hit(x, y) { FILL } else { sample(x, y) };
                assert_eq!(px, want, "sample ({x},{y})");
            }
        }

        // (d) page 1 shares the original image and is unchanged.
        let imgs1 = page_images(&pdf, 1);
        assert_eq!(imgs1.len(), 1);
        assert_eq!(imgs1[0].2, rgb_samples());
        assert_ne!(
            imgs0[0].1, imgs1[0].1,
            "page 0 must use a fresh image object"
        );

        // (b) vector ops under the box are gone; the others are intact.
        let ops = page_ops(&pdf, 0);
        assert!(!has_op(&ops, "re", &[80.0, 100.0, 40.0, 20.0]));
        assert!(!has_op(&ops, "m", &[0.0, 110.0]));
        assert!(has_op(&ops, "re", &[300.0, 250.0, 50.0, 30.0]));
        assert!(has_op(&ops, "m", &[10.0, 10.0]));
        let balance = |ops: &[(String, Vec<f64>)]| {
            let q = ops.iter().filter(|(o, _)| o == "q").count();
            let big_q = ops.iter().filter(|(o, _)| o == "Q").count();
            (q, big_q)
        };
        let (q, big_q) = balance(&ops);
        assert_eq!(q, big_q, "q/Q must stay balanced");

        // (c) rendering: the region shows the box colour.
        let reopened = Document::open(out.clone(), None).expect("reopen");
        let rendered = reopened.render(0, 72.0).expect("render");
        let at = |x: u32, y: u32| {
            let i = ((y * rendered.width + x) * 4) as usize;
            [rendered.rgba[i], rendered.rgba[i + 1], rendered.rgba[i + 2]]
        };
        assert_eq!(at(85, 190), [255, 0, 0]);
        assert_eq!(at(95, 175), [255, 0, 0]);
        // Image area outside the box still shows image pixels (not the box colour).
        assert_ne!(at(140, 240), [255, 0, 0]);
        // The untouched red rect and line stay drawn: (325, 35) upright is inside `300 250 50 30`.
        assert_eq!(at(325, 35), [255, 0, 0]);
    }

    #[test]
    fn options_can_disable_image_and_vector_passes() {
        let doc = Document::open(two_page_pdf(flate_rgb_image(), PAGE0_CONTENT, b"\n"), None)
            .expect("open");
        let out = redact(
            &doc,
            RedactOptions {
                images: false,
                vectors: false,
            },
        );
        let pdf = open(&out);
        assert_eq!(page_images(&pdf, 0)[0].2, rgb_samples());
        let ops = page_ops(&pdf, 0);
        assert!(has_op(&ops, "re", &[80.0, 100.0, 40.0, 20.0]));
        assert!(has_op(&ops, "m", &[0.0, 110.0]));

        let only_images = open(&redact(
            &doc,
            RedactOptions {
                images: true,
                vectors: false,
            },
        ));
        assert_ne!(page_images(&only_images, 0)[0].2, rgb_samples());
        assert!(has_op(&page_ops(&only_images, 0), "m", &[0.0, 110.0]));
    }

    #[test]
    fn dct_image_is_decoded_and_blanked() {
        let mut jpeg = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut jpeg, 100);
        enc.encode(
            &rgb_samples(),
            IMG as u16,
            IMG as u16,
            jpeg_encoder::ColorType::Rgb,
        )
        .expect("jpeg encode");
        let image = stream_obj(
            &format!(
                "/Type /XObject /Subtype /Image /Width {IMG} /Height {IMG} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode"
            ),
            &jpeg,
        );
        let doc = Document::open(one_page_pdf(image, PAGE0_CONTENT), None).expect("open");
        let out = redact(&doc, RedactOptions::default());
        let pdf = open(&out);
        let imgs = page_images(&pdf, 0);
        assert_eq!(imgs.len(), 1);
        let data = &imgs[0].2;
        assert_eq!(data.len(), IMG * IMG * 3);
        for y in 0..IMG {
            for x in 0..IMG {
                let px = &data[(y * IMG + x) * 3..(y * IMG + x) * 3 + 3];
                if in_hit(x, y) {
                    assert_eq!(px, FILL, "blanked sample ({x},{y})");
                } else {
                    // Lossy source: outside samples only need to stay close to the original.
                    let want = sample(x, y);
                    for c in 0..3 {
                        assert!(
                            (i32::from(px[c]) - i32::from(want[c])).abs() < 40,
                            "sample ({x},{y}) drifted: {px:?} vs {want:?}"
                        );
                    }
                }
            }
        }
        // The compressed JPEG bytes must no longer be in the output.
        assert!(!out.windows(8).any(|w| w == &jpeg[2..10]));
    }

    #[test]
    fn undecodable_image_draw_is_dropped() {
        let image = stream_obj(
            &format!(
                "/Type /XObject /Subtype /Image /Width {IMG} /Height {IMG} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode"
            ),
            b"definitely-not-a-jpeg-SECRETPAYLOAD",
        );
        let doc = Document::open(one_page_pdf(image, PAGE0_CONTENT), None).expect("open");
        let out = redact(&doc, RedactOptions::default());
        let pdf = open(&out);
        assert!(
            page_images(&pdf, 0).is_empty(),
            "image draw must be removed"
        );
        assert!(!page_ops(&pdf, 0).iter().any(|(o, _)| o == "Do"));
        assert!(!out.windows(13).any(|w| w == b"SECRETPAYLOAD"));
        Document::open(out, None)
            .expect("reopen")
            .render(0, 72.0)
            .expect("render");
    }

    #[test]
    fn indexed_four_bit_image_and_soft_mask_are_blanked() {
        // 4-bit indexed image (palette: 0 = white, 1 = blue, 2 = black) with an SMask.
        let n = 20usize;
        let mut idx = vec![0u8; n.div_ceil(2) * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x + y) % 2 + 1) as u8;
                let byte = y * n.div_ceil(2) + x / 2;
                idx[byte] |= if x % 2 == 0 { v << 4 } else { v };
            }
        }
        let alpha = vec![200u8; n * n];
        let image = stream_obj(
            &format!(
                "/Type /XObject /Subtype /Image /Width {n} /Height {n} /ColorSpace [/Indexed /DeviceRGB 2 <FFFFFF 0000FF 000000>] /BitsPerComponent 4 /SMask 9 0 R /Filter /FlateDecode"
            ),
            &flate(&idx),
        );
        let smask = stream_obj(
            &format!(
                "/Type /XObject /Subtype /Image /Width {n} /Height {n} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode"
            ),
            &flate(&alpha),
        );
        let mut objs = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 6 0 R >>".to_vec(),
            b"\n".to_vec(),
            image,
            stream_obj("", b"q 100 0 0 100 50 50 cm /Im0 Do Q\n"),
            b"\n".to_vec(),
            b"\n".to_vec(),
            smask,
        ];
        objs[3] = b"<< >>".to_vec();
        objs[6] = b"<< >>".to_vec();
        objs[7] = b"<< >>".to_vec();
        let doc = Document::open(build_pdf_from_objects(&objs, 1), None).expect("open");
        let out = redact(&doc, RedactOptions::default());
        let pdf = open(&out);
        let res = pdf.pages()[0].resources().clone();
        let s = res
            .x_objects
            .keys()
            .next()
            .and_then(|k| res.x_objects.get::<Stream<'_>>(k.as_ref()))
            .expect("image");
        let data = s.decoded().expect("decode").to_vec();
        let stride = n.div_ceil(2);
        // 5 pt per sample: x 71..101 -> cols 4.2..10.2 => 4..=10; y 171..211 -> rows 4.2..12.2 => 4..=12.
        for y in 0..n {
            for x in 0..n {
                let byte = data[y * stride + x / 2];
                let v = if x % 2 == 0 { byte >> 4 } else { byte & 0xF };
                if (4..=10).contains(&x) && (4..=12).contains(&y) {
                    assert_eq!(v, 2, "palette black expected at ({x},{y})");
                } else {
                    assert_eq!(v, ((x + y) % 2 + 1) as u8, "untouched ({x},{y})");
                }
            }
        }
        let sm = s.dict().get::<Stream<'_>>(b"SMask").expect("smask kept");
        let a = sm.decoded().expect("smask decode").to_vec();
        for y in 0..n {
            for x in 0..n {
                let want = if (4..=10).contains(&x) && (4..=12).contains(&y) {
                    0
                } else {
                    200
                };
                assert_eq!(a[y * n + x], want, "alpha ({x},{y})");
            }
        }
    }

    #[test]
    fn inline_image_under_box_is_replaced_and_others_survive() {
        let mut content = b"q 100 0 0 100 50 50 cm\nBI /W 4 /H 4 /BPC 8 /CS /RGB ID\n".to_vec();
        content.extend((0..48u8).map(|i| i.wrapping_mul(5)));
        content
            .extend_from_slice(b"\nEI Q\nq 40 0 0 40 300 20 cm\nBI /W 2 /H 2 /BPC 8 /CS /G ID\n");
        content.extend_from_slice(&[10, 20, 30, 40]);
        content.extend_from_slice(b"\nEI Q\n");
        let doc =
            Document::open(two_page_pdf(flate_rgb_image(), &content, b"\n"), None).expect("open");
        let out = redact(&doc, RedactOptions::default());
        let pdf = open(&out);
        let ops = page_ops(&pdf, 0);
        assert_eq!(ops.iter().filter(|(o, _)| o == "BI").count(), 1, "{ops:?}");
        assert!(ops.iter().any(|(o, _)| o == "Do"));
        Document::open(out, None)
            .expect("reopen")
            .render(0, 72.0)
            .expect("render");
    }

    #[test]
    fn image_inside_form_on_rotated_page_is_redacted() {
        // The form wraps the image; the page is rotated 90 degrees, so upright (x, y) = PDF (y, x).
        // Upright rect x 71..101, y 71..111 -> image cols 8..=24, rows 19..=31.
        let form = stream_obj(
            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Matrix [1 0 0 1 50 50] /Resources << /XObject << /Im0 5 0 R >> >>",
            b"q 100 0 0 100 0 0 cm /Im0 Do Q\n",
        );
        let pdf_bytes = build_pdf_from_objects(
            &[
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Rotate 90 /Resources << /XObject << /Fm0 7 0 R >> >> /Contents 6 0 R >>".to_vec(),
                b"<< >>".to_vec(),
                flate_rgb_image(),
                stream_obj("", b"/Fm0 Do\n"),
                form,
            ],
            1,
        );
        let doc = Document::open(pdf_bytes, None).expect("open");
        let out = doc
            .redact_with(
                &[(0, vec![[71.0, 71.0, 30.0, 40.0]])],
                [1.0, 0.0, 0.0],
                SaveOptions::default(),
                RedactOptions::default(),
            )
            .expect("redact");
        let pdf = open(&out);
        let page = &pdf.pages()[0];
        let res = page.resources().clone();
        // Find the (single) rewritten form, then its image.
        let form_stream = res
            .x_objects
            .keys()
            .next()
            .and_then(|k| res.x_objects.get::<Stream<'_>>(k.as_ref()))
            .expect("form");
        assert_eq!(
            res.x_objects.keys().count(),
            1,
            "original form must be dropped"
        );
        let fres = form_stream
            .dict()
            .get::<hayro::hayro_syntax::object::Dict<'_>>(b"Resources")
            .expect("form resources");
        let fx = fres
            .get::<hayro::hayro_syntax::object::Dict<'_>>(b"XObject")
            .expect("form xobjects");
        assert_eq!(fx.keys().count(), 1);
        let img = fx
            .get::<Stream<'_>>(fx.keys().next().expect("key").as_ref())
            .expect("image");
        let data = img.decoded().expect("decode").to_vec();
        for y in 0..IMG {
            for x in 0..IMG {
                let px = &data[(y * IMG + x) * 3..(y * IMG + x) * 3 + 3];
                let hit = (8..=24).contains(&x) && (19..=31).contains(&y);
                let want = if hit { FILL } else { sample(x, y) };
                assert_eq!(px, want, "sample ({x},{y})");
            }
        }
    }

    #[test]
    fn filled_panel_is_cut_around_the_box_and_frames_survive() {
        // Panel (PDF 20,20 300x150 -> upright y 130..280) is cut; the stroked frame around it
        // never touches the box, so it is kept whole. A near-full-page background is kept too.
        let content = b"0.9 0.9 0.9 rg 0 0 400 300 re f\n\
0 0.5 0 rg 20 20 300 150 re f\n\
0 0 1 RG 4 w 10 10 380 280 re S\n";
        let doc = Document::open(one_page_pdf(flate_rgb_image(), content), None).expect("open");
        let out = redact(&doc, RedactOptions::default());
        let pdf = open(&out);
        let ops = page_ops(&pdf, 0);
        assert!(
            has_op(&ops, "re", &[0.0, 0.0, 400.0, 300.0]),
            "background kept"
        );
        assert!(
            has_op(&ops, "re", &[10.0, 10.0, 380.0, 280.0]),
            "frame kept"
        );
        assert!(
            !has_op(&ops, "re", &[20.0, 20.0, 300.0, 150.0]),
            "panel replaced by fragments"
        );
        assert!(ops.iter().filter(|(o, _)| o == "re").count() >= 5);
        let rendered = Document::open(out, None)
            .expect("reopen")
            .render(0, 72.0)
            .expect("render");
        let at = |x: u32, y: u32| {
            let i = ((y * rendered.width + x) * 4) as usize;
            [rendered.rgba[i], rendered.rgba[i + 1], rendered.rgba[i + 2]]
        };
        assert_eq!(at(86, 191), [255, 0, 0], "box");
        assert_eq!(at(250, 250), [0, 128, 0], "panel remainder");
        assert_eq!(at(60, 191), [0, 128, 0], "panel left of the box");
        assert_eq!(at(386, 5), [230, 230, 230], "background");
    }
}

/// Lossy image optimisation (`save_with_images`) and `save_to_target`.
mod image_optimization {
    use std::io::Write as _;
    use std::sync::Arc;

    use hayro::hayro_syntax::Pdf;
    use hayro::hayro_syntax::object::stream::ImageDecodeParams;
    use hayro::hayro_syntax::object::{Array, Name, Stream};
    use quire_engine::{Document, ImageOptions, SaveOptions, TARGET_LADDER, TargetOptions};

    use super::build_pdf_from_objects;

    const SAVE: SaveOptions = SaveOptions { compress: true };

    fn flate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).expect("flate");
        e.finish().expect("flate finish")
    }

    fn stream_obj(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        v.extend_from_slice(data);
        v.extend_from_slice(b"\nendstream");
        v
    }

    /// Deterministic photographic-ish samples: smooth gradients plus a little noise.
    fn photo(w: usize, h: usize, comps: usize) -> Vec<u8> {
        let mut state = 0x1234_5678_u32;
        let mut out = Vec::with_capacity(w * h * comps);
        for y in 0..h {
            for x in 0..w {
                for c in 0..comps {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = ((state >> 24) % 9) as f64 - 4.0;
                    let base = 128.0
                        + 90.0 * ((x as f64 / 70.0) + c as f64).sin() * ((y as f64 / 90.0).cos())
                        + 20.0 * (((x + y) as f64) / 300.0);
                    out.push((base + noise).clamp(0.0, 255.0) as u8);
                }
            }
        }
        out
    }

    const IMG_DICT: &str = "/Type /XObject /Subtype /Image /BitsPerComponent 8";

    /// One page 400x300 drawing object 5 at `size`x`size` points; `pages` pages share the image.
    fn pdf_with_image(image_obj: Vec<u8>, size: u32, pages: usize) -> Vec<u8> {
        let content = format!("q {size} 0 0 {size} 50 50 cm /Im0 Do Q\n");
        let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 7 + i)).collect();
        let mut objs = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                kids.join(" ")
            )
            .into_bytes(),
            b"<< >>".to_vec(),
            b"<< >>".to_vec(),
            image_obj,
            stream_obj("", content.as_bytes()),
        ];
        for _ in 0..pages {
            objs.push(
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 6 0 R >>"
                    .to_vec(),
            );
        }
        build_pdf_from_objects(&objs, 1)
    }

    fn rgb_photo_pdf(w: usize, h: usize, size: u32, pages: usize) -> Vec<u8> {
        let image = stream_obj(
            &format!(
                "{IMG_DICT} /Width {w} /Height {h} /ColorSpace /DeviceRGB /Filter /FlateDecode"
            ),
            &flate(&photo(w, h, 3)),
        );
        pdf_with_image(image, size, pages)
    }

    #[derive(Debug)]
    struct Img {
        id: u32,
        w: i64,
        h: i64,
        filter: String,
        cs: String,
        raw: Vec<u8>,
        decoded: Vec<u8>,
    }

    fn images(bytes: &[u8], page: usize) -> Vec<Img> {
        let pdf = Pdf::new(Arc::new(bytes.to_vec())).expect("parse");
        let res = pdf.pages()[page].resources().clone();
        res.x_objects
            .keys()
            .filter_map(|k| {
                let s = res.x_objects.get::<Stream<'_>>(k.as_ref())?;
                let d = s.dict();
                let cs = d
                    .get::<Name<'_>>(b"ColorSpace")
                    .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
                    .or_else(|| {
                        let a = d.get::<Array<'_>>(b"ColorSpace")?;
                        let n = a.iter::<Name<'_>>().next()?;
                        Some(String::from_utf8_lossy(n.as_ref()).into_owned())
                    })
                    .unwrap_or_default();
                Some(Img {
                    id: s.obj_id().obj_number,
                    w: d.get::<i64>(b"Width")?,
                    h: d.get::<i64>(b"Height")?,
                    filter: d
                        .get::<Name<'_>>(b"Filter")
                        .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
                        .unwrap_or_default(),
                    cs,
                    raw: s.raw_data().to_vec(),
                    decoded: s
                        .decoded_image(&ImageDecodeParams {
                            width: d.get::<u32>(b"Width")?,
                            height: d.get::<u32>(b"Height")?,
                            bpc: Some(8),
                            ..ImageDecodeParams::default()
                        })
                        .map(|r| r.data.to_vec())
                        .unwrap_or_default(),
                })
            })
            .collect()
    }

    fn opts() -> ImageOptions {
        ImageOptions {
            quality: 75,
            max_dpi: Some(150),
            ..ImageOptions::default()
        }
    }

    fn assert_renders(bytes: &[u8]) {
        let doc = Document::open(bytes.to_vec(), None).expect("reopen");
        let page = doc.render(0, 72.0).expect("render");
        assert!(page.rgba.iter().any(|&b| b != 255), "page is not blank");
    }

    /// Mean absolute RGB difference (0..1) of two documents' first pages at 72 dpi.
    fn render_diff(a: &Document, b: &[u8]) -> f64 {
        let b = Document::open(b.to_vec(), None).expect("reopen");
        let (ra, rb) = (a.render(0, 72.0).expect("a"), b.render(0, 72.0).expect("b"));
        assert_eq!((ra.width, ra.height), (rb.width, rb.height));
        let sum: u64 = ra
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rb.rgba.as_chunks::<4>().0)
            .map(|(p, q)| (0..3).map(|i| u64::from(p[i].abs_diff(q[i]))).sum::<u64>())
            .sum();
        sum as f64 / (f64::from(ra.width) * f64::from(ra.height) * 3.0 * 255.0)
    }

    #[test]
    fn downsamples_to_max_dpi_and_shrinks() {
        let doc = Document::open(rgb_photo_pdf(1200, 1200, 144, 1), None).expect("open");
        let lossless = doc.save(SAVE).expect("lossless");
        let out = doc.save_with_images(SAVE, &opts()).expect("lossy");
        let img = &images(&out, 0)[0];
        assert!(
            (299..=301).contains(&img.w) && (299..=301).contains(&img.h),
            "{img:?}"
        );
        assert_eq!(img.filter, "DCTDecode");
        assert_eq!(img.cs, "DeviceRGB");
        assert!(
            out.len() * 4 < lossless.len(),
            "{} vs {}",
            out.len(),
            lossless.len()
        );
        assert_renders(&out);
    }

    #[test]
    fn plain_save_keeps_images_untouched() {
        let doc = Document::open(rgb_photo_pdf(600, 600, 144, 1), None).expect("open");
        let img = &images(&doc.save(SAVE).expect("save"), 0)[0];
        assert_eq!((img.w, img.filter.as_str()), (600, "FlateDecode"));
        assert_eq!(img.decoded, photo(600, 600, 3));
    }

    #[test]
    fn grayscale_converts_to_device_gray() {
        let doc = Document::open(rgb_photo_pdf(800, 800, 144, 1), None).expect("open");
        let o = ImageOptions {
            grayscale: true,
            max_dpi: None,
            ..opts()
        };
        let out = doc.save_with_images(SAVE, &o).expect("gray");
        let img = &images(&out, 0)[0];
        assert_eq!(img.cs, "DeviceGray");
        assert_eq!((img.w, img.h), (800, 800));
        assert_eq!(img.filter, "DCTDecode");
        assert_eq!(img.decoded.len(), 800 * 800);
        assert_renders(&out);
        assert!(render_diff(&doc, &out) < 0.05);
    }

    #[test]
    fn never_makes_an_image_larger() {
        // A flat, highly compressible Flate image: JPEG would be bigger, so it is kept.
        let flat = vec![200u8; 300 * 300 * 3];
        let image = stream_obj(
            &format!(
                "{IMG_DICT} /Width 300 /Height 300 /ColorSpace /DeviceRGB /Filter /FlateDecode"
            ),
            &flate(&flat),
        );
        let doc = Document::open(pdf_with_image(image, 300, 1), None).expect("open");
        let img = &images(&doc.save_with_images(SAVE, &opts()).expect("save"), 0)[0];
        assert_eq!((img.w, img.filter.as_str()), (300, "FlateDecode"));
        assert_eq!(img.decoded, flat);

        // A low-quality JPEG re-encoded at quality 95 would grow, so the bytes stay.
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 30)
            .encode(&photo(400, 400, 3), 400, 400, jpeg_encoder::ColorType::Rgb)
            .expect("jpeg");
        let image = stream_obj(
            &format!("{IMG_DICT} /Width 400 /Height 400 /ColorSpace /DeviceRGB /Filter /DCTDecode"),
            &jpeg,
        );
        let doc = Document::open(pdf_with_image(image, 288, 1), None).expect("open");
        let o = ImageOptions {
            quality: 95,
            ..opts()
        };
        let img = &images(&doc.save_with_images(SAVE, &o).expect("save"), 0)[0];
        assert_eq!((img.w, img.filter.as_str()), (400, "DCTDecode"));
        assert_eq!(img.raw, jpeg);
    }

    #[test]
    fn shared_image_is_encoded_once() {
        let doc = Document::open(rgb_photo_pdf(1000, 1000, 144, 2), None).expect("open");
        let out = doc.save_with_images(SAVE, &opts()).expect("lossy");
        let (a, b) = (&images(&out, 0)[0], &images(&out, 1)[0]);
        assert_eq!(a.id, b.id, "both pages still share one image object");
        assert!((299..=301).contains(&a.w), "{a:?}");
        assert_eq!(a.filter, "DCTDecode");
        let jpeg_markers = out.windows(2).filter(|w| *w == [0xFF, 0xD8]).count();
        assert_eq!(jpeg_markers, 1, "one JPEG stream in the file");
    }

    #[test]
    fn indexed_images_are_never_jpeg_encoded() {
        let n = 256usize;
        let idx: Vec<u8> = (0..n * n).map(|i| ((i / 7 + i / n) % 16) as u8).collect();
        let palette: String = (0..16)
            .map(|i| format!("{:02X}{:02X}80", i * 16, 255 - i * 16))
            .collect();
        let image = stream_obj(
            &format!(
                "{IMG_DICT} /Width {n} /Height {n} /ColorSpace [/Indexed /DeviceRGB 15 <{palette}>]"
            ),
            &idx,
        );
        let doc = Document::open(pdf_with_image(image, 144, 1), None).expect("open");
        let o = ImageOptions {
            max_dpi: Some(50),
            ..opts()
        };
        let out = doc.save_with_images(SAVE, &o).expect("save");
        let img = &images(&out, 0)[0];
        assert_ne!(img.filter, "DCTDecode");
        assert_eq!(img.cs, "Indexed");
        assert_eq!((img.w, img.h), (n as i64, n as i64));
        assert_eq!(img.decoded, idx, "indices are untouched");
    }

    #[test]
    fn two_tone_scan_becomes_one_bit() {
        // A 200 dpi "scan": dark text-like blocks on near-white paper, 8.5 x 11 in.
        let (w, h) = (1700usize, 2200usize);
        let mut state = 7u32;
        let mut px = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n = ((state >> 28) % 6) as u8;
                let ink = (x / 40 + y / 40) % 3 == 0 && (x % 40) < 28 && (y % 40) < 6;
                px.push(if ink { n } else { 250 + n.min(5) });
            }
        }
        let image = stream_obj(
            &format!(
                "{IMG_DICT} /Width {w} /Height {h} /ColorSpace /DeviceGray /Filter /FlateDecode"
            ),
            &flate(&px),
        );
        let doc = Document::open(pdf_with_image(image, 612, 1), None).expect("open");
        let o = ImageOptions {
            bilevel: Some(150),
            ..opts()
        };
        let out = doc.save_with_images(SAVE, &o).expect("save");
        let img = &images(&out, 0)[0];
        assert!((1274..=1276).contains(&img.w), "{img:?}");
        assert_eq!(img.filter, "FlateDecode");
        assert!(img.raw.len() < flate(&px).len() / 2);
        assert_eq!(
            img.decoded.len(),
            (img.w as usize).div_ceil(8) * img.h as usize
        );
        // Without `bilevel` the same scan is not made 1-bit.
        let plain = doc.save_with_images(SAVE, &opts()).expect("save");
        assert_ne!(images(&plain, 0)[0].decoded.len(), img.decoded.len());
    }

    #[test]
    fn min_ssim_trades_size_for_similarity() {
        let doc = Document::open(rgb_photo_pdf(600, 600, 288, 1), None).expect("open");
        let size = |min_ssim| {
            let o = ImageOptions {
                quality: 95,
                min_quality: 20,
                min_ssim: Some(min_ssim),
                max_dpi: None,
                ..opts()
            };
            doc.save_with_images(SAVE, &o).expect("save").len()
        };
        let (loose, strict) = (size(600), size(995));
        assert!(loose < strict, "{loose} vs {strict}");
    }

    #[test]
    fn save_to_target_picks_the_gentlest_fitting_step() {
        let doc = Document::open(rgb_photo_pdf(1200, 1200, 144, 1), None).expect("open");
        let lossless = doc.save(SAVE).expect("lossless");

        // A generous target is met losslessly.
        let r = doc
            .save_to_target(&TargetOptions {
                target: lossless.len() as u64 + 1000,
                grayscale: false,
            })
            .expect("generous");
        assert_eq!((r.step, r.fits), (None, true));
        assert_eq!(images(&r.bytes, 0)[0].w, 1200);

        // A target only a lossy step can meet.
        let step2 = doc
            .save_with_images(SAVE, &TARGET_LADDER[1])
            .expect("step 2");
        let r = doc
            .save_to_target(&TargetOptions {
                target: step2.len() as u64,
                grayscale: false,
            })
            .expect("tight");
        assert!(r.fits && r.bytes.len() <= step2.len());
        assert!(matches!(r.step, Some(n) if n <= 2), "{:?}", r.step);
        assert_renders(&r.bytes);

        // An impossible target gives the smallest output and fits: false.
        let r = doc
            .save_to_target(&TargetOptions {
                target: 100,
                grayscale: false,
            })
            .expect("impossible");
        assert!(!r.fits);
        assert!(r.step.is_some());
        let strongest = doc
            .save_with_images(SAVE, &TARGET_LADDER[4])
            .expect("step 5");
        assert!(r.bytes.len() <= strongest.len());
        assert_renders(&r.bytes);

        // Grayscale skips the lossless step.
        let r = doc
            .save_to_target(&TargetOptions {
                target: lossless.len() as u64 + 1000,
                grayscale: true,
            })
            .expect("gray");
        assert!(r.step.is_some() && r.fits);
        assert_eq!(images(&r.bytes, 0)[0].cs, "DeviceGray");
    }
}
