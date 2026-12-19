//! Opaque black glyphs composited straight into the target (`vendor/hayro/src/direct.rs`).
//!
//! `Document::render` draws such glyphs into its buffer directly and renders the rest of the page
//! around them in several parts. Every page here must come out byte for byte as hayro's plain
//! render path draws it (one vello_cpu render, no shortcuts for opaque targets). The pages cover
//! what decides whether a glyph may be drawn directly and how often the page is split: text that
//! alternates with other content more often than the split limit, rectangular clips (also with
//! fractional edges, nested, and cutting through glyphs), clips that are not rectangles, crop boxes,
//! rotated pages, glyphs partly off the page, black text over colors, colored text, text in
//! transparency groups, glyphs too large for the glyph cache, stroked text, and a blend mode that
//! only appears after the text (which makes the page render again without shortcuts).

use std::sync::Arc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{
    Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit, peniko::ImageAlphaType,
};
use hayro::{RenderCache, RenderSettings};
use quire_engine::Document;

const DPIS: [f32; 4] = [72.0, 100.0, 150.0, 200.0];

/// One page: its content stream and extra page dictionary entries.
struct Page {
    content: String,
    extra: &'static str,
}

fn page(content: String) -> Page {
    Page { content, extra: "" }
}

fn build_pdf(pages: &[Page]) -> Vec<u8> {
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >>".into(),
        "<< /Type /ExtGState /BM /Multiply >>".into(),
        "<< /Type /ExtGState /ca 0.5 >>".into(),
        // 7: a transparency group with black text.
        {
            let s = "BT /F1 14 Tf 20 40 Td (Inside a group) Tj ET";
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 300 100] \
                 /Group << /S /Transparency >> /Resources << /Font << /F1 3 0 R >> >> \
                 /Length {} >>\nstream\n{s}\nendstream",
                s.len()
            )
        },
    ];
    let resources = "<< /Font << /F1 3 0 R /F2 4 0 R >> \
                     /ExtGState << /GM 5 0 R /GA 6 0 R >> /XObject << /Grp 7 0 R >> >>";
    let first = objs.len() + 1;
    for (i, p) in pages.iter().enumerate() {
        let id = first + i * 2;
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] {} /Resources {resources} \
             /Contents {} 0 R >>",
            p.extra,
            id + 1
        ));
        objs.push(format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            p.content.len(),
            p.content
        ));
    }
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", first + i * 2))
        .collect();
    objs[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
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

fn text_lines(font: &str, size: f32, x: f32, y: f32, lines: usize) -> String {
    let mut s = format!("BT /{font} {size} Tf {} TL {x} {y} Td\n", size * 1.2);
    for l in 0..lines {
        s += &format!("(Line {l}: Sphinx of black quartz, judge my vow 0123456789) '\n");
    }
    s + "ET\n"
}

fn pages() -> Vec<Page> {
    let mut pages = Vec::new();

    // Text alternating with fills and strokes, more often than the split limit (64).
    let mut s = String::new();
    for i in 0..120 {
        let y = 780.0 - i as f32 * 6.4;
        s += &format!("BT /F1 6 Tf 20 {y} Td (Row {i} text before the rule) Tj ET\n");
        s += &format!("0.{} g 200 {y} 80 4 re f 0 g\n", i % 10);
        s += &format!("1 0 0 RG 0.6 w 300 {y} m 380 {} l S\n", y + 3.0);
    }
    pages.push(page(s));

    // Rectangular clips with fractional edges cutting through glyphs, nested, then popped.
    pages.push(page(format!(
        "q 40.3 600.7 200.45 120.2 re W n {} Q\n\
         q 30 300 300 200 re W n q 60.5 320.25 150.5 90.1 re W n {} Q {} Q\n\
         {}",
        text_lines("F1", 11.0, 20.0, 740.0, 12),
        text_lines("F2", 13.0, 10.0, 480.0, 10),
        text_lines("F1", 7.0, 250.0, 480.0, 20),
        text_lines("F2", 9.0, 20.0, 250.0, 10),
    )));

    // A clip that is not a rectangle (curves), and a rotated rectangle.
    pages.push(page(format!(
        "q 300 400 m 500 400 500 700 300 700 c 100 700 100 400 300 400 c W n {} Q\n\
         q 0.866 0.5 -0.5 0.866 300 100 cm 0 0 250 120 re W n 1 0 0 1 -300 -100 cm {} Q\n\
         {}",
        text_lines("F1", 10.0, 100.0, 690.0, 25),
        text_lines("F2", 10.0, 250.0, 260.0, 12),
        text_lines("F1", 8.0, 20.0, 90.0, 6),
    )));

    // Glyphs partly off every edge of the page.
    pages.push(page(format!(
        "{}{}{}{}",
        text_lines("F1", 24.0, -15.0, 780.0, 4),
        text_lines("F2", 24.0, 450.0, 400.0, 3),
        text_lines("F1", 30.0, 100.0, 8.0, 2),
        text_lines("F2", 18.0, 100.0, 800.0, 2),
    )));

    // A crop box smaller than the media box, with text across its edges.
    pages.push(Page {
        content: text_lines("F1", 12.0, 30.0, 760.0, 55),
        extra: "/CropBox [50.5 100.25 560.75 700.5]",
    });

    // A rotated page.
    pages.push(Page {
        content: text_lines("F2", 11.0, 30.0, 760.0, 55),
        extra: "/Rotate 90",
    });

    // Black text over colors and gray, colored and translucent text, stroked text, huge glyphs,
    // and a transparency group with text, interleaved with black text.
    pages.push(page(format!(
        "0.2 0.4 0.8 rg 0 500 612 292 re f 0.9 g 0 300 612 200 re f 0 g\n{}\
         0.8 0 0 rg {} 0 g {}\
         /GA gs {} q /Grp Do Q\n\
         BT /F1 1 Tr 20 Tf 30 200 Td (Stroked text) Tj 2 Tr 0 0 1 RG (and both) Tj 0 Tr ET\n\
         BT /F2 220 Tf 30 30 Td (Ag) Tj ET\n{}",
        text_lines("F1", 10.0, 20.0, 780.0, 40),
        text_lines("F2", 10.0, 320.0, 780.0, 10),
        text_lines("F1", 10.0, 320.0, 650.0, 10),
        text_lines("F2", 10.0, 320.0, 520.0, 5),
        text_lines("F1", 9.0, 320.0, 260.0, 20),
    )));

    // A blend mode that only appears after the text.
    pages.push(page(format!(
        "{} /GM gs 1 0.8 0 rg 100 300 300 300 re f",
        text_lines("F1", 10.0, 20.0, 760.0, 60),
    )));

    pages
}

/// hayro's plain render path, at the size `render_size` reports.
fn reference_render(data: &[u8], page_index: usize, dpi: f32) -> (u32, u32, Vec<u8>) {
    let (w, h) = Document::open(data.to_vec(), None)
        .expect("open")
        .render_size(page_index, dpi)
        .expect("render_size");
    let pdf = Pdf::new(Arc::new(data.to_vec())).expect("parse");
    let page = &pdf.pages()[page_index];
    let scale = f64::from(dpi / 72.0);
    let mut ctx = RenderContext::new(w as u16, h as u16);
    let transform =
        Affine::scale_non_uniform(scale, scale) * page.initial_transform(true).to_kurbo();
    hayro::render_into(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &mut ctx,
        transform,
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    (w, h, pixmap.take_rgba8(ImageAlphaType::Alpha))
}

#[test]
fn direct_glyphs_match_plain_render() {
    let pages = pages();
    let data = build_pdf(&pages);
    if let Some(dir) = std::env::var_os("QUIRE_DIRECT_DUMP") {
        std::fs::write(std::path::Path::new(&dir).join("direct_glyphs.pdf"), &data).unwrap();
    }
    let doc = Document::open(data.clone(), None).expect("open");
    let mut failures = Vec::new();
    for page_index in 0..pages.len() {
        for dpi in DPIS {
            let (rw, rh, reference) = reference_render(&data, page_index, dpi);
            // Twice: the second render reuses the document's caches and render context.
            for pass in 0..2 {
                let rendered = doc.render(page_index, dpi).expect("render");
                assert_eq!((rendered.width, rendered.height), (rw, rh));
                if rendered.rgba != reference {
                    let differing = rendered
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(reference.as_chunks::<4>().0.iter())
                        .filter(|(a, b)| a != b)
                        .count();
                    failures.push(format!(
                        "page {page_index} at {dpi} dpi (pass {pass}): {differing} pixels differ"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
