//! Pages drawn with embedded Type1 and Type3 fonts, for the two font caches of the vendored hayro:
//! the per-font code-to-glyph memo of `hayro-font` (Type1 and CFF) and the decoded CharProc cache
//! of `hayro-interpret` (Type3). The fonts share programs and CharProcs across font dictionaries
//! with different encodings and Differences, map several codes to one glyph, name missing glyphs,
//! and (Type3) contain a CharProc that fails to decode. The hashes were recorded from the engine
//! before either cache, so any difference in output fails.
//!
//! Set `QUIRE_FONT_CACHES_PRINT=1` to print the hashes instead of checking them.

use flate2::Compression;
use flate2::write::ZlibEncoder;
use quire_engine::Document;
use std::io::Write;

const DPIS: [f32; 2] = [72.0, 150.0];

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// Writes a PDF from object bodies (object `i + 1` is `objs[i]`); object 1 must be the catalog.
fn write_pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< /Length {} {dict} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

/// Two pages that draw text with fonts `/F1`.. in `fonts`, each font at several sizes and
/// positions, with every code from 64 to 70 and two codes outside any encoding.
fn pages(objs: &mut Vec<Vec<u8>>, fonts: &str, names: &[&str]) {
    let resources = format!("<< /Font << {fonts} >> >>");
    let mut kids = Vec::new();
    for page in 0..2 {
        let mut c = String::new();
        for row in 0..18 {
            let font = names[(row + page) % names.len()];
            let size = [9.0, 14.0, 23.5, 40.0][row % 4];
            c.push_str(&format!(
                "BT {font} {size} Tf {} {} Td ({}) Tj ET\n",
                20.0 + (row % 3) as f32 * 0.31,
                760.0 - row as f32 * 41.0,
                "@ABCDEF\\310 BADCAB ".repeat(3)
            ));
        }
        let content = objs.len() + 2;
        objs.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources {resources} \
                 /Contents {content} 0 R >>"
            )
            .into_bytes(),
        );
        kids.push(format!("{} 0 R", objs.len()));
        objs.push(stream("", c.as_bytes()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count 2 >>", kids.join(" ")).into_bytes();
}

// --- Type1 -------------------------------------------------------------------------------------

fn cs_num(out: &mut Vec<u8>, v: i32) {
    match v {
        -107..=107 => out.push((v + 139) as u8),
        108..=1131 => {
            let w = v - 108;
            out.extend([(w / 256 + 247) as u8, (w % 256) as u8]);
        }
        -1131..=-108 => {
            let w = -v - 108;
            out.extend([(w / 256 + 251) as u8, (w % 256) as u8]);
        }
        _ => {
            out.push(255);
            out.extend(v.to_be_bytes());
        }
    }
}

/// A Type1 charstring: `hsbw`, then a closed polygon through `points` (relative moves), `endchar`.
fn charstring(width: i32, start: (i32, i32), deltas: &[(i32, i32)]) -> Vec<u8> {
    let mut cs = Vec::new();
    cs_num(&mut cs, 0);
    cs_num(&mut cs, width);
    cs.push(13); // hsbw
    if !deltas.is_empty() {
        cs_num(&mut cs, start.0);
        cs_num(&mut cs, start.1);
        cs.push(21); // rmoveto
        for &(dx, dy) in deltas {
            cs_num(&mut cs, dx);
            cs_num(&mut cs, dy);
            cs.push(5); // rlineto
        }
        cs.push(9); // closepath
    }
    cs.push(14); // endchar
    cs
}

fn encrypt(data: &[u8], mut r: u16) -> Vec<u8> {
    data.iter()
        .map(|&p| {
            let c = p ^ (r >> 8) as u8;
            r = (u16::from(c).wrapping_add(r))
                .wrapping_mul(52845)
                .wrapping_add(22719);
            c
        })
        .collect()
}

/// A small Type1 font program with glyphs `A`, `B`, `C` and `D` of different shapes, and the
/// lengths of its clear, encrypted and trailer parts.
fn type1_program() -> (Vec<u8>, usize, usize, usize) {
    type1_program_with(700)
}

/// The test font, with glyphs `height` units tall: programs with different heights have the same
/// glyph names, widths and codes, and different outlines.
fn type1_program_with(height: i32) -> (Vec<u8>, usize, usize, usize) {
    let glyphs: [(&str, Vec<u8>); 5] = [
        (".notdef", charstring(500, (0, 0), &[])),
        (
            "A",
            charstring(600, (60, 0), &[(480, 0), (0, height), (-480, 0)]),
        ),
        ("B", charstring(600, (40, 0), &[(520, 0), (-260, height)])),
        (
            "C",
            charstring(600, (100, 400), &[(400, 0), (0, 300), (-400, 0)]),
        ),
        (
            "D",
            charstring(600, (300, 0), &[(260, 350), (-260, 350), (-260, -350)]),
        ),
    ];
    let clear = b"%!FontType1-1.0: QuireTest 001\n\
        11 dict begin\n\
        /FontInfo 1 dict dup begin /FullName (QuireTest) readonly def end readonly def\n\
        /FontName /QuireTest def\n\
        /Encoding StandardEncoding def\n\
        /PaintType 0 def\n\
        /FontType 1 def\n\
        /FontMatrix [0.001 0 0 0.001 0 0] readonly def\n\
        /FontBBox {0 0 1000 1000} readonly def\n\
        currentdict end\n\
        currentfile eexec\n"
        .to_vec();
    let mut private = b"dup /Private 8 dict dup begin\n\
        /RD {string currentfile exch readstring pop} executeonly def\n\
        /ND {noaccess def} executeonly def\n\
        /NP {noaccess put} executeonly def\n\
        /lenIV 4 def\n\
        /MinFeature {16 16} def\n\
        /password 5839 def\n\
        /BlueValues [] def\n\
        2 index /CharStrings 5 dict dup begin\n"
        .to_vec();
    for (name, cs) in &glyphs {
        let mut plain = vec![0u8; 4];
        plain.extend_from_slice(cs);
        let enc = encrypt(&plain, 4330);
        private.extend_from_slice(format!("/{name} {} RD ", enc.len()).as_bytes());
        private.extend_from_slice(&enc);
        private.extend_from_slice(b" ND\n");
    }
    private.extend_from_slice(
        b"end\nend\nreadonly put\nnoaccess put\n\
          dup /FontName get exch definefont pop\nmark currentfile closefile\n",
    );
    let mut plain = vec![0u8; 4];
    plain.extend_from_slice(&private);
    let encrypted = encrypt(&plain, 55665);
    let mut trailer = Vec::new();
    for _ in 0..8 {
        trailer.extend_from_slice(&[b'0'; 64]);
        trailer.push(b'\n');
    }
    trailer.extend_from_slice(b"cleartomark\n");
    let (l1, l2, l3) = (clear.len(), encrypted.len(), trailer.len());
    let mut program = clear;
    program.extend(encrypted);
    program.extend(trailer);
    (program, l1, l2, l3)
}

fn type1_pdf() -> Vec<u8> {
    let (program, l1, l2, l3) = type1_program();
    let mut objs = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), Vec::new()];
    // 3: the shared font program, 4: its descriptor.
    objs.push(stream(
        &format!("/Length1 {l1} /Length2 {l2} /Length3 {l3}"),
        &program,
    ));
    objs.push(
        b"<< /Type /FontDescriptor /FontName /QuireTest /Flags 32 /FontBBox [0 0 1000 1000] \
          /ItalicAngle 0 /Ascent 1000 /Descent 0 /CapHeight 700 /StemV 80 /FontFile 3 0 R >>"
            .to_vec(),
    );
    let widths = "/FirstChar 64 /LastChar 70 /Widths [500 600 600 600 600 600 500]";
    let encodings = [
        // Differences over the font's built-in encoding: swapped, repeated and missing names.
        "/Encoding << /Type /Encoding /Differences [64 /D 65 /B /A /A /nosuchglyph /Cee] >>",
        // The same program under WinAnsi with other Differences.
        "/Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [66 /D /C] >>",
        // The program's built-in encoding.
        "",
        // A named encoding.
        "/Encoding /MacRomanEncoding",
    ];
    let mut fonts = String::new();
    let mut names = Vec::new();
    for (i, enc) in encodings.iter().enumerate() {
        objs.push(
            format!(
                "<< /Type /Font /Subtype /Type1 /BaseFont /QuireTest {widths} \
                 /FontDescriptor 4 0 R {enc} >>"
            )
            .into_bytes(),
        );
        fonts.push_str(&format!("/F{} {} 0 R ", i + 1, objs.len()));
        names.push(["/F1", "/F2", "/F3", "/F4"][i]);
    }
    pages(&mut objs, &fonts, &names);
    write_pdf(&objs)
}

// --- Type3 -------------------------------------------------------------------------------------

fn type3_pdf() -> Vec<u8> {
    let mut objs = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), Vec::new()];
    // 3: a compressed shape glyph, 4: an uncompressed color glyph, 5: a CharProc whose data does
    // not inflate, 6: a shape glyph that strokes, 7: the CharProcs dictionary.
    objs.push(stream(
        "/Filter /FlateDecode",
        &deflate(b"600 0 0 0 600 700 d1 0 0 m 600 0 l 300 700 l f"),
    ));
    objs.push(stream(
        "",
        b"600 0 d0 1 0 0 rg 50 50 500 600 re f 0 0 1 rg 200 200 200 200 re f",
    ));
    objs.push(stream("/Filter /FlateDecode", b"this is not zlib data"));
    objs.push(stream(
        "",
        b"600 0 0 0 600 700 d1 40 w 100 100 m 500 600 l 500 100 l 100 600 l S",
    ));
    objs.push(b"<< /tri 3 0 R /box 4 0 R /bad 5 0 R /x 6 0 R /tri2 3 0 R >>".to_vec());
    let fonts_spec = [
        (
            "[0.001 0 0 0.001 0 0]",
            "[64 /x /tri /box /tri2 /bad /nosuchglyph /x]",
        ),
        ("[0.0012 0 0.0003 0.001 0 0]", "[65 /box /x /tri /tri]"),
    ];
    let mut fonts = String::new();
    let mut names = Vec::new();
    for (i, (matrix, diffs)) in fonts_spec.iter().enumerate() {
        objs.push(
            format!(
                "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 700] /FontMatrix {matrix} \
                 /CharProcs 7 0 R /Encoding << /Type /Encoding /Differences {diffs} >> \
                 /FirstChar 64 /LastChar 70 /Widths [600 600 600 600 600 600 600] >>"
            )
            .into_bytes(),
        );
        fonts.push_str(&format!("/F{} {} 0 R ", i + 1, objs.len()));
        names.push(["/F1", "/F2"][i]);
    }
    pages(&mut objs, &fonts, &names);
    write_pdf(&objs)
}

/// `(font kind, page, dpi, fnv1a(rgba))`, recorded from the engine before the font caches.
const EXPECTED: &[(&str, usize, u32, u64)] = &[
    ("type1", 0, 72, 0x002e31f7644e25ac),
    ("type1", 0, 150, 0xc92aa8f2a8cf3a10),
    ("type1", 1, 72, 0x396775eaf41154be),
    ("type1", 1, 150, 0xdfed613f9aae03f7),
    ("type3", 0, 72, 0x9bd7fd134db5750b),
    ("type3", 0, 150, 0xaa4de1ebf87afeba),
    ("type3", 1, 72, 0x182e89e1afddfd24),
    ("type3", 1, 150, 0x5407e0ea6ec8c40c),
];

fn check(kind: &str, pdf: Vec<u8>) {
    let print = std::env::var_os("QUIRE_FONT_CACHES_PRINT").is_some();
    let doc = Document::open(pdf, None).expect("test pdf parses");
    let mut mismatches = Vec::new();
    for page in 0..2 {
        for dpi in DPIS {
            let hash = fnv1a(&doc.render(page, dpi).expect("render").rgba);
            let row = format!("    (\"{kind}\", {page}, {}, 0x{hash:016x}),", dpi as u32);
            if print {
                println!("{row}");
            }
            if !EXPECTED
                .iter()
                .any(|e| e.0 == kind && e.1 == page && e.2 == dpi as u32 && e.3 == hash)
            {
                mismatches.push(row);
            }
        }
    }
    assert!(
        print || mismatches.is_empty(),
        "{kind} output changed for:\n{}",
        mismatches.join("\n")
    );
}

#[test]
fn type1_text_is_unchanged() {
    check("type1", type1_pdf());
}

#[test]
fn type3_text_is_unchanged() {
    check("type3", type3_pdf());
}

/// The glyphs are actually drawn from the embedded fonts, so the tests above do not pass on blank
/// pages or on a fallback font: Type3 pages have marks, and a Type1 page changes when its font
/// program is left out.
#[test]
fn test_fonts_draw_glyphs() {
    let render = |pdf: Vec<u8>| {
        let doc = Document::open(pdf, None).expect("test pdf parses");
        doc.render(0, 72.0).expect("render").rgba
    };
    let type3 = render(type3_pdf());
    let dark = type3
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] < 128 || p[2] < 128)
        .count();
    assert!(dark > 2000, "only {dark} dark pixels");

    let with_program = type1_pdf();
    let marker = b" /FontFile 3 0 R";
    let at = with_program
        .windows(marker.len())
        .position(|w| w == marker)
        .expect("descriptor names the font program");
    let mut without_program = with_program.clone();
    without_program[at..at + marker.len()].fill(b' ');
    assert_ne!(
        fnv1a(&render(with_program)),
        fnv1a(&render(without_program))
    );
}

/// Pages rendered after other pages, in any order and at other resolutions (with the caches warm),
/// give what a fresh document gives.
#[test]
fn font_caches_do_not_leak_between_pages() {
    for pdf in [type1_pdf(), type3_pdf()] {
        let fresh = |page: usize, dpi: f32| {
            let doc = Document::open(pdf.clone(), None).expect("test pdf parses");
            fnv1a(&doc.render(page, dpi).expect("render").rgba)
        };
        let doc = Document::open(pdf.clone(), None).expect("test pdf parses");
        for (page, dpi) in [(1, 150.0), (0, 72.0), (1, 72.0), (0, 150.0), (1, 150.0)] {
            let hash = fnv1a(&doc.render(page, dpi).expect("render").rgba);
            assert_eq!(hash, fresh(page, dpi), "page {page} at {dpi} dpi");
        }
    }
}

/// Two font programs with the same glyph names, codes and widths but different outlines, in one
/// document: the caches of glyphs and of hinted outlines, which are keyed by font program, never
/// give one font the glyphs of the other, whatever order the pages are drawn in.
#[test]
fn font_programs_with_equal_glyph_ids_do_not_share_glyphs() {
    let build = |names: &[&str]| {
        let mut objs = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), Vec::new()];
        let mut fonts = String::new();
        for (i, (name, height)) in [("/FA", 700), ("/FB", 380)].into_iter().enumerate() {
            if !names.contains(&name) {
                continue;
            }
            let (program, l1, l2, l3) = type1_program_with(height);
            objs.push(stream(
                &format!("/Length1 {l1} /Length2 {l2} /Length3 {l3}"),
                &program,
            ));
            let file = objs.len();
            objs.push(
                format!(
                    "<< /Type /FontDescriptor /FontName /QuireTest /Flags 32 \
                     /FontBBox [0 0 1000 1000] /ItalicAngle 0 /Ascent 1000 /Descent 0 \
                     /CapHeight 700 /StemV 80 /FontFile {file} 0 R >>"
                )
                .into_bytes(),
            );
            objs.push(
                format!(
                    "<< /Type /Font /Subtype /Type1 /BaseFont /QuireTest /FirstChar 64 \
                     /LastChar 70 /Widths [500 600 600 600 600 600 500] \
                     /FontDescriptor {} 0 R >>",
                    objs.len()
                )
                .into_bytes(),
            );
            fonts.push_str(&format!("{name} {} 0 R ", objs.len()));
            let _ = i;
        }
        // Pages that draw with one font each, in the order of `names`.
        let resources = format!("<< /Font << {fonts} >> >>");
        let mut kids = Vec::new();
        for name in names {
            let content = objs.len() + 2;
            objs.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources {resources} \
                     /Contents {content} 0 R >>"
                )
                .into_bytes(),
            );
            kids.push(format!("{} 0 R", objs.len()));
            let text = format!("BT {name} 30 Tf 40 700 Td (@ABCD ABCD) Tj ET");
            objs.push(stream("", text.as_bytes()));
        }
        objs[1] = format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            kids.len()
        )
        .into_bytes();
        write_pdf(&objs)
    };
    let hash =
        |doc: &Document, page: usize, dpi: f32| fnv1a(&doc.render(page, dpi).expect("render").rgba);
    let alone = |names: &[&str], dpi: f32| {
        let doc = Document::open(build(names), None).expect("test pdf parses");
        hash(&doc, 0, dpi)
    };

    for dpi in DPIS {
        let (tall, short) = (alone(&["/FA"], dpi), alone(&["/FB"], dpi));
        assert_ne!(
            tall, short,
            "the two programs draw different glyphs at {dpi} dpi"
        );
        // Both programs in one document, drawn in either order and again.
        let doc =
            Document::open(build(&["/FB", "/FA", "/FB", "/FA"]), None).expect("test pdf parses");
        let got: Vec<u64> = (0..4).map(|page| hash(&doc, page, dpi)).collect();
        assert_eq!(got, [short, tall, short, tall], "at {dpi} dpi");
    }
}
