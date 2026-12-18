// WASM pixel-handoff breakdown: public render() (copy) vs renderView() (no copy) vs engine-only.
// Builds its own PDFs (embeds a system TrueType font), touches nothing outside this repo.
// Usage: node bench/wasm-handoff.mjs [--runs N] [--font path.ttf] [--pkg dir]
//        node --cpu-prof bench/wasm-handoff.mjs --pkg pkg-prof --spin SECONDS --lines L --dpi D [--cold]
//   --spin: only loop renderView over a 40-page shared-font document for a profiler. --cold reopens the
//   document every pass (the benchmark's shape: parse + first-page glyph prep + 39 pages).
import { readFileSync, existsSync } from "node:fs";
import { performance } from "node:perf_hooks";
import { fileURLToPath } from "node:url";
import { dirname, join, resolve } from "node:path";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const opt = (k, d) => (args.includes(k) ? args[args.indexOf(k) + 1] : d);
// --pkg <dir> picks another build (e.g. a profiling build with names kept).
const quire = await import(resolve(root, opt("--pkg", "pkg"), "node.js"));
const RUNS = Number(opt("--runs", 30));
const fontPath = [opt("--font", ""), "/System/Library/Fonts/Supplemental/Arial.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"].find((p) => p && existsSync(p));
if (!fontPath) throw new Error("no TrueType font found; pass --font");
const font = readFileSync(fontPath);

function buildPdf(pageCount, linesPerPage) {
  const objs = []; // bodies as Buffers; object i+1
  const add = (b) => (objs.push(Buffer.isBuffer(b) ? b : Buffer.from(b, "latin1")), objs.length);
  const stream = (dict, data) => Buffer.concat([Buffer.from(`<< /Length ${data.length} ${dict} >>\nstream\n`), data, Buffer.from("\nendstream")]);
  add("<< /Type /Catalog /Pages 2 0 R >>");
  add(""); // pages placeholder
  const fontFile = add(stream(`/Length1 ${font.length}`, font));
  const desc = add(`<< /Type /FontDescriptor /FontName /BenchFont /Flags 32 /FontBBox [-200 -250 1200 950] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 ${fontFile} 0 R >>`);
  const widths = Array(95).fill(556).join(" ");
  const fontObj = add(`<< /Type /Font /Subtype /TrueType /BaseFont /BenchFont /FirstChar 32 /LastChar 126 /Widths [${widths}] /FontDescriptor ${desc} 0 R /Encoding /WinAnsiEncoding >>`);
  const kids = [];
  for (let p = 0; p < pageCount; p++) {
    let c = "BT /F1 10 Tf 12 TL 40 750 Td\n";
    for (let l = 0; l < linesPerPage; l++) c += `(Page ${p} line ${l}: the quick brown fox jumps over the lazy dog 0123456789) Tj T*\n`;
    c += "ET";
    const content = add(stream("", Buffer.from(c)));
    kids.push(add(`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents ${content} 0 R /Resources << /Font << /F1 ${fontObj} 0 R >> >> >>`));
  }
  objs[1] = Buffer.from(`<< /Type /Pages /Count ${pageCount} /Kids [${kids.map((k) => `${k} 0 R`).join(" ")}] >>`);
  const parts = [Buffer.from("%PDF-1.4\n")];
  const offs = [];
  let len = parts[0].length;
  objs.forEach((b, i) => {
    offs.push(len);
    const piece = Buffer.concat([Buffer.from(`${i + 1} 0 obj\n`), b, Buffer.from("\nendobj\n")]);
    parts.push(piece);
    len += piece.length;
  });
  let tail = `xref\n0 ${objs.length + 1}\n0000000000 65535 f \n` + offs.map((o) => `${String(o).padStart(10, "0")} 00000 n \n`).join("");
  tail += `trailer\n<< /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${len}\n%%EOF\n`;
  parts.push(Buffer.from(tail));
  return new Uint8Array(Buffer.concat(parts));
}

const spin = Number(opt("--spin", 0));
if (spin > 0) {
  const lines = Number(opt("--lines", 4)), dpi = Number(opt("--dpi", 72));
  const bytes = buildPdf(40, lines);
  const cold = args.includes("--cold");
  let doc = quire.open(bytes), passes = 0;
  const end = performance.now() + spin * 1000;
  const t0 = performance.now();
  while (performance.now() < end) {
    if (cold) { doc.free(); doc = quire.open(bytes); }
    for (let i = 0; i < 40; i++) doc.renderView(i, dpi);
    passes++;
  }
  console.log(`${cold ? "cold" : "warm"} ${lines} lines ${dpi} dpi: ${((performance.now() - t0) / passes).toFixed(3)} ms per 40-page pass (${passes} passes)`);
  process.exit(0);
}

const median = (a) => [...a].sort((x, y) => x - y)[a.length >> 1];
const fixtures = { "40-page shared font": buildPdf(40, 50), "single text page": buildPdf(1, 55) };

function run(mode, bytes, dpi) {
  const doc = quire.open(bytes);
  const n = doc.pageCount;
  const pass = () => {
    let sink = 0;
    for (let i = 0; i < n; i++) {
      const r = mode === "render" ? doc.render(i, dpi) : doc.renderView(i, dpi);
      sink ^= r.data[0] ^ r.width;
    }
    return sink;
  };
  pass(); // warm
  const t = [];
  for (let r = 0; r < RUNS; r++) { const s = performance.now(); pass(); t.push(performance.now() - s); }
  doc.free();
  return median(t);
}

console.log(`font ${fontPath}, runs ${RUNS}, median ms per full pass`);
console.log("fixture".padEnd(22), "dpi", "render()".padStart(9), "renderView()".padStart(13), "copy".padStart(8), "copy%".padStart(6), "grow/call(view-first)");
for (const [name, bytes] of Object.entries(fixtures)) {
  for (const dpi of [72, 150]) {
    const a = run("render", bytes, dpi);
    const b = run("view", bytes, dpi);
    // per-call fixed overhead: tiny call (pageSize) x1000
    const doc = quire.open(bytes);
    const s = performance.now(); for (let i = 0; i < 1000; i++) doc.renderSize(0, dpi); const call = (performance.now() - s) / 1000;
    const mem0 = quire.memory?.buffer?.byteLength;
    doc.free();
    console.log(name.padEnd(22), String(dpi).padStart(3), a.toFixed(3).padStart(9), b.toFixed(3).padStart(13), (a - b).toFixed(3).padStart(8), (((a - b) / a) * 100).toFixed(0).padStart(5) + "%", `renderSize call ${(call * 1000).toFixed(1)}us`);
  }
}

// memory growth: does a steady-state pass grow WASM memory?
{
  const doc = quire.open(fixtures["40-page shared font"]);
  let v = doc.renderView(0, 150);
  const before = v.data.buffer.byteLength;
  for (let i = 0; i < 40; i++) v = doc.renderView(i, 150);
  const after = v.data.buffer.byteLength;
  console.log(`wasm memory after 1st render ${(before / 1048576).toFixed(1)} MiB, after 40 more renders ${(after / 1048576).toFixed(1)} MiB (grew: ${after !== before})`);
  doc.free();
}
