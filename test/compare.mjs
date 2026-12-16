#!/usr/bin/env node
/**
 * Compare `quire-engine` (WASM) against `pdfjs-dist` on a corpus of PDFs.
 *
 * Usage:
 *   node test/compare.mjs [--dpi 72] [--max-pages 3] <file-or-dir>...
 *   (Pass `path/to/encrypted.pdf::password` to supply a password.)
 */

import { readdirSync, readFileSync, statSync, existsSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { createRequire } from "node:module";
import { open } from "../pkg/node.js";

const require = createRequire(import.meta.url);

async function loadPeerDeps() {
  const candidateRoots = [
    process.env.PDFJS_NODE_MODULES,
    resolve(import.meta.dirname, "../node_modules"),
    resolve(import.meta.dirname, "../../quire/tests/harness/node_modules"),
  ].filter(Boolean);

  let pdfjs = null;
  let canvas = null;
  let pixelmatch = null;

  for (const root of candidateRoots) {
    const pdfjsPath = join(root, "pdfjs-dist/legacy/build/pdf.mjs");
    if (!pdfjs && existsSync(pdfjsPath)) {
      pdfjs = await import(pdfjsPath);
      const canvasPath = join(root, "@napi-rs/canvas/index.js");
      if (existsSync(canvasPath)) {
        canvas = require(canvasPath);
      }
      const pmPath = join(root, "pixelmatch/index.js");
      if (existsSync(pmPath)) {
        pixelmatch = (await import(pmPath)).default;
      }
      const wasmDir = join(root, "pdfjs-dist/wasm/");
      const wasmUrl = existsSync(wasmDir) ? `file://${wasmDir}` : undefined;
      return { pdfjs, canvas, pixelmatch, wasmUrl };
    }
  }

  if (!pdfjs) {
    throw new Error(
      "Could not locate pdfjs-dist. Install devDependencies or set PDFJS_NODE_MODULES.",
    );
  }
  return { pdfjs, canvas, pixelmatch, wasmUrl: undefined };
}

function collectPdfs(args) {
  const entries = [];
  for (const raw of args) {
    const sep = raw.indexOf("::");
    const target = sep === -1 ? raw : raw.slice(0, sep);
    const password = sep === -1 ? undefined : raw.slice(sep + 2);
    const st = statSync(target);
    if (st.isDirectory()) {
      for (const name of readdirSync(target).sort()) {
        if (name.toLowerCase().endsWith(".pdf")) {
          entries.push({ path: join(target, name), password });
        }
      }
    } else {
      entries.push({ path: target, password });
    }
  }
  return entries;
}

function tokenize(str) {
  return (str.toLowerCase().match(/[\p{L}\p{N}]{2,}/gu) ?? []);
}

function computeTextRecall(pdfjsText, quireText) {
  const refTokens = tokenize(pdfjsText);
  if (refTokens.length === 0) {
    return { refCount: 0, matched: 0, recall: 1.0 };
  }
  const haystack = quireText.toLowerCase();
  // Also strip whitespace for substring Find matching across minor word-break differences.
  const compactHaystack = haystack.replace(/\s+/g, "");
  let matched = 0;
  for (const tok of refTokens) {
    if (haystack.includes(tok) || compactHaystack.includes(tok)) {
      matched++;
    }
  }
  return { refCount: refTokens.length, matched, recall: matched / refTokens.length };
}

function computeRgbaMae(a, b) {
  const len = Math.min(a.length, b.length);
  if (len === 0) return 255;
  let sum = 0;
  let count = 0;
  for (let i = 0; i < len; i += 4) {
    sum += Math.abs(a[i] - b[i]) + Math.abs(a[i + 1] - b[i + 1]) + Math.abs(a[i + 2] - b[i + 2]);
    count += 3;
  }
  return sum / count;
}

async function renderWithPdfJs(pdfPage, scale, canvasMod) {
  const viewport = pdfPage.getViewport({ scale });
  const width = Math.max(1, Math.floor(viewport.width));
  const height = Math.max(1, Math.floor(viewport.height));
  const c = canvasMod.createCanvas(width, height);
  const ctx = c.getContext("2d");
  ctx.fillStyle = "#ffffff";
  ctx.fillRect(0, 0, width, height);
  await pdfPage.render({ canvasContext: ctx, viewport }).promise;
  const img = ctx.getImageData(0, 0, width, height);
  return { width, height, data: new Uint8Array(img.data.buffer, img.data.byteOffset, img.data.byteLength) };
}

function parseCli(argv) {
  let dpi = 72;
  let maxPages = 3;
  const inputs = [];
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--dpi" && argv[i + 1]) {
      dpi = Number(argv[++i]);
    } else if (argv[i] === "--max-pages" && argv[i + 1]) {
      maxPages = Number(argv[++i]);
    } else {
      inputs.push(argv[i]);
    }
  }
  if (inputs.length === 0) {
    const defaultDir = resolve(import.meta.dirname, "corpus");
    if (existsSync(defaultDir)) inputs.push(defaultDir);
  }
  return { dpi, maxPages, inputs };
}

async function main() {
  const { dpi, maxPages, inputs } = parseCli(process.argv.slice(2));
  if (inputs.length === 0) {
    console.error("Usage: node test/compare.mjs [--dpi 72] [--max-pages 3] <pdf-or-dir>...");
    process.exit(2);
  }

  const { pdfjs, canvas, pixelmatch, wasmUrl } = await loadPeerDeps();
  const entries = collectPdfs(inputs);
  const scale = dpi / 72;

  let passed = 0;
  let failed = 0;

  console.log(
    `Comparing quire-engine vs pdf.js on ${entries.length} PDF(s) @ ${dpi} DPI (max ${maxPages} pages/file)\n`,
  );

  for (const { path: filePath, password } of entries) {
    const name = basename(filePath);
    const bytes = readFileSync(filePath);

    let loadingTask = null;
    let pdfjsDoc = null;
    let engineDoc = null;
    try {
      loadingTask = pdfjs.getDocument({
        data: new Uint8Array(bytes),
        password,
        wasmUrl,
        verbosity: 0,
        useSystemFonts: false,
        disableFontFace: true,
        isEvalSupported: false,
      });
      pdfjsDoc = await loadingTask.promise;

      const t0 = performance.now();
      engineDoc = open(bytes, password ? { password } : undefined);
      const openMs = performance.now() - t0;

      const pagesMatch = engineDoc.pageCount === pdfjsDoc.numPages;
      const pagesToCheck = Math.min(engineDoc.pageCount, pdfjsDoc.numPages, maxPages);

      let maxSizeDelta = 0;
      let maxMae = 0;
      let maxDiffPct = 0;
      let minRecall = 1.0;
      let totalRefTokens = 0;
      let totalMatchedTokens = 0;
      let renderMs = 0;
      let textMs = 0;
      let bboxIssues = 0;

      for (let p = 0; p < pagesToCheck; p++) {
        const pdfPage = await pdfjsDoc.getPage(p + 1);
        const vp1 = pdfPage.getViewport({ scale: 1.0 });
        const size = engineDoc.pageSize(p);
        maxSizeDelta = Math.max(
          maxSizeDelta,
          Math.abs(size.width - vp1.width),
          Math.abs(size.height - vp1.height),
        );

        const tr0 = performance.now();
        const engRender = engineDoc.render(p, dpi);
        renderMs += performance.now() - tr0;

        if (canvas) {
          const refRender = await renderWithPdfJs(pdfPage, scale, canvas);
          if (engRender.width === refRender.width && engRender.height === refRender.height) {
            const mae = computeRgbaMae(engRender.data, refRender.data);
            maxMae = Math.max(maxMae, mae);
            if (pixelmatch) {
              const diffPx = pixelmatch(
                engRender.data,
                refRender.data,
                null,
                engRender.width,
                engRender.height,
                { threshold: 0.2 },
              );
              maxDiffPct = Math.max(maxDiffPct, (diffPx / (engRender.width * engRender.height)) * 100);
            }
          } else {
            // Allow 1-px rounding difference; compare overlapping region MAE.
            const mae = computeRgbaMae(engRender.data, refRender.data);
            maxMae = Math.max(maxMae, mae);
          }
        }

        const tt0 = performance.now();
        const engItems = engineDoc.text(p);
        textMs += performance.now() - tt0;

        for (const item of engItems) {
          if (
            !Number.isFinite(item.x) ||
            !Number.isFinite(item.y) ||
            !Number.isFinite(item.w) ||
            !Number.isFinite(item.h) ||
            item.w < 0 ||
            item.h < 0
          ) {
            bboxIssues++;
          }
        }

        const refTextContent = await pdfPage.getTextContent();
        const refText = refTextContent.items.map((it) => it.str ?? "").join(" ");
        const engText = engItems.map((it) => it.str).join(" ");
        const { refCount, matched, recall } = computeTextRecall(refText, engText);
        totalRefTokens += refCount;
        totalMatchedTokens += matched;
        if (refCount > 0) {
          minRecall = Math.min(minRecall, recall);
        }
      }

      const overallRecall = totalRefTokens === 0 ? 1.0 : totalMatchedTokens / totalRefTokens;
      const ok = pagesMatch && maxSizeDelta <= 2.0 && bboxIssues === 0 && overallRecall >= 0.85;
      if (ok) passed++;
      else failed++;

      const status = ok ? "PASS" : "FAIL";
      console.log(
        `${status}  ${name.padEnd(42)} pages=${engineDoc.pageCount}/${pdfjsDoc.numPages}  ` +
          `sizeΔ=${maxSizeDelta.toFixed(1)}pt  mae=${maxMae.toFixed(1)}  diff=${maxDiffPct.toFixed(1)}%  ` +
          `find=${(overallRecall * 100).toFixed(0)}% (${totalMatchedTokens}/${totalRefTokens})  ` +
          `[${openMs.toFixed(0)}ms open, ${renderMs.toFixed(0)}ms render, ${textMs.toFixed(0)}ms text]`,
      );
    } catch (err) {
      failed++;
      console.log(`FAIL  ${name.padEnd(42)} ERROR: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      if (engineDoc) engineDoc.free();
      if (pdfjsDoc && typeof pdfjsDoc.destroy === "function") {
        await pdfjsDoc.destroy();
      } else if (loadingTask && typeof loadingTask.destroy === "function") {
        await loadingTask.destroy();
      }
    }
  }

  console.log(`\nSummary: ${passed} passed, ${failed} failed out of ${entries.length} PDF(s).`);
  if (failed > 0) process.exit(1);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
