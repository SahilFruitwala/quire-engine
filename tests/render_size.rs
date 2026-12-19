//! Pixel dimensions must be `floor(points * dpi / 72)` computed exactly, so float error never drops a
//! row (US Letter at 150 dpi used to come out 1275x1649 instead of 1275x1650).

use quire_engine::{Document, SaveOptions};

const DPIS: [f32; 5] = [72.0, 96.0, 150.0, 200.0, 300.0];

/// Page size in points and the expected pixel size at each of `DPIS`.
type SizeCase = (f32, f32, [(u32, u32); 5]);

const CASES: &[SizeCase] = &[
    // US Letter
    (
        612.0,
        792.0,
        [
            (612, 792),
            (816, 1056),
            (1275, 1650),
            (1700, 2200),
            (2550, 3300),
        ],
    ),
    // A4
    (
        595.28,
        841.89,
        [
            (595, 841),
            (793, 1122),
            (1240, 1753),
            (1653, 2338),
            (2480, 3507),
        ],
    ),
    // Odd, non-integer size
    (
        200.5,
        333.3,
        [(200, 333), (267, 444), (417, 694), (556, 925), (835, 1388)],
    ),
];

#[test]
fn render_size_matches_exact_rule() {
    for &(w, h, expected) in CASES {
        let doc = Document::open(Document::create_blank(w, h).unwrap(), None).unwrap();
        for (dpi, want) in DPIS.iter().zip(expected) {
            assert_eq!(doc.render_size(0, *dpi).unwrap(), want, "{w}x{h} at {dpi}");
        }
    }
}

#[test]
fn render_output_has_predicted_size() {
    let doc = Document::open(Document::create_blank(612.0, 792.0).unwrap(), None).unwrap();
    let page = doc.render(0, 150.0).unwrap();
    assert_eq!((page.width, page.height), (1275, 1650));
    assert_eq!(page.rgba.len(), 1275 * 1650 * 4);
    let mut buf = Vec::new();
    assert_eq!(doc.render_into(0, 150.0, &mut buf).unwrap(), (1275, 1650));
    assert_eq!(buf.len(), 1275 * 1650 * 4);
}

#[test]
fn rotated_page_swaps_dimensions() {
    for &(w, h, expected) in CASES {
        let doc = Document::open(Document::create_blank(w, h).unwrap(), None).unwrap();
        let rotated = doc
            .rotate_pages(&[(0, 90)], SaveOptions::default())
            .unwrap();
        let doc = Document::open(rotated, None).unwrap();
        for (dpi, (ew, eh)) in DPIS.iter().zip(expected) {
            assert_eq!(
                doc.render_size(0, *dpi).unwrap(),
                (eh, ew),
                "{w}x{h} rotated at {dpi}"
            );
        }
        let page = doc.render(0, 150.0).unwrap();
        assert_eq!((page.width, page.height), (expected[2].1, expected[2].0));
    }
}
