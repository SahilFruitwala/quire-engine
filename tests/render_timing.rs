//! Timing probe for page fill and glyph blending. Run with:
//! `cargo test --release --test render_timing -- --ignored --nocapture`

use std::time::Instant;

use quire_engine::Document;

fn build_pdf(contents: &[String]) -> Vec<u8> {
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    let first = objs.len() + 1;
    for (i, c) in contents.iter().enumerate() {
        let id = first + i * 2;
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            id + 1
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()));
    }
    let kids: Vec<String> = (0..contents.len())
        .map(|i| format!("{} 0 R", first + i * 2))
        .collect();
    objs[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        contents.len()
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

fn lines(size: f32, n: usize) -> String {
    let mut s = format!("BT /F1 {size} Tf {} TL 30 760 Td\n", size * 1.2);
    for l in 0..n {
        s += &format!(
            "(Line {l}: Sphinx of black quartz, judge my vow 0123456789 and more text to fill) '\n"
        );
    }
    s + "ET\n"
}

fn time(name: &str, data: &[u8], pages: usize, dpi: f32) {
    let doc = Document::open(data.to_vec(), None).unwrap();
    let mut buf = Vec::new();
    for _ in 0..2 {
        for p in 0..pages {
            doc.render_into(p, dpi, &mut buf).unwrap();
        }
    }
    let mut best = f64::MAX;
    for _ in 0..7 {
        let t = Instant::now();
        for p in 0..pages {
            doc.render_into(p, dpi, &mut buf).unwrap();
        }
        best = best.min(t.elapsed().as_secs_f64() * 1000.0 / pages as f64);
    }
    println!("{name:<28} {dpi:>5} dpi  {best:8.3} ms/page");
}

#[test]
#[ignore]
fn timing() {
    let blank = build_pdf(&vec![String::new(); 40]);
    let light = build_pdf(&(0..40).map(|_| lines(11.0, 4)).collect::<Vec<_>>());
    let dense = build_pdf(&[lines(10.0, 60)]);
    if let Ok(dir) = std::env::var("DUMP_DIR") {
        std::fs::write(format!("{dir}/blank40.pdf"), &blank).unwrap();
        std::fs::write(format!("{dir}/light40.pdf"), &light).unwrap();
        std::fs::write(format!("{dir}/dense1.pdf"), &dense).unwrap();
    }
    for dpi in [72.0, 150.0] {
        time("blank x40", &blank, 40, dpi);
        time("light text x40", &light, 40, dpi);
        time("dense text x1", &dense, 1, dpi);
    }
}

#[test]
#[ignore]
fn memset_floor() {
    let mut buf = vec![0u8; 1275 * 1650 * 4];
    let mut best = f64::MAX;
    for i in 0..50u8 {
        let t = Instant::now();
        buf.fill(255 - (i & 1) * 0);
        std::hint::black_box(&buf);
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    println!("memset 8.4MB floor: {best:.3} ms");
}

#[test]
#[ignore]
fn spin_dense() {
    let dense = build_pdf(&[lines(10.0, 60)]);
    let doc = Document::open(dense, None).unwrap();
    let mut buf = Vec::new();
    let end = Instant::now() + std::time::Duration::from_secs(12);
    while Instant::now() < end {
        doc.render_into(0, 150.0, &mut buf).unwrap();
    }
}
