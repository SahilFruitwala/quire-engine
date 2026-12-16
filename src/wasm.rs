//! Thin `wasm-bindgen` exports for `quire-engine`.

use wasm_bindgen::prelude::*;

use crate::text::text_items_to_json;
use crate::{Document, EngineError, RenderedPage};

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

#[wasm_bindgen]
pub struct WasmDocument {
    inner: Document,
}

#[wasm_bindgen]
impl WasmDocument {
    #[wasm_bindgen(constructor)]
    pub fn open(data: &[u8], password: Option<String>) -> Result<WasmDocument, JsValue> {
        let doc = Document::open(data.to_vec(), password.as_deref()).map_err(to_js_err)?;
        Ok(WasmDocument { inner: doc })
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

    #[wasm_bindgen(js_name = textJson)]
    pub fn text_json(&self, page: usize) -> Result<String, JsValue> {
        let items = self.inner.text(page).map_err(to_js_err)?;
        Ok(text_items_to_json(&items))
    }
}
