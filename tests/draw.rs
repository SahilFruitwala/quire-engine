//! `Document::draw`: batched vector drawing. Output is checked by rendering with the engine and
//! asserting pixels.

use std::sync::Arc;

use quire_engine::draw::parse_draw_items_json;
use quire_engine::{
    BlendMode, Document, DrawItem, EngineError, FillRule, ImageStamp, LineCap, PathItem, PathOp,
    SaveOptions, TextStamp,
};

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

fn build_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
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
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn stream(data: &str) -> Vec<u8> {
    format!("<< /Length {} >>\nstream\n{data}\nendstream", data.len()).into_bytes()
}

const FONT: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";

/// One 400x300 page. `page_extra` adds keys to the page dict (e.g. `/Rotate 90`); `resources`
/// is the page's /Resources value.
fn page_pdf(page_extra: &str, resources: &str, content: &str) -> Vec<u8> {
    build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] {page_extra} \
             /Resources {resources} /Contents 5 0 R >>"
        )
        .into_bytes(),
        FONT.as_bytes().to_vec(),
        stream(content),
    ])
}

const RES: &str = "<< /Font << /F1 4 0 R >> >>";

fn blank() -> Vec<u8> {
    page_pdf("", RES, "")
}

fn open(bytes: &[u8]) -> Document {
    Document::open(bytes.to_vec(), None).expect("open")
}

fn draw(bytes: &[u8], items: &[DrawItem]) -> Vec<u8> {
    let out = open(bytes)
        .draw(items, SaveOptions::default())
        .expect("draw");
    qpdf_check(&out);
    out
}

fn qpdf_check(bytes: &[u8]) {
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let file = std::env::temp_dir().join(format!(
        "quire-draw-{}-{}.pdf",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&file, bytes).unwrap();
    let result = Command::new("qpdf").arg("--check").arg(&file).output();
    let _ = std::fs::remove_file(&file);
    let Ok(out) = result else {
        return; // qpdf is not installed
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // Exit 0 is clean, 3 is warnings only; anything else is an error.
    assert!(out.status.code() == Some(0), "qpdf --check: {text}");
}

fn path(page: usize, ops: Vec<PathOp>) -> PathItem {
    PathItem::new(page, ops)
}

fn fill_rect(page: usize, rect: [f32; 4], color: [f32; 3]) -> DrawItem {
    let mut p = path(page, vec![PathOp::Rect(rect[0], rect[1], rect[2], rect[3])]);
    p.fill = Some(color);
    DrawItem::Path(p)
}

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

fn px(doc: &Document, page: usize, x: u32, y: u32) -> [u8; 3] {
    let r = doc.render(page, 72.0).expect("render");
    let i = (y as usize * r.width as usize + x as usize) * 4;
    [r.rgba[i], r.rgba[i + 1], r.rgba[i + 2]]
}

fn near(a: [u8; 3], b: [u8; 3], tol: i32) -> bool {
    a.iter()
        .zip(b)
        .all(|(&x, y)| (i32::from(x) - i32::from(y)).abs() <= tol)
}

#[track_caller]
fn assert_px(doc: &Document, page: usize, x: u32, y: u32, want: [u8; 3]) {
    let got = px(doc, page, x, y);
    assert!(
        near(got, want, 6),
        "pixel ({x},{y}) page {page}: got {got:?}, want {want:?}"
    );
}

const WHITE_PX: [u8; 3] = [255, 255, 255];
const RED_PX: [u8; 3] = [255, 0, 0];

/// Bounding box (x0, y0, x1, y1) of strongly red pixels.
fn red_bbox(doc: &Document, page: usize) -> Option<(u32, u32, u32, u32)> {
    let r = doc.render(page, 72.0).expect("render");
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
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&[255, 0, 0, 255]).unwrap();
    drop(w);
    out
}

/// 1x1 opaque PNG (no soft mask, so it is exactly one image XObject).
fn red_rgb_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 1, 1);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&[255, 0, 0]).unwrap();
    drop(w);
    out
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

// ---------------------------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------------------------

#[test]
fn filled_rect_lands_where_expected() {
    let out = draw(&blank(), &[fill_rect(0, [100.0, 50.0, 60.0, 40.0], RED)]);
    let doc = open(&out);
    assert_px(&doc, 0, 130, 70, RED_PX);
    assert_px(&doc, 0, 102, 52, RED_PX);
    assert_px(&doc, 0, 50, 50, WHITE_PX);
    assert_px(&doc, 0, 130, 100, WHITE_PX); // below the rect (Y grows downward)
    assert_px(&doc, 0, 130, 40, WHITE_PX); // above it
    assert_px(&doc, 0, 170, 70, WHITE_PX);
}

#[test]
fn stroke_only_rect_has_hollow_centre() {
    let mut p = path(0, vec![PathOp::Rect(100.0, 50.0, 60.0, 40.0)]);
    p.stroke = Some(BLACK);
    p.width = 6.0;
    let doc = open(&draw(&blank(), &[DrawItem::Path(p)]));
    assert_px(&doc, 0, 130, 70, WHITE_PX);
    assert_px(&doc, 0, 101, 70, [0, 0, 0]); // left edge, inside the stroke
    assert_px(&doc, 0, 130, 51, [0, 0, 0]); // top edge
    assert_px(&doc, 0, 95, 70, WHITE_PX); // well outside
}

#[test]
fn ellipse_fills_centre_but_not_corners_and_strokes_with_fill() {
    let mut p = path(0, vec![PathOp::Ellipse(100.0, 100.0, 80.0, 80.0)]);
    p.fill = Some(BLUE);
    let doc = open(&draw(&blank(), &[DrawItem::Path(p)]));
    assert_px(&doc, 0, 140, 140, [0, 0, 255]);
    assert_px(&doc, 0, 102, 102, WHITE_PX); // bbox corner
    assert_px(&doc, 0, 178, 178, WHITE_PX);
    assert_px(&doc, 0, 101, 140, [0, 0, 255]); // left tip is inside

    // fill + stroke together (B operator): blue centre, black ring
    let mut p = path(0, vec![PathOp::Ellipse(100.0, 100.0, 80.0, 80.0)]);
    p.fill = Some(BLUE);
    p.stroke = Some(BLACK);
    p.width = 8.0;
    let doc = open(&draw(&blank(), &[DrawItem::Path(p)]));
    assert_px(&doc, 0, 140, 140, [0, 0, 255]);
    assert_px(&doc, 0, 100, 140, [0, 0, 0]);
}

#[test]
fn multiply_highlight_keeps_black_content_black() {
    // Black block at upright (100,100,50,50); PDF y = 300 - 150.
    let src = page_pdf("", RES, "0 0 0 rg 100 150 50 50 re f");
    let mut hl = path(0, vec![PathOp::Rect(80.0, 90.0, 100.0, 70.0)]);
    hl.fill = Some([1.0, 1.0, 0.0]);
    hl.blend = BlendMode::Multiply;
    let doc = open(&draw(&src, &[DrawItem::Path(hl)]));
    assert_px(&doc, 0, 125, 125, [0, 0, 0]); // black stays black
    assert_px(&doc, 0, 90, 95, [255, 255, 0]); // white -> yellow
    assert_px(&doc, 0, 60, 95, WHITE_PX);

    // Control: without multiply the highlight covers the black.
    let mut hl = path(0, vec![PathOp::Rect(80.0, 90.0, 100.0, 70.0)]);
    hl.fill = Some([1.0, 1.0, 0.0]);
    let doc = open(&draw(&src, &[DrawItem::Path(hl)]));
    assert_px(&doc, 0, 125, 125, [255, 255, 0]);
}

#[test]
fn half_opacity_fill_is_intermediate() {
    let mut p = path(0, vec![PathOp::Rect(100.0, 50.0, 60.0, 40.0)]);
    p.fill = Some(RED);
    p.stroke = Some(RED);
    p.opacity = 0.5;
    let doc = open(&draw(&blank(), &[DrawItem::Path(p)]));
    let got = px(&doc, 0, 130, 70);
    assert!(
        got[0] > 245 && (118..=138).contains(&got[1]) && (118..=138).contains(&got[2]),
        "{got:?}"
    );
}

#[test]
fn line_caps_and_evenodd() {
    let line = |cap| {
        let mut p = path(
            0,
            vec![PathOp::MoveTo(100.0, 50.0), PathOp::LineTo(200.0, 50.0)],
        );
        p.stroke = Some(BLACK);
        p.width = 12.0;
        p.cap = cap;
        DrawItem::Path(p)
    };
    let butt = open(&draw(&blank(), &[line(LineCap::Butt)]));
    assert_px(&butt, 0, 150, 50, [0, 0, 0]);
    assert_px(&butt, 0, 97, 50, WHITE_PX);
    let square = open(&draw(&blank(), &[line(LineCap::Square)]));
    assert_px(&square, 0, 97, 50, [0, 0, 0]);

    // Two nested rectangles in one path: even-odd leaves a hole, non-zero does not.
    let nested = |rule| {
        let mut p = path(
            0,
            vec![
                PathOp::Rect(100.0, 100.0, 100.0, 100.0),
                PathOp::Rect(125.0, 125.0, 50.0, 50.0),
            ],
        );
        p.fill = Some(RED);
        p.fill_rule = rule;
        DrawItem::Path(p)
    };
    let eo = open(&draw(&blank(), &[nested(FillRule::EvenOdd)]));
    assert_px(&eo, 0, 150, 150, WHITE_PX);
    assert_px(&eo, 0, 110, 150, RED_PX);
    let nz = open(&draw(&blank(), &[nested(FillRule::NonZero)]));
    assert_px(&nz, 0, 150, 150, RED_PX);
}

#[test]
fn cubic_and_close_ops_draw_a_triangle() {
    let mut p = path(
        0,
        vec![
            PathOp::MoveTo(100.0, 200.0),
            PathOp::LineTo(200.0, 200.0),
            PathOp::CurveTo(200.0, 200.0, 150.0, 100.0, 100.0, 200.0),
            PathOp::Close,
        ],
    );
    p.fill = Some(GREEN);
    let doc = open(&draw(&blank(), &[DrawItem::Path(p)]));
    assert_px(&doc, 0, 150, 185, [0, 255, 0]);
    assert_px(&doc, 0, 150, 120, WHITE_PX);
}

#[test]
fn draw_order_is_array_order() {
    let a = fill_rect(0, [100.0, 100.0, 60.0, 60.0], RED);
    let b = fill_rect(0, [130.0, 130.0, 60.0, 60.0], BLUE);
    let doc = open(&draw(&blank(), &[a.clone(), b.clone()]));
    assert_px(&doc, 0, 145, 145, [0, 0, 255]);
    let doc = open(&draw(&blank(), &[b, a]));
    assert_px(&doc, 0, 145, 145, RED_PX);
}

// ---------------------------------------------------------------------------------------------
// Placement parity with stampText / stampImage
// ---------------------------------------------------------------------------------------------

const GEOMETRIES: &[(&str, &str)] = &[
    ("plain", ""),
    ("rot90", "/Rotate 90"),
    ("rot180", "/Rotate 180"),
    ("rot270", "/Rotate 270"),
    ("cropbox", "/CropBox [50 40 350 260]"),
    ("cropbox+rot90", "/CropBox [50 40 350 260] /Rotate 90"),
    ("cropbox+rot270", "/CropBox [30 70 380 250] /Rotate 270"),
];

#[test]
fn rect_lands_where_stamp_image_does_on_rotated_and_cropped_pages() {
    for (name, extra) in GEOMETRIES {
        let src = page_pdf(extra, RES, "");
        let doc = open(&src);
        let stamped = open(
            &doc.stamp_image(
                0,
                &ImageStamp {
                    bytes: red_png(),
                    x: 20.0,
                    y: 30.0,
                    w: 40.0,
                    h: 25.0,
                },
                SaveOptions::default(),
            )
            .unwrap(),
        );
        let drawn = open(&draw(&src, &[fill_rect(0, [20.0, 30.0, 40.0, 25.0], RED)]));
        let want = red_bbox(&stamped, 0).expect("stamp visible");
        let got = red_bbox(&drawn, 0).expect("rect visible");
        let close = |a: u32, b: u32| a.abs_diff(b) <= 1;
        assert!(
            close(want.0, got.0)
                && close(want.1, got.1)
                && close(want.2, got.2)
                && close(want.3, got.3),
            "{name}: stampImage bbox {want:?} vs draw bbox {got:?}"
        );

        // The image item itself is identical to stampImage.
        let item = DrawItem::Image {
            page: 0,
            x: 20.0,
            y: 30.0,
            w: 40.0,
            h: 25.0,
            bytes: Arc::from(red_png()),
        };
        let via_draw = open(&draw(&src, &[item]));
        assert_eq!(
            via_draw.render(0, 72.0).unwrap().rgba,
            stamped.render(0, 72.0).unwrap().rgba,
            "{name}: image item differs from stampImage"
        );
    }
}

#[test]
fn text_item_renders_identically_to_stamp_text() {
    for (name, extra) in GEOMETRIES {
        for opacity in [1.0, 0.5] {
            let src = page_pdf(extra, RES, "");
            let stamp = TextStamp {
                text: "Hello (draw)".to_string(),
                x: 40.0,
                y: 60.0,
                size: 24.0,
                color: [0.8, 0.1, 0.1],
                opacity,
                rotation: 20.0,
            };
            let stamped = open(
                &open(&src)
                    .stamp_text(0, &stamp, SaveOptions::default())
                    .unwrap(),
            );
            let item = DrawItem::Text {
                page: 0,
                stamp,
                font: None,
            };
            let drawn = open(&draw(&src, &[item]));
            let a = stamped.render(0, 72.0).unwrap().rgba;
            assert!(
                a.iter().any(|&b| b != 255),
                "{name}: stamp rendered nothing"
            );
            assert_eq!(
                a,
                drawn.render(0, 72.0).unwrap().rgba,
                "{name} opacity {opacity}"
            );
            assert!(
                !drawn.search("Hello", true).unwrap().is_empty(),
                "{name}: text not extractable"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Existing content, resources
// ---------------------------------------------------------------------------------------------

#[test]
fn leaked_graphics_state_in_original_content_does_not_move_overlay() {
    let cases = [
        ("changed CTM", "1 0 0 1 100 100 cm 0 0 1 rg 0 0 10 10 re f"),
        ("unbalanced q", "q 2 0 0 2 0 0 cm 0 0 1 rg 0 0 10 10 re f"),
        ("extra Q", "Q Q 0 0 1 rg 0 0 10 10 re f Q"),
        (
            "nested unbalanced q",
            "q q 0.5 0 0 0.5 30 30 cm 0 0 1 rg 0 0 10 10 re f q",
        ),
        (
            "leaked colour and line width",
            "0 1 0 rg 0 1 0 RG 30 w 0 0 10 10 re f",
        ),
    ];
    for (name, content) in cases {
        for (gname, extra) in [("plain", ""), ("rot90", "/Rotate 90")] {
            let src = page_pdf(extra, RES, content);
            let clean = page_pdf(extra, RES, "");
            let item = fill_rect(0, [20.0, 20.0, 30.0, 30.0], RED);
            let drawn = open(&draw(&src, std::slice::from_ref(&item)));
            let reference = open(&draw(&clean, &[item]));
            assert_eq!(
                red_bbox(&drawn, 0),
                red_bbox(&reference, 0),
                "{name}/{gname}: overlay moved"
            );
            assert_px(&drawn, 0, 35, 35, RED_PX);
        }
    }
}

#[test]
fn original_content_survives_and_stays_underneath() {
    let src = page_pdf(
        "",
        RES,
        "0 0 1 rg 100 100 100 100 re f BT /F1 20 Tf 10 280 Td (Original) Tj ET",
    );
    let doc = open(&draw(
        &src,
        &[fill_rect(0, [150.0, 100.0, 30.0, 30.0], RED)],
    ));
    // blue block spans upright y 100..200; red square on top of it at y 100..130
    assert_px(&doc, 0, 120, 150, [0, 0, 255]);
    assert_px(&doc, 0, 160, 110, RED_PX);
    assert!(!doc.search("Original", true).unwrap().is_empty());
}

#[test]
fn pages_sharing_one_resources_dict_keep_their_own_entries() {
    // Both pages point at the same /Resources object (5) holding a font and an ExtGState that
    // the original content uses.
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources 5 0 R /Contents 7 0 R >>"
            .to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources 5 0 R /Contents 7 0 R >>"
            .to_vec(),
        b"<< /Font << /F1 6 0 R >> /ExtGState << /G1 << /ca 0.5 >> >> >>".to_vec(),
        FONT.as_bytes().to_vec(),
        stream("/G1 gs 0 0 0 rg 300 200 50 50 re f BT /F1 20 Tf 10 10 Td (Shared) Tj ET"),
    ];
    let src = build_pdf(&objects);

    let mut a = path(0, vec![PathOp::Rect(20.0, 20.0, 50.0, 50.0)]);
    a.fill = Some(RED);
    a.opacity = 0.5;
    let mut b = path(1, vec![PathOp::Rect(20.0, 20.0, 50.0, 50.0)]);
    b.fill = Some(RED);
    b.opacity = 0.25;
    let text = DrawItem::Text {
        page: 1,
        stamp: TextStamp {
            text: "Mine".into(),
            x: 100.0,
            y: 100.0,
            size: 20.0,
            ..Default::default()
        },
        font: None,
    };
    let doc = open(&draw(&src, &[DrawItem::Path(a), DrawItem::Path(b), text]));

    // Each page has its own opacity for its own overlay (a shared dict would clobber one).
    let p0 = px(&doc, 0, 40, 40);
    let p1 = px(&doc, 1, 40, 40);
    assert!(
        (118..=138).contains(&p0[1]),
        "page 0 overlay opacity: {p0:?}"
    );
    assert!(
        (185..=200).contains(&p1[1]),
        "page 1 overlay opacity: {p1:?}"
    );
    // Original content (via the shared /G1, /F1) still works on both pages.
    for page in 0..2 {
        assert_px(&doc, page, 325, 75, [128, 128, 128]);
        assert!(!doc.search("Shared", true).unwrap().is_empty());
    }
    assert!(doc.text(1).unwrap().iter().any(|t| t.str.contains("Mine")));
    assert!(!doc.text(0).unwrap().iter().any(|t| t.str.contains("Mine")));
}

#[test]
fn inherited_resources_are_kept_and_names_do_not_collide() {
    // Resources live on the /Pages node; the original content uses an ExtGState that is already
    // named like our first choice.
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 400 300] \
          /Resources << /Font << /F1 4 0 R /QDrawF0 4 0 R >> \
          /ExtGState << /QDrawGS0 << /ca 0.1 >> /QDrawGS1 << /ca 0.2 >> >> \
          /XObject << /QDrawIm0 6 0 R >> >> >>"
            .to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
        FONT.as_bytes().to_vec(),
        stream(
            "/QDrawGS0 gs 0 0 0 rg 300 200 50 50 re f BT /QDrawF0 20 Tf 10 10 Td (Inherited) Tj ET",
        ),
        // A 1x1 green image occupying the name /QDrawIm0 that the original content never uses.
        b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB \
          /BitsPerComponent 8 /Length 3 >>\nstream\n\x00\xff\x00\nendstream"
            .to_vec(),
    ];
    let src = build_pdf(&objects);
    let mut p = path(0, vec![PathOp::Rect(20.0, 20.0, 50.0, 50.0)]);
    p.fill = Some(RED);
    p.opacity = 0.5;
    let items = [
        DrawItem::Path(p),
        DrawItem::Text {
            page: 0,
            stamp: TextStamp {
                text: "Over".into(),
                x: 100.0,
                y: 100.0,
                size: 20.0,
                ..Default::default()
            },
            font: None,
        },
        DrawItem::Image {
            page: 0,
            x: 200.0,
            y: 20.0,
            w: 30.0,
            h: 30.0,
            bytes: Arc::from(red_png()),
        },
    ];
    let doc = open(&draw(&src, &items));
    assert_px(&doc, 0, 325, 75, [230, 230, 230]); // original: ca 0.1 black (255*0.9 = 230)
    let p = px(&doc, 0, 40, 40);
    assert!((118..=138).contains(&p[1]), "overlay opacity {p:?}");
    assert_px(&doc, 0, 215, 35, RED_PX);
    let t = doc.text(0).unwrap();
    assert!(t.iter().any(|i| i.str.contains("Inherited")));
    assert!(t.iter().any(|i| i.str.contains("Over")));
}

// ---------------------------------------------------------------------------------------------
// Structure
// ---------------------------------------------------------------------------------------------

#[test]
fn many_items_on_a_page_share_one_content_stream() {
    let one = draw(&blank(), &[fill_rect(0, [10.0, 10.0, 5.0, 5.0], RED)]);
    let many: Vec<DrawItem> = (0..25)
        .map(|i| fill_rect(0, [10.0 + i as f32 * 3.0, 10.0, 2.0, 2.0], RED))
        .collect();
    let many = draw(&blank(), &many);
    // Same object count: no per-item objects.
    let size = |b: &[u8]| {
        let s = String::from_utf8_lossy(b).into_owned();
        let i = s.rfind("/Size ").expect("/Size");
        s[i + 6..]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    assert_eq!(size(&one), size(&many));
}

#[test]
fn repeated_image_is_embedded_once() {
    let png = red_rgb_png();
    let two_pages = {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> >>".to_vec(),
        ];
        build_pdf(&objects)
    };
    let img = |page, x| DrawItem::Image {
        page,
        x,
        y: 10.0,
        w: 20.0,
        h: 20.0,
        // separate allocations with equal bytes: deduplicated by content
        bytes: Arc::from(png.clone()),
    };
    let out = draw(
        &two_pages,
        &[img(0, 10.0), img(0, 50.0), img(1, 10.0), img(1, 90.0)],
    );
    assert_eq!(
        count(&out, b"/Subtype /Image"),
        1,
        "image embedded more than once"
    );
    let doc = open(&out);
    assert_px(&doc, 0, 20, 20, RED_PX);
    assert_px(&doc, 0, 60, 20, RED_PX);
    assert_px(&doc, 1, 100, 20, RED_PX);
    assert_px(&doc, 1, 60, 20, WHITE_PX);
}

#[test]
fn untouched_pages_are_preserved() {
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> /Contents 5 0 R >>"
            .to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> >>".to_vec(),
        stream("0 0 1 rg 0 0 100 100 re f"),
    ];
    let doc = open(&draw(
        &build_pdf(&objects),
        &[fill_rect(1, [0.0, 0.0, 10.0, 10.0], RED)],
    ));
    assert_px(&doc, 0, 50, 250, [0, 0, 255]);
    assert_px(&doc, 1, 5, 5, RED_PX);
    assert_px(&doc, 1, 50, 250, WHITE_PX);
}

// ---------------------------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------------------------

#[test]
fn invalid_items_are_rejected() {
    let doc = open(&blank());
    let run = |items: Vec<DrawItem>| doc.draw(&items, SaveOptions::default());
    let invalid = |r: Result<Vec<u8>, EngineError>, needle: &str| match r {
        Err(EngineError::InvalidArgument(m)) => {
            assert!(
                m.contains(needle),
                "message {m:?} should mention {needle:?}"
            )
        }
        other => panic!(
            "expected InvalidArgument({needle}), got {:?}",
            other.map(|v| v.len())
        ),
    };
    let rect = || path(0, vec![PathOp::Rect(1.0, 1.0, 5.0, 5.0)]);

    invalid(run(vec![]), "at least one item");
    assert!(matches!(
        run(vec![fill_rect(3, [0.0, 0.0, 5.0, 5.0], RED)]),
        Err(EngineError::PageOutOfRange { page: 3, count: 1 })
    ));

    let mut p = rect();
    p.fill = Some(RED);
    p.ops = vec![];
    invalid(run(vec![DrawItem::Path(p)]), "ops must not be empty");

    let mut p = path(0, vec![PathOp::LineTo(1.0, 1.0)]);
    p.fill = Some(RED);
    invalid(run(vec![DrawItem::Path(p)]), "must start with");

    let mut p = path(0, vec![PathOp::MoveTo(f32::NAN, 1.0)]);
    p.fill = Some(RED);
    invalid(run(vec![DrawItem::Path(p)]), "finite");

    let mut p = rect();
    p.fill = Some(RED);
    p.width = -1.0;
    invalid(run(vec![DrawItem::Path(p)]), "width");

    let mut p = rect();
    p.fill = Some(RED);
    p.opacity = 1.5;
    invalid(run(vec![DrawItem::Path(p)]), "opacity");
    let mut p = rect();
    p.fill = Some(RED);
    p.opacity = f32::NAN;
    invalid(run(vec![DrawItem::Path(p)]), "opacity");

    // neither stroke nor fill, and stroke with zero width but no fill
    invalid(run(vec![DrawItem::Path(rect())]), "visible paint");
    let mut p = rect();
    p.stroke = Some(RED);
    p.width = 0.0;
    invalid(run(vec![DrawItem::Path(p)]), "visible paint");

    let mut p = rect();
    p.fill = Some([2.0, 0.0, 0.0]);
    invalid(run(vec![DrawItem::Path(p)]), "0..=1");

    invalid(
        run(vec![DrawItem::Text {
            page: 0,
            stamp: TextStamp {
                size: 0.0,
                ..Default::default()
            },
            font: None,
        }]),
        "size",
    );
    invalid(
        run(vec![DrawItem::Image {
            page: 0,
            x: 0.0,
            y: 0.0,
            w: -1.0,
            h: 5.0,
            bytes: Arc::from(red_png()),
        }]),
        "w and h",
    );
    // Errors name the offending item.
    let mut bad = rect();
    bad.width = f32::INFINITY;
    bad.fill = Some(RED);
    invalid(
        run(vec![
            fill_rect(0, [0.0, 0.0, 1.0, 1.0], RED),
            DrawItem::Path(bad),
        ]),
        "item 1",
    );
}

// ---------------------------------------------------------------------------------------------
// JSON boundary
// ---------------------------------------------------------------------------------------------

#[test]
fn json_items_parse_and_draw() {
    let png = red_rgb_png();
    let json = format!(
        r#"[
        {{"page":0,"kind":"path","ops":[["M",20,20],["L",120,20],["Z"],["rect",1,2,3,4],["ellipse",5,6,7,8],["C",1,2,3,4,5,6]],
          "stroke":[0,0,0],"fill":[1,0,0],"width":2.5,"cap":"round","join":"bevel","opacity":0.5,
          "blend":"multiply","fillRule":"evenodd"}},
        {{"page":0,"kind":"text","text":"Café 😀 \"q\"","x":10,"y":20,"size":14,"color":[0,0,1]}},
        {{"page":0,"kind":"image","blob":[0,{n}],"x":50,"y":50,"w":10,"h":10}},
        {{"page":0,"kind":"image","blob":[0,{n}],"x":70,"y":50,"w":10,"h":10}}
        ]"#,
        n = png.len()
    );
    let items = parse_draw_items_json(&json, &png).expect("parse");
    assert_eq!(items.len(), 4);
    match &items[0] {
        DrawItem::Path(p) => {
            assert_eq!(p.ops.len(), 6);
            assert_eq!(p.ops[3], PathOp::Rect(1.0, 2.0, 3.0, 4.0));
            assert_eq!(p.cap, LineCap::Round);
            assert_eq!(p.blend, BlendMode::Multiply);
            assert_eq!(p.fill_rule, FillRule::EvenOdd);
            assert_eq!(p.width, 2.5);
        }
        _ => panic!("expected path"),
    }
    match &items[1] {
        DrawItem::Text { stamp, .. } => assert_eq!(stamp.text, "Caf\u{e9} \u{1F600} \"q\""),
        _ => panic!("expected text"),
    }
    let out = draw(&blank(), &items);
    assert_eq!(count(&out, b"/Subtype /Image"), 1);
}

#[test]
fn json_errors_are_invalid_argument() {
    let cases = [
        (
            r#"[{"page":0,"kind":"path","ops":[["L",1]],"fill":[1,0,0]}]"#,
            "takes 2 numbers",
        ),
        (
            r#"[{"page":0,"kind":"path","ops":[["Z",1]],"fill":[1,0,0]}]"#,
            "takes 0 numbers",
        ),
        (
            r#"[{"page":0,"kind":"path","ops":[["rect",1,2,3]],"fill":[1,0,0]}]"#,
            "takes 4 numbers",
        ),
        (
            r#"[{"page":0,"kind":"path","ops":[["X",1,2]],"fill":[1,0,0]}]"#,
            "unknown path op",
        ),
        (
            r#"[{"page":0,"kind":"path","ops":[["M","NaN",2]],"fill":[1,0,0]}]"#,
            "finite number",
        ),
        (
            r#"[{"page":0,"kind":"path","ops":[["M",1,2]],"fill":[1,0,0],"cap":"fancy"}]"#,
            "unknown cap",
        ),
        (
            r#"[{"page":-1,"kind":"path","ops":[["M",1,2]],"fill":[1,0,0]}]"#,
            "page",
        ),
        (r#"[{"page":0,"kind":"blob"}]"#, "unknown kind"),
        (
            r#"[{"page":0,"kind":"image","blob":[0,999],"x":0,"y":0,"w":1,"h":1}]"#,
            "offset, length",
        ),
        (
            r#"[{"page":0,"kind":"text","text":"x","x":0}]"#,
            "missing \"y\"",
        ),
        (r#"{"a":1}"#, "must be an array"),
        (r#"[{"page":0,"kind":"#, "unexpected end"),
        (r#"[] trailing"#, "trailing"),
    ];
    for (json, needle) in cases {
        match parse_draw_items_json(json, &[]) {
            Err(EngineError::InvalidArgument(m)) => {
                assert!(
                    m.contains(needle),
                    "{json}: message {m:?} should mention {needle:?}"
                )
            }
            other => panic!(
                "{json}: expected InvalidArgument, got {:?}",
                other.map(|v| v.len())
            ),
        }
    }
    // Validation that is not about shape (first op) comes from draw().
    let items = parse_draw_items_json(
        r#"[{"page":0,"kind":"path","ops":[["L",1,2]],"fill":[1,0,0]}]"#,
        &[],
    )
    .unwrap();
    assert!(matches!(
        open(&blank()).draw(&items, SaveOptions::default()),
        Err(EngineError::InvalidArgument(_))
    ));
}
