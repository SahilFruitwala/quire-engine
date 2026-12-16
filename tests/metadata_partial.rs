//! `set_metadata` is a partial update: keys that are not given keep their values.

use quire_engine::{Document, Metadata, SaveOptions};

fn pdf_with_info(info: &str) -> Vec<u8> {
    let objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>".to_string(),
        info.to_string(),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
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

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

const FULL_INFO: &str = "<< /Title (Old Title) /Author (Ann Author) /Subject (Old Subject) \
/Keywords (a, b) /Creator (Maker) /Producer (Prod 1.0) \
/CreationDate (D:20200102030405Z) /ModDate (D:20210203040506Z) /Custom (kept-custom-value) >>";

#[test]
fn partial_update_changes_only_the_given_keys() {
    let doc = Document::open(pdf_with_info(FULL_INFO), None).expect("open");
    let out = doc
        .set_metadata(
            &Metadata {
                title: Some("New Title".to_string()),
                ..Default::default()
            },
            SaveOptions::default(),
        )
        .expect("set_metadata");

    let m = Document::open(out.clone(), None)
        .expect("reopen")
        .metadata();
    assert_eq!(m.title.as_deref(), Some("New Title"));
    assert_eq!(m.author.as_deref(), Some("Ann Author"));
    assert_eq!(m.subject.as_deref(), Some("Old Subject"));
    assert_eq!(m.keywords.as_deref(), Some("a, b"));
    assert_eq!(m.creator.as_deref(), Some("Maker"));
    assert_eq!(m.producer.as_deref(), Some("Prod 1.0"));

    // Keys the Metadata struct does not model survive too, and nothing is touched implicitly.
    assert!(contains(&out, b"/CreationDate (D:20200102030405Z)"));
    assert!(contains(&out, b"/ModDate (D:20210203040506Z)"));
    assert!(contains(&out, b"/Custom (kept-custom-value)"));
    assert!(!contains(&out, b"Old Title"));
}

#[test]
fn partial_updates_compose() {
    let doc = Document::open(pdf_with_info(FULL_INFO), None).expect("open");
    let once = doc
        .set_metadata(
            &Metadata {
                author: Some("Bob".to_string()),
                ..Default::default()
            },
            SaveOptions { compress: true },
        )
        .expect("first update");
    let twice = Document::open(once, None)
        .expect("reopen")
        .set_metadata(
            &Metadata {
                subject: Some("Fresh".to_string()),
                ..Default::default()
            },
            SaveOptions { compress: true },
        )
        .expect("second update");
    let m = Document::open(twice, None).expect("reopen").metadata();
    assert_eq!(m.title.as_deref(), Some("Old Title"));
    assert_eq!(m.author.as_deref(), Some("Bob"));
    assert_eq!(m.subject.as_deref(), Some("Fresh"));
    assert_eq!(m.producer.as_deref(), Some("Prod 1.0"));
}

#[test]
fn empty_string_clears_a_key_and_others_stay() {
    let doc = Document::open(pdf_with_info(FULL_INFO), None).expect("open");
    let out = doc
        .set_metadata(
            &Metadata {
                author: Some(String::new()),
                ..Default::default()
            },
            SaveOptions::default(),
        )
        .expect("set_metadata");
    let m = Document::open(out.clone(), None)
        .expect("reopen")
        .metadata();
    assert_eq!(m.author, None);
    assert!(!contains(&out, b"Ann Author"));
    assert_eq!(m.title.as_deref(), Some("Old Title"));
    assert!(contains(&out, b"/Custom (kept-custom-value)"));
}

#[test]
fn update_on_a_document_without_info_just_sets_the_given_keys() {
    let mut bytes = pdf_with_info("<< >>");
    // Same file, but the trailer no longer points at an /Info dictionary.
    let text = String::from_utf8_lossy(&bytes).replace(" /Info 4 0 R", "");
    bytes = text.into_bytes();
    let doc = Document::open(bytes, None).expect("open");
    let out = doc
        .set_metadata(
            &Metadata {
                title: Some("Only".to_string()),
                ..Default::default()
            },
            SaveOptions::default(),
        )
        .expect("set_metadata");
    let m = Document::open(out, None).expect("reopen").metadata();
    assert_eq!(m.title.as_deref(), Some("Only"));
    assert_eq!(m.author, None);
}
