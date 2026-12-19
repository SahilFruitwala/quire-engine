//! Every edit that appends to a page's content (text and image stamps, form flattening,
//! redaction boxes, `draw`) must land in the same place however unbalanced the page's original
//! `q`/`Q` operators are. Each case renders the edit on a page with hostile content and on a
//! clean page and compares where the red overlay lands.

use quire_engine::{Document, DrawItem, ImageStamp, PathItem, PathOp, SaveOptions, TextStamp};

fn build_pdf(objects: &[Vec<u8>], trailer_extra: &str) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R {trailer_extra} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn stream(data: &str) -> Vec<u8> {
    format!("<< /Length {} >>\nstream\n{data}\nendstream", data.len()).into_bytes()
}

/// One 400x300 page whose content is `content`, with a text-field widget at
/// `[200 100 250 150]` (PDF space) whose appearance is a solid red square, so flattening has
/// something to bake.
fn page_pdf(page_extra: &str, content: &str) -> Vec<u8> {
    build_pdf(
        &[
            b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] >> >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] {page_extra} \
                 /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R /Annots [6 0 R] >>"
            )
            .into_bytes(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            stream(content),
            b"<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (b) /P 3 0 R \
              /Rect [200 100 250 150] /AP << /N 7 0 R >> >>"
                .to_vec(),
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 50 50] /Length {} >>\nstream\n{}\nendstream",
                "1 0 0 rg 0 0 50 50 re f".len(),
                "1 0 0 rg 0 0 50 50 re f"
            )
            .into_bytes(),
        ],
        "",
    )
}

/// Original content that leaves the graphics state disturbed, in ways a single `q ... Q`
/// wrapper does not undo. The blue square it paints stays clear of every overlay below.
const HOSTILE: &[(&str, &str)] = &[
    ("changed CTM", "1 0 0 1 5 5 cm 0 0 1 rg 0 0 10 10 re f"),
    (
        "one unclosed q",
        "q 0.5 0 0 0.5 0 0 cm 0 0 1 rg 0 0 10 10 re f",
    ),
    (
        "nested unclosed q",
        "q q 0.5 0 0 0.5 3 3 cm 0 0 1 rg 0 0 10 10 re f q",
    ),
    (
        "excess Q then base cm",
        "Q Q 0.5 0 0 0.5 3 3 cm 0 0 1 rg 0 0 10 10 re f",
    ),
    (
        "excess Q then unclosed q",
        "Q 0.5 0 0 0.5 0 0 cm q 0.5 0 0 0.5 0 0 cm 0 0 1 rg 0 0 10 10 re f",
    ),
    ("leaked clip", "q 0 0 5 5 re W n q 0 0 1 rg 0 0 10 10 re f"),
];

const GEOMETRIES: &[(&str, &str)] = &[
    ("plain", ""),
    ("rot90", "/Rotate 90"),
    ("cropped", "/CropBox [10 20 390 290]"),
];

fn open(bytes: &[u8]) -> Document {
    Document::open(bytes.to_vec(), None).expect("open")
}

/// Bounding box (x0, y0, x1, y1) of strongly red pixels at 72 dpi.
fn red_bbox(doc: &Document) -> Option<(u32, u32, u32, u32)> {
    let r = doc.render(0, 72.0).expect("render");
    let mut bb: Option<(u32, u32, u32, u32)> = None;
    for y in 0..r.height {
        for x in 0..r.width {
            let i = (y as usize * r.width as usize + x as usize) * 4;
            if r.rgba[i] > 200 && r.rgba[i + 1] < 60 && r.rgba[i + 2] < 60 {
                bb = Some(match bb {
                    None => (x, y, x, y),
                    Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x), d.max(y)),
                });
            }
        }
    }
    bb
}

fn red_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 1, 1);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&[255, 0, 0]).unwrap();
    drop(w);
    out
}

type Edit = fn(&Document) -> Vec<u8>;

fn stamp_text(doc: &Document) -> Vec<u8> {
    let stamp = TextStamp {
        text: "MMMM".to_string(),
        x: 120.0,
        y: 60.0,
        size: 30.0,
        color: [1.0, 0.0, 0.0],
        ..TextStamp::default()
    };
    doc.stamp_text(0, &stamp, SaveOptions::default())
        .expect("stamp_text")
}

fn stamp_image(doc: &Document) -> Vec<u8> {
    let stamp = ImageStamp {
        bytes: red_png(),
        x: 120.0,
        y: 60.0,
        w: 60.0,
        h: 40.0,
    };
    doc.stamp_image(0, &stamp, SaveOptions::default())
        .expect("stamp_image")
}

fn draw(doc: &Document) -> Vec<u8> {
    let mut p = PathItem::new(0, vec![PathOp::Rect(120.0, 60.0, 60.0, 40.0)]);
    p.fill = Some([1.0, 0.0, 0.0]);
    doc.draw(&[DrawItem::Path(p)], SaveOptions::default())
        .expect("draw")
}

fn redact(doc: &Document) -> Vec<u8> {
    doc.redact(
        &[(0, vec![[120.0, 60.0, 60.0, 40.0]])],
        [1.0, 0.0, 0.0],
        SaveOptions::default(),
    )
    .expect("redact")
}

fn flatten_form(doc: &Document) -> Vec<u8> {
    doc.fill_form(&[], true, SaveOptions::default())
        .expect("fill_form")
}

const EDITS: &[(&str, Edit)] = &[
    ("stampText", stamp_text),
    ("stampImage", stamp_image),
    ("draw", draw),
    ("redact", redact),
    ("fillForm flatten", flatten_form),
];

#[test]
fn appended_content_is_isolated_from_unbalanced_original_content() {
    let mut failures = Vec::new();
    for (edit_name, edit) in EDITS {
        for (geo_name, extra) in GEOMETRIES {
            let reference = open(&edit(&open(&page_pdf(extra, ""))));
            let want = red_bbox(&reference);
            assert!(
                want.is_some(),
                "{edit_name}/{geo_name}: the edit paints nothing red on a clean page"
            );
            for (content_name, content) in HOSTILE {
                let got = red_bbox(&open(&edit(&open(&page_pdf(extra, content)))));
                if got != want {
                    failures.push(format!(
                        "{edit_name}/{geo_name}/{content_name}: red at {got:?}, want {want:?}"
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "overlay moved:\n{}",
        failures.join("\n")
    );
}

#[test]
fn balanced_content_is_wrapped_in_a_single_q() {
    // The common case must not grow: one `q` stream before, one `Q` stream after.
    let out = stamp_text(&open(&page_pdf("", "q 0 0 1 rg 0 0 10 10 re f Q")));
    let text = String::from_utf8_lossy(&out);
    assert!(
        !text.contains("q\nq\n"),
        "extra q emitted for balanced content"
    );
    assert!(
        !text.contains("Q\n\nQ\n"),
        "extra Q emitted for balanced content"
    );
}
