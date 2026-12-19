//! Timing probe for soft mask rendering (ignored; run with
//! `cargo test --release --test soft_mask_timing -- --ignored --nocapture`).

use quire_engine::Document;

const DPIS: [f32; 2] = [72.0, 150.0];

fn pdf(objects: &[String], content: &str, resources: &str) -> Vec<u8> {
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
    ];
    let first = 5;
    let content_id = first + objects.len();
    objs.push(
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << {resources} >> \
             /Contents {content_id} 0 R >>"
        )
        .into_bytes(),
    );
    objs.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    for object in objects {
        objs.push(object.clone().into_bytes());
    }
    objs.push(stream("", content).into_bytes());

    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn stream(dict: &str, data: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// The objects every page gets, numbered from 5: the mask group's shading, a mask group with a
/// small box, the same group rotated, a group spanning the page, two images, a stencil and a
/// transparency group form that draws masked objects itself.
fn shared_objects() -> Vec<String> {
    let group = |bbox: &str, matrix: &str| {
        stream(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [{bbox}] /Matrix [{matrix}] \
                 /Group << /S /Transparency /CS /DeviceGray >> /Resources << /Shading << /Sh 5 0 R >> >>"
            ),
            "/Sh sh 0.2 g 150 150 120 300 re f 1 g 300 300 m 450 320 380 500 c f",
        )
    };
    vec![
        // 5: shading
        "<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [100 100 500 700] /Function << \
         /FunctionType 2 /Domain [0 1] /C0 [0.05] /C1 [0.95] /N 1 >> /Extend [true true] >>"
            .to_owned(),
        // 6: group with a box inside the page
        group("100 100 500 700", "1 0 0 1 0 0"),
        // 7: the same group, rotated and scaled
        group("100 100 500 700", "0.6 0.5 -0.5 0.6 350 50"),
        // 8: group spanning the page
        group("0 0 612 792", "1 0 0 1 0 0"),
        // 9: 2x2 interpolated image
        stream(
            "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Interpolate true",
            "\u{7f}\u{0}\u{0}\u{0}\u{7f}\u{0}\u{0}\u{0}\u{7f}\u{7f}\u{7f}\u{0}",
        ),
        // 10: 4x3 stencil
        stream(
            "/Type /XObject /Subtype /Image /Width 4 /Height 3 /ImageMask true \
             /BitsPerComponent 1 /Interpolate true",
            "\u{50}\u{20}\u{70}",
        ),
        // 11: transparency group form drawing masked objects with masks of its own
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 200 150] /Group << /S /Transparency >> \
             /Resources << /ExtGState << /K0 20 0 R /K1 22 0 R >> >>",
            "q /K0 gs 1 0 0 rg 10 10 120 80 re f Q q /K1 gs 0 0 1 RG 12 w 0 0 m 200 150 l S Q",
        ),
    ]
}

/// The soft masks, as `ExtGState` dictionaries (objects 12 onwards), and their names.
const MASKS: &[(&str, &str)] = &[
    ("lum", "/S /Luminosity /G 6 0 R"),
    ("lum_bc", "/S /Luminosity /G 6 0 R /BC [0.7]"),
    (
        "lum_bc_tr",
        "/S /Luminosity /G 6 0 R /BC [0.25] /TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>",
    ),
    ("alpha", "/S /Alpha /G 6 0 R"),
    (
        "alpha_tr",
        "/S /Alpha /G 6 0 R /TR << /FunctionType 2 /Domain [0 1] /C0 [0.2] /C1 [0.9] /N 2.5 >>",
    ),
    ("lum_bc_rotated", "/S /Luminosity /G 7 0 R /BC [0.9]"),
    ("lum_page", "/S /Luminosity /G 8 0 R /BC [0.4]"),
];

/// Objects 12.. are the masks of [`MASKS`]; 20 and 22 are used by the form (object 11).
fn mask_objects() -> Vec<String> {
    let mut objs: Vec<String> = MASKS
        .iter()
        .map(|(_, mask)| format!("<< /Type /ExtGState /SMask << /Type /Mask {mask} >> >>"))
        .collect();
    // 19: padding, so the form's masks are 20 and 22.
    objs.push("<< >>".to_owned());
    objs.push(format!(
        "<< /Type /ExtGState /SMask << /Type /Mask {} >> >>",
        MASKS[1].1
    ));
    objs.push("<< >>".to_owned());
    objs.push(format!(
        "<< /Type /ExtGState /SMask << /Type /Mask {} >> >>",
        MASKS[2].1
    ));
    objs
}

/// The masked objects. Each is drawn with the current mask set by the caller.
const OBJECTS: &[(&str, &str)] = &[
    ("small_fill", "0.8 0.1 0.2 rg 200 300 60 40 re f"),
    ("fill_across_box_edge", "0.1 0.6 0.2 rg 60 60 120 700 re f"),
    ("fill_outside_box", "0.1 0.1 0.9 rg 520 20 80 60 re f"),
    (
        "mitered_stroke_across_edge",
        "0.2 0.2 0.6 RG 30 w 0 j 40 M 60 400 m 300 420 l 60 440 l S",
    ),
    (
        "round_stroke",
        "0.6 0.1 0.6 RG 45 w 1 J 1 j 480 650 m 560 760 l S",
    ),
    ("hairline", "0 0 0 RG 0 w 90 90 m 530 710 l S"),
    (
        "dashed_curve",
        "0.9 0.4 0 RG 9 w [15 7] 3 d 80 200 m 600 300 -50 600 500 720 c S",
    ),
    (
        "rotated_fill_and_stroke",
        "0.7 0.7 -0.7 0.7 300 120 cm 0.3 0.5 0.9 rg 0 0.4 0 RG 12 w 0 0 150 60 re B",
    ),
    (
        "skewed_eo_fill",
        "1 0.4 0.9 1 60 380 cm 0.5 0.2 0 rg 0 0 m 200 0 l 0 150 l h 30 20 m 100 20 l 30 90 l h f*",
    ),
    ("image_scaled_up", "300 0 0 220 50 80 cm /Im Do"),
    ("image_rotated_off_page", "0 260 -300 0 650 500 cm /Im Do"),
    ("stencil", "0.1 0.5 0.4 rg 160 0 30 120 380 560 cm /St Do"),
    ("clipped_shading", "90 480 300 200 re W n /Sh sh"),
    (
        "text",
        "BT /F1 60 Tf 30 450 Td 0.2 0 0.4 rg (Crop me) Tj 2 Tr 1 0 0 RG 2 w 0 -80 Td (Outline) Tj ET",
    ),
    ("nested_group", "1.5 0 0 1.5 60 120 cm /Fm Do"),
    (
        "partly_off_page",
        "0.3 0.3 0.3 rg -80 -80 200 180 re f 520 700 200 200 re f",
    ),
    ("off_page", "0 0 0 rg 700 900 50 50 re f"),
    (
        "degenerate",
        "0 0 0 rg 300 300 m 300 300 l f 1e9 1e9 1 1 re f",
    ),
];

const BACKGROUND: &str = "0.95 0.85 0.3 rg 0 0 612 792 re f 0 0.5 0.7 rg 40 40 530 300 re f \
    0.8 0 0.3 rg 300 400 m 600 450 500 780 320 700 c f";

fn resources() -> String {
    let gs: Vec<String> = (0..MASKS.len())
        .map(|i| format!("/M{i} {} 0 R", 12 + i))
        .collect();
    format!(
        "/Font << /F1 4 0 R >> /Shading << /Sh 5 0 R >> /ExtGState << {} >> \
         /XObject << /Im 9 0 R /St 10 0 R /Fm 11 0 R >>",
        gs.join(" ")
    )
}

fn objects() -> Vec<String> {
    let mut objs = shared_objects();
    objs.extend(mask_objects());
    objs
}

fn time_case(name: &str, pdf: &[u8]) {
    let doc = Document::open(pdf.to_vec(), None).expect("parse");
    for dpi in DPIS {
        let _ = doc.render(0, dpi).expect("render");
        let n: usize = std::env::var("QUIRE_SMASK_N")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(40);
        let t = std::time::Instant::now();
        for _ in 0..n {
            let _ = doc.render(0, dpi).expect("render");
        }
        let ms = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!("{name:<28} {dpi:>5} dpi {ms:8.2} ms");
    }
}

#[test]
#[ignore]
fn soft_mask_timing() {
    let objs = objects();
    let resources = resources();
    if std::env::var_os("QUIRE_SMASK_PAGEONLY").is_some() {
        let m = 1;
        let content = format!("{BACKGROUND}\nq /M{m} gs 0.1 0.3 0.8 rg 0 0 612 792 re f Q");
        time_case("pageonly", &pdf(&objs, &content, &resources));
        return;
    }
    time_case("bg_only", &pdf(&objs, BACKGROUND, &resources));
    let only = std::env::var("QUIRE_SMASK_ONLY").ok();
    for (m, (mask, _)) in MASKS.iter().enumerate() {
        if only.as_deref().is_some_and(|o| o != *mask) {
            continue;
        }
        let all: Vec<String> = OBJECTS
            .iter()
            .map(|(_, content)| format!("q /M{m} gs {content} Q"))
            .collect();
        let content = format!("{BACKGROUND}\n{}", all.join("\n"));
        time_case(mask, &pdf(&objs, &content, &resources));
    }
    for (m, (mask, _)) in MASKS.iter().enumerate() {
        if only.as_deref().is_some_and(|o| o != *mask) {
            continue;
        }
        let content = format!("{BACKGROUND}\nq /M{m} gs 0.1 0.3 0.8 rg 0 0 612 792 re f Q");
        time_case(
            &format!("{mask}/page_fill"),
            &pdf(&objs, &content, &resources),
        );
    }
    let content = format!("{BACKGROUND}\n{}", {
        let v: Vec<String> = OBJECTS.iter().map(|(_, c)| format!("q {c} Q")).collect();
        v.join("\n")
    });
    time_case("no_mask_baseline", &pdf(&objs, &content, &resources));
}

/// A masked full-page fill, rendered in a loop for a profiler:
/// `cargo test --release --test soft_mask_timing spin_page_fill -- --ignored`.
#[test]
#[ignore]
fn spin_page_fill() {
    let content = format!("{BACKGROUND}\nq /M1 gs 0.1 0.3 0.8 rg 0 0 612 792 re f Q");
    let doc = Document::open(pdf(&objects(), &content, &resources()), None).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(7);
    while std::time::Instant::now() < end {
        let _ = doc.render(0, 150.0).unwrap();
    }
}

/// Writes the synthetic soft mask PDFs to `$QUIRE_SMASK_DUMP` for external (wasm) loops.
#[test]
#[ignore]
fn dump_pdfs() {
    let dir = std::env::var("QUIRE_SMASK_DUMP").expect("QUIRE_SMASK_DUMP");
    let objs = objects();
    let res = resources();
    let page_fill = format!("{BACKGROUND}\nq /M1 gs 0.1 0.3 0.8 rg 0 0 612 792 re f Q");
    std::fs::write(format!("{dir}/page_fill.pdf"), pdf(&objs, &page_fill, &res)).unwrap();
    let all: Vec<String> = OBJECTS
        .iter()
        .map(|(_, content)| format!("q /M1 gs {content} Q"))
        .collect();
    let content = format!("{BACKGROUND}\n{}", all.join("\n"));
    std::fs::write(format!("{dir}/objects.pdf"), pdf(&objs, &content, &res)).unwrap();
    std::fs::write(format!("{dir}/bg.pdf"), pdf(&objs, BACKGROUND, &res)).unwrap();
}

#[test]
#[ignore]
fn dump_light_pdf() {
    let dir = std::env::var("QUIRE_SMASK_DUMP").expect("QUIRE_SMASK_DUMP");
    let content = format!(
        "{BACKGROUND}\nq /M1 gs 0.8 0.1 0.2 rg 200 300 60 40 re f 0.1 0.6 0.2 rg 60 60 120 300 re f Q"
    );
    std::fs::write(
        format!("{dir}/light.pdf"),
        pdf(&objects(), &content, &resources()),
    )
    .unwrap();
}

/// Alternating masked renders of different sizes on long-lived documents must give the same
/// bytes as a fresh document each time (no state leaks between renders through reused buffers).
#[test]
fn alternating_masked_renders_match_fresh_documents() {
    let objs = objects();
    let res = resources();
    let full = format!("{BACKGROUND}\nq /M1 gs 0.1 0.3 0.8 rg 0 0 612 792 re f Q");
    let small = format!("{BACKGROUND}\nq /M2 gs 0.8 0.1 0.2 rg 200 300 60 40 re f Q");
    let pdfs = [pdf(&objs, &full, &res), pdf(&objs, &small, &res)];
    let long: Vec<Document> = pdfs
        .iter()
        .map(|p| Document::open(p.clone(), None).unwrap())
        .collect();
    for round in 0..3 {
        for (i, dpi) in [(0, 150.0), (1, 36.0), (0, 72.0), (1, 150.0), (0, 36.0)] {
            let fresh = Document::open(pdfs[i].clone(), None).unwrap();
            let want = fresh.render(0, dpi).unwrap().rgba;
            let got = long[i].render(0, dpi).unwrap().rgba;
            assert!(want == got, "round {round} pdf {i} dpi {dpi} differs");
        }
    }
}
