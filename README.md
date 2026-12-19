# quire-engine

A PDF render, text and editing engine for [Quire](https://github.com/SahilFruitwala/quire), built on [`hayro`](https://github.com/LaurenzV/hayro) 0.10 and compiled to WebAssembly. It opens PDFs (including encrypted ones), renders pages to RGBA pixels, extracts and searches positioned text, and produces edited PDFs: merge/split/rotate/crop, stamps, annotations, form filling, true redaction, attachments, page labels, AES-128 encryption and lossy image optimization. It is pure Rust with no native dependencies, so the same code runs in Node, browsers, Web Workers and as a normal Rust crate.

Page indices are always 0-based. Coordinates are in PDF points (1 pt = 1/72 in) in the upright page frame with a top-left origin (Y grows downward). Editing methods never mutate the open document; they return the bytes of a new PDF.

## Install and build

Prerequisites:

- Rust stable (1.92 or newer) with the `wasm32-unknown-unknown` target: `rustup target add wasm32-unknown-unknown`
- `wasm-bindgen-cli` at exactly 0.2.130: `cargo install wasm-bindgen-cli --version 0.2.130 --locked`
- Node.js 22 or newer
- `wasm-opt` (Binaryen) on `PATH`; `scripts/build-wasm.sh` requires it for the release WASM build (Homebrew: `brew install binaryen`)

```sh
npm run build:wasm
```

This builds the `wasm-release` Cargo profile, runs `wasm-bindgen --target web`, and copies `js/*.js` and `js/*.d.ts` next to the generated glue. Everything lands in `pkg/` (git-ignored): `quire_engine_bg.wasm`, `quire_engine.js`, `index.js`, `node.js`, `worker.js`, `worker-client.js` and the `.d.ts` files. `package.json` exports point into `pkg/`, so run the build before packing or testing.

## Quick start

### Node

The `node` export initializes the WASM module synchronously on import, so `init()` is not needed.

```js
import { readFileSync, writeFileSync } from "node:fs";
import { open } from "quire-engine";

const doc = open(readFileSync("input.pdf"), { password: "optional" });
try {
  console.log(doc.pageCount, doc.pageSize(0));

  const { width, height, data } = doc.render(0, 150); // straight RGBA8, width*height*4 bytes
  const items = doc.text(0);                          // [{ str, x, y, w, h }, ...]
  const hits = doc.search("invoice");                 // [{ page, str, x, y, w, h }, ...]

  const stamped = doc.stampText(0, { text: "DRAFT", x: 72, y: 72, size: 48, opacity: 0.3, rotation: 45 });
  writeFileSync("out.pdf", stamped);
} finally {
  doc.free(); // release WASM memory (EngineDocument also implements Symbol.dispose)
}
```

### Browser

The WASM binary uses SIMD (`simd128`), so it needs Chrome 91, Firefox 89 or Safari 16.4 or newer.

Initialize once before opening documents. `init()` accepts a URL, `Response`, `BufferSource` or `WebAssembly.Module`; with no argument it fetches `quire_engine_bg.wasm` next to the module.

```js
import { init, open } from "quire-engine";

await init();
const bytes = new Uint8Array(await file.arrayBuffer());
const doc = open(bytes);
const page = doc.render(0, 96);
ctx.putImageData(new ImageData(new Uint8ClampedArray(page.data), page.width, page.height), 0, 0);
```

### Rendering without copies

`render()` copies the finished bitmap out of WASM memory into a new JS array (8.4 MB for a Letter page at 150 dpi). For viewers that draw straight to a canvas, two methods avoid that:

```js
// Zero copy: a view into WASM memory, consumed immediately.
const { width, height, data } = doc.renderView(0, 150);
ctx.putImageData(new ImageData(data, width, height), 0, 0);

// Reusable buffer: no allocation per page, and the result is yours to keep.
const { width: w, height: h } = doc.renderSize(0, 150);
const image = new ImageData(w, h);
doc.renderInto(0, 150, image.data);
ctx.putImageData(image, 0, 0);
```

`renderView` validity rules:

- `data` is only valid until the next call into the engine. The next `renderView` / `renderInto` on the same document overwrites it, and any call that grows WASM memory detaches it (its `length` becomes 0). Use it or `data.slice()` it immediately, and never hold it across an `await` that may call the engine.
- The view is created from the current `memory.buffer` on every call, so it is always valid when returned. Do not cache `data.buffer`.
- Use `render()` or `renderInto()` for pixels you want to keep.
- Each document keeps one reusable output buffer, sized to its largest render so far. Call `releaseRenderBuffer()` after a one-off large render to give the memory back.

In the Web Worker client, `renderView` does not exist (a view into the worker's memory cannot be sent). `renderInto(page, dpi, out)` there transfers `out`'s `ArrayBuffer` to the worker and back: the `out` you pass is detached, and you keep rendering by passing the returned `data` (or `data.buffer`) to the next call. A `SharedArrayBuffer` is rejected, and a failed render discards the transferred buffer.

### Caching and memory

Each document keeps one render cache and one text cache for its whole lifetime, shared by `render*`, `text` and `search`. A font embedded in every page is inflated and parsed once, and glyph bitmaps and glyph boxes are reused, which makes rendering or extracting a long document page by page substantially faster. The caches are an optimization only: output is byte-identical to a freshly opened document, and a document is never affected by another document's cache.

- The caches are rebuilt from empty after 64 pages (counted separately for rendering and for text extraction), so memory stays bounded on long documents. WASM memory never shrinks, but the freed space is reused.
- `doc.clearCache()` drops them immediately; `free()` drops them too. Editing methods return new bytes, so edits show up in the document you open from those bytes, never in a stale cache.
- In Rust, `Document` holds these caches (which contain `Rc`s) next to its `Pdf`, so it is no longer `Send` or `Sync`; open one `Document` per thread. `Document::clear_cache()` is the Rust equivalent. This crate depends on `self_cell` (Apache-2.0 option) for the safe self-referential storage.

### Web Worker

`quire-engine/worker` is the worker script and `quire-engine/worker-client` is a promise-based client that forwards every call to it. Binary results are transferred, not copied.

```js
import { EngineWorkerClient } from "quire-engine/worker-client";

const client = new EngineWorkerClient();         // or new EngineWorkerClient(workerUrl)
const doc = await client.open(bytes, { password: "optional" });
const page = await doc.render(0, 150);
const pdf = await doc.redact([{ page: 0, rects: [[72, 100, 200, 20]] }]);
await doc.free();
client.terminate();
```

The default worker URL is `./worker.js` relative to `worker-client.js`. When a bundler does not preserve that layout, pass your own URL.

## API reference

Types live in `js/index.d.ts` (shipped as `pkg/index.d.ts`). In the worker client, every document method has the same signature but returns a `Promise`. `SaveOptions` is `{ compress?: boolean }` (lossless Flate compression of unfiltered streams plus unreachable-object cleanup); every editing method accepts it as its last argument.

### Module functions

| Function | Notes |
| --- | --- |
| `init(input?)` | Load the WASM module (browser/bundler). No-op on Node. Safe to call repeatedly. |
| `open(data, { password? })` | Returns an `EngineDocument`. Accepts `Uint8Array` or `ArrayBuffer`. |
| `merge(inputs, options?)` | Each input is bytes or `{ data, password?, pages? }` (0-based page selection and order). Merging, splitting, extracting and reordering all use this path. |
| `createBlank(width?, height?)` | A one-page blank PDF. |
| `fromImages(images, options?)` | One page per image, in order. Images are `Uint8Array` or `ArrayBuffer` (JPEG, PNG, BMP, GIF; detected by signature). See [Images to PDF](#images-to-pdf). |

### Images to PDF

```js
const pdf = fromImages([jpegBytes, pngBytes], {
  pageSize: "a4",   // "image" (default) | "a4" | "a3" | "a5" | "letter" | "legal" | [width, height] in points
  margin: 18,       // points on every side, default 0
  dpi: 96,          // for images without their own resolution, default 96
  compress: false,  // SaveOptions
});
```

- `pageSize: "image"`: each page is the image's pixel size at its own resolution (JFIF density, PNG `pHYs`, BMP) or `dpi`, plus `margin` on every side. A page side over 14,400 pt scales the whole page down uniformly.
- A paper name or `[width, height]`: the page is turned to match each image (landscape for a landscape image, portrait for portrait; a square image keeps the orientation you gave), and the image is scaled up or down to fit inside the margins, centred, keeping its aspect ratio. Paper sizes: A4 595.28x841.89, A3 841.89x1190.55, A5 419.53x595.28, Letter 612x792, Legal 612x1008 (points).
- JPEG (baseline, extended and progressive; 8-bit gray, RGB or CMYK) is embedded byte for byte as `/DCTDecode`; Adobe CMYK JPEGs get the `/Decode` inversion they need. Lossless, hierarchical, arithmetic-coded and 12-bit JPEGs are `unsupported`.
- PNG gray, RGB and palette images (any bit depth, `tRNS` colour keys included) keep their compressed data; interlaced PNGs and PNGs with an alpha channel or palette transparency are decoded to 8-bit with a soft mask when something is see-through. Corrupt or truncated PNGs fail up front.
- BMP (uncompressed 8-bit palette, 24-bit, 32-bit) and the first frame of a GIF are decoded. TIFF, WebP, HEIC and anything unrecognised is `unsupported`.
- EXIF orientation (JPEG `APP1`, PNG `eXIf`) is applied by the placement matrix, never by re-encoding; the page has the displayed size.
- Errors about one image start with `image N:` (0-based). An empty list, a negative margin, `dpi <= 0`, a non-finite or non-positive page size and margins that leave no room are `invalid-argument`.

### Reading

| Method | Returns |
| --- | --- |
| `pageCount` | Number of pages. |
| `pageSize(page)` | `{ width, height }` in points, upright (accounts for `/CropBox`, `/Rotate`, `/UserUnit`). |
| `render(page, dpi = 150)` | `{ width, height, data }`, RGBA8 on an opaque white background (alpha is always 255, so straight and premultiplied are identical). `data` is a new `Uint8Array` you own. Output is capped at 16384 px per axis. |
| `renderAll(dpi = 150, { pages? })` | `[{ page, width, height, data }]`: every page in order, or the 0-based `pages` given (any order, repeats allowed), each rendered as `render` does. The page list is checked before anything is drawn. Every bitmap is held at once (8.4 MB for a Letter page at 150 dpi), so loop over `render` for long documents. In the worker client it is one round trip and every buffer is transferred. |
| `renderView(page, dpi = 150)` | `{ width, height, data }` with no copy: `data` is a `Uint8ClampedArray` view into WASM memory over a buffer the document reuses. See "Rendering without copies". |
| `renderInto(page, dpi, out)` | Renders into your own reusable buffer (`Uint8Array`, `Uint8ClampedArray` such as `ImageData.data`, or `ArrayBuffer`) of at least `width * height * 4` bytes; returns `{ width, height, data }` where `data` views the first `width * height * 4` bytes of `out`. Throws `invalid-argument` before drawing if `out` is too small. |
| `renderSize(page, dpi = 150)` | `{ width, height }` in pixels that the render methods produce, so you can size `out` first. |
| `releaseRenderBuffer()` | Frees the buffer `renderView` / `renderInto` keep inside the document (it is also freed by `free()`). |
| `clearCache()` | Drops the document's cached fonts, glyph bitmaps and text boxes (see "Caching and memory"). Output never changes; the next call rebuilds what it needs. |
| `text(page)` | `TextItem[]`: `{ str, x, y, w, h }`. |
| `search(query, { caseSensitive? })` | `SearchMatch[]` across the whole document (`TextItem` plus `page`). |
| `metadata()` | `{ title, author, subject, keywords, creator, producer }` (each `string \| null`). |
| `outline()` | `OutlineItem[]`: `{ title, page \| null, children }`. |
| `formFields()` | `FormField[]`: `{ name, kind, value, page, rect, readOnly }`. |
| `annotations(page)` | `AnnotationInfo[]`: `{ kind, rect, contents, uri, destPage }`. |
| `pageLabels()` / `pageLabel(page)` | Label ranges / the display label of one page. |
| `attachments()` / `attachmentBytes(name)` | Embedded files (`{ name, filename, description, mime, size }`) / raw bytes. |
| `signatures()` | `SignatureInfo[]` (inspection only, see Signatures). |

### Page operations

All return new PDF bytes (`Uint8Array`).

| Method | Notes |
| --- | --- |
| `extractPages(pages, options?)` | Keeps the listed pages, in that order. |
| `reorderPages(order, options?)` | Alias of `extractPages`. |
| `deletePages(pages, options?)` | Removes the listed pages. |
| `rotatePages([{ page, degrees }], options?)` | Multiples of 90. |
| `cropPage(page, [x, y, w, h], options?)` | Upright top-left rectangle in points. |
| `insertBlankPage(at, width, height, options?)` | `at` in `0..=pageCount`. |

### Metadata, outlines and page labels

| Method | Notes |
| --- | --- |
| `setMetadata(partialMetadata, options?)` | Partial update of `/Info`: a key you pass a non-empty string for is set; a key that is omitted, `undefined` or `null` is left exactly as it was; an empty string removes the key. Other `/Info` entries (`CreationDate`, `ModDate`, custom keys) are carried over unchanged, and nothing (not even `ModDate` or `Producer`) is stamped implicitly. In Rust, `set_metadata` takes a `Metadata` with the same meaning for `None` / `Some("")` / `Some(text)`. |
| `setOutline(items, options?)` | Replaces the bookmark tree with `OutlineItem[]`. |
| `setPageLabels(ranges, options?)` | `{ page, style?: "D" \| "R" \| "r" \| "A" \| "a" \| "", prefix?, start? }[]`. |

### Stamps and watermarks

- `stampText(page, { text, x, y, size = 12, color = [0,0,0], opacity = 1, rotation = 0, font? }, options?)`. Use `opacity` and `rotation` for watermarks.
- `stampImage(page, { bytes, x, y, w, h }, options?)` places a JPEG or PNG.

### Drawing marks in bulk

`draw(items, options?)` bakes many items onto many pages into the page content and saves once, where `stampText` / `stampImage` each re-save the whole document for one item. Coordinates are upright page points with a top-left origin (Y grows downward), the same as the stamps, so rotated pages and crop boxes are handled for you. Items on a page are painted in array order (later on top); each touched page gets one content stream appended, with its original content isolated in `q ... Q` so leftover graphics state in the source cannot move the overlay.

```js
const out = doc.draw([
  // arrow: a line plus a head
  { page: 0, kind: "path", stroke: [0.8, 0, 0], width: 3, cap: "round", join: "round",
    ops: [["M", 60, 200], ["L", 200, 120], ["M", 180, 118], ["L", 200, 120], ["L", 190, 138]] },
  // yellow highlight: multiply keeps the text underneath readable
  { page: 0, kind: "path", fill: [1, 1, 0], blend: "multiply", ops: [["rect", 72, 90, 220, 18]] },
  { page: 1, kind: "text", text: "Approved", x: 72, y: 72, size: 18, color: [0, 0.5, 0] },
  { page: 1, kind: "image", bytes: signaturePng, x: 72, y: 700, w: 120, h: 40 },
]);
```

| Kind | Fields |
| --- | --- |
| `path` | `page`, `ops`, `stroke?: [r,g,b]`, `fill?: [r,g,b]`, `width = 1`, `cap = "butt"` (`"round"`, `"square"`), `join = "miter"` (`"round"`, `"bevel"`), `opacity = 1`, `blend = "normal"` (`"multiply"`), `fillRule = "nonzero"` (`"evenodd"`) |
| `text` | `page` plus the `stampText` fields: `text`, `x`, `y`, `size`, `color`, `opacity`, `rotation`, `font` |
| `image` | `page` plus the `stampImage` fields: `bytes`, `x`, `y`, `w`, `h` |

Path `ops` are `["M", x, y]`, `["L", x, y]`, `["C", x1, y1, x2, y2, x, y]`, `["Z"]`, plus the shortcuts `["rect", x, y, w, h]` and `["ellipse", x, y, w, h]` (bounding box). The first op must be `"M"`, `"rect"` or `"ellipse"`. A path is stroked when `stroke` is set and `width > 0`, filled when `fill` is set, and needs at least one of the two. `opacity` applies to stroke and fill together. Colour components are `0..=1`. An image whose bytes appear several times (the same buffer or equal contents) is embedded once.

Bad input throws `"invalid-argument"` (empty `items`, non-finite numbers, negative `width`, `opacity` outside `0..=1`, empty or malformed `ops`, a path with nothing to paint) or `"page-out-of-range"`. In Rust: `Document::draw(&[DrawItem], SaveOptions)`.

### Annotations

`addAnnotation(page, annot, options?)` where `annot.kind` is one of:

| Kind | Fields |
| --- | --- |
| `highlight`, `underline`, `strikeout` | `rect`, `color?`, `contents?` |
| `note` | `x`, `y`, `contents`, `color?` |
| `square` (or `rect`) | `rect`, `color?`, `borderWidth?` |
| `freetext` | `rect`, `text`, `fontSize?`, `color?`, `font?` |
| `ink` | `strokes: [x, y][][]`, `color?`, `width?` |

`deleteAnnotation(page, annotIndex, options?)` removes the annotation at that index of `annotations(page)`. Colors are RGB in `0..1`.

### Forms

`fillForm(values, { flatten?, compress?, font? })` sets fields from a `Record<string, string>`. With `flatten: true`, appearances are baked into page content and the interactive form is removed. `font` embeds a TrueType font for regenerated text-field appearances. Field discovery is `formFields()`.

### Redaction

`redact([{ page, rects }], { color = [0,0,0], compress?, images = true, vectors = true })`

Rectangles are `[x, y, w, h]` in upright page points. Text-showing operations whose glyphs intersect a box are stripped from the content stream (not just covered), then opaque boxes are painted.

- `images`: blank the covered samples of raster images; undecodable images are dropped.
- `vectors`: remove painted vector paths and shadings that intersect a rectangle.

Replacement text does not outlive the content it describes. When a glyph (or, with `images`, an image) inside a marked-content sequence (`BDC ... EMC`) is redacted, that sequence's `/ActualText`, `/Alt` and `/E` entries are removed, whether the property list is inline or a named `/Resources /Properties` entry (a scrubbed copy is used, so other sequences sharing the entry keep it). Sequences with nothing redacted are left alone.

### Attachments

`addAttachment(name, data, { mime?, description?, compress? })` adds or replaces an embedded file; `removeAttachment(name, options?)` removes one. Both return new PDF bytes.

### Signatures

`signatures()` lists `/FT /Sig` fields: `{ fieldName, signed, filter, subFilter, signerName, reason, location, signingTime, byteRange, coversWholeDocument, contentsLen }`. This is inspection only. Signatures are neither verified nor created.

### Encryption

`encrypt({ userPassword?, ownerPassword?, permissions?: { print?, modify?, copy?, annotate? } }, options?)` saves the document encrypted with the Standard Security Handler V=4/R=4 (AES-128-CBC). Every permission defaults to `true`. An empty `ownerPassword` falls back to the user password; an empty `userPassword` gives permissions-only encryption. Opening an encrypted file takes `open(data, { password })` (user or owner password).

### Saving and optimization

`save(options?)` rewrites the document cleanly. Pass `images` for lossy image recompression:

```js
doc.save({
  compress: true,
  images: {
    quality: 75,      // JPEG quality 1-100 (the ceiling when minSsim is set); default 75
    maxDpi: 150,      // downsample images placed above this dpi; default 150, 0/null keeps pixel sizes
    grayscale: false, // convert colour images to DeviceGray
    bilevel: 300,     // store two-tone scans as 1-bit Flate at <= this dpi (needs >= 200 dpi placed)
    minSsim: 955,     // pick the lowest quality whose mean 8x8 luma SSIM >= 0.955 (thousandths)
    minQuality: 30,   // lowest quality the minSsim search may choose; default 30
  },
});
```

An image is only replaced when the result is smaller.

`saveToTarget({ target, grayscale? })` finds the gentlest settings whose output is at most `target` bytes: lossless compress first, then a 5-step lossy ladder (using at most four saves). It returns `{ bytes, step, fits }`, where `step` is `null` for lossless or the 1-based ladder step (1 is gentlest, 5 strongest). When nothing fits, the smallest result is returned with `fits: false`. `grayscale: true` converts colours in every try and skips the lossless step.

### Unicode fonts

`stampText`, `freetext` annotations and `fillForm` accept `font` (`Uint8Array` or `ArrayBuffer`). The font is embedded as a subset so text can contain any character the font covers; missing characters render as `.notdef`.

- TrueType with `glyf` outlines only (`.ttf`, or the first face of a `.ttc`). OpenType/CFF fonts are rejected with `invalid-font`.
- No text shaping: no ligatures, kerning or RTL/bidi reordering.

Without `font`, stamps use Helvetica.

### Errors

Failures throw `QuireEngineError` with a stable `code` (also set on errors coming back from the worker client).

| Code | Meaning |
| --- | --- |
| `password` | Missing or incorrect password for an encrypted PDF. |
| `encrypted` | Unsupported or invalid encryption handler. |
| `invalid-pdf` | The bytes could not be parsed as a PDF. |
| `page-out-of-range` | A page index is outside `0..pageCount`. |
| `invalid-argument` | A parameter is invalid (for example `dpi <= 0`, an oversized render, opacity outside `0..1`). |
| `invalid-font` | The supplied font is not a usable TrueType (`glyf`) font. |
| `unsupported` | A well-formed input uses a format or feature that is not supported (for example a TIFF passed to `fromImages`). |
| `freed` | The document was already freed. |
| `not-initialized` | `open`/`merge` was called before `await init()`. |
| `internal` | Anything else. |

## Rust usage

The crate is `quire-engine` (`cdylib` and `rlib`). `Document` mirrors the JS API with 0-based pages and `SaveOptions { compress }`.

```rust
use quire_engine::{Document, EngineError, SaveOptions};

fn main() -> Result<(), EngineError> {
    let bytes = std::fs::read("input.pdf").expect("read input");
    let doc = Document::open(bytes, None)?; // Some("password") for encrypted files

    println!("{} pages, first is {:?}", doc.page_count(), doc.page_size(0)?);
    let page = doc.render(0, 150.0)?; // RenderedPage { width, height, rgba }
    let mut buf = Vec::new();         // reusable: render_into resizes it and keeps its capacity
    let (w, h) = doc.render_into(0, 150.0, &mut buf)?;
    let text = doc.text(0)?;
    let hits = doc.search("invoice", false)?;
    println!("{}x{} px, {} text runs, {} hits", page.width, page.height, text.len(), hits.len());

    // Truly redact a rectangle [x, y, w, h] on page 0 (black box).
    let redacted = doc.redact(
        &[(0, vec![[72.0, 100.0, 200.0, 20.0]])],
        [0.0, 0.0, 0.0],
        SaveOptions { compress: true },
    )?;
    std::fs::write("redacted.pdf", redacted).expect("write output");
    Ok(())
}
```

Other methods follow the same shape: `save`, `save_with_images`, `save_to_target`, `encrypt`, `Document::merge`, `Document::from_images` (also `images_to_pdf`, with `ImagesOptions`), `rotate_pages`, `crop_page`, `insert_blank_page`, `set_metadata`, `set_outline`, `form_fields`, `fill_form`, `fill_form_with_font`, `annotations`, `add_annotations`, `add_annotations_with_font`, `delete_annotation`, `stamp_text`, `stamp_text_with_font`, `stamp_image`, `redact`, `redact_with`, `page_labels`, `page_label`, `set_page_labels`, `attachments`, `attachment_bytes`, `add_attachment`, `remove_attachment`, `signatures`. Errors are `EngineError` values; `EngineError::code()` returns the same stable strings as the table above. The WASM bindings are compiled only for `wasm32` targets.

## Testing

```sh
cargo test          # Rust unit and integration tests
npm test            # Node + Worker E2E against the built pkg/ (run npm run build:wasm first)
npm run test:evals  # corpus evaluations (see below)
```

`npm test` runs `test/engine.test.mjs` and `test/worker.test.mjs`. One font test is skipped unless `/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf` exists.

`npm run test:evals` runs `node test/quire-evals.mjs --tier ab|c [--offset N] [--limit N] [--only substr] [--dpi N] [--max-pages N]` (defaults: `--tier ab`, `--dpi 72`, `--max-pages 2`). It exercises the built `pkg/node.js` and has these requirements:

- The sibling Quire repository checked out at `../quire` (relative to this repo), with its corpus at `../quire/tests/corpus` (`exclusions.json`, `text-known.json`, `tier-b.json`, `generated/`, `third-party/`, `tier-c/`).
- The Quire harness dependencies installed in `../quire/tests/harness/node_modules` (`pdfjs-dist`, `@napi-rs/canvas`, `pixelmatch`), used as the reference renderer and text extractor.
- `qpdf` on `PATH`; saved, merged and redacted outputs are validated with `qpdf --check` and reopened.

For each document it checks open/page size, render parity and text recall against pdf.js, `save` and `merge` output with qpdf, outlines, annotations/forms smoke, and (for text-bearing files) real redaction. Use `--offset` and `--limit` to run the large Tier C set in batches.

## Fuzzing

`fuzz/` is a [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) crate with its own Cargo
workspace, so it is never part of the main or the WASM build. It needs a nightly toolchain and
`cargo install cargo-fuzz`.

| Target | What it does with the input |
| --- | --- |
| `load_render` | Opens it, renders and extracts text from the first pages, reads metadata, outline, forms, annotations, labels, attachments and signatures, searches |
| `redact` | Redacts a box and the whole page (text, images, vectors), saves, reopens the result and exercises it |
| `save_roundtrip` | Saves (compressed and not), rotates a page, sets metadata, reopens each result and saves again |

```sh
cd fuzz
cargo +nightly fuzz run load_render corpus/load_render seeds -- -max_total_time=300
```

`fuzz/seeds/` holds the PDFs that the tests in `tests/` build, as the starting corpus;
`corpus/` and `artifacts/` are ignored by git. A crash is saved in `fuzz/artifacts/<target>/`;
reproduce it with `cargo +nightly fuzz run <target> <file>`, fix the engine, and add the input as a
regression test in `tests/`.

## Evaluation results

State as of this release:

- Tier A + B: 182 of 183 pass. The only failure is an attachment-only-encrypted R6 file that `hayro-syntax` cannot open without a password.
- Tier C (SafeDocs, 998 valid PDFs): open, render parity, save + qpdf and merge + qpdf all at 100%; text recall of at least 85% on 995 of 998 files. Redaction spot checks pass 25/25 per batch.
- Image optimization over 1241 corpus files: 25.5% smaller in total than lossless saving, with 0 qpdf failures.

## Limitations

- PDFs that use attachment-only encryption (for example some R6 files that encrypt just embedded files) cannot be opened without a password.
- Encryption on save is AES-128 (V=4/R=4) only. AES-256 (R6) output is not implemented.
- Signatures are inspected only: no cryptographic verification and no signing.
- Embedded fonts: TrueType `glyf` only (CFF/OpenType rejected), no shaping, no RTL/bidi, no ligatures or kerning.
- Vector redaction removes the whole painted path when it intersects a box (only a fill-only axis-aligned rectangle is cut down to its remaining fragments); non-rectangular paths are not clipped to the box. Large page-background fills are kept.
- `saveToTarget` does not trim vector content; it only applies lossless compression and image recompression.
- CCITT G4 output is not implemented; scanned two-tone images are stored as 1-bit Flate.

## Versioning

Versions follow [semver](https://semver.org). Every push to `master` that passes CI is released automatically: the `release` job in `.github/workflows/ci.yml` bumps `Cargo.toml`, `Cargo.lock` and `package.json`, commits `chore(release): vX.Y.Z`, tags `vX.Y.Z` and creates a GitHub release. The latest `v*` tag is the current version; before the first tag it is the version in `Cargo.toml` (`0.1.0`).

Put one marker in the PR title (a squash merge carries it into the commit message):

| Marker | Bump | Use for |
| --- | --- | --- |
| `#major` | `1.2.3` → `2.0.0` | breaking API changes |
| `#minor` | `1.2.3` → `1.3.0` | new API, backwards compatible |
| `#patch` | `1.2.3` → `1.2.4` | fixes. This is also the default when there is no marker. |

If several are present the highest wins. The project is in `0.x`: the API can still change, so use `#minor` for features and breaking changes until `1.0.0` is a deliberate decision (`#major` from `0.x` jumps straight to `1.0.0`).

**Skipping a release.** Add `#skip` (or `[skip release]`) to push to `master` without a new version, for example docs or CI tweaks. It only works for logins listed in the `RELEASE_SKIP_USERS` repository variable (comma separated; default: the repository owner). For anyone else the marker is ignored and a patch release is made.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option.
