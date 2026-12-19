//! Thin `wasm-bindgen` exports for the complete `quire-engine` PDF engine.

use wasm_bindgen::prelude::*;

use crate::annots::{ImageStamp, NewAnnotation, TextStamp, annotations_to_json};
use crate::forms::form_fields_to_json;
use crate::ops::{
    Metadata, OutlineItem, SaveOptions, metadata_to_json, outline_to_json, search_matches_to_json,
};
use crate::text::text_items_to_json;
use crate::{
    Document, EngineError, ImageOptions, ImagesOptions, PageSizeSpec, PaperSize, RedactOptions,
    RenderBuffer, RenderedPage, TargetOptions,
};

fn to_js_err(err: EngineError) -> JsValue {
    JsValue::from_str(&format!("{}:{}", err.code(), err))
}

#[wasm_bindgen]
pub struct WasmRenderedPage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

#[wasm_bindgen]
impl WasmRenderedPage {
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Take ownership of the RGBA8 pixel buffer (copies once into a JS `Uint8Array`).
    #[wasm_bindgen(js_name = takeData)]
    pub fn take_data(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.rgba)
    }
}

/// Result of `saveToTarget`: the bytes plus which ladder step produced them.
#[wasm_bindgen]
pub struct WasmTargetResult {
    bytes: Vec<u8>,
    step: Option<u32>,
    fits: bool,
}

#[wasm_bindgen]
impl WasmTargetResult {
    /// Take ownership of the saved PDF bytes (copies once into a JS `Uint8Array`).
    #[wasm_bindgen(js_name = takeBytes)]
    pub fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }

    /// 1-based ladder step, or `undefined` for lossless.
    #[wasm_bindgen(getter)]
    pub fn step(&self) -> Option<u32> {
        self.step
    }

    #[wasm_bindgen(getter)]
    pub fn fits(&self) -> bool {
        self.fits
    }
}

#[wasm_bindgen]
pub struct WasmDocument {
    inner: Document,
    /// Reusable RGBA8 output buffer for `renderToBuffer`. JS reads it in place through WASM memory,
    /// so the allocation lives here (safe Rust) rather than in a JS-owned array.
    render_buf: RenderBuffer,
}

#[wasm_bindgen]
impl WasmDocument {
    #[wasm_bindgen(constructor)]
    pub fn open(data: Vec<u8>, password: Option<String>) -> Result<WasmDocument, JsValue> {
        let doc = Document::open(data, password.as_deref()).map_err(to_js_err)?;
        Ok(WasmDocument {
            inner: doc,
            render_buf: RenderBuffer::new(),
        })
    }

    #[wasm_bindgen(getter, js_name = pageCount)]
    pub fn page_count(&self) -> usize {
        self.inner.page_count()
    }

    #[wasm_bindgen(js_name = pageSize)]
    pub fn page_size(&self, page: usize) -> Result<Box<[f32]>, JsValue> {
        let size = self.inner.page_size(page).map_err(to_js_err)?;
        Ok(Box::new([size.width, size.height]))
    }

    pub fn render(&self, page: usize, dpi: f32) -> Result<WasmRenderedPage, JsValue> {
        let RenderedPage {
            width,
            height,
            rgba,
        } = self.inner.render(page, dpi).map_err(to_js_err)?;
        Ok(WasmRenderedPage {
            width,
            height,
            rgba,
        })
    }

    /// Render into this document's reusable buffer, with no copy out of WASM memory.
    ///
    /// Returns `[ptr, byteLength, width, height]`: the pixels are `byteLength` bytes of straight
    /// RGBA8 at byte offset `ptr` of the module's linear memory. They stay valid only until the next
    /// call that renders into this buffer, `releaseRenderBuffer`, `free`, or anything that grows
    /// memory (which detaches `memory.buffer`); the JS layer turns this into a typed-array view.
    /// `maxBytes`, when given, rejects a render that would not fit before any drawing starts.
    #[wasm_bindgen(js_name = renderToBuffer)]
    pub fn render_to_buffer(
        &mut self,
        page: usize,
        dpi: f32,
        max_bytes: Option<usize>,
    ) -> Result<Box<[u32]>, JsValue> {
        if let Some(max) = max_bytes {
            let (w, h) = self.inner.render_size(page, dpi).map_err(to_js_err)?;
            let needed = w as usize * h as usize * 4;
            if needed > max {
                return Err(to_js_err(EngineError::InvalidArgument(format!(
                    "output buffer holds {max} bytes but a {w}x{h} render needs {needed}"
                ))));
            }
        }
        let (width, height) = self
            .inner
            .render_into_buffer(page, dpi, &mut self.render_buf)
            .map_err(to_js_err)?;
        Ok(Box::new([
            self.render_buf.data.as_ptr() as usize as u32,
            self.render_buf.data.len() as u32,
            width,
            height,
        ]))
    }

    /// Pixel size `[width, height]` that `render` / `renderToBuffer` produce for `page` at `dpi`.
    #[wasm_bindgen(js_name = renderSize)]
    pub fn render_size(&self, page: usize, dpi: f32) -> Result<Box<[u32]>, JsValue> {
        let (w, h) = self.inner.render_size(page, dpi).map_err(to_js_err)?;
        Ok(Box::new([w, h]))
    }

    /// Free the reusable render buffer (the next `renderToBuffer` allocates a new one).
    #[wasm_bindgen(js_name = releaseRenderBuffer)]
    pub fn release_render_buffer(&mut self) {
        self.render_buf.release();
    }

    /// Drop the document's cached fonts, glyphs and text boxes (see `Document::clear_cache`).
    #[wasm_bindgen(js_name = clearCache)]
    pub fn clear_cache(&self) {
        self.inner.clear_cache();
    }

    #[wasm_bindgen(js_name = textJson)]
    pub fn text_json(&self, page: usize) -> Result<String, JsValue> {
        let items = self.inner.text(page).map_err(to_js_err)?;
        Ok(text_items_to_json(&items))
    }

    #[wasm_bindgen(js_name = metadataJson)]
    pub fn metadata_json(&self) -> String {
        metadata_to_json(&self.inner.metadata())
    }

    #[wasm_bindgen(js_name = outlineJson)]
    pub fn outline_json(&self) -> String {
        outline_to_json(&self.inner.outline())
    }

    #[wasm_bindgen(js_name = searchJson)]
    pub fn search_json(&self, query: &str, case_sensitive: bool) -> Result<String, JsValue> {
        let hits = self
            .inner
            .search(query, case_sensitive)
            .map_err(to_js_err)?;
        Ok(search_matches_to_json(&hits))
    }

    #[wasm_bindgen(js_name = formFieldsJson)]
    pub fn form_fields_json(&self) -> String {
        form_fields_to_json(&self.inner.form_fields())
    }

    #[wasm_bindgen(js_name = annotationsJson)]
    pub fn annotations_json(&self, page: usize) -> Result<String, JsValue> {
        let annots = self.inner.annotations(page).map_err(to_js_err)?;
        Ok(annotations_to_json(&annots))
    }

    pub fn save(&self, compress: bool) -> Result<Vec<u8>, JsValue> {
        self.inner.save(SaveOptions { compress }).map_err(to_js_err)
    }

    /// `save` with lossy image recompression. `0` for `max_dpi`, `bilevel` and `min_ssim` means
    /// "off".
    #[wasm_bindgen(js_name = saveWithImages)]
    #[allow(clippy::too_many_arguments)]
    pub fn save_with_images(
        &self,
        compress: bool,
        quality: u8,
        max_dpi: u32,
        grayscale: bool,
        bilevel: u32,
        min_ssim: u32,
        min_quality: u8,
    ) -> Result<Vec<u8>, JsValue> {
        let images = ImageOptions {
            quality,
            max_dpi: (max_dpi > 0).then_some(max_dpi),
            grayscale,
            bilevel: (bilevel > 0).then_some(bilevel),
            min_ssim: (min_ssim > 0).then(|| min_ssim.min(1000) as u16),
            min_quality,
        };
        self.inner
            .save_with_images(SaveOptions { compress }, &images)
            .map_err(to_js_err)
    }

    /// Save with the gentlest settings that fit `target` bytes (a JS number).
    #[wasm_bindgen(js_name = saveToTarget)]
    pub fn save_to_target(
        &self,
        target: f64,
        grayscale: bool,
    ) -> Result<WasmTargetResult, JsValue> {
        if !target.is_finite() || target < 0.0 {
            return Err(to_js_err(EngineError::InvalidArgument(
                "target must be a non-negative finite number of bytes".to_string(),
            )));
        }
        let r = self
            .inner
            .save_to_target(&TargetOptions {
                target: target as u64,
                grayscale,
            })
            .map_err(to_js_err)?;
        Ok(WasmTargetResult {
            bytes: r.bytes,
            step: r.step.map(|s| s as u32),
            fits: r.fits,
        })
    }

    #[wasm_bindgen(js_name = extractPages)]
    pub fn extract_pages(&self, pages: &[u32], compress: bool) -> Result<Vec<u8>, JsValue> {
        let sel: Vec<usize> = pages.iter().map(|&p| p as usize).collect();
        Document::merge(&[(&self.inner, Some(&sel))], SaveOptions { compress }).map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = rotatePages)]
    pub fn rotate_pages(
        &self,
        pages: &[u32],
        degrees: &[i32],
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        if pages.len() != degrees.len() {
            return Err(to_js_err(EngineError::InvalidArgument(
                "pages and degrees lengths must match".to_string(),
            )));
        }
        let rots: Vec<(usize, i32)> = pages
            .iter()
            .zip(degrees.iter())
            .map(|(&p, &d)| (p as usize, d))
            .collect();
        self.inner
            .rotate_pages(&rots, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = cropPage)]
    pub fn crop_page(
        &self,
        page: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        self.inner
            .crop_page(page, [x, y, w, h], SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = insertBlankPage)]
    pub fn insert_blank_page(
        &self,
        at: usize,
        width: f32,
        height: f32,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        self.inner
            .insert_blank_page(at, width, height, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = setMetadata)]
    #[allow(clippy::too_many_arguments)]
    pub fn set_metadata(
        &self,
        title: Option<String>,
        author: Option<String>,
        subject: Option<String>,
        keywords: Option<String>,
        creator: Option<String>,
        producer: Option<String>,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        let meta = Metadata {
            title,
            author,
            subject,
            keywords,
            creator,
            producer,
        };
        self.inner
            .set_metadata(&meta, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = fillForm)]
    pub fn fill_form(
        &self,
        names: Vec<String>,
        values: Vec<String>,
        flatten: bool,
        compress: bool,
        font: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, JsValue> {
        if names.len() != values.len() {
            return Err(to_js_err(EngineError::InvalidArgument(
                "names and values lengths must match".to_string(),
            )));
        }
        let pairs: Vec<(String, String)> = names.into_iter().zip(values).collect();
        self.inner
            .fill_form_with_font(&pairs, flatten, font.as_deref(), SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = deleteAnnotation)]
    pub fn delete_annotation(
        &self,
        page: usize,
        annot_index: usize,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        self.inner
            .delete_annotation(page, annot_index, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = stampText)]
    #[allow(clippy::too_many_arguments)]
    pub fn stamp_text(
        &self,
        page: usize,
        text: String,
        x: f32,
        y: f32,
        size: f32,
        r: f32,
        g: f32,
        b: f32,
        opacity: f32,
        rotation: f32,
        compress: bool,
        font: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, JsValue> {
        let stamp = TextStamp {
            text,
            x,
            y,
            size,
            color: [r, g, b],
            opacity,
            rotation,
        };
        self.inner
            .stamp_text_with_font(page, &stamp, font.as_deref(), SaveOptions { compress })
            .map_err(to_js_err)
    }

    /// `items_json` is the item list built by `js/index.js`; image and font bytes travel in `blob`
    /// as `[offset, length]` ranges (see `draw::parse_draw_items_json`).
    #[wasm_bindgen(js_name = draw)]
    pub fn draw(&self, items_json: &str, blob: &[u8], compress: bool) -> Result<Vec<u8>, JsValue> {
        let items = crate::draw::parse_draw_items_json(items_json, blob).map_err(to_js_err)?;
        self.inner
            .draw(&items, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = setOutline)]
    pub fn set_outline(
        &self,
        titles: Vec<String>,
        pages: &[i32],
        depths: &[u32],
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        if titles.len() != pages.len() || titles.len() != depths.len() {
            return Err(to_js_err(EngineError::InvalidArgument(
                "outline titles, pages, and depths lengths must match".to_string(),
            )));
        }
        let items = rebuild_outline_from_flat(&titles, pages, depths);
        self.inner
            .set_outline(&items, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = stampImage)]
    #[allow(clippy::too_many_arguments)]
    pub fn stamp_image(
        &self,
        page: usize,
        bytes: &[u8],
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        let stamp = ImageStamp {
            bytes: bytes.to_vec(),
            x,
            y,
            w,
            h,
        };
        self.inner
            .stamp_image(page, &stamp, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = redact)]
    pub fn redact(
        &self,
        pages: &[u32],
        rects_flat: &[f32],
        r: f32,
        g: f32,
        b: f32,
        compress: bool,
        images: bool,
        vectors: bool,
    ) -> Result<Vec<u8>, JsValue> {
        if rects_flat.len() != pages.len() * 4 {
            return Err(to_js_err(EngineError::InvalidArgument(
                "rects_flat must have length pages.length * 4".to_string(),
            )));
        }
        let mut by_page: std::collections::BTreeMap<usize, Vec<[f32; 4]>> =
            std::collections::BTreeMap::new();
        for (i, &p) in pages.iter().enumerate() {
            let base = i * 4;
            by_page.entry(p as usize).or_default().push([
                rects_flat[base],
                rects_flat[base + 1],
                rects_flat[base + 2],
                rects_flat[base + 3],
            ]);
        }
        let list: Vec<(usize, Vec<[f32; 4]>)> = by_page.into_iter().collect();
        self.inner
            .redact_with(
                &list,
                [r, g, b],
                SaveOptions { compress },
                RedactOptions { images, vectors },
            )
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = addSimpleAnnotation)]
    #[allow(clippy::too_many_arguments)]
    pub fn add_simple_annotation(
        &self,
        page: usize,
        kind: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        text: Option<String>,
        size: f32,
        compress: bool,
        font: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, JsValue> {
        let annot = match kind {
            "highlight" => NewAnnotation::Highlight {
                rect: [x, y, w, h],
                color: [r, g, b],
                contents: text,
            },
            "underline" => NewAnnotation::Underline {
                rect: [x, y, w, h],
                color: [r, g, b],
                contents: text,
            },
            "strikeout" => NewAnnotation::StrikeOut {
                rect: [x, y, w, h],
                color: [r, g, b],
                contents: text,
            },
            "note" => NewAnnotation::Note {
                x,
                y,
                contents: text.unwrap_or_default(),
                color: [r, g, b],
            },
            "square" | "rect" => NewAnnotation::Square {
                rect: [x, y, w, h],
                color: [r, g, b],
                border_width: size,
            },
            "freetext" => NewAnnotation::FreeText {
                rect: [x, y, w, h],
                text: text.unwrap_or_default(),
                font_size: size,
                color: [r, g, b],
            },
            other => {
                return Err(to_js_err(EngineError::InvalidArgument(format!(
                    "unsupported annotation kind: {other}"
                ))));
            }
        };
        self.inner
            .add_annotations_with_font(page, &[annot], font.as_deref(), SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = addInkAnnotation)]
    #[allow(clippy::too_many_arguments)]
    pub fn add_ink_annotation(
        &self,
        page: usize,
        stroke_lengths: &[u32],
        points_flat: &[f32],
        r: f32,
        g: f32,
        b: f32,
        width: f32,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        let mut strokes = Vec::with_capacity(stroke_lengths.len());
        let mut cursor = 0usize;
        for &len in stroke_lengths {
            let needed = (len as usize) * 2;
            if cursor + needed > points_flat.len() {
                return Err(to_js_err(EngineError::InvalidArgument(
                    "ink points_flat shorter than stroke_lengths".to_string(),
                )));
            }
            let mut pts = Vec::with_capacity(len as usize);
            for i in 0..(len as usize) {
                pts.push([points_flat[cursor + i * 2], points_flat[cursor + i * 2 + 1]]);
            }
            cursor += needed;
            strokes.push(pts);
        }
        let annot = NewAnnotation::Ink {
            strokes,
            color: [r, g, b],
            width,
        };
        self.inner
            .add_annotations(page, &[annot], SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = pageLabelsJson)]
    pub fn page_labels_json(&self) -> String {
        crate::labels::page_labels_to_json(&self.inner.page_labels())
    }

    #[wasm_bindgen(js_name = pageLabel)]
    pub fn page_label(&self, page: usize) -> Result<String, JsValue> {
        self.inner.page_label(page).map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = setPageLabels)]
    pub fn set_page_labels(
        &self,
        pages: &[u32],
        styles: Vec<String>,
        prefixes: Vec<String>,
        starts: &[u32],
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        if pages.len() != styles.len()
            || pages.len() != prefixes.len()
            || pages.len() != starts.len()
        {
            return Err(to_js_err(EngineError::InvalidArgument(
                "page label parallel arrays must have equal length".to_string(),
            )));
        }
        let mut ranges = Vec::with_capacity(pages.len());
        for i in 0..pages.len() {
            let style = crate::PageLabelStyle::from_code(&styles[i]).map_err(to_js_err)?;
            let prefix = if prefixes[i].is_empty() {
                None
            } else {
                Some(prefixes[i].clone())
            };
            ranges.push(crate::PageLabelRange {
                page: pages[i] as usize,
                style,
                prefix,
                start: starts[i],
            });
        }
        self.inner
            .set_page_labels(&ranges, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = attachmentsJson)]
    pub fn attachments_json(&self) -> String {
        crate::attachments::attachments_to_json(&self.inner.attachments())
    }

    #[wasm_bindgen(js_name = attachmentBytes)]
    pub fn attachment_bytes(&self, name: &str) -> Result<Vec<u8>, JsValue> {
        self.inner.attachment_bytes(name).map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = addAttachment)]
    pub fn add_attachment(
        &self,
        name: &str,
        data: &[u8],
        mime: Option<String>,
        description: Option<String>,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        self.inner
            .add_attachment(
                name,
                data,
                mime.as_deref(),
                description.as_deref(),
                SaveOptions { compress },
            )
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = removeAttachment)]
    pub fn remove_attachment(&self, name: &str, compress: bool) -> Result<Vec<u8>, JsValue> {
        self.inner
            .remove_attachment(name, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = encrypt)]
    pub fn encrypt(
        &self,
        user_password: &str,
        owner_password: &str,
        allow_print: bool,
        allow_modify: bool,
        allow_copy: bool,
        allow_annotate: bool,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        let opts = crate::EncryptOptions {
            user_password: user_password.to_string(),
            owner_password: owner_password.to_string(),
            permissions: crate::Permissions {
                print: allow_print,
                modify: allow_modify,
                copy: allow_copy,
                annotate: allow_annotate,
            },
        };
        self.inner
            .encrypt(&opts, SaveOptions { compress })
            .map_err(to_js_err)
    }

    #[wasm_bindgen(js_name = signaturesJson)]
    pub fn signatures_json(&self) -> String {
        crate::signatures::signatures_to_json(&self.inner.signatures())
    }
}

/// Multi-document merge builder so JS can merge arbitrary documents without re-parsing.
#[wasm_bindgen]
pub struct WasmMerger {
    docs: Vec<(Document, Option<Vec<usize>>)>,
}

#[wasm_bindgen]
impl WasmMerger {
    #[wasm_bindgen(constructor)]
    pub fn new() -> WasmMerger {
        WasmMerger { docs: Vec::new() }
    }

    #[wasm_bindgen(js_name = addBytes)]
    pub fn add_bytes(
        &mut self,
        data: Vec<u8>,
        password: Option<String>,
        pages: Option<Vec<u32>>,
    ) -> Result<(), JsValue> {
        let doc = Document::open(data, password.as_deref()).map_err(to_js_err)?;
        let sel = pages.map(|v| v.into_iter().map(|p| p as usize).collect());
        self.docs.push((doc, sel));
        Ok(())
    }

    pub fn finish(&self, compress: bool) -> Result<Vec<u8>, JsValue> {
        let refs: Vec<(&Document, Option<&[usize]>)> = self
            .docs
            .iter()
            .map(|(d, sel)| (d, sel.as_deref()))
            .collect();
        Document::merge(&refs, SaveOptions { compress }).map_err(to_js_err)
    }
}

/// Collects the images for `fromImages` so JS can hand them over one at a time.
#[wasm_bindgen]
pub struct WasmImageList {
    images: Vec<Vec<u8>>,
}

#[wasm_bindgen]
impl WasmImageList {
    #[wasm_bindgen(constructor)]
    pub fn new() -> WasmImageList {
        WasmImageList { images: Vec::new() }
    }

    pub fn add(&mut self, data: Vec<u8>) {
        self.images.push(data);
    }

    /// `page_size` is `"image"`, a paper name (`a4`, `a3`, `a5`, `letter`, `legal`) or
    /// `"custom"`, which uses `width` and `height` (points).
    pub fn finish(
        &self,
        page_size: &str,
        width: f32,
        height: f32,
        margin: f32,
        dpi: f32,
        compress: bool,
    ) -> Result<Vec<u8>, JsValue> {
        let page_size = match page_size {
            "image" => PageSizeSpec::Image,
            "custom" => PageSizeSpec::Custom(width, height),
            name => PageSizeSpec::Named(PaperSize::from_name(name).ok_or_else(|| {
                to_js_err(EngineError::InvalidArgument(format!(
                    "unknown page size \"{name}\""
                )))
            })?),
        };
        let refs: Vec<&[u8]> = self.images.iter().map(Vec::as_slice).collect();
        let opts = ImagesOptions {
            page_size,
            margin,
            dpi,
            save: SaveOptions { compress },
        };
        Document::from_images(&refs, &opts).map_err(to_js_err)
    }
}

/// The module's linear memory (`WebAssembly.Memory`), for building views over `renderToBuffer` output.
#[wasm_bindgen(js_name = wasmMemory)]
pub fn wasm_memory() -> JsValue {
    wasm_bindgen::memory()
}

#[wasm_bindgen(js_name = createBlankPdf)]
pub fn create_blank_pdf(width: f32, height: f32) -> Result<Vec<u8>, JsValue> {
    Document::create_blank(width, height).map_err(to_js_err)
}

fn rebuild_outline_from_flat(titles: &[String], pages: &[i32], depths: &[u32]) -> Vec<OutlineItem> {
    fn build_at(
        titles: &[String],
        pages: &[i32],
        depths: &[u32],
        idx: &mut usize,
        min_depth: u32,
    ) -> Vec<OutlineItem> {
        let mut out: Vec<OutlineItem> = Vec::new();
        while *idx < titles.len() && depths[*idx] >= min_depth {
            let cur_depth = depths[*idx];
            if cur_depth > min_depth && !out.is_empty() {
                let children = build_at(titles, pages, depths, idx, cur_depth);
                if let Some(last) = out.last_mut() {
                    last.children.extend(children);
                }
                continue;
            }
            let title = titles[*idx].clone();
            let page = if pages[*idx] >= 0 {
                Some(pages[*idx] as usize)
            } else {
                None
            };
            *idx += 1;
            let children = if *idx < titles.len() && depths[*idx] > cur_depth {
                build_at(titles, pages, depths, idx, cur_depth + 1)
            } else {
                Vec::new()
            };
            out.push(OutlineItem {
                title,
                page,
                children,
            });
        }
        out
    }

    let mut idx = 0;
    build_at(titles, pages, depths, &mut idx, 0)
}
