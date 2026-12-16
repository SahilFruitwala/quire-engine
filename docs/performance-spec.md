# quire-engine performance spec

Status: proposed, 2026-12-16. Baseline commit: `ef5f26d`.

## 1. Summary

quire-engine is not slow because of its architecture, and it does not need a rewrite. Most of the gap to MuPDF-WASM comes from how the WASM binary is compiled: **SIMD is off and the crate is optimized for size.** Changing those two things, with no source changes, makes it as fast as MuPDF on the existing benchmark and faster than MuPDF on a wider corpus, with identical pixels.

After that there are four smaller, well-located problems: text extraction, per-page cache loss, bitmap copies, and soft masks.

## 2. Measurements

Apple M2, Node 26.13.0, MuPDF.js 1.28.6. Builds differ only in the flags listed.

### 2.1 Existing benchmark (`bench/mupdf/compare.mjs`, 10 files)

Ratio is quire time / MuPDF time, geomean. Below 1.0 means quire is faster.

| Build | 72 dpi | 150 dpi | wasm gzip -9 |
| --- | ---: | ---: | ---: |
| Current (`opt-level = "s"`, `wasm-opt -Os`, no SIMD) | 2.50x | 3.02x | 2.05 MB |
| + `simd128` only | 1.47x | 1.64x | 1.99 MB |
| + `opt-level = 3`, `wasm-opt -O3` only | 1.81x | 2.20x | 2.21 MB |
| **+ both** | **1.03x** | **1.09x** | 2.19 MB (+7%) |

The baseline reproduces the committed Linux report (2.67x / 3.05x). Current build used 5 timed runs per file, the variants 7.

### 2.2 Wider check: 198 PDFs sampled evenly from `quire/tests/corpus/tier-c`

First page at 100 dpi, best of 3, 2 files skipped on error.

| | Geomean vs MuPDF | Total time | Files faster than MuPDF |
| --- | ---: | ---: | ---: |
| Current build | 1.50x | 7.6 s | 33 / 198 |
| SIMD + O3 | **0.70x** | **3.3 s** | **164 / 198** |
| MuPDF | 1.00x | 4.6 s | |

### 2.3 Output equivalence

SIMD + O3 versus current, first 2 pages of every openable file in `quire/tests/corpus/generated` (20 files, 33 pages, 72 dpi): **33/33 pages byte-identical.** This is a spot check; Phase 0 still runs the full evals.

### 2.4 Operations the existing benchmark does not cover

Open + operate on all pages, median of 9.

| Operation | Current | SIMD + O3 | MuPDF | Remaining gap |
| --- | ---: | ---: | ---: | ---: |
| Text extraction, `text-500.pdf` (500 pages) | 1990 ms | 1531 ms | 429 ms | **3.6x** |
| Text extraction, 40 pages sharing one embedded TrueType font | 10.6 ms | 9.0 ms | 1.4 ms | **6.4x** |
| Save with compression, `text-500.pdf` | 15.6 ms | 13.2 ms | 12.5 ms | parity |

## 3. Root causes, in order of impact

### RC1. WASM SIMD is disabled

`scripts/build-wasm.sh:12` builds without `-C target-feature=+simd128`, and there is no `.cargo/config.toml`. hayro's rasterizer (`vello_cpu`) is built on `fearless_simd`, which selects its kernels at compile time on wasm32. Without the flag, every fill, blend and composite runs the scalar fallback.

Impact: about 1.7-1.8x overall by itself; more than 2x on some files (JPEG 2000 sample: 804 ms to 330 ms).

### RC2. The binary is optimized for size

`Cargo.toml:39` sets `opt-level = "s"` and `scripts/build-wasm.sh:19` runs `wasm-opt -Os`. This suppresses inlining and loop optimization in rasterizers, decoders and parsers, which is nearly all of the runtime.

Impact: about 1.4x by itself, and it compounds with RC1.

### RC3. Text extraction builds every glyph's outline to get a bounding box

`src/text.rs:322` calls `outline_glyph.outline().bounding_box()` for **every glyph occurrence**. That interprets the font charstring, allocates a Bezier path and solves for curve extrema, once per character on the page, only to produce a box that is then clamped to fixed ascent/descent values anyway.

Evidence: in a profile of `text-500.pdf`, charstring evaluation plus kurbo bounding-box code is over 50% of extraction time. MuPDF uses advance widths and font metrics for this and never touches outlines.

### RC4. All caches are thrown away between pages

- `src/lib.rs:187` creates a new `RenderCache` on every `render()` call.
- `src/text.rs:44` creates a new `InterpreterCache` for every page of `text()`, and therefore for every page of `search()` (`src/ops.rs:307`).

So each page re-inflates and re-parses the same embedded fonts and re-rasterizes the same glyphs.

Evidence: sharing one `RenderCache` across 40 pages saved 12-14% on `text-500.pdf` (standard fonts) and 38% at 150 dpi / 67% at 72 dpi on a 40-page file with a shared embedded font. In text extraction of that file, zlib inflate alone is 53% of the profile.

### RC5. The finished bitmap is copied, and MuPDF's is not

A Letter page at 150 dpi is 8.4 MB. We allocate it, fill it white, unpremultiply it (`src/lib.rs:206`), then copy it into a new JS array (`src/wasm.rs:38`). MuPDF.js `getPixels()` returns a view into WASM memory with no copy, and renders 3-channel RGB instead of 4.

Evidence: on `classic.pdf` at 150 dpi (SIMD + O3), `takeData` is 27% of the profile, background fill (`init_uncovered`) 21%, `Pixmap::new` 5%. For simple pages, moving pixels costs more than drawing them. This is why the gap is consistently worse at 150 dpi than at 72.

### RC6. Soft masks are computed over the whole page with scalar float math

hayro 0.10 `src/mask.rs` `draw_soft_mask` allocates and renders a full-page pixmap for each soft mask regardless of the mask's bounding box, and vello_common 0.4 `Mask::new_with` converts it to luminance with three float divisions per pixel.

Evidence: `Mask::new_with` is 57% of the profile for `transparency-smask-tr.pdf`, the worst remaining file (4.1x at 150 dpi). This one is in our dependencies.

## 4. Plan

Each phase is independently shippable. Do them in order; re-measure after each.

### Phase 0: build flags (about an hour)

Fixes RC1, RC2.

1. `scripts/build-wasm.sh`: set `RUSTFLAGS="-C target-feature=+simd128"` for the wasm build, change `wasm-opt -Os` to `-O3` and add `--enable-simd`.
2. `Cargo.toml`: `[profile.wasm-release] opt-level = 3`. Try `lto = "fat"` and keep it only if it measures better (not tested here).
3. Fail the build if `wasm-opt` is missing for a release build, so published numbers are reproducible.
4. Document the browser floor in the README: Chrome 91, Firefox 89, Safari 16.4.

Done when:
- `cargo test`, `npm test`, `npm run test:evals` pass with no new failures.
- `compare.mjs` geomean is <= 1.2x at both dpi.
- gzip size is <= 2.3 MB.

### Phase 1: measurement that catches regressions (about a day)

Do this before touching code, or later phases cannot be trusted.

1. Make `compare.mjs` take corpus and MuPDF paths from env/args (defaults are currently hardcoded to `/home/ubuntu/...`), and write results to a path argument so a run does not overwrite the committed JSON.
2. Add modes: `render-first`, `render-all` (multi-page, exposes RC4), `text`, `search`, `open`.
3. Add a fixed ~200-file sample from tier-c; report geomean, p95 ratio and the 10 worst files.
4. Report "engine time" and "time including handing pixels to JS" as separate columns (RC5).
5. Add a pixel-hash + text-output snapshot over the generated corpus, so an optimization that changes output is flagged.

Done when: one command prints the full table for a given build in under 5 minutes.

### Phase 2: text extraction (2-3 days)

Fixes RC3 and the text half of RC4.

1. Replace the per-glyph outline bbox with advance width + font ascent/descent. If hayro does not expose these on `OutlineGlyph`, the interim step is a `(font, glyph id) -> Rect` cache.
2. Hold one `InterpreterCache` for the whole of `search()`, then for the lifetime of the `Document`.
3. Run `glyph_name_to_unicode` and standard-font width lookups once per (font, code), if they still show in the profile after 1 and 2.

Risk: boxes feed `search` highlights and **redaction hit-testing**. A box that shrinks can leave a character unredacted. Gate on the redaction tests plus a diff of char boxes against the current implementation; where they differ, the new box must contain the glyph.

Done when: `text-500.pdf` full extraction is <= 1.2x MuPDF (~500 ms) and text recall in evals does not drop.

### Phase 3: document-lifetime render cache (3-5 days)

Fixes the render half of RC4.

1. Keep one `RenderCache` per `Document`. `RenderCache<'a>` borrows from `Pdf`, so this is a self-referential struct and the crate is `#![forbid(unsafe_code)]`. Options, in order of preference: an upstream hayro change to make the cache owned; a session type (`doc.renderer()`) that borrows the document and owns the cache; `self_cell`.
2. Bound its memory. hayro has no eviction yet (there is a TODO in `RenderCache`), and WASM memory never shrinks. Start with "drop the cache past N MB or N pages".

Done when: rendering all pages of the 40-page shared-font fixture is >= 35% faster at 150 dpi, and peak WASM memory on `text-500.pdf` (all pages) stays under an agreed cap.

### Phase 4: pixel path (3-4 days)

Fixes RC5.

1. Add `renderView(page, dpi)` returning a `Uint8ClampedArray` view over WASM memory, valid until the next engine call. Keep `render()` as the safe copying API.
2. Add `renderInto(page, dpi)` with a reusable output buffer, so a viewer does not allocate 8 MB per page.
3. Skip unpremultiplication when the background is opaque white (every pixel already has alpha 255). Verify with the pixel-hash test.
4. In the worker, evaluate sending an `ImageBitmap` instead of RGBA bytes.

Done when: `classic.pdf` at 150 dpi including JS handoff improves by >= 30%.

### Phase 5: hayro / vello work (1-2 weeks, open-ended)

Fixes RC6 and starts on the long tail. Needs a fork or upstream PRs; prefer upstream.

1. Integer (or SIMD) luminance conversion in `Mask::new_with`.
2. Render soft masks and transparency groups at their clipped bounding box, not page size.
3. Profile the worst files from the Phase 1 report one by one. Current starting list from the 198-file run: `0000010.pdf` (5.4x), `0000395.pdf` (3.7x), `0000225.pdf` (2.7x), `0000975.pdf` (2.6x).

Done when: no file in the fixed sample is worse than 3x MuPDF.

## 5. Explicitly not recommended yet

- **Writing our own rasterizer or parser.** With Phase 0, the existing stack already beats MuPDF on the median real-world file. This would be months of work aimed at something that is not the bottleneck.
- **WASM threads.** Needs cross-origin isolation in every host app and complicates the worker. For a viewer, N workers rendering N pages gets most of the win. Revisit after Phase 5.
- **Optimizing save.** Already at parity.
- **Tiled / partial rendering.** Probably right for deep zoom in a viewer, but it is a feature with its own API design and it will not move these benchmarks.

## 6. Open questions

These change priorities but do not block Phase 0 or 1.

1. **What is the main workload?** An interactive viewer makes Phases 3 and 4 most important; search, indexing or AI ingestion makes Phase 2 most important. This spec assumes a viewer that also searches.
2. **Do you need browsers older than Safari 16.4?** If yes, Phase 0 ships two binaries with feature detection instead of one. This spec assumes no.
3. **What does "my own PDF processor" mean for hayro?** Staying on upstream hayro and contributing fixes is much cheaper than forking; owning the engine eventually means forking. This spec assumes upstream first, fork only if a PR stalls.
4. **Is native (non-WASM) performance a goal?** Everything here is measured in WASM. A native target would need its own baseline against native MuPDF.

## 7. Limits of this analysis

- Measured in Node (V8) on one M2. Safari and Firefox were not measured.
- The 198-file run is first page only at 100 dpi.
- MuPDF renders RGB without alpha, quire renders RGBA, so MuPDF has a small structural advantage in all render numbers.
- Phases 2-5 targets are estimates from profiles and, for caching, a prototype. Only Phase 0 was measured end to end.
