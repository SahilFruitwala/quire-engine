//! Glyphs of any solid color, translucent or not, composited straight into the target
//! (`vendor/hayro/src/direct.rs`) must come out byte for byte as hayro's plain render path draws
//! them (one vello_cpu render, no shortcuts for opaque targets): many colors and opacities, text
//! over colored and white backgrounds, overlapping glyphs, clips, sizes from tiny to huge,
//! and several fonts, at several resolutions.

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

const DPIS: [f32; 6] = [72.0, 96.0, 100.0, 133.0, 150.0, 200.0];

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

fn colored_pages() -> Vec<Page> {
    let mut pages = Vec::new();
    let colors = [
        "1 0 0 rg",
        "0 0.5 0 rg",
        "0 0 1 rg",
        "0.8 0.1 0.1 rg",
        "0.33 0.66 0.99 rg",
        "1 1 1 rg",
        "0.5 g",
        "0.97 g",
        "0.01 0.02 0.03 rg",
        "0 1 1 0 k",
        "0.2 0.3 0.4 0.1 k",
    ];
    // Each color on its own page, at several sizes, over white and over a colored background.
    for (i, c) in colors.iter().enumerate() {
        pages.push(page(format!(
            "{c}\n{}0.9 0.8 0.2 rg 0 0 612 120 re f {c}\n{}",
            text_lines("F1", 10.0, 20.0, 780.0, 40),
            text_lines("F2", 6.5 + i as f32, 20.0, 100.0, 7),
        )));
    }
    // Translucent text (opacity 0.5) over a colored background and over white.
    pages.push(page(format!(
        "0.2 0.4 0.8 rg 0 300 612 150 re f /GA gs 0.8 0.2 0.1 rg\n{}0 g {}",
        text_lines("F1", 12.0, 20.0, 780.0, 40),
        text_lines("F2", 9.0, 20.0, 440.0, 20),
    )));
    // Overlapping glyphs (tight and negative character spacing), colored.
    pages.push(page(format!(
        "0.7 0.1 0.4 rg -2 Tc 1.5 Tw 150 Tz\n{}",
        text_lines("F1", 14.0, 20.0, 760.0, 30)
    )));
    // Colored text under clips.
    pages.push(page(format!(
        "0.1 0.5 0.3 rg q 40.3 600.7 200.45 120.2 re W n {} Q 0.6 0.2 0.9 rg {}",
        text_lines("F1", 11.0, 20.0, 740.0, 12),
        text_lines("F2", 13.0, 10.0, 480.0, 10),
    )));
    // Clips with edges on and off the 4 pixel tile grid, at integer and fractional positions,
    // nested, around colored text.
    for (i, clip) in [
        "40 600 200 120 re",
        "41 601 199 119 re",
        "40.5 600.25 200.5 120.75 re",
        "12 590 300 150 re",
        "60 610 3 100 re",
    ]
    .iter()
    .enumerate()
    {
        pages.push(page(format!(
            "0.1 0.5 0.9 rg q {clip} W n {} q 70 {} 90 60 re W n 0.9 0.4 0.1 rg {} Q Q",
            text_lines("F1", 9.0 + i as f32, 20.0, 740.0, 14),
            640 + i,
            text_lines("F2", 8.0, 50.0, 700.0, 12),
        )));
    }
    // Colored, huge, off-page, rotated.
    pages.push(page(format!(
        "0.9 0.3 0.1 rg BT /F2 220 Tf 30 30 Td (Ag) Tj ET\n{}0.3 0.3 0.9 rg {}",
        text_lines("F1", 24.0, -15.0, 780.0, 4),
        text_lines("F1", 30.0, 100.0, 8.0, 2),
    )));
    pages.push(Page {
        content: format!("0.1 0.6 0.6 rg {}", text_lines("F2", 11.0, 30.0, 760.0, 55)),
        extra: "/Rotate 90",
    });
    pages.push(Page {
        content: format!("0.7 0.5 0.1 rg {}", text_lines("F1", 12.0, 30.0, 760.0, 55)),
        extra: "/CropBox [50.5 100.25 560.75 700.5]",
    });
    pages
}

#[test]
fn direct_colored_glyphs_match_plain_render() {
    let pages = colored_pages();
    let data = build_pdf(&pages);
    let doc = Document::open(data.clone(), None).expect("open");
    let mut failures = Vec::new();
    for page_index in 0..pages.len() {
        for dpi in DPIS {
            let (rw, rh, reference) = reference_render(&data, page_index, dpi);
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
