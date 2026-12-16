//! Every save path carries the whole `/Info` dictionary and the catalog's XMP `/Metadata`
//! stream over, and a metadata update keeps the XMP in step with `/Info`.

use quire_engine::{Document, Metadata, OutlineItem, SaveOptions};

const XMP: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" pdf:Producer="Prod 1.0" xmp:CreatorTool="Maker">
<dc:title><rdf:Alt><rdf:li xml:lang="x-default">Old Title</rdf:li></rdf:Alt></dc:title>
<dc:creator><rdf:Seq><rdf:li>Ann Author</rdf:li></rdf:Seq></dc:creator>
<dc:description><rdf:Alt><rdf:li xml:lang="x-default">Old Subject</rdf:li></rdf:Alt></dc:description>
<pdf:Keywords>a, b</pdf:Keywords>
<xmp:CustomMarker>XMP-MARKER-1234</xmp:CustomMarker>
</rdf:Description></rdf:RDF></x:xmpmeta>
<?xpacket end="w"?>"#;

fn source_pdf() -> Vec<u8> {
    let objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 6 0 R >>".to_string(),
        "<< /Title (Old Title) /Author (Ann Author) /Subject (Old Subject) /Keywords (a, b) \
         /Creator (Maker) /Producer (Prod 1.0) /CreationDate (D:20200102030405Z) \
         /Custom (kept-custom-value) >>"
            .to_string(),
        format!(
            "<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n{XMP}\nendstream",
            XMP.len()
        ),
        "<< /Length 18 >>\nstream\n0 0 1 rg 10 10 50 50 re f\nendstream".to_string(),
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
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
            "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

const RAW: SaveOptions = SaveOptions { compress: false };

fn assert_preserved(label: &str, out: &[u8]) {
    assert!(
        contains(out, "/Custom (kept-custom-value)"),
        "{label}: custom /Info key dropped"
    );
    assert!(
        contains(out, "/CreationDate (D:20200102030405Z)"),
        "{label}: /CreationDate dropped"
    );
    assert!(
        contains(out, "XMP-MARKER-1234"),
        "{label}: XMP /Metadata dropped"
    );
    assert!(
        contains(out, "/Metadata"),
        "{label}: catalog /Metadata missing"
    );
    let reopened = Document::open(out.to_vec(), None).expect("reopen");
    assert_eq!(
        reopened.metadata().title.as_deref(),
        Some("Old Title"),
        "{label}"
    );
}

#[test]
fn every_save_path_keeps_info_and_xmp() {
    let doc = Document::open(source_pdf(), None).expect("open");
    assert_preserved("save", &doc.save(RAW).unwrap());
    assert_preserved("rotate", &doc.rotate_pages(&[(0, 90)], RAW).unwrap());
    assert_preserved(
        "crop",
        &doc.crop_page(0, [0.0, 0.0, 100.0, 100.0], RAW).unwrap(),
    );
    assert_preserved(
        "insert blank",
        &doc.insert_blank_page(1, 100.0, 100.0, RAW).unwrap(),
    );
    assert_preserved(
        "merge",
        &Document::merge(&[(&doc, None), (&doc, None)], RAW).unwrap(),
    );
    assert_preserved(
        "set_outline",
        &doc.set_outline(
            &[OutlineItem {
                title: "A".into(),
                page: Some(0),
                children: vec![],
            }],
            RAW,
        )
        .unwrap(),
    );
    assert_preserved("fill_form", &doc.fill_form(&[], false, RAW).unwrap());
    assert_preserved(
        "redact",
        &doc.redact(&[(0, vec![[0.0, 0.0, 30.0, 30.0]])], [0.0, 0.0, 0.0], RAW)
            .unwrap(),
    );
    assert_preserved("set_page_labels", &doc.set_page_labels(&[], RAW).unwrap());
    assert_preserved(
        "add_attachment",
        &doc.add_attachment("a.txt", b"hi", None, None, RAW).unwrap(),
    );
}

#[test]
fn metadata_update_keeps_xmp_consistent() {
    let doc = Document::open(source_pdf(), None).expect("open");
    let out = doc
        .set_metadata(
            &Metadata {
                title: Some("New & Title".into()),
                author: Some("Bob".into()),
                producer: Some("Prod 2.0".into()),
                keywords: Some(String::new()),
                ..Default::default()
            },
            RAW,
        )
        .unwrap();
    assert!(contains(&out, "/Custom (kept-custom-value)"));
    assert!(
        contains(&out, "XMP-MARKER-1234"),
        "XMP dropped by set_metadata"
    );
    assert!(contains(&out, "New &amp; Title"), "dc:title not updated");
    assert!(!contains(&out, "Old Title"));
    assert!(
        contains(&out, "<rdf:li>Bob</rdf:li>"),
        "dc:creator not updated"
    );
    assert!(!contains(&out, "Ann Author"));
    assert!(
        contains(&out, "pdf:Producer=\"Prod 2.0\""),
        "pdf:Producer not updated"
    );
    assert!(
        !contains(&out, "<pdf:Keywords>"),
        "removed keywords stayed in XMP"
    );
    // Untouched fields stay as they were.
    assert!(contains(&out, "Old Subject"));
    assert!(contains(&out, "xmp:CreatorTool=\"Maker\""));
}
