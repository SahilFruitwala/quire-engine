//! Soft masks are computed only for the pixels the masked draw can touch (see `vendor/README.md`).
//!
//! Every masked object below is drawn alone on a busy page, through each of several soft masks,
//! and the output must be byte for byte what it was before masks were cropped to the draw. The
//! objects reach across the edge of the mask group's bounding box (where a luminosity mask with a
//! `/BC` backdrop is not zero), use wide mitered strokes, hairlines, rotated and skewed transforms,
//! interpolated images (which are padded beyond their rectangle), stencil masks, clipped shadings,
//! text, nested transparency groups and draws partly or entirely off the page. A second set of
//! pages draws many objects through one shared mask, so that a mask cropped to one draw is reused
//! for draws inside its window and replaced by the full mask for a draw outside of it.
//!
//! The expected values are 64-bit FNV-1a hashes of the RGBA output at 72 and 150 dpi, recorded
//! from the engine before the crop existed. To print them (only when output is meant to change),
//! run `QUIRE_SMASK_CROP_PRINT=1 cargo test --test soft_mask_crop -- --nocapture`.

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

fn render_hash(pdf: &[u8]) -> u64 {
    let doc = Document::open(pdf.to_vec(), None).expect("test pdf parses");
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for dpi in DPIS {
        let page = doc.render(0, dpi).expect("render");
        for &byte in page.rgba.iter().chain(&page.width.to_le_bytes()) {
            h ^= u64::from(byte);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn objects() -> Vec<String> {
    let mut objs = shared_objects();
    objs.extend(mask_objects());
    objs
}

/// `(mask, object, hash)` for each object drawn alone through mask `m`, then `(mask, "all", hash)`
/// for every object on one page through that one mask.
fn outputs(m: usize) -> Vec<(&'static str, &'static str, u64)> {
    let objs = objects();
    let resources = resources();
    let mask = MASKS[m].0;
    let mut out = Vec::new();
    for (object, content) in OBJECTS {
        let content = format!("{BACKGROUND}\nq /M{m} gs {content} Q");
        out.push((
            mask,
            *object,
            render_hash(&pdf(&objs, &content, &resources)),
        ));
    }
    let all: Vec<String> = OBJECTS
        .iter()
        .map(|(_, content)| format!("q /M{m} gs {content} Q"))
        .collect();
    let content = format!("{BACKGROUND}\n{}", all.join("\n"));
    out.push((mask, "all", render_hash(&pdf(&objs, &content, &resources))));
    out
}

fn check_mask(m: usize) {
    let outputs = outputs(m);
    if std::env::var_os("QUIRE_SMASK_CROP_PRINT").is_some() {
        for (mask, object, hash) in &outputs {
            println!("    (\"{mask}\", \"{object}\", 0x{hash:016x}),");
        }
        return;
    }
    let mismatches: Vec<String> = outputs
        .iter()
        .filter(|(mask, object, hash)| !EXPECTED.contains(&(*mask, *object, *hash)))
        .map(|(mask, object, hash)| format!("{mask} / {object}: 0x{hash:016x}"))
        .collect();
    assert!(
        mismatches.is_empty(),
        "output changed:\n{}",
        mismatches.join("\n")
    );
}

/// One test per mask, so they run in parallel (debug builds also render every mask in full).
macro_rules! mask_tests {
    ($($name:ident = $m:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                check_mask($m);
            }
        )*

        #[test]
        fn every_mask_has_a_test_and_recorded_output() {
            let tested = [$($m),*];
            assert_eq!(tested.len(), MASKS.len());
            assert_eq!(EXPECTED.len(), MASKS.len() * (OBJECTS.len() + 1));
        }
    };
}

mask_tests!(
    lum = 0,
    lum_bc = 1,
    lum_bc_tr = 2,
    alpha = 3,
    alpha_tr = 4,
    lum_bc_rotated = 5,
    lum_page = 6,
);

#[test]
fn masks_are_not_vacuous() {
    // The mask must change what the objects look like, or the test above proves nothing.
    let objs = objects();
    let resources = resources();
    let unmasked: Vec<String> = OBJECTS
        .iter()
        .map(|(_, content)| format!("q {content} Q"))
        .collect();
    let unmasked = render_hash(&pdf(
        &objs,
        &format!("{BACKGROUND}\n{}", unmasked.join("\n")),
        &resources,
    ));
    for (mask, _) in MASKS {
        let all = EXPECTED
            .iter()
            .find(|e| e.0 == *mask && e.1 == "all")
            .expect("recorded");
        assert_ne!(all.2, unmasked, "{mask} does not change the output");
    }
}

/// `(mask, object, fnv1a(rgba at 72 dpi, width, rgba at 150 dpi, width))`, recorded before the crop.
const EXPECTED: &[(&str, &str, u64)] = &[
    ("lum", "small_fill", 0xe03037408cd46197),
    ("lum", "fill_across_box_edge", 0x7f598c99718b4882),
    ("lum", "fill_outside_box", 0xbff7adfb5df0fb43),
    ("lum", "mitered_stroke_across_edge", 0x328d4dae9ffdeb7a),
    ("lum", "round_stroke", 0xfc61e79a0014cfba),
    ("lum", "hairline", 0x1311e463576c5051),
    ("lum", "dashed_curve", 0x1ae08ba61a37c2aa),
    ("lum", "rotated_fill_and_stroke", 0x0e7384c497c7539d),
    ("lum", "skewed_eo_fill", 0x224dfd9f68468134),
    ("lum", "image_scaled_up", 0x9a30c65b11341a20),
    ("lum", "image_rotated_off_page", 0xba3f0797035838c3),
    ("lum", "stencil", 0x92d9f72fba7ef3c6),
    ("lum", "clipped_shading", 0x4db136650b25b192),
    ("lum", "text", 0x8cf87565c22d5be8),
    ("lum", "nested_group", 0x418883244c8f1a7a),
    ("lum", "partly_off_page", 0x07debc743d5bba12),
    ("lum", "off_page", 0xbff7adfb5df0fb43),
    ("lum", "degenerate", 0xbff7adfb5df0fb43),
    ("lum", "all", 0x009e92558d71c4e6),
    ("lum_bc", "small_fill", 0xe03037408cd46197),
    ("lum_bc", "fill_across_box_edge", 0x43417a68e828ec33),
    ("lum_bc", "fill_outside_box", 0x39bb92c7c077d8bd),
    ("lum_bc", "mitered_stroke_across_edge", 0x8d0f373047a27f60),
    ("lum_bc", "round_stroke", 0xf7c5d32ca4a789a3),
    ("lum_bc", "hairline", 0x568078f85ecaf5b4),
    ("lum_bc", "dashed_curve", 0x46795998a8c7a0a4),
    ("lum_bc", "rotated_fill_and_stroke", 0x0e7384c497c7539d),
    ("lum_bc", "skewed_eo_fill", 0x3dc5be097b2fd00e),
    ("lum_bc", "image_scaled_up", 0xfb1a575496ea1368),
    ("lum_bc", "image_rotated_off_page", 0xf6af1cd4207e2921),
    ("lum_bc", "stencil", 0x167db9cd6df1642f),
    ("lum_bc", "clipped_shading", 0x54e83d9b2b8a25ce),
    ("lum_bc", "text", 0xa7c37a282663a11a),
    ("lum_bc", "nested_group", 0x9c46ffe2c4e5ac49),
    ("lum_bc", "partly_off_page", 0x577aea23217faff1),
    ("lum_bc", "off_page", 0xbff7adfb5df0fb43),
    ("lum_bc", "degenerate", 0xbff7adfb5df0fb43),
    ("lum_bc", "all", 0x41bdf6fab1d10732),
    ("lum_bc_tr", "small_fill", 0xc8d92917b5e6aaa2),
    ("lum_bc_tr", "fill_across_box_edge", 0xa77fe58cfd18bc6b),
    ("lum_bc_tr", "fill_outside_box", 0x4e2778c8b4989eb9),
    (
        "lum_bc_tr",
        "mitered_stroke_across_edge",
        0xfef1ac014f9fab6e,
    ),
    ("lum_bc_tr", "round_stroke", 0xac51d5d055f41d36),
    ("lum_bc_tr", "hairline", 0x3e61dc9d0ab5f73e),
    ("lum_bc_tr", "dashed_curve", 0x9fc69218600cb8b2),
    ("lum_bc_tr", "rotated_fill_and_stroke", 0x7c925fd03ecd3d5a),
    ("lum_bc_tr", "skewed_eo_fill", 0x08aa607b8a925d54),
    ("lum_bc_tr", "image_scaled_up", 0x8d9b37bb0d85bce7),
    ("lum_bc_tr", "image_rotated_off_page", 0x7f09b080667e61f4),
    ("lum_bc_tr", "stencil", 0x05a7a00af63e4efd),
    ("lum_bc_tr", "clipped_shading", 0xbdd2ac024cee7f47),
    ("lum_bc_tr", "text", 0xeba2405daaab047b),
    ("lum_bc_tr", "nested_group", 0x372280a8ac5ef3e6),
    ("lum_bc_tr", "partly_off_page", 0x0b619dd7230ef242),
    ("lum_bc_tr", "off_page", 0xbff7adfb5df0fb43),
    ("lum_bc_tr", "degenerate", 0xbff7adfb5df0fb43),
    ("lum_bc_tr", "all", 0x624aa79785323496),
    ("alpha", "small_fill", 0x8d906977968f7aba),
    ("alpha", "fill_across_box_edge", 0xe04db6251f5d44d8),
    ("alpha", "fill_outside_box", 0xbff7adfb5df0fb43),
    ("alpha", "mitered_stroke_across_edge", 0xfd6f5eb1eb021796),
    ("alpha", "round_stroke", 0x08af53dc1e49e946),
    ("alpha", "hairline", 0x853bfd6b57530bde),
    ("alpha", "dashed_curve", 0x2167f0845e3cddd6),
    ("alpha", "rotated_fill_and_stroke", 0x26619e8a593bb141),
    ("alpha", "skewed_eo_fill", 0xbade2ca28beaddd4),
    ("alpha", "image_scaled_up", 0xdf81d1f44eb73e85),
    ("alpha", "image_rotated_off_page", 0xe97a67254d418c60),
    ("alpha", "stencil", 0xc56f5aeea85b1e08),
    ("alpha", "clipped_shading", 0xb747a00c747df3d1),
    ("alpha", "text", 0x01951580859f1488),
    ("alpha", "nested_group", 0x49e3cad91d348bf1),
    ("alpha", "partly_off_page", 0x80c2b9933c45099e),
    ("alpha", "off_page", 0xbff7adfb5df0fb43),
    ("alpha", "degenerate", 0xbff7adfb5df0fb43),
    ("alpha", "all", 0x0d5990cf0fd616a9),
    ("alpha_tr", "small_fill", 0x527cd15e00b86c1a),
    ("alpha_tr", "fill_across_box_edge", 0xdecfcc34c6e5fa5b),
    ("alpha_tr", "fill_outside_box", 0x989cb311fe094ba1),
    ("alpha_tr", "mitered_stroke_across_edge", 0x65b43eed32338ae7),
    ("alpha_tr", "round_stroke", 0x6ff2e8a0758d67e5),
    ("alpha_tr", "hairline", 0x86fd70b277460d8b),
    ("alpha_tr", "dashed_curve", 0xec3314d03ec5ddf7),
    ("alpha_tr", "rotated_fill_and_stroke", 0x6e60088a5ff28509),
    ("alpha_tr", "skewed_eo_fill", 0xef276874344a7766),
    ("alpha_tr", "image_scaled_up", 0xc603bf7f0d5c546a),
    ("alpha_tr", "image_rotated_off_page", 0x84656a69a444401c),
    ("alpha_tr", "stencil", 0x7664d78aedf5ff1e),
    ("alpha_tr", "clipped_shading", 0xb4c1209d47e5c9be),
    ("alpha_tr", "text", 0xdbed0693b2a7967a),
    ("alpha_tr", "nested_group", 0x2f0d2005e375cb0f),
    ("alpha_tr", "partly_off_page", 0xd00fb894788fd23e),
    ("alpha_tr", "off_page", 0xbff7adfb5df0fb43),
    ("alpha_tr", "degenerate", 0xbff7adfb5df0fb43),
    ("alpha_tr", "all", 0x11af5fd93b5dfa7d),
    ("lum_bc_rotated", "small_fill", 0x71ea538c55a89a05),
    ("lum_bc_rotated", "fill_across_box_edge", 0xe0b6d44c94e996ac),
    ("lum_bc_rotated", "fill_outside_box", 0x2b86062a1277bbc8),
    (
        "lum_bc_rotated",
        "mitered_stroke_across_edge",
        0xf0fbf34675281795,
    ),
    ("lum_bc_rotated", "round_stroke", 0xe8138d5e636a7068),
    ("lum_bc_rotated", "hairline", 0x460426100604cfbc),
    ("lum_bc_rotated", "dashed_curve", 0x40a06128ff8c537b),
    (
        "lum_bc_rotated",
        "rotated_fill_and_stroke",
        0x4a081d9c94bc873a,
    ),
    ("lum_bc_rotated", "skewed_eo_fill", 0xa7ffb308dd5f72fc),
    ("lum_bc_rotated", "image_scaled_up", 0x8396576aa07cd148),
    (
        "lum_bc_rotated",
        "image_rotated_off_page",
        0x8dd564b9c96c4bc7,
    ),
    ("lum_bc_rotated", "stencil", 0x5a2db7da300cdf1d),
    ("lum_bc_rotated", "clipped_shading", 0xb3fb70fd5a9f479e),
    ("lum_bc_rotated", "text", 0x2e2f9947ca133aa4),
    ("lum_bc_rotated", "nested_group", 0x07f8e3c8ec155ad3),
    ("lum_bc_rotated", "partly_off_page", 0x80efed369b7765bb),
    ("lum_bc_rotated", "off_page", 0xbff7adfb5df0fb43),
    ("lum_bc_rotated", "degenerate", 0xbff7adfb5df0fb43),
    ("lum_bc_rotated", "all", 0xeaa8a875ff405cbf),
    ("lum_page", "small_fill", 0xe03037408cd46197),
    ("lum_page", "fill_across_box_edge", 0xa50677098ddcf277),
    ("lum_page", "fill_outside_box", 0x0f487ff63fe6b273),
    ("lum_page", "mitered_stroke_across_edge", 0x52c6cb18ff9101bc),
    ("lum_page", "round_stroke", 0x3daf6bc69c20ce7a),
    ("lum_page", "hairline", 0xa74d952a8a25c997),
    ("lum_page", "dashed_curve", 0xc86ea6d834bf3409),
    ("lum_page", "rotated_fill_and_stroke", 0x0e7384c497c7539d),
    ("lum_page", "skewed_eo_fill", 0x0b18fa4add8babc9),
    ("lum_page", "image_scaled_up", 0x25c9f10f47762e0f),
    ("lum_page", "image_rotated_off_page", 0x4209d9edc366d170),
    ("lum_page", "stencil", 0x575727e898303d68),
    ("lum_page", "clipped_shading", 0x89074698197dd406),
    ("lum_page", "text", 0x594ba4f06a6b21f1),
    ("lum_page", "nested_group", 0xc7922b27a69905eb),
    ("lum_page", "partly_off_page", 0x02c4d0384424993f),
    ("lum_page", "off_page", 0xbff7adfb5df0fb43),
    ("lum_page", "degenerate", 0xbff7adfb5df0fb43),
    ("lum_page", "all", 0x0851235443475e9a),
];
