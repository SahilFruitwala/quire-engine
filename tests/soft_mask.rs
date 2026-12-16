//! Soft-mask rendering regression tests.
//!
//! Soft masks (luminosity and alpha, with and without `/BC`, `/TR`, nesting, rotation and a mask
//! group much smaller than the page) must render byte for byte as they did before the mask code
//! learned to work on the mask's bounding box only. The expected values are 64-bit FNV-1a hashes
//! of the RGBA output, recorded from the unmodified hayro 0.10 / vello 0.4 code paths before the
//! `vendor/` patches existed.
//!
//! To record a new reference (only when output is meant to change), run
//! `QUIRE_SMASK_PRINT=1 cargo test --test soft_mask -- --nocapture` and paste the printed rows.
//! `QUIRE_SMASK_DUMP=<dir>` additionally writes every test PDF to `<dir>`.

use quire_engine::Document;

const DPIS: [f32; 3] = [72.0, 100.0, 150.0];

struct Builder {
    objs: Vec<Vec<u8>>,
}

impl Builder {
    fn new() -> Self {
        Self { objs: Vec::new() }
    }

    fn add(&mut self, dict: &str) -> usize {
        self.objs.push(format!("<< {dict} >>").into_bytes());
        self.objs.len()
    }

    fn stream(&mut self, dict: &str, data: &str) -> usize {
        let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data.as_bytes());
        body.extend_from_slice(b"\nendstream");
        self.objs.push(body);
        self.objs.len()
    }

    fn finish(self, root: usize) -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in self.objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
        );
        for off in &offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }
}

/// What lies under the mask: a busy opaque background so a wrong mask value shows up anywhere.
const BACKGROUND: &str = "0.9 0.9 0.2 rg 0 0 612 792 re f\n\
    0 0.4 0.8 rg 50 50 500 300 re f\n\
    0.8 0 0.3 rg 300 20 m 600 100 500 400 320 380 c f\n\
    BT /F1 48 Tf 1 0 0 1 60 600 Tm 0.1 0.1 0.5 rg (Soft mask test) Tj ET\n\
    0 0.6 0 RG 6 w 30 700 m 580 740 l S\n";

/// Mask group content with hard edges, curves and several gray levels.
const LUMINOSITY_SHAPES: &str = "0.15 g 120 120 150 150 re f\n\
    0.55 g 220 220 200 200 re f\n\
    1 g 300 300 m 450 300 450 450 300 450 c h f\n\
    0.8 g 140 480 m 400 580 l 380 520 l f\n\
    0.3 0.9 0.4 rg 380 120 90 40 re f\n";

/// What is painted through the mask.
const PAINT_THROUGH: &str =
    "0.9 0.1 0.1 rg -400 -400 1400 1400 re f\n0 0 0 rg BT /F1 90 Tf 40 420 Td (Masked) Tj ET\n";

struct Case {
    name: &'static str,
    pdf: Vec<u8>,
}

/// One page, 612 x 792, with the shared resources. `extra_objs` is called with the builder so a
/// case can add its own objects, and returns `(ExtGState entries, XObject entries, content)`.
fn page(build: impl FnOnce(&mut Builder) -> (String, String, String)) -> Vec<u8> {
    let mut b = Builder::new();
    b.add("/Type /Catalog /Pages 2 0 R");
    b.add("/Type /Pages /Kids [3 0 R] /Count 1");
    // Object 3 is patched below once the content and resources are known.
    b.add("");
    b.add("/Type /Font /Subtype /Type1 /BaseFont /Helvetica");
    let (gs, xobjects, content) = build(&mut b);
    let content_id = b.stream("", &content);
    b.objs[2] = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> \
         /ExtGState << {gs} >> /XObject << {xobjects} >> >> /Contents {content_id} 0 R >>"
    )
    .into_bytes();
    b.finish(1)
}

/// A soft-mask group form XObject: `bbox`, color space, matrix, content, extra resources.
fn mask_group(
    b: &mut Builder,
    bbox: &str,
    cs: &str,
    matrix: &str,
    resources: &str,
    content: &str,
) -> usize {
    b.stream(
        &format!(
            "/Type /XObject /Subtype /Form /BBox {bbox} /Matrix {matrix} \
             /Group << /S /Transparency /CS /{cs} >> /Resources << {resources} >>"
        ),
        content,
    )
}

const IDENTITY: &str = "[1 0 0 1 0 0]";
const TR_INVERT: &str = "/TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>";
const TR_CURVE: &str = "/TR << /FunctionType 2 /Domain [0 1] /C0 [0.1] /C1 [1] /N 2.2 >>";

fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    let mut add = |name, pdf| out.push(Case { name, pdf });

    // Plain luminosity mask, mask group clipped to a box well inside the page.
    add(
        "lum_basic",
        page(|b| {
            let g = mask_group(
                b,
                "[100 100 500 600]",
                "DeviceGray",
                IDENTITY,
                "",
                LUMINOSITY_SHAPES,
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {g} 0 R >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // Small, rotated mask with fractional coordinates: the device bounding box is much larger
    // than the mask group's area.
    add(
        "lum_small_rotated",
        page(|b| {
            let g = mask_group(
                b,
                "[10.3 20.7 160.6 150.2]",
                "DeviceGray",
                IDENTITY,
                "",
                "0.2 g 10 20 80 60 re f 0.9 g 60 60 100 90 re f 0.5 g 30 30 m 100 140 160 40 60 100 c f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {g} 0 R >> >>"
                ),
                String::new(),
                format!(
                    "{BACKGROUND}q 1.8 1.3 -1.1 1.6 220.4 140.7 cm /SM gs 1 0.5 0 rg -500 -500 2000 2000 re f Q\n"
                ),
            )
        }),
    );

    // Transfer function that inverts the mask: everything outside the mask group becomes opaque.
    add(
        "lum_tr_invert",
        page(|b| {
            let g = mask_group(
                b,
                "[100 100 500 600]",
                "DeviceGray",
                IDENTITY,
                "",
                LUMINOSITY_SHAPES,
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {g} 0 R {TR_INVERT} >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // Non-linear transfer function with a small, translated mask group (matrix on the form).
    add(
        "lum_tr_curve_matrix",
        page(|b| {
            let g = mask_group(
                b,
                "[0 0 220 180]",
                "DeviceGray",
                "[1.2 0.2 -0.1 1.1 150 200]",
                "",
                "0.1 g 0 0 100 100 re f 0.7 g 80 40 140 140 re f 1 g 120 100 m 220 100 180 180 120 160 c f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {g} 0 R {TR_CURVE} >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // White backdrop colour: outside the mask group the luminosity is 1, not 0.
    add(
        "lum_bc_white",
        page(|b| {
            let g = mask_group(
                b,
                "[150 150 400 420]",
                "DeviceGray",
                IDENTITY,
                "",
                LUMINOSITY_SHAPES,
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /BC [1] /G {g} 0 R >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // Colored backdrop in an RGB group plus a transfer function.
    add(
        "lum_bc_rgb_tr",
        page(|b| {
            let g = mask_group(
                b,
                "[60 60 330 300]",
                "DeviceRGB",
                IDENTITY,
                "",
                "1 0 0 rg 80 80 120 120 re f 0 1 0 rg 160 140 120 120 re f 0 0 1 rg 100 200 100 80 re f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /BC [0.2 0.6 0.9] /G {g} 0 R {TR_INVERT} >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // Alpha mask with partially transparent shapes in the group.
    add(
        "alpha_basic",
        page(|b| {
            let g = mask_group(
                b,
                "[100 100 500 600]",
                "DeviceRGB",
                IDENTITY,
                "/ExtGState << /H << /ca 0.4 >> /Q << /ca 0.75 >> >>",
                "0 g 120 120 200 200 re f /H gs 1 0 0 rg 250 250 200 200 re f /Q gs 0 0 1 rg 300 150 m 450 200 450 400 380 450 c f\n",
            );
            (
                format!("/SM << /Type /ExtGState /SMask << /Type /Mask /S /Alpha /G {g} 0 R >> >>"),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // Alpha mask with a transfer function and a small mask group.
    add(
        "alpha_tr_small",
        page(|b| {
            let g = mask_group(
                b,
                "[300 300 460 400]",
                "DeviceRGB",
                IDENTITY,
                "/ExtGState << /H << /ca 0.5 >> >>",
                "/H gs 0 g 310 310 120 70 re f 1 g 400 350 m 460 350 440 400 400 390 c f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Alpha /G {g} 0 R {TR_CURVE} >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // Nested: the mask group itself draws through another soft mask and a transparency group.
    add(
        "nested",
        page(|b| {
            let inner = mask_group(
                b,
                "[200 200 420 400]",
                "DeviceGray",
                IDENTITY,
                "",
                "0.4 g 200 200 100 100 re f 1 g 280 280 140 120 re f\n",
            );
            let form = b.stream(
                "/Type /XObject /Subtype /Form /BBox [100 100 520 560] /Group << /S /Transparency /I true >> /Resources << /ExtGState << /H << /ca 0.6 >> >> >>",
                "/H gs 0.7 g 150 150 300 300 re f 1 g 330 330 140 140 re f\n",
            );
            let outer = mask_group(
                b,
                "[100 100 520 560]",
                "DeviceGray",
                IDENTITY,
                &format!(
                    "/ExtGState << /IN << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {inner} 0 R >> >> >> /XObject << /Fm {form} 0 R >>"
                ),
                "/IN gs /Fm Do\n0.6 g 440 120 60 60 re f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {outer} 0 R >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // A transparency-group form drawn under a soft mask (the push_transparency_group path), and
    // an image drawn under a soft mask.
    add(
        "group_and_image",
        page(|b| {
            let g = mask_group(
                b,
                "[100 100 500 600]",
                "DeviceGray",
                IDENTITY,
                "",
                LUMINOSITY_SHAPES,
            );
            let form = b.stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Group << /S /Transparency >>",
                "0.1 0.7 0.2 rg 60 60 400 400 re f 0.9 0.2 0.6 rg 200 200 300 300 re f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {g} 0 R >> >>"
                ),
                format!("/Fm {form} 0 R"),
                format!(
                    "{BACKGROUND}q /SM gs /Fm Do Q\n\
                     q /SM gs 300 0 0 300 150 250 cm BI /W 2 /H 2 /CS /RGB /BPC 8 /F /AHx ID ff0000 00ff00 0000ff ffff00> EI Q\n"
                ),
            )
        }),
    );

    // Mask group partly off the page (negative coordinates).
    add(
        "bbox_partly_off_page",
        page(|b| {
            let g = mask_group(
                b,
                "[-200 -200 260 240]",
                "DeviceGray",
                IDENTITY,
                "",
                "0.3 g -200 -200 300 300 re f 0.9 g 20 20 200 150 re f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /BC [0.8] /G {g} 0 R >> >>"
                ),
                String::new(),
                format!("{BACKGROUND}q /SM gs {PAINT_THROUGH} Q\n"),
            )
        }),
    );

    // Mask group entirely off the page, with and without a backdrop colour.
    add(
        "bbox_off_page",
        page(|b| {
            let g = mask_group(
                b,
                "[900 900 1000 1000]",
                "DeviceGray",
                IDENTITY,
                "",
                "1 g 900 900 100 100 re f\n",
            );
            let g2 = mask_group(
                b,
                "[900 900 1000 1000]",
                "DeviceGray",
                IDENTITY,
                "",
                "1 g 900 900 100 100 re f\n",
            );
            (
                format!(
                    "/SM << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {g} 0 R >> >> \
                     /SW << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /BC [1] /G {g2} 0 R >> >>"
                ),
                String::new(),
                format!(
                    "{BACKGROUND}q /SM gs 1 0 0 rg 0 0 300 300 re f Q q /SW gs 0 0 1 rg 300 300 300 300 re f Q\n"
                ),
            )
        }),
    );

    // The same mask used twice (cache hit) and two different masks on one page, plus /None.
    add(
        "multiple_masks",
        page(|b| {
            let g1 = mask_group(
                b,
                "[100 100 300 300]",
                "DeviceGray",
                IDENTITY,
                "",
                "0.9 g 100 100 150 150 re f 0.4 g 200 200 100 100 re f\n",
            );
            let g2 = mask_group(
                b,
                "[300 400 560 700]",
                "DeviceGray",
                IDENTITY,
                "",
                "0.6 g 300 400 260 300 re f 1 g 350 450 100 100 re f\n",
            );
            (
                format!(
                    "/M1 << /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {g1} 0 R >> >> \
                     /M2 << /Type /ExtGState /SMask << /Type /Mask /S /Alpha /G {g2} 0 R >> >> \
                     /M0 << /Type /ExtGState /SMask /None >>"
                ),
                String::new(),
                format!(
                    "{BACKGROUND}q /M1 gs 1 0 0 rg 0 0 612 792 re f /M0 gs 0 0 0 rg 20 20 40 40 re f Q\n\
                     q /M2 gs 0 0.5 0 rg 0 0 612 792 re f Q q /M1 gs 0 0 1 rg 90 90 400 400 re f Q\n"
                ),
            )
        }),
    );

    out
}

/// 64-bit FNV-1a.
fn fnv1a(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in data {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `(case, dpi, width, height, fnv1a(rgba))`, recorded from the unmodified engine.
const EXPECTED: &[(&str, u32, u32, u32, u64)] = &[
    ("lum_basic", 72, 612, 792, 0x5db71ebcd9bbd53e),
    ("lum_basic", 100, 850, 1100, 0xa453d6cd4a46ab73),
    ("lum_basic", 150, 1275, 1650, 0xf5f4b2de6139925c),
    ("lum_small_rotated", 72, 612, 792, 0x64d8d9f54c97a0f8),
    ("lum_small_rotated", 100, 850, 1100, 0x45fa1f534a84cefd),
    ("lum_small_rotated", 150, 1275, 1650, 0x63404aa6b815b880),
    ("lum_tr_invert", 72, 612, 792, 0x10fc5e5b4df9d2b5),
    ("lum_tr_invert", 100, 850, 1100, 0xbc88dba857079335),
    ("lum_tr_invert", 150, 1275, 1650, 0xa7a5151f1459a3f9),
    ("lum_tr_curve_matrix", 72, 612, 792, 0xff844313d9ffc904),
    ("lum_tr_curve_matrix", 100, 850, 1100, 0x8fbe82e72eb085b9),
    ("lum_tr_curve_matrix", 150, 1275, 1650, 0x9f40836647d1ab6e),
    ("lum_bc_white", 72, 612, 792, 0x417bfe8d90d4fb7f),
    ("lum_bc_white", 100, 850, 1100, 0x00c82a417c804ef1),
    ("lum_bc_white", 150, 1275, 1650, 0x72cbbb691205e87a),
    ("lum_bc_rgb_tr", 72, 612, 792, 0x704a98175ceef59b),
    ("lum_bc_rgb_tr", 100, 850, 1100, 0xcf6554a428b7a279),
    ("lum_bc_rgb_tr", 150, 1275, 1650, 0x5994cb3f34b44932),
    ("alpha_basic", 72, 612, 792, 0xd2adcd6111c331cb),
    ("alpha_basic", 100, 850, 1100, 0x330b2bb2397f631d),
    ("alpha_basic", 150, 1275, 1650, 0xb4b06e56b18e6726),
    ("alpha_tr_small", 72, 612, 792, 0x161873f3badfc5ce),
    ("alpha_tr_small", 100, 850, 1100, 0xe921e92905e33907),
    ("alpha_tr_small", 150, 1275, 1650, 0x4b0368bc39287011),
    ("nested", 72, 612, 792, 0xa350edca0dfccc19),
    ("nested", 100, 850, 1100, 0x8094b9792c010b3c),
    ("nested", 150, 1275, 1650, 0xfd3f152fe41f308b),
    ("group_and_image", 72, 612, 792, 0xf59d4fb186338b10),
    ("group_and_image", 100, 850, 1100, 0x7ea114d221a5f4a6),
    ("group_and_image", 150, 1275, 1650, 0x19d604da0711d145),
    ("bbox_partly_off_page", 72, 612, 792, 0xddafd8adc20a03e4),
    ("bbox_partly_off_page", 100, 850, 1100, 0x5ebda787c14fe61c),
    ("bbox_partly_off_page", 150, 1275, 1650, 0x0345435fe27eedd4),
    ("bbox_off_page", 72, 612, 792, 0x5329caf6c56f3dfa),
    ("bbox_off_page", 100, 850, 1100, 0x89dec2af06838797),
    ("bbox_off_page", 150, 1275, 1650, 0xa2a5ae71ff7e1ce0),
    ("multiple_masks", 72, 612, 792, 0xebc5a47f33c3a19f),
    ("multiple_masks", 100, 850, 1100, 0x060088658d91143f),
    ("multiple_masks", 150, 1275, 1650, 0xc5e5980b529014f7),
];

fn check_case(name: &str) {
    let print = std::env::var_os("QUIRE_SMASK_PRINT").is_some();
    let dump = std::env::var_os("QUIRE_SMASK_DUMP");
    let case = cases()
        .into_iter()
        .find(|case| case.name == name)
        .expect("known case");
    if let Some(dir) = &dump {
        let path = std::path::Path::new(dir).join(format!("smask_{}.pdf", case.name));
        std::fs::write(path, &case.pdf).expect("dump pdf");
    }
    let doc = Document::open(case.pdf.clone(), None).expect("test pdf parses");
    let mut mismatches = Vec::new();
    for dpi in DPIS {
        let page = doc.render(0, dpi).expect("render");
        let hash = fnv1a(&page.rgba);
        let row = format!(
            "    (\"{}\", {}, {}, {}, 0x{hash:016x}),",
            case.name, dpi as u32, page.width, page.height
        );
        if print {
            println!("{row}");
        }
        let expected = EXPECTED
            .iter()
            .find(|e| e.0 == case.name && e.1 == dpi as u32);
        match expected {
            Some(e) if e.2 == page.width && e.3 == page.height && e.4 == hash => {}
            _ => mismatches.push(row),
        }
    }
    assert!(
        print || mismatches.is_empty(),
        "soft-mask output changed for:\n{}",
        mismatches.join("\n")
    );
}

/// One test per case, so they run in parallel.
macro_rules! case_tests {
    ($($name:ident),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                check_case(stringify!($name));
            }
        )*

        const CASE_NAMES: &[&str] = &[$(stringify!($name)),*];
    };
}

case_tests!(
    lum_basic,
    lum_small_rotated,
    lum_tr_invert,
    lum_tr_curve_matrix,
    lum_bc_white,
    lum_bc_rgb_tr,
    alpha_basic,
    alpha_tr_small,
    nested,
    group_and_image,
    bbox_partly_off_page,
    bbox_off_page,
    multiple_masks,
);

#[test]
fn every_case_has_a_test_and_recorded_output() {
    let names: Vec<_> = cases().into_iter().map(|case| case.name).collect();
    assert_eq!(names, CASE_NAMES);
    for name in names {
        for dpi in DPIS {
            assert!(
                EXPECTED.iter().any(|e| e.0 == name && e.1 == dpi as u32),
                "no recorded output for {name} at {dpi} dpi"
            );
        }
    }
}

/// Every case must actually exercise a soft mask: stripping the mask must change the output.
#[test]
fn soft_mask_cases_are_not_vacuous() {
    for case in cases() {
        let text = String::from_utf8_lossy(&case.pdf).into_owned();
        assert!(text.contains("/SMask"), "{} has no soft mask", case.name);
        let doc = Document::open(case.pdf.clone(), None).expect("test pdf parses");
        let page = doc.render(0, 72.0).expect("render");
        let masked = fnv1a(&page.rgba);

        let stripped = text.replace("/SMask", "/XMask").into_bytes();
        let doc = Document::open(stripped, None).expect("stripped pdf parses");
        let page = doc.render(0, 72.0).expect("render");
        assert_ne!(
            masked,
            fnv1a(&page.rgba),
            "{}: the soft mask has no visible effect",
            case.name
        );
    }
}

/// A tiny deterministic random number generator.
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    /// A value in `lo..hi`.
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * (self.next() % 100_000) as f32 / 100_000.0
    }
}

/// The soft mask group is clipped to its `/BBox`. Rendering only the bounding box of a mask must
/// give the same page as one whose `/BBox` is huge (so that the whole page is rendered), for any
/// mask content that lies inside the small box. This is checked for random boxes, including
/// fractional, rotated, tiny and partly or completely off-page ones.
#[test]
fn small_mask_boxes_match_huge_mask_boxes() {
    let mut rng = Rng(0x9e37_79b9);
    for round in 0..24 {
        // The mask box in the mask's own coordinate space and a transform for it.
        let (bx, by) = (rng.range(-80.0, 520.0), rng.range(-80.0, 700.0));
        let (bw, bh) = match round % 5 {
            0 => (rng.range(0.3, 3.0), rng.range(0.3, 3.0)),
            1 => (rng.range(300.0, 900.0), rng.range(300.0, 900.0)),
            _ => (rng.range(10.0, 250.0), rng.range(10.0, 250.0)),
        };
        // 6.28 is a plain bound for the random angle (not TAU): the recorded output depends on it.
        #[allow(clippy::approx_constant)]
        let angle = if round % 3 == 0 {
            0.0
        } else {
            rng.range(0.0, 6.28)
        };
        let scale = rng.range(0.5, 1.8);
        let (sin, cos) = angle.sin_cos();
        let cm = format!(
            "{:.4} {:.4} {:.4} {:.4} {:.3} {:.3} cm",
            cos * scale,
            sin * scale,
            -sin * scale,
            cos * scale,
            rng.range(0.0, 300.0),
            rng.range(0.0, 300.0)
        );

        // Content strictly inside the box, at least two pixels from its edges, so that the
        // anti-aliased clip cannot change it. Boxes that are too small to hold any are empty.
        let margin = 2.5 / scale;
        let mut content = String::new();
        let shapes = if bw.min(bh) > 2.0 * margin + 1.0 {
            4
        } else {
            0
        };
        for _ in 0..shapes {
            let point = |rng: &mut Rng| {
                (
                    bx + rng.range(margin, (bw - margin).max(margin)),
                    by + rng.range(margin, (bh - margin).max(margin)),
                )
            };
            let (a, b, c) = (point(&mut rng), point(&mut rng), point(&mut rng));
            content.push_str(&format!(
                "{:.2} {:.2} {:.2} rg {:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} l f\n",
                rng.range(0.0, 1.0),
                rng.range(0.0, 1.0),
                rng.range(0.0, 1.0),
                a.0,
                a.1,
                b.0,
                b.1,
                c.0,
                c.1
            ));
        }

        let alpha = round % 4 == 3;
        let backdrop = match round % 3 {
            0 => "",
            1 => "/BC [1]",
            _ => "/BC [0.4]",
        };
        let transfer = if round % 2 == 0 { TR_CURVE } else { "" };
        let render = |bbox: &str| {
            let pdf = page(|b| {
                let g = mask_group(
                    b,
                    bbox,
                    if alpha { "DeviceRGB" } else { "DeviceGray" },
                    IDENTITY,
                    "/ExtGState << /H << /ca 0.6 >> >>",
                    &format!("/H gs {content}"),
                );
                let kind = if alpha { "Alpha" } else { "Luminosity" };
                let backdrop = if alpha { "" } else { backdrop };
                (
                    format!(
                        "/SM << /Type /ExtGState /SMask << /Type /Mask /S /{kind} {backdrop} /G {g} 0 R {transfer} >> >>"
                    ),
                    String::new(),
                    format!("{BACKGROUND}q {cm} /SM gs 1 0.4 0 rg -3000 -3000 6000 6000 re f Q\n"),
                )
            });
            let doc = Document::open(pdf, None).expect("test pdf parses");
            doc.render(0, 72.0).expect("render").rgba
        };

        let small = render(&format!("[{bx:.3} {by:.3} {:.3} {:.3}]", bx + bw, by + bh));
        let huge = render("[-100000 -100000 100000 100000]");
        assert!(
            small == huge,
            "round {round}: the small and the huge mask box render differently"
        );
    }
}
