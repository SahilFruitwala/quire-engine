//! Text rendering regression tests.
//!
//! Text pages must render byte for byte as they did before the standard-font width cache, the
//! cheaper glyph keys, the combined glyph bitmaps and the reuse of the rasterizer between renders.
//! The expected values are 64-bit FNV-1a hashes of the RGBA output, recorded from the unmodified
//! engine (the commit before those changes).
//!
//! The pages use the standard 14 fonts only, so they do not depend on fonts of the machine. They
//! cover what decides whether glyph bitmaps can be combined: text that touches or overlaps
//! (negative character spacing, kerning, horizontal scaling, rotation, skew), colored and
//! translucent text, clipping, and blend modes and transparency groups, also ones that only show
//! up after the text.
//!
//! To record a new reference (only when output is meant to change), run
//! `QUIRE_TEXT_PRINT=1 cargo test --test text_render -- --nocapture` and paste the printed rows.
//! `QUIRE_TEXT_DUMP=<dir>` additionally writes every test PDF to `<dir>`.

use quire_engine::Document;

const DPIS: [f32; 3] = [72.0, 100.0, 150.0];

/// Builds a PDF from page content streams that share one resource dictionary.
fn build_pdf(contents: &[String]) -> Vec<u8> {
    let page_count = contents.len();
    // 1 catalog, 2 pages, 3..=6 fonts, 7..=11 graphics states and the group, then page objects.
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Bold >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique >>".into(),
        "<< /Type /ExtGState /ca 0.5 /CA 0.5 >>".into(),
        "<< /Type /ExtGState /BM /Multiply >>".into(),
        "<< /Type /ExtGState /BM /Screen /ca 0.8 >>".into(),
        "<< /Type /ExtGState /ca 0.6 >>".into(),
    ];
    let resources = "<< /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> \
                     /ExtGState << /GA 7 0 R /GM 8 0 R /GX 9 0 R /GO 10 0 R >> \
                     /XObject << /Grp 11 0 R >> >>";
    // The transparency group: text drawn in an isolated group.
    let group_body = "BT /F1 11 Tf 0 g 40 400 Td (Text inside a transparency group, AVAVAV Tj) Tj \
                      0 -14 Td (second line of the group with tight spacing -0.4 Tc) Tj ET\n";
    objs.push(format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] \
         /Group << /S /Transparency /I true >> \
         /Resources << /Font << /F1 3 0 R >> >> /Length {} >>\nstream\n{group_body}\nendstream",
        group_body.len()
    ));
    let first_page = objs.len() + 1;
    for (i, content) in contents.iter().enumerate() {
        let page = first_page + i * 2;
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources {resources} \
             /Contents {} 0 R >>",
            page + 1
        ));
        objs.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", first_page + i * 2))
        .collect();
    objs[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
        kids.join(" ")
    );

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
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
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    pdf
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

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next() as usize % items.len()]
    }
}

const WORDS: [&str; 18] = [
    "The",
    "quick",
    "brown",
    "fox",
    "jumps",
    "over",
    "lazy",
    "dog",
    "AVAVAV",
    "fi",
    "fl",
    "Wow",
    "Tj",
    "ffi",
    "rn",
    "mm",
    "WWW",
    "1234567890",
];

fn sentence(rng: &mut Rng, words: usize) -> String {
    let mut text = Vec::new();
    for _ in 0..words {
        text.push(*rng.pick(&WORDS));
    }
    text.join(" ")
}

/// Fifty lines of black Helvetica text of different sizes, no overlaps.
fn plain_page() -> String {
    let mut rng = Rng(0x1234_5678);
    let mut c = String::from("BT /F1 10 Tf 12 TL 30 760 Td\n");
    for line in 0..58 {
        let size = [8.0, 9.0, 10.0, 10.0, 11.0, 12.0][line % 6];
        c += &format!(
            "/F{} {size} Tf ({}) '\n",
            1 + line % 3,
            sentence(&mut rng, 11)
        );
    }
    c + "ET\n"
}

/// Text that touches or overlaps itself in many ways, in black and in colors.
fn overlap_page() -> String {
    let mut rng = Rng(0x0bad_cafe);
    let mut c = String::new();
    for i in 0..60 {
        let size = *rng.pick(&[5.0_f32, 8.0, 10.0, 14.0, 24.0, 40.0]);
        let color = match i % 5 {
            0 | 1 => "0 g".to_string(),
            2 => "0 0 0 rg".to_string(),
            3 => format!(
                "{:.2} {:.2} {:.2} rg",
                rng.range(0.0, 1.0),
                rng.range(0.0, 0.6),
                0.2
            ),
            _ => format!("{:.2} g", rng.range(0.0, 0.8)),
        };
        let (x, y) = (rng.range(10.0, 400.0), rng.range(30.0, 760.0));
        c += &format!("BT /F{} {size} Tf {color} ", 1 + i % 4);
        match i % 6 {
            0 => c += &format!("{:.2} Tc ", rng.range(-1.5, 0.3)),
            1 => c += &format!("{:.0} Tz ", rng.range(40.0, 150.0)),
            2 => {
                let a: f32 = rng.range(-1.0, 1.0);
                c += &format!(
                    "{:.4} {:.4} {:.4} {:.4} {x:.2} {y:.2} Tm ",
                    a.cos(),
                    a.sin(),
                    -a.sin(),
                    a.cos()
                );
            }
            3 => c += &format!("1 0 0.3 1 {x:.2} {y:.2} Tm "),
            _ => {}
        }
        if i % 6 != 2 && i % 6 != 3 {
            c += &format!("{x:.2} {y:.2} Td ");
        }
        if i % 3 == 0 {
            // Kerning that moves the glyphs onto each other.
            c += "[";
            for _ in 0..4 {
                c += &format!(
                    "({}) {} ",
                    rng.pick(&WORDS),
                    rng.pick(&[-300, -120, 0, 80, 700, 2000, 2400])
                );
            }
            c += "] TJ ET\n";
        } else {
            c += &format!("({}) Tj ET\n", sentence(&mut rng, 7));
        }
    }
    c
}

/// Text under clipping paths and with graphics states that make it translucent.
fn clip_alpha_page() -> String {
    let mut rng = Rng(0x7777_1111);
    let mut c = String::from("0.9 0.9 0.6 rg 100 300 300 200 re f\n");
    for i in 0..40 {
        let (x, y) = (rng.range(10.0, 400.0), rng.range(30.0, 760.0));
        let clip = format!(
            "{:.1} {:.1} {:.1} {:.1} re W n",
            rng.range(50.0, 300.0),
            rng.range(200.0, 600.0),
            rng.range(40.0, 250.0),
            rng.range(10.0, 90.0)
        );
        let state = ["", "/GA gs", "/GO gs", ""][i % 4];
        c += &format!(
            "q {clip} {state} BT /F{} {} Tf 0 g {x:.2} {y:.2} Td ({}) Tj ET Q\n",
            1 + i % 4,
            rng.pick(&[9.0, 12.0, 18.0, 30.0]),
            sentence(&mut rng, 6)
        );
    }
    c
}

/// Black text first, then a blend mode at the top level: vello_cpu draws the whole page differently.
fn blend_late_page() -> String {
    let mut rng = Rng(0x2468_ace0);
    let mut c = String::new();
    for _ in 0..30 {
        c += &format!(
            "BT /F1 {} Tf 0 g {:.2} {:.2} Td ({}) Tj ET\n",
            rng.pick(&[8.0, 10.0, 14.0]),
            rng.range(10.0, 300.0),
            rng.range(30.0, 760.0),
            sentence(&mut rng, 8)
        );
    }
    c += "q /GM gs 1 0.8 0.2 rg 80 300 300 120 re f Q\n";
    c += "q /GX gs BT /F2 30 Tf 0 g 60 200 Td (Screen blended text) Tj ET Q\n";
    c
}

/// Black text, a blend mode only inside a group, text in a group, and text drawn over all that.
fn group_page() -> String {
    let mut rng = Rng(0x1357_9bdf);
    let mut c = String::new();
    for _ in 0..20 {
        c += &format!(
            "BT /F1 {} Tf 0 g {:.2} {:.2} Td ({}) Tj ET\n",
            rng.pick(&[9.0, 12.0]),
            rng.range(10.0, 300.0),
            rng.range(30.0, 760.0),
            sentence(&mut rng, 8)
        );
    }
    c += "q /GA gs /Grp Do Q\n";
    c += "q /GM gs /Grp Do Q\n";
    c += "BT /F1 12 Tf 0 g 40 360 Td (Text after the groups, drawn onto the page) Tj ET\n";
    c
}

/// Random mixtures of everything above.
fn random_page(seed: u32) -> String {
    let mut rng = Rng(seed);
    let mut c = String::new();
    if rng.next().is_multiple_of(2) {
        c += &format!(
            "{:.2} {:.2} {:.2} rg 0 0 612 792 re f\n",
            rng.range(0.5, 1.0),
            rng.range(0.5, 1.0),
            rng.range(0.5, 1.0)
        );
    }
    for _ in 0..40 {
        let color = match rng.next() % 4 {
            0 | 1 => "0 g".to_string(),
            2 => format!(
                "{:.2} {:.2} {:.2} rg",
                rng.range(0.0, 1.0),
                rng.range(0.0, 1.0),
                0.5
            ),
            _ => format!(
                "{:.2} {:.2} {:.2} {:.2} k",
                0.3,
                0.6,
                0.1,
                rng.range(0.0, 1.0)
            ),
        };
        let state = *rng.pick(&["", "", "", "/GA gs", "/GO gs"]);
        let tz = *rng.pick(&["", "", "80 Tz", "130 Tz"]);
        let tc = *rng.pick(&["", "", "-0.6 Tc", "0.4 Tc"]);
        let x = rng.range(10.0, 480.0);
        let y = rng.range(30.0, 760.0);
        let size = *rng.pick(&[4.0_f32, 6.0, 9.0, 10.0, 12.0, 18.0, 36.0, 90.0]);
        c += &format!(
            "q {state} BT /F{} {size} Tf {color} {tz} {tc} {x:.2} {y:.2} Td ({}) Tj ET Q\n",
            1 + rng.next() % 4,
            sentence(&mut rng, 6)
        );
    }
    c
}

struct Case {
    name: &'static str,
    pdf: Vec<u8>,
    pages: usize,
}

fn cases() -> Vec<Case> {
    let single = |name: &'static str, content: String| Case {
        name,
        pdf: build_pdf(&[content]),
        pages: 1,
    };
    vec![
        single("plain", plain_page()),
        single("overlap", overlap_page()),
        single("clip_alpha", clip_alpha_page()),
        single("blend_late", blend_late_page()),
        single("group", group_page()),
        Case {
            name: "random",
            pdf: build_pdf(&[
                random_page(0x0000_0101),
                random_page(0x0000_0202),
                random_page(0x0000_0303),
                random_page(0x0000_0404),
                random_page(0x0000_0505),
            ]),
            pages: 5,
        },
    ]
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in data {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `(case, page, dpi, width, height, fnv1a(rgba))`, recorded from the unmodified engine.
const EXPECTED: &[(&str, usize, u32, u32, u32, u64)] = &[
    ("blend_late", 0, 100, 849, 1100, 0x5bcbb48dbef5cb78),
    ("blend_late", 0, 150, 1275, 1649, 0xa0a0bf062993bae1),
    ("blend_late", 0, 72, 612, 792, 0xeab146ee8f3029ff),
    ("clip_alpha", 0, 100, 849, 1100, 0xb151b24370a1e7a8),
    ("clip_alpha", 0, 150, 1275, 1649, 0xd6627794287b0275),
    ("clip_alpha", 0, 72, 612, 792, 0xc401cd4d948e7783),
    ("group", 0, 100, 849, 1100, 0x00f15c32ebdbb3be),
    ("group", 0, 150, 1275, 1649, 0x791093b5ada2b760),
    ("group", 0, 72, 612, 792, 0x3c9e59cf5db3e1e8),
    ("overlap", 0, 100, 849, 1100, 0x792370edda1ac221),
    ("overlap", 0, 150, 1275, 1649, 0x5479f72b53aa3a43),
    ("overlap", 0, 72, 612, 792, 0xf5d107ac44e5066e),
    ("plain", 0, 100, 849, 1100, 0x39bee4678708a0ed),
    ("plain", 0, 150, 1275, 1649, 0x879441a9f15c4069),
    ("plain", 0, 72, 612, 792, 0x46b112cbeedaf6d6),
    ("random", 0, 100, 849, 1100, 0xba348a21fb7de1fb),
    ("random", 0, 150, 1275, 1649, 0x3c6733c46019af7e),
    ("random", 0, 72, 612, 792, 0x3792401b3a45338c),
    ("random", 1, 100, 849, 1100, 0x608f7288ff8346dd),
    ("random", 1, 150, 1275, 1649, 0xc01b8de7ef132942),
    ("random", 1, 72, 612, 792, 0x773f39e4c5eaa951),
    ("random", 2, 100, 849, 1100, 0xbe26003a6b6a025f),
    ("random", 2, 150, 1275, 1649, 0xcbca5352e6d5a10e),
    ("random", 2, 72, 612, 792, 0x924e897e987ebe9c),
    ("random", 3, 100, 849, 1100, 0xdf8fcdf021011098),
    ("random", 3, 150, 1275, 1649, 0x75a73aceacbacc54),
    ("random", 3, 72, 612, 792, 0xdc877ad122c48a5a),
    ("random", 4, 100, 849, 1100, 0x5c12b60d84368246),
    ("random", 4, 150, 1275, 1649, 0x44dee018498d6318),
    ("random", 4, 72, 612, 792, 0x869679bef05a99ce),
];

fn check_case(name: &str) {
    let print = std::env::var_os("QUIRE_TEXT_PRINT").is_some();
    let case = cases()
        .into_iter()
        .find(|case| case.name == name)
        .expect("known case");
    if let Some(dir) = std::env::var_os("QUIRE_TEXT_DUMP") {
        let path = std::path::Path::new(&dir).join(format!("text_{}.pdf", case.name));
        std::fs::write(path, &case.pdf).expect("dump pdf");
    }
    let doc = Document::open(case.pdf.clone(), None).expect("test pdf parses");
    let mut mismatches = Vec::new();
    for page_index in 0..case.pages {
        for dpi in DPIS {
            let page = doc.render(page_index, dpi).expect("render");
            let hash = fnv1a(&page.rgba);
            let row = format!(
                "    (\"{}\", {page_index}, {}, {}, {}, 0x{hash:016x}),",
                case.name, dpi as u32, page.width, page.height
            );
            if print {
                println!("{row}");
            }
            let expected = EXPECTED
                .iter()
                .find(|e| e.0 == case.name && e.1 == page_index && e.2 == dpi as u32);
            match expected {
                Some(e) if e.3 == page.width && e.4 == page.height && e.5 == hash => {}
                _ => mismatches.push(row),
            }
        }
    }
    assert!(
        print || mismatches.is_empty(),
        "text output changed for:\n{}",
        mismatches.join("\n")
    );
}

#[test]
fn plain_text_is_unchanged() {
    check_case("plain");
}

#[test]
fn overlapping_and_colored_text_is_unchanged() {
    check_case("overlap");
}

#[test]
fn clipped_and_translucent_text_is_unchanged() {
    check_case("clip_alpha");
}

#[test]
fn text_before_a_blend_mode_is_unchanged() {
    check_case("blend_late");
}

#[test]
fn text_around_transparency_groups_is_unchanged() {
    check_case("group");
}

#[test]
fn random_text_pages_are_unchanged() {
    check_case("random");
}

/// Every recorded value belongs to a case and the other way round.
#[test]
fn every_case_has_recorded_output() {
    if std::env::var_os("QUIRE_TEXT_PRINT").is_some() {
        return;
    }
    for case in cases() {
        for page in 0..case.pages {
            for dpi in DPIS {
                assert!(
                    EXPECTED
                        .iter()
                        .any(|e| e.0 == case.name && e.1 == page && e.2 == dpi as u32),
                    "no recorded output for {} page {page} at {dpi} dpi",
                    case.name
                );
            }
        }
    }
}

/// The pages must contain text that is drawn, so a broken generator cannot pass vacuously.
#[test]
fn text_pages_are_not_blank() {
    for case in cases() {
        let doc = Document::open(case.pdf.clone(), None).expect("test pdf parses");
        for page_index in 0..case.pages {
            let page = doc.render(page_index, 72.0).expect("render");
            let dark = page
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[0] < 100 && p[1] < 100 && p[2] < 100)
                .count();
            assert!(dark > 500, "{} page {page_index} has no text", case.name);
        }
    }
}

/// Rendering several pages and sizes one after the other with one document (which reuses its
/// rasterizer) gives what a document that has rendered nothing else gives.
#[test]
fn renders_do_not_depend_on_earlier_renders() {
    let case = cases()
        .into_iter()
        .find(|case| case.name == "random")
        .expect("known case");
    let fresh = |page: usize, dpi: f32| {
        let doc = Document::open(case.pdf.clone(), None).expect("test pdf parses");
        fnv1a(&doc.render(page, dpi).expect("render").rgba)
    };
    let doc = Document::open(case.pdf.clone(), None).expect("test pdf parses");
    let order = [
        (0, 150.0),
        (3, 72.0),
        (1, 100.0),
        (0, 72.0),
        (4, 150.0),
        (3, 150.0),
        (2, 100.0),
        (0, 150.0),
    ];
    for (page, dpi) in order {
        let hash = fnv1a(&doc.render(page, dpi).expect("render").rgba);
        assert_eq!(hash, fresh(page, dpi), "page {page} at {dpi} dpi");
    }
}
