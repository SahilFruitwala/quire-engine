import { deflateSync } from "node:zlib";

/**
 * One-page PDF with a `size` x `size` px photographic-ish RGB image (Flate) drawn at
 * `placedPt` x `placedPt` points. Deterministic gradients plus noise.
 */
export function photoPdf(size = 1000, placedPt = 144) {
  const px = Buffer.alloc(size * size * 3);
  let state = 0x12345678;
  let i = 0;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      for (let c = 0; c < 3; c++) {
        state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
        const noise = ((state >>> 24) % 9) - 4;
        const base = 128 + 90 * Math.sin(x / 70 + c) * Math.cos(y / 90) + 20 * ((x + y) / 300);
        px[i++] = Math.max(0, Math.min(255, Math.round(base + noise)));
      }
    }
  }
  const image = deflateSync(px);
  const content = Buffer.from(`q ${placedPt} 0 0 ${placedPt} 50 50 cm /Im0 Do Q\n`);
  const objects = [
    Buffer.from("<< /Type /Catalog /Pages 2 0 R >>"),
    Buffer.from("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
    Buffer.from(
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>",
    ),
    Buffer.concat([
      Buffer.from(
        `<< /Type /XObject /Subtype /Image /Width ${size} /Height ${size} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length ${image.length} >>\nstream\n`,
      ),
      image,
      Buffer.from("\nendstream"),
    ]),
    Buffer.concat([
      Buffer.from(`<< /Length ${content.length} >>\nstream\n`),
      content,
      Buffer.from("\nendstream"),
    ]),
  ];
  const parts = [Buffer.from("%PDF-1.4\n")];
  let offset = parts[0].length;
  const offsets = [];
  objects.forEach((body, n) => {
    offsets.push(offset);
    const chunk = Buffer.concat([Buffer.from(`${n + 1} 0 obj\n`), body, Buffer.from("\nendobj\n")]);
    parts.push(chunk);
    offset += chunk.length;
  });
  let xref = `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const off of offsets) xref += `${String(off).padStart(10, "0")} 00000 n \n`;
  xref += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${offset}\n%%EOF\n`;
  parts.push(Buffer.from(xref));
  return new Uint8Array(Buffer.concat(parts));
}

/** Whether the PDF bytes contain `needle` (latin1 search). */
export function containsText(bytes, needle) {
  return Buffer.from(bytes).includes(Buffer.from(needle, "latin1"));
}
