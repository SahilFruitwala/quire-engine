#!/usr/bin/env node
/**
 * quire-engine (hayro WASM) vs MuPDF-WASM render bench.
 *
 * Usage:
 *   node bench/mupdf/compare.mjs [--dpi 72,150] [--pages 3] [--runs 5] [pdf...]
 * Requires a built pkg/ and MuPDF at MUPDF_JS or
 * /home/ubuntu/Coding/quire-bench/node_modules/mupdf/dist/mupdf.js
 */
import { basename, dirname, join, resolve } from "node:path";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../..");

function parseArgs(argv) {
  let dpis = [72, 150];
  let pages = 3;
  let runs = 5;
  const files = [];
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--dpi" && argv[i + 1]) dpis = argv[++i].split(",").map(Number);
    else if (argv[i] === "--pages" && argv[i + 1]) pages = Number(argv[++i]);
    else if (argv[i] === "--runs" && argv[i + 1]) runs = Number(argv[++i]);
    else files.push(resolve(argv[i]));
  }
  return { dpis, pages, runs, files };
}

function median(xs) {
  const a = [...xs].sort((x, y) => x - y);
  return a[a.length >> 1];
}

function geomean(xs) {
  if (xs.length === 0) return null;
  return Math.exp(xs.reduce((s, x) => s + Math.log(x), 0) / xs.length);
}

async function loadEngines() {
  const enginePath = join(root, "pkg/node.js");
  if (!existsSync(enginePath)) {
    throw new Error(`Missing ${enginePath}; run npm run build:wasm first`);
  }
  const quire = await import(pathToFileURL(enginePath).href);

  const mupdfJs = process.env.MUPDF_JS
    ?? "/home/ubuntu/Coding/quire-bench/node_modules/mupdf/dist/mupdf.js";
  if (!existsSync(mupdfJs)) {
    throw new Error(`Missing MuPDF at ${mupdfJs}`);
  }
  const mupdf = await import(pathToFileURL(mupdfJs).href);
  return { quire, mupdf, mupdfPath: mupdfJs };
}

function defaultCorpus() {
  const candidates = [
    // Text-heavy (bench corpus)
    "/home/ubuntu/Coding/quire-bench/corpus/text-500.pdf",
    "/home/ubuntu/Coding/quire-bench/corpus/text-500-zip.pdf",
    // Image / JP2K
    "/home/ubuntu/Coding/quire/tests/corpus/third-party/openpreserve__format-corpus/pdfCabinetOfHorrors/balloon_a1b_jp2k.pdf",
    "/home/ubuntu/Coding/quire/tests/corpus/third-party/openpreserve__format-corpus/pdfCabinetOfHorrors/veraPDFHiRes.pdf",
    "/home/ubuntu/Coding/quire/crates/core/tests/data/images/lzw.pdf",
    // Generated fixtures
    "/home/ubuntu/Coding/quire/tests/corpus/generated/classic.pdf",
    "/home/ubuntu/Coding/quire/tests/corpus/generated/fonts-truetype-simple.pdf",
    "/home/ubuntu/Coding/quire/tests/corpus/generated/transparency-smask-tr.pdf",
    "/home/ubuntu/Coding/quire/tests/corpus/generated/transparency-knockout.pdf",
    "/home/ubuntu/Coding/quire/tests/corpus/third-party/pdf-association__safedocs/Miscellaneous Targeted Test PDFs/PatternTextInsideText.pdf",
  ];
  const mozilla = "/home/ubuntu/Coding/quire/tests/corpus/third-party/mozilla__pdf.js/test/pdfs";
  if (existsSync(mozilla)) {
    for (const name of [
      "tracemonkey.pdf",
      "bug766138.pdf",
      "calrgb.pdf",
      "canvas.pdf",
      "annotation-line.pdf",
      "basicapi.pdf",
      "issue5644.pdf",
    ]) {
      candidates.push(join(mozilla, name));
    }
  }
  return [...new Set(candidates.filter(existsSync))];
}

function renderQuire(quire, bytes, dpi, maxPages) {
  let sink = 0;
  const doc = quire.open(bytes);
  try {
    const n = Math.min(maxPages, doc.pageCount);
    for (let i = 0; i < n; i++) {
      // renderView returns a view into WASM memory (no pixel copy), like MuPDF's pix.getPixels() below.
      const page = doc.renderView(i, dpi);
      sink ^= page.data[0] ?? 0;
      sink ^= page.width ^ page.height;
    }
    return { pages: n, sink };
  } finally {
    doc.free();
  }
}

function renderMupdf(mupdf, bytes, dpi, maxPages) {
  let sink = 0;
  const scale = dpi / 72;
  const doc = mupdf.Document.openDocument(bytes, "application/pdf");
  try {
    if (typeof doc.needsPassword === "function" && doc.needsPassword()) {
      throw new Error("password required");
    }
    const n = Math.min(maxPages, doc.countPages());
    for (let i = 0; i < n; i++) {
      const page = doc.loadPage(i);
      try {
        const pix = page.toPixmap(
          mupdf.Matrix.scale(scale, scale),
          mupdf.ColorSpace.DeviceRGB,
          false,
          true,
        );
        try {
          const pixels = pix.getPixels();
          sink ^= pixels[0] ?? 0;
          sink ^= pix.getWidth() ^ pix.getHeight();
        } finally {
          pix.destroy();
        }
      } finally {
        page.destroy();
      }
    }
    return { pages: n, sink };
  } finally {
    doc.destroy();
  }
}

async function main() {
  const { dpis, pages, runs, files: cliFiles } = parseArgs(process.argv.slice(2));
  const files = cliFiles.length ? cliFiles : defaultCorpus();
  if (files.length === 0) {
    console.error("No PDF inputs found");
    process.exit(2);
  }

  const { quire, mupdf, mupdfPath } = await loadEngines();
  console.log(
    `quire-engine vs MuPDF-WASM | files=${files.length} pages≤${pages} dpi=${dpis.join(",")} runs=${runs} (median after 1 warmup)\n` +
      `mupdf from ${mupdfPath}\n`,
  );

  const rows = [];
  const ratiosByDpi = Object.fromEntries(dpis.map((d) => [d, []]));

  for (const file of files) {
    const name = basename(file);
    const bytes = new Uint8Array(readFileSync(file));
    const row = { file: name, path: file, size: bytes.byteLength };

    for (const dpi of dpis) {
      const qTimes = [];
      const mTimes = [];
      let qErr = null;
      let mErr = null;
      let pageCount = null;

      // Warmup + timed runs, interleaved so thermal drift hits both.
      for (let r = 0; r <= runs; r++) {
        if (!qErr) {
          try {
            const t0 = performance.now();
            const res = renderQuire(quire, bytes, dpi, pages);
            const ms = performance.now() - t0;
            pageCount = res.pages;
            if (r > 0) qTimes.push(ms);
          } catch (e) {
            qErr = String(e?.message ?? e).slice(0, 120);
          }
        }
        if (!mErr) {
          try {
            const t0 = performance.now();
            const res = renderMupdf(mupdf, bytes, dpi, pages);
            const ms = performance.now() - t0;
            pageCount ??= res.pages;
            if (r > 0) mTimes.push(ms);
          } catch (e) {
            mErr = String(e?.message ?? e).slice(0, 120);
          }
        }
      }

      const qMs = qTimes.length ? median(qTimes) : null;
      const mMs = mTimes.length ? median(mTimes) : null;
      const ratio = qMs != null && mMs != null && mMs > 0 ? qMs / mMs : null;
      row[`dpi${dpi}`] = {
        pages: pageCount,
        quireMs: qMs,
        mupdfMs: mMs,
        ratio,
        quireErr: qErr,
        mupdfErr: mErr,
      };
      if (ratio != null) ratiosByDpi[dpi].push(ratio);

      const fmt = (ms, err) => (err ? `ERR ${err}` : `${ms.toFixed(1)}ms`);
      console.log(
        `${name.padEnd(36).slice(0, 36)} @${String(dpi).padStart(3)}dpi  ` +
          `quire ${fmt(qMs, qErr).padEnd(28)} mupdf ${fmt(mMs, mErr).padEnd(28)} ` +
          `ratio ${ratio != null ? ratio.toFixed(2) + "×" : "—"}`,
      );
    }
    rows.push(row);
  }

  console.log("\n=== Summary (geomean quire/mupdf, lower is better for quire) ===");
  const summary = {};
  for (const dpi of dpis) {
    const g = geomean(ratiosByDpi[dpi]);
    summary[dpi] = {
      files: ratiosByDpi[dpi].length,
      geomean: g,
      min: ratiosByDpi[dpi].length ? Math.min(...ratiosByDpi[dpi]) : null,
      max: ratiosByDpi[dpi].length ? Math.max(...ratiosByDpi[dpi]) : null,
    };
    console.log(
      `  ${dpi} dpi: n=${summary[dpi].files}  geomean=${g != null ? g.toFixed(2) + "×" : "—"}  ` +
        `range ${summary[dpi].min?.toFixed(2) ?? "—"}–${summary[dpi].max?.toFixed(2) ?? "—"}×`,
    );
  }

  const outPath = join(here, "quire-engine-vs-mupdf.json");
  const out = {
    when: new Date().toISOString(),
    engine: "quire-engine (hayro 0.10 WASM)",
    mupdf: "mupdf npm 1.28.6 WASM",
    pages,
    runs,
    dpis,
    node: process.version,
    platform: process.platform + " " + process.arch,
    summary,
    rows,
  };
  writeFileSync(outPath, JSON.stringify(out, null, 2));
  console.log(`\nwrote ${outPath}`);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
