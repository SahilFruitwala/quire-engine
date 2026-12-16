# quire-engine vs MuPDF — render speed

**Date:** 2026-12-16  
**Machine:** Linux x64, Node v24.24.0  
**Engines:** quire-engine 0.1.0 (hayro 0.10 WASM, 4.3 MB) vs MuPDF.js 1.28.6 (WASM)  
**Method:** open from bytes → render first ≤3 pages → copy/read pixel buffer on both sides; 1 warmup + median of 5 timed runs, engines interleaved per file.

Raw data: [quire-engine-vs-mupdf.json](./quire-engine-vs-mupdf.json)  
Harness: [`compare.mjs`](./compare.mjs)

## Summary

| DPI | Files | Geomean (quire ÷ mupdf) | Range |
| --- | ---: | ---: | --- |
| 72 | 10 | **2.67×** | 0.78× – 8.83× |
| 150 | 10 | **3.05×** | 1.14× – 12.23× |

Lower is better for quire-engine. Values above 1× mean MuPDF is faster.

## Per-file (median ms)

| File | Pages | quire @72 | mupdf @72 | ratio | quire @150 | mupdf @150 | ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| text-500.pdf | 3 | 56.9 | 20.3 | 2.80× | 104.4 | 26.3 | 3.97× |
| text-500-zip.pdf | 3 | 57.6 | 17.0 | 3.39× | 113.9 | 22.4 | 5.08× |
| balloon_a1b_jp2k.pdf | 1 | 2037.0 | 1323.6 | 1.54× | 2771.9 | 2181.2 | 1.27× |
| veraPDFHiRes.pdf | 1 | 128.1 | 14.5 | 8.83× | 138.1 | 83.2 | 1.66× |
| lzw.pdf | 1 | 1.1 | 0.8 | 1.36× | 1.0 | 0.5 | 2.08× |
| classic.pdf | 1 | 13.4 | 2.6 | 5.25× | 28.6 | 5.3 | 5.38× |
| fonts-truetype-simple.pdf | 1 | 8.3 | 3.1 | 2.69× | 26.2 | 4.7 | 5.62× |
| transparency-smask-tr.pdf | 1 | 7.9 | 1.4 | 5.74× | 32.3 | 2.6 | 12.23× |
| transparency-knockout.pdf | 1 | 6.6 | 4.0 | 1.67× | 24.1 | 12.8 | 1.88× |
| PatternTextInsideText.pdf | 1 | 5.1 | 6.6 | **0.78×** | 8.4 | 7.4 | 1.14× |

## Takeaways

- On this small mixed corpus, quire-engine is roughly **3× slower** than MuPDF-WASM overall.
- **Text-heavy** pages (text-500, classic, fonts): typically **3–5×** slower.
- **JPEG 2000** (balloon): closer, about **1.3–1.5×**.
- **Soft-mask** (transparency-smask-tr @ 150 dpi): worst case at **12.2×**.
- One win: PatternTextInsideText @ 72 dpi was **0.78×** (quire faster).
- quire-engine currently allocates a fresh `RenderCache` per `render()` call, so glyph cache does not persist across pages within a document.

## Context vs native hayro

Upstream native hayro vs native MuPDF reports are often ~1.5–1.8× on a corpus with glyph caching (image pages sometimes faster than MuPDF). This WASM↔WASM run sits further behind, reflecting both the corpus mix and the lack of retained cache across pages.
