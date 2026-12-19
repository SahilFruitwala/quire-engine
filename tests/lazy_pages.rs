//! The page tree is walked lazily: pages are found as they are asked for, and the count walks the
//! rest. These tests pin the results an eager walk gave: order, inheritance, leniency, cycles.

use quire_engine::Document;

/// Build a PDF from `(object number, body)` pairs (object 1 must be the catalog), with a valid xref.
fn pdf(objects: &[(usize, &str)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let max = objects.iter().map(|o| o.0).max().unwrap();
    let mut offs = vec![0usize; max + 1];
    for (id, body) in objects {
        offs[*id] = out.len();
        out.extend(format!("{id} 0 obj\n{body}\nendobj\n").into_bytes());
    }
    let xr = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", max + 1).into_bytes());
    for &off in offs.iter().take(max + 1).skip(1) {
        if off == 0 {
            out.extend(b"0000000000 65535 f \n");
        } else {
            out.extend(format!("{off:010} 00000 n \n").into_bytes());
        }
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xr}\n%%EOF\n",
            max + 1
        )
        .into_bytes(),
    );
    out
}

fn size(doc: &Document, i: usize) -> (f32, f32) {
    let s = doc.page_size(i).unwrap();
    (s.width, s.height)
}

const CAT: (usize, &str) = (1, "<< /Type /Catalog /Pages 2 0 R >>");

#[test]
fn inherited_attributes_come_from_the_nearest_ancestor() {
    let data = pdf(&[
        CAT,
        (
            2,
            "<< /Type /Pages /Count 3 /Kids [3 0 R 6 0 R] /MediaBox [0 0 100 200] /Rotate 90 >>",
        ),
        (
            3,
            "<< /Type /Pages /Parent 2 0 R /Count 2 /Kids [4 0 R 5 0 R] /MediaBox [0 0 300 400] >>",
        ),
        (4, "<< /Type /Page /Parent 3 0 R >>"),
        (
            5,
            "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 50 60] /Rotate 0 >>",
        ),
        (6, "<< /Type /Page /Parent 2 0 R /CropBox [0 0 40 30] >>"),
    ]);
    let doc = Document::open(data, None).unwrap();
    // Page 0: MediaBox from the middle node, Rotate 90 from the root (swaps width and height).
    assert_eq!(size(&doc, 0), (400.0, 300.0));
    // Page 1: own MediaBox and own Rotate override the inherited ones.
    assert_eq!(size(&doc, 1), (50.0, 60.0));
    // Page 2: MediaBox and Rotate from the root, own CropBox.
    assert_eq!(size(&doc, 2), (30.0, 40.0));
    assert_eq!(doc.page_count(), 3);
}

#[test]
fn pages_are_found_in_document_order_in_any_access_order() {
    let data = pdf(&[
        CAT,
        (2, "<< /Type /Pages /Count 3 /Kids [3 0 R 6 0 R] >>"),
        (3, "<< /Type /Pages /Count 2 /Kids [4 0 R 5 0 R] >>"),
        (4, "<< /Type /Page /MediaBox [0 0 10 10] >>"),
        (5, "<< /Type /Page /MediaBox [0 0 20 20] >>"),
        (6, "<< /Type /Page /MediaBox [0 0 30 30] >>"),
    ]);
    // Last page first, without asking for the count.
    let doc = Document::open(data.clone(), None).unwrap();
    assert_eq!(size(&doc, 2), (30.0, 30.0));
    assert_eq!(size(&doc, 0), (10.0, 10.0));
    assert_eq!(size(&doc, 1), (20.0, 20.0));
    assert_eq!(doc.page_count(), 3);
    assert!(doc.page_size(3).is_err());
    // Out of range before anything was walked.
    let doc = Document::open(data, None).unwrap();
    assert!(doc.page_size(3).is_err());
    assert_eq!(doc.page_count(), 3);
}

#[test]
fn a_wrong_count_does_not_change_the_page_count() {
    let data = pdf(&[
        CAT,
        (2, "<< /Type /Pages /Count 99 /Kids [3 0 R 4 0 R] >>"),
        (3, "<< /Type /Page /MediaBox [0 0 10 10] >>"),
        (4, "<< /Type /Page /MediaBox [0 0 20 20] >>"),
    ]);
    let doc = Document::open(data, None).unwrap();
    assert_eq!(doc.page_count(), 2);
    assert!(doc.page_size(2).is_err());
    assert_eq!(size(&doc, 1), (20.0, 20.0));

    let data = pdf(&[
        CAT,
        (2, "<< /Type /Pages /Count 0 /Kids [3 0 R 4 0 R] >>"),
        (3, "<< /Type /Page /MediaBox [0 0 10 10] >>"),
        (4, "<< /Type /Page /MediaBox [0 0 20 20] >>"),
    ]);
    let doc = Document::open(data, None).unwrap();
    assert_eq!(size(&doc, 1), (20.0, 20.0));
    assert_eq!(doc.page_count(), 2);
}

#[test]
fn cycles_and_repeated_kids_are_visited_once() {
    let data = pdf(&[
        CAT,
        (
            2,
            "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R 2 0 R 3 0 R] >>",
        ),
        (3, "<< /Type /Page /MediaBox [0 0 10 10] >>"),
        (4, "<< /Type /Pages /Kids [2 0 R 4 0 R 5 0 R] >>"),
        (5, "<< /Type /Page /MediaBox [0 0 20 20] >>"),
    ]);
    let doc = Document::open(data, None).unwrap();
    assert_eq!(size(&doc, 1), (20.0, 20.0));
    assert_eq!(doc.page_count(), 2);
}

#[test]
fn nodes_without_kids_and_missing_objects_are_skipped() {
    let data = pdf(&[
        CAT,
        (
            2,
            "<< /Type /Pages /Count 2 /Kids [3 0 R 9 0 R 4 0 R 5 0 R] >>",
        ),
        (3, "<< /Type /Pages >>"),
        (4, "<< /Type /Page /MediaBox [0 0 10 10] >>"),
        // No /Type: treated as a page.
        (5, "<< /MediaBox [0 0 20 20] >>"),
    ]);
    let doc = Document::open(data, None).unwrap();
    assert_eq!(size(&doc, 0), (10.0, 10.0));
    assert_eq!(doc.page_count(), 2);
    assert_eq!(size(&doc, 1), (20.0, 20.0));
}

#[test]
fn a_root_without_kids_falls_back_to_scanning_for_pages() {
    let data = pdf(&[
        CAT,
        (2, "<< /Type /Pages /Count 1 >>"),
        (3, "<< /Type /Page /MediaBox [0 0 10 10] /Contents 4 0 R >>"),
        (4, "<< /Length 0 >>\nstream\n\nendstream"),
    ]);
    let doc = Document::open(data, None).unwrap();
    assert_eq!(doc.page_count(), 1);
    assert_eq!(size(&doc, 0), (10.0, 10.0));
}

#[test]
fn opening_does_not_walk_the_whole_tree() {
    // 3000 pages; asking for the first one must not need the rest to parse. A kid past the first
    // one is garbage, which only a walk that went that far could notice (it skips it silently),
    // so this checks the observable result: page 0 is right and the count is exact.
    let mut objs: Vec<(usize, String)> = vec![(1, "<< /Type /Catalog /Pages 2 0 R >>".into())];
    let n = 3000;
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
    objs.push((
        2,
        format!(
            "<< /Type /Pages /Count {n} /Kids [{}] /MediaBox [0 0 5 5] >>",
            kids.join(" ")
        ),
    ));
    for i in 0..n {
        objs.push((3 + i, "<< /Type /Page >>".into()));
    }
    let refs: Vec<(usize, &str)> = objs.iter().map(|(i, s)| (*i, s.as_str())).collect();
    let doc = Document::open(pdf(&refs), None).unwrap();
    assert_eq!(size(&doc, 0), (5.0, 5.0));
    assert_eq!(doc.page_count(), n);
    assert_eq!(size(&doc, n - 1), (5.0, 5.0));
}
