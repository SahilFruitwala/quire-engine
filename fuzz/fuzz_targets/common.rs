use quire_engine::Document;

/// Pages at most this many pixels are rendered, so huge MediaBoxes do not just measure memory.
const MAX_PIXELS: u64 = 1 << 21;

/// Open, then render and extract text from the first pages, like a viewer would.
pub fn exercise(doc: &Document) {
    for page in 0..doc.page_count().min(2) {
        let _ = doc.page_size(page);
        if let Ok((w, h)) = doc.render_size(page, 36.0)
            && (w as u64) * (h as u64) <= MAX_PIXELS
        {
            let _ = doc.render(page, 36.0);
        }
        let _ = doc.text(page);
        let _ = doc.annotations(page);
    }
    let _ = doc.metadata();
    let _ = doc.outline();
    let _ = doc.form_fields();
    let _ = doc.page_labels();
    let _ = doc.attachments();
    let _ = doc.signatures();
}
