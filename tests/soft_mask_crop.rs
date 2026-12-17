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
//! from the engine before the crop existed, and re-pinned once after the page-size fix (150 dpi
//! pages gained the row float error had dropped), when cropped output was checked equal to
//! uncropped output for every case. To print them (only when output is meant to change),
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
    ("lum", "small_fill", 0x9d2d040097daccfe),
    ("lum", "fill_across_box_edge", 0x57eea9025713806f),
    ("lum", "fill_outside_box", 0x9dfce1fa8efce5ca),
    ("lum", "mitered_stroke_across_edge", 0xe3110f1833d33417),
    ("lum", "round_stroke", 0xe59690c4f7c4eb57),
    ("lum", "hairline", 0xd3e39d90fd902d28),
    ("lum", "dashed_curve", 0x4a0d75d13ad205a7),
    ("lum", "rotated_fill_and_stroke", 0xec1a2e20d6a73874),
    ("lum", "skewed_eo_fill", 0x851467bf38d69841),
    ("lum", "image_scaled_up", 0xfd5818634302178d),
    ("lum", "image_rotated_off_page", 0xbb6459ae1ddd664a),
    ("lum", "stencil", 0x0a0fdd8b3f9b6e93),
    ("lum", "clipped_shading", 0x56728ba24eb1ab5f),
    ("lum", "text", 0x7608e3bf69437665),
    ("lum", "nested_group", 0x9b4b76ba656d3317),
    ("lum", "partly_off_page", 0x4fa7dbd21be506df),
    ("lum", "off_page", 0x9dfce1fa8efce5ca),
    ("lum", "degenerate", 0x9dfce1fa8efce5ca),
    ("lum", "all", 0xf78370344e536fb3),
    ("lum_bc", "small_fill", 0x9d2d040097daccfe),
    ("lum_bc", "fill_across_box_edge", 0x34524daa584417da),
    ("lum_bc", "fill_outside_box", 0x83a26ee8d0bd3094),
    ("lum_bc", "mitered_stroke_across_edge", 0xb9dbc1e02c654bcd),
    ("lum_bc", "round_stroke", 0x1258f946f547e7aa),
    ("lum_bc", "hairline", 0x9a555ba7fd7379c1),
    ("lum_bc", "dashed_curve", 0xf49782463b398011),
    ("lum_bc", "rotated_fill_and_stroke", 0xec1a2e20d6a73874),
    ("lum_bc", "skewed_eo_fill", 0x3e0bfe14d11e3a8b),
    ("lum_bc", "image_scaled_up", 0x2943185f14d4d0e5),
    ("lum_bc", "image_rotated_off_page", 0x4ef4dc37f83bdb18),
    ("lum_bc", "stencil", 0xb80bdd0a5b6553a6),
    ("lum_bc", "clipped_shading", 0x4c6d596c1f43fc4b),
    ("lum_bc", "text", 0xb1d9601ed5ca73b7),
    ("lum_bc", "nested_group", 0x9c0cfd378ad4c030),
    ("lum_bc", "partly_off_page", 0x16a8d0f01afbac04),
    ("lum_bc", "off_page", 0x9dfce1fa8efce5ca),
    ("lum_bc", "degenerate", 0x9dfce1fa8efce5ca),
    ("lum_bc", "all", 0x61162750fc0aa2eb),
    ("lum_bc_tr", "small_fill", 0x1811b2cf3ec5718f),
    ("lum_bc_tr", "fill_across_box_edge", 0x6ef8584d081f1ee2),
    ("lum_bc_tr", "fill_outside_box", 0x3336d5d0b332b280),
    (
        "lum_bc_tr",
        "mitered_stroke_across_edge",
        0xfc27d3926f74206b,
    ),
    ("lum_bc_tr", "round_stroke", 0xa4e5be3ef2067b63),
    ("lum_bc_tr", "hairline", 0xcff7396692d5169b),
    ("lum_bc_tr", "dashed_curve", 0xfce54e492a02957f),
    ("lum_bc_tr", "rotated_fill_and_stroke", 0x646dfff28713eff7),
    ("lum_bc_tr", "skewed_eo_fill", 0xff3eeab6803a30e1),
    ("lum_bc_tr", "image_scaled_up", 0x508034608ed1a4ee),
    ("lum_bc_tr", "image_rotated_off_page", 0x4f0ff9bcbc583501),
    ("lum_bc_tr", "stencil", 0xc25e80fde51b1bd4),
    ("lum_bc_tr", "clipped_shading", 0xa8dee9d91fb0664e),
    ("lum_bc_tr", "text", 0xd9608e9406c84652),
    ("lum_bc_tr", "nested_group", 0x043de1cea3896eb3),
    ("lum_bc_tr", "partly_off_page", 0xda4b1768275919ef),
    ("lum_bc_tr", "off_page", 0x9dfce1fa8efce5ca),
    ("lum_bc_tr", "degenerate", 0x9dfce1fa8efce5ca),
    ("lum_bc_tr", "all", 0x3c6db6eb44092a43),
    ("alpha", "small_fill", 0xe092bcedba4fa657),
    ("alpha", "fill_across_box_edge", 0x4ce5e8e5020f5635),
    ("alpha", "fill_outside_box", 0x9dfce1fa8efce5ca),
    ("alpha", "mitered_stroke_across_edge", 0x20fa31a36f4dbf43),
    ("alpha", "round_stroke", 0xc4eb0eb4e1b91b13),
    ("alpha", "hairline", 0xb00cbe6fa6c6973b),
    ("alpha", "dashed_curve", 0xa290b194ec23bf83),
    ("alpha", "rotated_fill_and_stroke", 0x9b8c4993fbadb738),
    ("alpha", "skewed_eo_fill", 0xfcc331d2d8724c61),
    ("alpha", "image_scaled_up", 0xf56ae939d319546c),
    ("alpha", "image_rotated_off_page", 0x513b12bb6546c8cd),
    ("alpha", "stencil", 0x15a50658b8c46785),
    ("alpha", "clipped_shading", 0x3ddc80a1c488c1a8),
    ("alpha", "text", 0xb5130feb2520b705),
    ("alpha", "nested_group", 0xcd52c4d2506e8bc8),
    ("alpha", "partly_off_page", 0xe8e199dcf74aa6fb),
    ("alpha", "off_page", 0x9dfce1fa8efce5ca),
    ("alpha", "degenerate", 0x9dfce1fa8efce5ca),
    ("alpha", "all", 0x3bdad8e01270ea90),
    ("alpha_tr", "small_fill", 0x276ce0c75b154eb7),
    ("alpha_tr", "fill_across_box_edge", 0x4ab76e12be3a91b2),
    ("alpha_tr", "fill_outside_box", 0x813385645e483a98),
    ("alpha_tr", "mitered_stroke_across_edge", 0x3082e1e29cb612ee),
    ("alpha_tr", "round_stroke", 0xef0803c40f318c4c),
    ("alpha_tr", "hairline", 0x2c203a6e51faf982),
    ("alpha_tr", "dashed_curve", 0x6e23bcd3d2f22bde),
    ("alpha_tr", "rotated_fill_and_stroke", 0x31b617356cc2a6f0),
    ("alpha_tr", "skewed_eo_fill", 0x77d16d22a5024333),
    ("alpha_tr", "image_scaled_up", 0x6af05278acbf7b67),
    ("alpha_tr", "image_rotated_off_page", 0xb4f7bc5321a0bbb9),
    ("alpha_tr", "stencil", 0x017ea55071474f7b),
    ("alpha_tr", "clipped_shading", 0x007c4dd4eb5a861b),
    ("alpha_tr", "text", 0xd885a0e98b5cef17),
    ("alpha_tr", "nested_group", 0xcf993c3bdd0bdd86),
    ("alpha_tr", "partly_off_page", 0x24dcb72e4317554f),
    ("alpha_tr", "off_page", 0x9dfce1fa8efce5ca),
    ("alpha_tr", "degenerate", 0x9dfce1fa8efce5ca),
    ("alpha_tr", "all", 0x0e06f3e75aa96260),
    ("lum_bc_rotated", "small_fill", 0xbe2b504093580eec),
    ("lum_bc_rotated", "fill_across_box_edge", 0xda46cd5209c43da9),
    ("lum_bc_rotated", "fill_outside_box", 0x7689f71c34ec8e45),
    (
        "lum_bc_rotated",
        "mitered_stroke_across_edge",
        0xad6ad34eb3f7099c,
    ),
    ("lum_bc_rotated", "round_stroke", 0x4e6d8ff34dd69de5),
    ("lum_bc_rotated", "hairline", 0x4dc96da5168b36d9),
    ("lum_bc_rotated", "dashed_curve", 0x0a51bfd655b86552),
    (
        "lum_bc_rotated",
        "rotated_fill_and_stroke",
        0xaadc39e591c9d9d7,
    ),
    ("lum_bc_rotated", "skewed_eo_fill", 0x808865d08dde6419),
    ("lum_bc_rotated", "image_scaled_up", 0x47872da6bf1d4cc5),
    (
        "lum_bc_rotated",
        "image_rotated_off_page",
        0x54b70effa38477ce,
    ),
    ("lum_bc_rotated", "stencil", 0x71d4d671da0880f4),
    ("lum_bc_rotated", "clipped_shading", 0x9ed9452bb43084fb),
    ("lum_bc_rotated", "text", 0x51e0011aed91fa11),
    ("lum_bc_rotated", "nested_group", 0x7e50cb36198b3cfa),
    ("lum_bc_rotated", "partly_off_page", 0xf128064a4ac5f676),
    ("lum_bc_rotated", "off_page", 0x9dfce1fa8efce5ca),
    ("lum_bc_rotated", "degenerate", 0x9dfce1fa8efce5ca),
    ("lum_bc_rotated", "all", 0xc8fb342f09d80caa),
    ("lum_page", "small_fill", 0x9d2d040097daccfe),
    ("lum_page", "fill_across_box_edge", 0x111b17d6472c755e),
    ("lum_page", "fill_outside_box", 0x71e419363566861a),
    ("lum_page", "mitered_stroke_across_edge", 0xdd36b7a4b1c0c8d9),
    ("lum_page", "round_stroke", 0x216f048ebe10a717),
    ("lum_page", "hairline", 0x12ff590aefefb4fe),
    ("lum_page", "dashed_curve", 0x40f94416f9c025f0),
    ("lum_page", "rotated_fill_and_stroke", 0xec1a2e20d6a73874),
    ("lum_page", "skewed_eo_fill", 0xf1f9ffd92fdce6b0),
    ("lum_page", "image_scaled_up", 0x8be3bdd350aed086),
    ("lum_page", "image_rotated_off_page", 0x8bf75e609eb390bd),
    ("lum_page", "stencil", 0x730ca2351122dae5),
    ("lum_page", "clipped_shading", 0x3dcb8a47a9227fd3),
    ("lum_page", "text", 0xd0b00c68fe0141c8),
    ("lum_page", "nested_group", 0xdf3678d8f9ee8f62),
    ("lum_page", "partly_off_page", 0x3a04357f65a421ea),
    ("lum_page", "off_page", 0x9dfce1fa8efce5ca),
    ("lum_page", "degenerate", 0x9dfce1fa8efce5ca),
    ("lum_page", "all", 0x7a065917aa2adab3),
];
