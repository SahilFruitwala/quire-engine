import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { QuireEngineError, createBlank, merge, open } from "../pkg/node.js";
import { containsText, photoPdf } from "./image-pdf.mjs";

const DEJAVU = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
const UNICODE_SAMPLE = "Héllo Привет Ωμέγα";

/** Minimal single-page PDF with one text field `name` (classic xref built by hand). */
function textFieldPdf() {
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << >> /Annots [4 0 R] >>",
    "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [20 220 380 250] /P 3 0 R >>",
  ];
  let pdf = "%PDF-1.4\n";
  const offsets = objects.map((body, i) => {
    const off = pdf.length;
    pdf += `${i + 1} 0 obj\n${body}\nendobj\n`;
    return off;
  });
  const xref = pdf.length;
  pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const off of offsets) pdf += `${String(off).padStart(10, "0")} 00000 n \n`;
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return new TextEncoder().encode(pdf);
}

function assertUnicodeFound(doc) {
  for (const needle of [UNICODE_SAMPLE, "Héllo", "Привет", "Ωμέγα"]) {
    assert.ok(doc.search(needle, { caseSensitive: true }).length > 0, `missing ${needle}`);
  }
}

describe("quire-engine WASM E2E", () => {
  it("creates blank PDF, stamps text/watermark, searches, rotates, crops, and merges", () => {
    const blankBytes = createBlank(400, 300);
    assert.ok(blankBytes instanceof Uint8Array && blankBytes.length > 50);

    const doc = open(blankBytes);
    try {
      assert.equal(doc.pageCount, 1);
      const sz = doc.pageSize(0);
      assert.ok(Math.abs(sz.width - 400) < 0.1);
      assert.ok(Math.abs(sz.height - 300) < 0.1);

      const stampedBytes = doc.stampText(0, {
        text: "Hello Quire Engine",
        x: 40,
        y: 60,
        size: 16,
        color: [0.1, 0.2, 0.3],
        opacity: 0.8,
        rotation: 0,
      });

      const stamped = open(stampedBytes);
      try {
        const hits = stamped.search("Quire", { caseSensitive: true });
        assert.equal(hits.length, 1);
        assert.equal(hits[0].page, 0);
        assert.equal(hits[0].str, "Quire");

        const rendered = stamped.render(0, 72);
        assert.equal(rendered.width, 400);
        assert.equal(rendered.height, 300);
        assert.equal(rendered.data.length, 400 * 300 * 4);

        const mergedBytes = merge([stampedBytes, { data: blankBytes, pages: [0] }], {
          compress: true,
        });
        const merged = open(mergedBytes);
        try {
          assert.equal(merged.pageCount, 2);

          const outlineBytes = merged.setOutline([
            {
              title: "Cover",
              page: 0,
              children: [{ title: "Details", page: 0, children: [] }],
            },
            { title: "Appendix", page: 1, children: [] },
          ]);

          const withOutline = open(outlineBytes);
          try {
            const outline = withOutline.outline();
            assert.equal(outline.length, 2);
            assert.equal(outline[0].title, "Cover");
            assert.equal(outline[0].children[0].title, "Details");
            assert.equal(outline[1].page, 1);

            const metaBytes = withOutline.setMetadata({
              title: "WASM E2E",
              author: "Quire",
            });
            const withMeta = open(metaBytes);
            try {
              assert.equal(withMeta.metadata().title, "WASM E2E");
              // Outline must survive metadata update
              assert.equal(withMeta.outline().length, 2);
            } finally {
              withMeta.free();
            }
          } finally {
            withOutline.free();
          }
        } finally {
          merged.free();
        }
      } finally {
        stamped.free();
      }
    } finally {
      doc.free();
    }
  });

  it("adds/reads/deletes annotations and performs partial-line true redaction", () => {
    const blank = createBlank(400, 300);
    const d0 = open(blank);
    let stampedBytes;
    try {
      stampedBytes = d0.stampText(0, {
        text: "Keep SECRET Keep2",
        x: 36,
        y: 80,
        size: 16,
      });
    } finally {
      d0.free();
    }

    const d1 = open(stampedBytes);
    try {
      const withAnnotBytes = d1.addAnnotation(0, {
        kind: "highlight",
        rect: [36, 75, 100, 20],
        color: [1, 0.9, 0],
        contents: "Check this",
      });
      const d2 = open(withAnnotBytes);
      try {
        const annots = d2.annotations(0);
        assert.equal(annots.length, 1);
        assert.equal(annots[0].kind, "Highlight");
        assert.equal(annots[0].contents, "Check this");
        assert.equal(annots[0].uri, null);
        assert.equal(annots[0].destPage, null);

        const hits = d2.search("SECRET", { caseSensitive: true });
        assert.equal(hits.length, 1);
        const h = hits[0];

        const redactedBytes = d2.redact(
          [{ page: 0, rects: [[h.x, h.y, h.w, h.h]] }],
          { color: [0, 0, 0], compress: false },
        );
        const d3 = open(redactedBytes);
        try {
          assert.equal(d3.search("SECRET", { caseSensitive: false }).length, 0);
          const rawStr = new TextDecoder("latin1").decode(redactedBytes);
          assert.ok(!rawStr.includes("SECRET"), "SECRET bytes must be stripped");
          assert.equal(d3.search("Keep", { caseSensitive: true }).length, 2);
        } finally {
          d3.free();
        }
      } finally {
        d2.free();
      }
    } finally {
      d1.free();
    }
  });

  it("redacts images and vector paths under the box, with opt-out flags", () => {
    // Blue vector triangle (PDF 20,100 / 220,100 / 120,200) + 4x4 green ASCIIHex image at PDF (250,100) size 100x100.
    const hexPixels = "11EE22".repeat(16);
    const content =
      "0 0 1 rg 20 100 m 220 100 l 120 200 l h f\nq 100 0 0 100 250 100 cm /Im0 Do Q\n";
    const imageBody = `<< /Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length ${hexPixels.length + 1} >>\nstream\n${hexPixels}>\nendstream`;
    const objects = [
      "<< /Type /Catalog /Pages 2 0 R >>",
      "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>",
      imageBody,
      `<< /Length ${content.length} >>\nstream\n${content}endstream`,
    ];
    let pdf = "%PDF-1.4\n";
    const offsets = objects.map((body, i) => {
      const off = pdf.length;
      pdf += `${i + 1} 0 obj\n${body}\nendobj\n`;
      return off;
    });
    const xref = pdf.length;
    pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
    for (const off of offsets) pdf += `${String(off).padStart(10, "0")} 00000 n \n`;
    pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
    const bytes = new TextEncoder().encode(pdf);

    // Upright box x 90..110, y 120..140 covers vector pixels only; second box covers the image.
    const rects = [
      [90, 120, 20, 20],
      [280, 120, 20, 20],
    ];
    const pixel = (rendered, x, y) => {
      const i = (y * rendered.width + x) * 4;
      return [rendered.data[i], rendered.data[i + 1], rendered.data[i + 2]];
    };
    const run = (options) => {
      const doc = open(bytes);
      try {
        const out = doc.redact([{ page: 0, rects }], { color: [1, 0, 0], ...options });
        const re = open(out);
        try {
          return {
            raw: new TextDecoder("latin1").decode(out),
            rendered: re.render(0, 72),
          };
        } finally {
          re.free();
        }
      } finally {
        doc.free();
      }
    };

    const full = run({});
    assert.ok(!full.raw.includes("11EE22"), "image samples under the box must be rewritten");
    // The triangle (non-rect path) is removed entirely, even where it lies outside the box; the green image
    // outside its box stays visible.
    assert.deepEqual(pixel(full.rendered, 120, 190), [255, 255, 255]);
    assert.deepEqual(pixel(full.rendered, 100, 130), [255, 0, 0]);
    assert.deepEqual(pixel(full.rendered, 330, 180), [0x11, 0xee, 0x22]);
    assert.deepEqual(pixel(full.rendered, 290, 130), [255, 0, 0]);

    const off = run({ images: false, vectors: false });
    assert.ok(off.raw.includes("11EE22"), "images:false keeps the original image bytes");
    assert.deepEqual(pixel(off.rendered, 120, 190), [0, 0, 255]);

    const imagesOnly = run({ vectors: false });
    assert.ok(!imagesOnly.raw.includes("11EE22"));
    assert.deepEqual(pixel(imagesOnly.rendered, 120, 190), [0, 0, 255]);
  });

  it("surfaces typed QuireEngineError codes", () => {
    assert.throws(
      () => open(new Uint8Array([1, 2, 3, 4])),
      (err) => err instanceof QuireEngineError && err.code === "invalid-pdf",
    );

    const doc = open(createBlank(200, 200));
    try {
      assert.throws(
        () => doc.pageSize(5),
        (err) => err instanceof QuireEngineError && err.code === "page-out-of-range",
      );
    } finally {
      doc.free();
    }
    assert.throws(
      () => doc.pageCount,
      (err) => err instanceof QuireEngineError && err.code === "freed",
    );
  });

  it("reads and writes page labels and embedded file attachments", () => {
    const b = createBlank(200, 200);
    const merged = merge([b, b, b, b]);
    const doc = open(merged);
    try {
      const labeledBytes = doc.setPageLabels(
        [
          { page: 0, style: "r" },
          { page: 2, style: "D", prefix: "§", start: 7 },
          { page: 3, style: "A", start: 27 },
        ],
        { compress: true },
      );
      const labeled = open(labeledBytes);
      try {
        assert.equal(labeled.pageLabels().length, 3);
        assert.equal(labeled.pageLabel(0), "i");
        assert.equal(labeled.pageLabel(1), "ii");
        assert.equal(labeled.pageLabel(2), "§7");
        assert.equal(labeled.pageLabel(3), "AA");

        const payload = new TextEncoder().encode("quire attachment payload\n");
        const withAttBytes = labeled.addAttachment("hello.txt", payload, {
          mime: "text/plain",
          description: "greeting",
          compress: true,
        });
        const withAtt = open(withAttBytes);
        try {
          const atts = withAtt.attachments();
          assert.equal(atts.length, 1);
          assert.equal(atts[0].name, "hello.txt");
          assert.equal(atts[0].description, "greeting");
          assert.equal(atts[0].mime, "text/plain");
          assert.deepEqual(withAtt.attachmentBytes("hello.txt"), payload);
          // Page labels survived addAttachment
          assert.equal(withAtt.pageLabel(2), "§7");

          const removedBytes = withAtt.removeAttachment("hello.txt");
          const removed = open(removedBytes);
          try {
            assert.equal(removed.attachments().length, 0);
          } finally {
            removed.free();
          }
        } finally {
          withAtt.free();
        }
      } finally {
        labeled.free();
      }
    } finally {
      doc.free();
    }
  });

  it("encrypts PDFs with AES-128 user/owner passwords and permissions", () => {
    const blank = createBlank(300, 200);
    const d0 = open(blank);
    let stampedBytes;
    try {
      stampedBytes = d0.stampText(0, { text: "Confidential Text", x: 36, y: 80, size: 16 });
    } finally {
      d0.free();
    }
    const d1 = open(stampedBytes);
    let encBytes;
    try {
      encBytes = d1.encrypt(
        {
          userPassword: "user",
          ownerPassword: "owner",
          permissions: { print: false, copy: false },
        },
        { compress: true },
      );
    } finally {
      d1.free();
    }

    assert.throws(
      () => open(encBytes),
      (err) => err instanceof QuireEngineError && err.code === "password",
    );
    assert.throws(
      () => open(encBytes, { password: "wrong" }),
      (err) => err instanceof QuireEngineError && err.code === "password",
    );

    for (const pw of ["user", "owner"]) {
      const opened = open(encBytes, { password: pw });
      try {
        assert.equal(opened.pageCount, 1);
        assert.equal(opened.search("Confidential", { caseSensitive: true }).length, 1);
      } finally {
        opened.free();
      }
    }
  });

  it("embeds a TrueType font for Unicode stamps, FreeText annotations, and form fields", {
    skip: !existsSync(DEJAVU) && `${DEJAVU} not found`,
  }, () => {
    const font = new Uint8Array(readFileSync(DEJAVU));
    const blank = createBlank(400, 300);

    const doc = open(blank);
    let stamped;
    let freetext;
    try {
      stamped = doc.stampText(0, { text: UNICODE_SAMPLE, x: 20, y: 60, size: 20, font });
      freetext = doc.addAnnotation(0, {
        kind: "freetext",
        rect: [20, 120, 300, 30],
        text: UNICODE_SAMPLE,
        fontSize: 16,
        color: [0, 0, 0],
        font,
      });
      // ArrayBuffer fonts are accepted too; garbage is a typed error.
      doc.stampText(0, { text: "ok", x: 0, y: 0, font: font.buffer.slice(0) });
      assert.throws(
        () => doc.stampText(0, { text: "x", x: 0, y: 0, font: new Uint8Array([1, 2, 3]) }),
        (err) => err instanceof QuireEngineError && err.code === "invalid-font",
      );
    } finally {
      doc.free();
    }

    const s = open(stamped);
    try {
      assertUnicodeFound(s);
      assert.equal(s.render(0, 72).width, 400);
    } finally {
      s.free();
    }
    const f = open(freetext);
    try {
      const [annot] = f.annotations(0);
      assert.equal(annot.kind, "FreeText");
      assert.equal(annot.contents, UNICODE_SAMPLE);
      assert.equal(f.render(0, 72).height, 300);
    } finally {
      f.free();
    }

    const form = open(textFieldPdf());
    let flat;
    let filled;
    try {
      filled = form.fillForm({ name: UNICODE_SAMPLE }, { font });
      flat = form.fillForm({ name: UNICODE_SAMPLE }, { font, flatten: true, compress: true });
    } finally {
      form.free();
    }
    const fd = open(filled);
    try {
      assert.equal(fd.formFields()[0].value, UNICODE_SAMPLE);
    } finally {
      fd.free();
    }
    const fl = open(flat);
    try {
      assertUnicodeFound(fl);
    } finally {
      fl.free();
    }
  });

  it("recompresses images on save({ images }) and fits a target size with saveToTarget", () => {
    const source = photoPdf(1000, 144);
    const doc = open(source);
    try {
      const lossless = doc.save({ compress: true });
      assert.ok(!containsText(lossless, "/DCTDecode"));

      const lossy = doc.save({ compress: true, images: { quality: 75, maxDpi: 150 } });
      assert.ok(lossy.length * 4 < lossless.length, `${lossy.length} vs ${lossless.length}`);
      assert.ok(containsText(lossy, "/DCTDecode"));
      assert.ok(containsText(lossy, "/Width 300"));
      const gray = doc.save({ images: { grayscale: true, maxDpi: null } });
      assert.ok(containsText(gray, "/DeviceGray"));
      assert.ok(containsText(gray, "/Width 1000"));
      for (const bytes of [lossy, gray]) {
        const re = open(bytes);
        try {
          assert.equal(re.pageCount, 1);
          assert.equal(re.render(0, 72).width, 400);
        } finally {
          re.free();
        }
      }

      // Generous target: lossless, step null.
      const easy = doc.saveToTarget({ target: lossless.length + 1000 });
      assert.equal(easy.step, null);
      assert.equal(easy.fits, true);
      assert.ok(easy.bytes instanceof Uint8Array && easy.bytes.length <= lossless.length + 1000);

      // Tight target: needs a lossy step.
      const tight = doc.saveToTarget({ target: Math.floor(lossless.length / 5) });
      assert.equal(tight.fits, true);
      assert.ok(Number.isInteger(tight.step) && tight.step >= 1 && tight.step <= 5);
      assert.ok(tight.bytes.length <= lossless.length / 5);

      // Impossible target: smallest output, fits false.
      const impossible = doc.saveToTarget({ target: 100 });
      assert.equal(impossible.fits, false);
      assert.ok(impossible.step >= 1);
      assert.ok(impossible.bytes.length <= tight.bytes.length);

      const gs = doc.saveToTarget({ target: lossless.length, grayscale: true });
      assert.ok(gs.step >= 1 && gs.fits);
      assert.ok(containsText(gs.bytes, "/DeviceGray"));

      assert.throws(
        () => doc.saveToTarget({ target: -1 }),
        (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
      );
    } finally {
      doc.free();
    }
  });
});
