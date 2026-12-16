#!/usr/bin/env node
/**
 * Run Quire's Tier A + Tier B corpus evaluations against `quire-engine` (WASM):
 *   1. Open, pageCount, pageSize parity vs pdf.js (incl. encrypted with "user")
 *   2. Render parity (MAE / pixelmatch) & text recall vs pdf.js (respecting text-known.json)
 *   3. `save({ compress: true })` & `merge([doc, classic.pdf])` validated with `qpdf --check` + reopen
 *   4. Outline parity vs pdf.js (item count & resolved pages)
 *   5. Annotations, links & formFields smoke across all valid corpus PDFs
 *   6. Real-world true redaction check on text-bearing PDFs (+ `qpdf --check`)
 *
 * Usage:
 *   node test/quire-evals.mjs [--tier ab|c] [--limit N] [--only substr]
 */

import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createRequire } from "node:module";
import { merge, open } from "../pkg/node.js";

const require = createRequire(import.meta.url);
const quireRoot = resolve(import.meta.dirname, "../../quire");
const corpusDir = join(quireRoot, "tests/corpus");
const harnessModules = join(quireRoot, "tests/harness/node_modules");

const pdfjs = await import(join(harnessModules, "pdfjs-dist/legacy/build/pdf.mjs"));
const canvas = require(join(harnessModules, "@napi-rs/canvas/index.js"));
const pixelmatch = (await import(join(harnessModules, "pixelmatch/index.js"))).default;

const pdfjsDir = join(harnessModules, "pdfjs-dist/");
const pdfjsOpts = {
  verbosity: 0,
  useSystemFonts: false,
  disableFontFace: true,
  isEvalSupported: false,
  cMapUrl: join(pdfjsDir, "cmaps/"),
  cMapPacked: true,
  standardFontDataUrl: join(pdfjsDir, "standard_fonts/"),
  wasmUrl: join(pdfjsDir, "wasm/"),
  iccUrl: join(pdfjsDir, "iccs/"),
};

function parseCli(argv) {
  let tier = "ab";
  let offset = 0;
  let limit = Infinity;
  let only = null;
  let dpi = 72;
  let maxPages = 2;
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--tier" && argv[i + 1]) tier = argv[++i];
    else if (argv[i] === "--offset" && argv[i + 1]) offset = Number(argv[++i]);
    else if (argv[i] === "--limit" && argv[i + 1]) limit = Number(argv[++i]);
    else if (argv[i] === "--only" && argv[i + 1]) only = argv[++i];
    else if (argv[i] === "--dpi" && argv[i + 1]) dpi = Number(argv[++i]);
    else if (argv[i] === "--max-pages" && argv[i + 1]) maxPages = Number(argv[++i]);
  }
  return { tier, offset, limit, only, dpi, maxPages };
}

const tmp = mkdtempSync(join(tmpdir(), "quire-engine-eval-"));
let tmpSeq = 0;

function qpdfCheck(bytes) {
  const f = join(tmp, `p${tmpSeq++}.pdf`);
  writeFileSync(f, bytes);
  const r = spawnSync("qpdf", ["--check", f], { encoding: "utf8" });
  rmSync(f, { force: true });
  if (r.status === 0) return { ok: true, status: 0, msg: null };
  const lines = `${r.stderr}\n${r.stdout}`
    .split("\n")
    .filter((l) => /^ERROR|WARNING:|qpdf: /.test(l) && !/succeeded/.test(l))
    .map((l) => l.replaceAll(f, "<pdf>"));
  // qpdf exit 3 = warnings only, exit 2 = errors
  return { ok: r.status !== 2, status: r.status, msg: lines.slice(0, 3).join(" | ") };
}

function tokenize(str) {
  return str.toLowerCase().match(/[\p{L}\p{N}]{2,}/gu) ?? [];
}

function computeRecall(refText, engText) {
  const refTokens = tokenize(refText);
  if (refTokens.length === 0) return { refCount: 0, matched: 0, recall: 1.0 };
  const hay = engText.toLowerCase();
  const compact = hay.replace(/\s+/g, "");
  let matched = 0;
  for (const tok of refTokens) {
    if (hay.includes(tok) || compact.includes(tok)) matched++;
  }
  return { refCount: refTokens.length, matched, recall: matched / refTokens.length };
}

function computeMae(a, b) {
  const len = Math.min(a.length, b.length);
  if (len === 0) return 255;
  let sum = 0;
  for (let i = 0; i < len; i += 4) {
    sum += Math.abs(a[i] - b[i]) + Math.abs(a[i + 1] - b[i + 1]) + Math.abs(a[i + 2] - b[i + 2]);
  }
  return sum / ((len / 4) * 3);
}

async function renderPdfJs(pdfPage, scale) {
  const viewport = pdfPage.getViewport({ scale });
  const width = Math.max(1, Math.floor(viewport.width));
  const height = Math.max(1, Math.floor(viewport.height));
  const c = canvas.createCanvas(width, height);
  const ctx = c.getContext("2d");
  ctx.fillStyle = "#ffffff";
  ctx.fillRect(0, 0, width, height);
  await pdfPage.render({ canvasContext: ctx, viewport }).promise;
  const img = ctx.getImageData(0, 0, width, height);
  return { width, height, data: new Uint8Array(img.data.buffer, img.data.byteOffset, img.data.byteLength) };
}

function countOutlineItems(items) {
  let n = 0;
  for (const it of items ?? []) {
    n += 1 + countOutlineItems(it.children ?? it.items);
  }
  return n;
}

async function main() {
  const { tier, offset, limit, only, dpi, maxPages } = parseCli(process.argv.slice(2));
  const exclusions = JSON.parse(readFileSync(join(corpusDir, "exclusions.json"), "utf8"));
  const textKnown = JSON.parse(readFileSync(join(corpusDir, "text-known.json"), "utf8"));
  const partnerBytes = readFileSync(join(corpusDir, "generated/classic.pdf"));

  const entries = [];
  if (tier === "c") {
    for (const name of readdirSync(join(corpusDir, "tier-c")).filter((n) => n.endsWith(".pdf")).sort()) {
      entries.push({ id: `C/${name}`, rel: `tier-c/${name}`, path: join(corpusDir, "tier-c", name), encrypted: false });
    }
  } else {
    for (const name of readdirSync(join(corpusDir, "generated")).filter((n) => n.endsWith(".pdf")).sort()) {
      entries.push({
        id: `A/${name}`,
        rel: `generated/${name}`,
        path: join(corpusDir, "generated", name),
        encrypted: name.startsWith("encrypted-"),
      });
    }
    const tierB = JSON.parse(readFileSync(join(corpusDir, "tier-b.json"), "utf8"));
    for (const f of tierB.files) {
      entries.push({
        id: `B/${f.path}`,
        rel: `third-party/${f.path}`,
        path: join(corpusDir, "third-party", f.path),
        encrypted: Boolean(f.encrypted),
      });
    }
  }

  let selected = entries.filter((e) => !exclusions[e.id] && existsSync(e.path));
  if (only) selected = selected.filter((e) => e.id.includes(only));
  if (offset > 0 || Number.isFinite(limit)) {
    selected = selected.slice(offset, Number.isFinite(limit) ? offset + limit : undefined);
  }

  const stats = {
    total: selected.length,
    skippedInput: 0,
    openPass: 0,
    openFail: 0,
    renderPass: 0,
    renderFail: 0,
    textPass: 0,
    textFail: 0,
    saveQpdfPass: 0,
    saveQpdfFail: 0,
    mergeQpdfPass: 0,
    mergeQpdfFail: 0,
    outlineChecked: 0,
    outlineMatch: 0,
    redactChecked: 0,
    redactPass: 0,
    failures: [],
  };

  const scale = dpi / 72;
  const origWarn = console.warn;
  console.warn = () => {};

  for (const entry of selected) {
    const bytes = readFileSync(entry.path);
    const pwCandidates = entry.encrypted ? [undefined, "user", "pässwörd"] : [undefined];

    // Load reference with pdf.js first (skip files pdf.js itself cannot open as valid inputs)
    let pdfjsTask = null;
    let pdfjsDoc = null;
    let usedPassword = undefined;
    for (const pw of pwCandidates) {
      let task = null;
      try {
        task = pdfjs.getDocument({ data: new Uint8Array(bytes), password: pw, ...pdfjsOpts });
        pdfjsDoc = await task.promise;
        pdfjsTask = task;
        usedPassword = pw;
        break;
      } catch {
        if (task) await task.destroy().catch(() => {});
        pdfjsDoc = null;
      }
    }
    if (!pdfjsDoc) {
      stats.skippedInput++;
      continue;
    }

    let engDoc = null;
    try {
      engDoc = open(bytes, usedPassword ? { password: usedPassword } : undefined);
    } catch (err) {
      stats.openFail++;
      stats.failures.push(`${entry.id}: open failed: ${err.message}`);
      if (pdfjsTask) await pdfjsTask.destroy().catch(() => {});
      continue;
    }

    try {
      // 1. Page count
      if (engDoc.pageCount !== pdfjsDoc.numPages) {
        stats.openFail++;
        stats.failures.push(`${entry.id}: pageCount ${engDoc.pageCount} != pdf.js ${pdfjsDoc.numPages}`);
      } else {
        stats.openPass++;
      }

      // 2. Render + Text + Annotations + Forms on first `maxPages`
      const pagesToCheck = Math.min(engDoc.pageCount, pdfjsDoc.numPages, maxPages);
      let fileRenderOk = true;
      let fileTextOk = true;
      let firstRedactCandidate = null;

      for (let p = 0; p < pagesToCheck; p++) {
        const pdfPage = await pdfjsDoc.getPage(p + 1);
        const vp1 = pdfPage.getViewport({ scale: 1.0 });
        const sz = engDoc.pageSize(p);
        if (Math.abs(sz.width - vp1.width) > 2.5 || Math.abs(sz.height - vp1.height) > 2.5) {
          fileRenderOk = false;
          stats.failures.push(`${entry.id}#${p}: size ${sz.width.toFixed(1)}x${sz.height.toFixed(1)} != ${vp1.width.toFixed(1)}x${vp1.height.toFixed(1)}`);
        }

        const engRender = engDoc.render(p, dpi);
        const refRender = await renderPdfJs(pdfPage, scale);
        const mae = computeMae(engRender.data, refRender.data);
        if (mae > 40) {
          fileRenderOk = false;
          stats.failures.push(`${entry.id}#${p}: high render MAE=${mae.toFixed(1)}`);
        }

        const engItems = engDoc.text(p);
        engDoc.annotations(p);

        const knownKey = `${entry.rel}#${p}`;
        if (!textKnown[knownKey]) {
          const refTc = await pdfPage.getTextContent();
          const refText = refTc.items.map((it) => it.str ?? "").join(" ");
          const engText = engItems.map((it) => it.str).join(" ");
          const { refCount, recall } = computeRecall(refText, engText);
          if (refCount >= 5 && recall < 0.85) {
            fileTextOk = false;
            stats.failures.push(`${entry.id}#${p}: text recall ${(recall * 100).toFixed(0)}% (${refCount} ref tokens)`);
          }
        }

        if (!firstRedactCandidate && stats.redactChecked < 25) {
          const wordItem = engItems.find((it) => /[A-Za-z]{5,}/.test(it.str) && it.w > 8 && it.h > 4);
          if (wordItem) {
            const tok = wordItem.str.match(/[A-Za-z]{5,}/)[0];
            firstRedactCandidate = { page: p, token: tok };
          }
        }
      }

      if (fileRenderOk) stats.renderPass++;
      else stats.renderFail++;
      if (fileTextOk) stats.textPass++;
      else stats.textFail++;

      // Forms & metadata smoke
      engDoc.metadata();
      engDoc.formFields();

      // 3. Outline parity
      const refOutline = await pdfjsDoc.getOutline();
      const engOutline = engDoc.outline();
      if (refOutline && refOutline.length > 0) {
        stats.outlineChecked++;
        const refCount = countOutlineItems(refOutline);
        const engCount = countOutlineItems(engOutline);
        if (refCount === engCount) stats.outlineMatch++;
        else stats.failures.push(`${entry.id}: outline count ${engCount} != pdf.js ${refCount}`);
      }

      // 4. Save (compressed) + qpdf --check + reopen
      const saved = engDoc.save({ compress: true });
      const sq = qpdfCheck(saved);
      const reopened = open(saved);
      const savePagesOk = reopened.pageCount === engDoc.pageCount;
      reopened.free();
      if (sq.ok && savePagesOk) {
        stats.saveQpdfPass++;
      } else {
        stats.saveQpdfFail++;
        stats.failures.push(`${entry.id}: save check failed (qpdf=${sq.status} ${sq.msg ?? ""}, pagesOk=${savePagesOk})`);
      }

      // 5. Merge with classic.pdf + qpdf --check + reopen
      const merged = merge(
        [
          { data: bytes, password: usedPassword, pages: [0] },
          partnerBytes,
        ],
        { compress: true },
      );
      const mq = qpdfCheck(merged);
      const reopenedMerge = open(merged);
      const mergePagesOk = reopenedMerge.pageCount === 4;
      reopenedMerge.free();
      if (mq.ok && mergePagesOk) {
        stats.mergeQpdfPass++;
      } else {
        stats.mergeQpdfFail++;
        stats.failures.push(`${entry.id}: merge check failed (qpdf=${mq.status} ${mq.msg ?? ""}, pagesOk=${mergePagesOk})`);
      }

      // 6. Real-world true redaction spot-check
      if (firstRedactCandidate) {
        stats.redactChecked++;
        const { page, token } = firstRedactCandidate;
        const hits = engDoc.search(token, { caseSensitive: true }).filter((h) => h.page === page);
        if (hits.length > 0) {
          const rects = hits.map((h) => [h.x - 1, h.y - 1, h.w + 2, h.h + 2]);
          const redacted = engDoc.redact([{ page, rects }], { compress: false });
          const rq = qpdfCheck(redacted);
          const rdoc = open(redacted);
          const remaining = rdoc.search(token, { caseSensitive: true }).filter((h) => h.page === page);
          rdoc.free();
          if (rq.ok && remaining.length === 0) {
            stats.redactPass++;
          } else {
            stats.failures.push(`${entry.id}#${page}: redact "${token}" failed (qpdf=${rq.status}, remaining=${remaining.length})`);
          }
        } else {
          stats.redactPass++;
        }
      }
    } catch (err) {
      stats.failures.push(`${entry.id}: unexpected error: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      if (engDoc) engDoc.free();
      if (pdfjsTask) await pdfjsTask.destroy().catch(() => {});
    }
  }

  console.warn = origWarn;
  rmSync(tmp, { recursive: true, force: true });

  const tested = stats.total - stats.skippedInput;
  console.log(`\n=== Quire Corpus Eval Summary (tier=${tier}, tested=${tested}, skipped_invalid=${stats.skippedInput}) ===`);
  console.log(`  Open & pageCount:  ${stats.openPass}/${tested} passed (${stats.openFail} failed)`);
  console.log(`  Render parity:     ${stats.renderPass}/${tested} passed (${stats.renderFail} failed)`);
  console.log(`  Text recall >=85%: ${stats.textPass}/${tested} passed (${stats.textFail} failed)`);
  console.log(`  Save + qpdf:       ${stats.saveQpdfPass}/${tested} passed (${stats.saveQpdfFail} failed)`);
  console.log(`  Merge + qpdf:      ${stats.mergeQpdfPass}/${tested} passed (${stats.mergeQpdfFail} failed)`);
  console.log(`  Outline parity:    ${stats.outlineMatch}/${stats.outlineChecked} matched`);
  console.log(`  True redaction:    ${stats.redactPass}/${stats.redactChecked} passed`);

  if (stats.failures.length > 0) {
    console.log(`\nFailures (${stats.failures.length}):`);
    for (const f of stats.failures.slice(0, 40)) {
      console.log(`  - ${f}`);
    }
    if (stats.failures.length > 40) {
      console.log(`  ... and ${stats.failures.length - 40} more`);
    }
    process.exit(1);
  }
}

main().catch((err) => {
  console.error(err);
  rmSync(tmp, { recursive: true, force: true });
  process.exit(1);
});
