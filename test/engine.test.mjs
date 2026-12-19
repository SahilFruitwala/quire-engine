import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { QuireEngineError, createBlank, fromImages, merge, open } from "../pkg/node.js";
import { containsText, photoPdf, solidPng } from "./image-pdf.mjs";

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

/** Minimal one-page PDF whose trailer points at an /Info dictionary with the given body. */
function pdfWithInfo(infoBody) {
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
    infoBody,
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
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R /Info 4 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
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

  it("setMetadata is a partial update: only the given keys change", () => {
    const info =
      "<< /Title (Old Title) /Author (Ann) /Subject (Old Subject) /Keywords (k1, k2) " +
      "/Creator (Maker) /Producer (Prod) /CreationDate (D:20200102030405Z) " +
      "/ModDate (D:20210203040506Z) /Custom (custom-value) >>";
    const doc = open(pdfWithInfo(info));
    try {
      const text = (bytes) => new TextDecoder("latin1").decode(bytes);

      const out = doc.setMetadata({ title: "New Title" });
      const meta = open(out);
      try {
        assert.deepEqual(meta.metadata(), {
          title: "New Title",
          author: "Ann",
          subject: "Old Subject",
          keywords: "k1, k2",
          creator: "Maker",
          producer: "Prod",
        });
      } finally {
        meta.free();
      }
      const raw = text(out);
      assert.ok(raw.includes("/CreationDate (D:20200102030405Z)"));
      assert.ok(raw.includes("/ModDate (D:20210203040506Z)"));
      assert.ok(raw.includes("/Custom (custom-value)"));

      // undefined and null both mean "leave unchanged"; an empty string removes the key.
      const out2 = doc.setMetadata({ title: "T2", author: undefined, subject: null, keywords: "" });
      const meta2 = open(out2);
      try {
        const m = meta2.metadata();
        assert.equal(m.title, "T2");
        assert.equal(m.author, "Ann");
        assert.equal(m.subject, "Old Subject");
        assert.equal(m.keywords, null);
        assert.equal(m.creator, "Maker");
      } finally {
        meta2.free();
      }
      assert.ok(text(out2).includes("/Custom (custom-value)"));

      // An empty update is a no-op on the metadata, and updates compose.
      const out3 = doc.setMetadata({});
      const meta3 = open(out3);
      try {
        assert.equal(meta3.metadata().title, "Old Title");
        const out4 = meta3.setMetadata({ author: "Bob" });
        const meta4 = open(out4);
        try {
          assert.equal(meta4.metadata().title, "Old Title");
          assert.equal(meta4.metadata().author, "Bob");
        } finally {
          meta4.free();
        }
      } finally {
        meta3.free();
      }
    } finally {
      doc.free();
    }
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

  describe("zero-copy and reusable-buffer rendering", () => {
    /** Two pages of different size and content: stamped text on a blank page, and a photo page. */
    function renderTestDoc() {
      const stamped = open(createBlank(400, 300)).stampText(0, {
        text: "Render view parity",
        x: 40,
        y: 60,
        size: 18,
        color: [0.7, 0.1, 0.1],
        opacity: 0.6,
      });
      const photo = photoPdf(200, 144);
      return open(merge([stamped, photo]));
    }

    const CASES = [
      [0, 36],
      [0, 72],
      [0, 150],
      [1, 72],
      [1, 96.5],
      [1, 150],
    ];

    it("renderAll renders every page, or the given pages, exactly as render does", () => {
      const doc = renderTestDoc();
      try {
        const all = doc.renderAll(72);
        assert.deepEqual(all.map((p) => p.page), [0, 1]);
        for (const p of all) {
          const one = doc.render(p.page, 72);
          assert.equal(p.width, one.width);
          assert.equal(p.height, one.height);
          assert.ok(Buffer.from(p.data).equals(Buffer.from(one.data)), `page ${p.page}`);
        }
        assert.notEqual(all[0].data.buffer, all[1].data.buffer, "each page owns its buffer");

        const picked = doc.renderAll(36, { pages: [1, 0, 1] });
        assert.deepEqual(picked.map((p) => p.page), [1, 0, 1]);
        assert.ok(Buffer.from(picked[0].data).equals(Buffer.from(picked[2].data)));
        assert.deepEqual(doc.renderAll(72, { pages: [] }), []);

        const sizes = doc.renderAll().map(({ width, height }) => ({ width, height }));
        assert.deepEqual(sizes, [doc.renderSize(0), doc.renderSize(1)], "dpi defaults to 150");

        for (const pages of [[2], [-1], [0.5], ["0"], 1]) {
          assert.throws(
            () => doc.renderAll(72, { pages }),
            (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
            JSON.stringify(pages),
          );
        }
      } finally {
        doc.free();
      }
    });

    it("renderView matches render byte for byte and reports the same size", () => {
      const doc = renderTestDoc();
      try {
        assert.equal(doc.pageCount, 2);
        for (const [page, dpi] of CASES) {
          const expected = doc.render(page, dpi);
          const view = doc.renderView(page, dpi);
          assert.ok(view.data instanceof Uint8ClampedArray);
          assert.equal(view.width, expected.width);
          assert.equal(view.height, expected.height);
          assert.equal(view.data.length, expected.data.length);
          assert.deepEqual(doc.renderSize(page, dpi), { width: expected.width, height: expected.height });
          // Compare before any other engine call: the view is only valid until then.
          assert.ok(Buffer.from(view.data).equals(Buffer.from(expected.data)), `page ${page} @ ${dpi}`);
          // Opaque white background: every alpha byte is 255.
          for (let i = 3; i < view.data.length; i += 4) {
            if (view.data[i] !== 255) assert.fail(`alpha != 255 at pixel ${(i - 3) / 4}`);
          }
        }
      } finally {
        doc.free();
      }
    });

    it("renderView can be called repeatedly, in any order, reusing one buffer", () => {
      const doc = renderTestDoc();
      try {
        const expected = new Map();
        for (const [page, dpi] of CASES) expected.set(`${page}@${dpi}`, doc.render(page, dpi));
        const order = [...CASES, ...CASES.slice().reverse(), ...CASES];
        for (const [page, dpi] of order) {
          const want = expected.get(`${page}@${dpi}`);
          const view = doc.renderView(page, dpi);
          assert.ok(Buffer.from(view.data).equals(Buffer.from(want.data)), `page ${page} @ ${dpi}`);
        }
        // A copy taken from a view stays valid after later renders.
        const kept = doc.renderView(0, 72).data.slice();
        doc.renderView(1, 150);
        assert.ok(Buffer.from(kept).equals(Buffer.from(expected.get("0@72").data)));
        // Releasing the buffer is safe; the next call allocates again.
        doc.releaseRenderBuffer();
        const again = doc.renderView(1, 72);
        assert.ok(Buffer.from(again.data).equals(Buffer.from(expected.get("1@72").data)));
      } finally {
        doc.free();
      }
    });

    it("renderInto fills a reusable caller buffer identically to render", () => {
      const doc = renderTestDoc();
      try {
        const big = new Uint8Array(doc.renderSize(0, 150).width * doc.renderSize(0, 150).height * 4 + 64);
        big.fill(0xab);
        for (const [page, dpi] of CASES) {
          const expected = doc.render(page, dpi);
          const out = doc.renderInto(page, dpi, big);
          assert.ok(out.data instanceof Uint8Array && !(out.data instanceof Uint8ClampedArray));
          assert.equal(out.data.buffer, big.buffer);
          assert.equal(out.width, expected.width);
          assert.equal(out.height, expected.height);
          assert.equal(out.data.length, expected.data.length);
          assert.ok(Buffer.from(out.data).equals(Buffer.from(expected.data)), `page ${page} @ ${dpi}`);
        }
        // Bytes past the rendered area are left alone.
        const last = doc.render(1, 150);
        for (let i = last.data.length; i < big.length; i++) {
          if (big[i] !== 0xab) assert.fail(`byte ${i} past the render was overwritten`);
        }
      } finally {
        doc.free();
      }
    });

    it("renderInto accepts Uint8ClampedArray (ImageData.data), ArrayBuffer and offset views", () => {
      const doc = renderTestDoc();
      try {
        const expected = doc.render(0, 72);
        const n = expected.data.length;

        const clamped = new Uint8ClampedArray(n);
        const a = doc.renderInto(0, 72, clamped);
        assert.ok(a.data instanceof Uint8ClampedArray);
        assert.ok(Buffer.from(a.data).equals(Buffer.from(expected.data)));

        const ab = new ArrayBuffer(n);
        const b = doc.renderInto(0, 72, ab);
        assert.ok(Buffer.from(b.data).equals(Buffer.from(expected.data)));

        const backing = new ArrayBuffer(n + 100);
        const slice = new Uint8Array(backing, 40, n);
        const c = doc.renderInto(0, 72, slice);
        assert.equal(c.data.byteOffset, 40);
        assert.ok(Buffer.from(c.data).equals(Buffer.from(expected.data)));
        assert.equal(new Uint8Array(backing, 0, 40).every((v) => v === 0), true);
        assert.equal(new Uint8Array(backing, 40 + n).every((v) => v === 0), true);
      } finally {
        doc.free();
      }
    });

    it("renderInto defaults dpi to 150 and rejects bad buffers and bad arguments", () => {
      const doc = renderTestDoc();
      try {
        const { width, height } = doc.renderSize(0);
        assert.deepEqual({ width, height }, { width: doc.render(0).width, height: doc.render(0).height });
        const out = new Uint8Array(width * height * 4);
        assert.equal(doc.renderInto(0, undefined, out).width, width);

        assert.throws(
          () => doc.renderInto(0, 150, new Uint8Array(width * height * 4 - 1)),
          (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
        );
        assert.throws(
          () => doc.renderInto(0, 150, [1, 2, 3]),
          (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
        );
        assert.throws(
          () => doc.renderInto(0, 0, out),
          (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
        );
        assert.throws(
          () => doc.renderInto(9, 72, out),
          (err) => err instanceof QuireEngineError && err.code === "page-out-of-range",
        );
        assert.throws(
          () => doc.renderView(9, 72),
          (err) => err instanceof QuireEngineError && err.code === "page-out-of-range",
        );
        assert.throws(
          () => doc.renderView(0, -1),
          (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
        );
        // A failed call leaves the engine usable.
        assert.equal(doc.renderView(0, 72).width, 400);
      } finally {
        doc.free();
      }
      assert.throws(
        () => doc.renderView(0, 72),
        (err) => err instanceof QuireEngineError && err.code === "freed",
      );
    });
  });

  describe("document-lifetime caches", () => {
    const SYSTEM_FONTS = [
      "/System/Library/Fonts/Supplemental/Arial.ttf",
      DEJAVU,
    ];
    const fontPath = SYSTEM_FONTS.find((p) => existsSync(p));
    const PAGES = 70; // more than the cache's 64-page reset interval

    /** PAGES pages that each carry the same embedded font (when a system font exists) plus their own text. */
    function sharedFontDoc() {
      const font = fontPath ? readFileSync(fontPath) : undefined;
      const pages = [];
      for (let i = 0; i < PAGES; i++) {
        pages.push(
          open(createBlank(300, 200)).stampText(0, {
            text: `Page ${i} cache check quick brown fox`,
            x: 20 + (i % 5),
            y: 40 + i,
            size: 14,
            font,
          }),
        );
      }
      return merge(pages);
    }

    function sameBytes(a, b) {
      return a.length === b.length && Buffer.from(a).equals(Buffer.from(b));
    }

    it("repeated and shared-font renders are byte-identical to a fresh document", () => {
      const bytes = sharedFontDoc();
      const doc = open(bytes);
      try {
        assert.equal(doc.pageCount, PAGES);
        for (const dpi of [72, 150]) {
          for (let page = 0; page < PAGES; page++) {
            const fresh = open(bytes);
            const want = fresh.render(page, dpi);
            fresh.free();
            const got = doc.render(page, dpi);
            assert.equal(got.width, want.width);
            assert.ok(sameBytes(got.data, want.data), `page ${page} @ ${dpi} dpi`);
          }
        }
        // The same page again, on a fully warm cache, through every render entry point.
        const first = doc.render(3, 72);
        assert.ok(sameBytes(doc.render(3, 72).data, first.data));
        assert.ok(sameBytes(doc.renderView(3, 72).data, first.data));
        const out = new Uint8Array(first.data.length);
        assert.ok(sameBytes(doc.renderInto(3, 72, out).data, first.data));
      } finally {
        doc.free();
      }
    });

    it("text and search repeat identically and match a fresh document", () => {
      const bytes = sharedFontDoc();
      const doc = open(bytes);
      const fresh = open(bytes);
      try {
        for (let pass = 0; pass < 2; pass++) {
          for (let page = 0; page < PAGES; page++) {
            assert.deepEqual(doc.text(page), fresh.text(page), `page ${page} pass ${pass}`);
          }
        }
        assert.deepEqual(doc.search("cache check"), fresh.search("cache check"));
        assert.equal(doc.search("cache check").length, PAGES);
      } finally {
        doc.free();
        fresh.free();
      }
    });

    it("clearCache leaves output unchanged and is safe to call repeatedly", () => {
      const bytes = sharedFontDoc();
      const doc = open(bytes);
      try {
        const text = doc.text(5);
        const pixels = doc.render(5, 72);
        doc.clearCache();
        doc.clearCache();
        assert.deepEqual(doc.text(5), text);
        assert.ok(sameBytes(doc.render(5, 72).data, pixels.data));
      } finally {
        doc.free();
      }
      assert.throws(
        () => doc.clearCache(),
        (err) => err instanceof QuireEngineError && err.code === "freed",
      );
    });

    it("an edit is a new document: no stale cache shows through", () => {
      const bytes = sharedFontDoc();
      const doc = open(bytes);
      try {
        const before = doc.render(0, 72);
        const textBefore = doc.text(0);
        const editedBytes = doc.stampText(0, { text: "AFTER-EDIT", x: 10, y: 150, size: 14 });
        const edited = open(editedBytes);
        try {
          assert.ok(edited.text(0).some((t) => t.str.includes("AFTER-EDIT")));
          assert.ok(!sameBytes(edited.render(0, 72).data, before.data));
        } finally {
          edited.free();
        }
        assert.ok(!doc.text(0).some((t) => t.str.includes("AFTER-EDIT")));
        assert.deepEqual(doc.text(0), textBefore);
        assert.ok(sameBytes(doc.render(0, 72).data, before.data));
      } finally {
        doc.free();
      }
    });
  });
});

describe("render size", () => {
  const dpis = [72, 96, 150, 200, 300];
  const cases = [
    [612, 792, [[612, 792], [816, 1056], [1275, 1650], [1700, 2200], [2550, 3300]]],
    [595.28, 841.89, [[595, 841], [793, 1122], [1240, 1753], [1653, 2338], [2480, 3507]]],
    [200.5, 333.3, [[200, 333], [267, 444], [417, 694], [556, 925], [835, 1388]]],
  ];

  it("predicts exact pixel sizes, upright and rotated 90 degrees", () => {
    for (const [w, h, expected] of cases) {
      const doc = open(createBlank(w, h));
      const rotated = open(doc.rotatePages([{ page: 0, degrees: 90 }]));
      dpis.forEach((dpi, i) => {
        const [ew, eh] = expected[i];
        assert.deepEqual(doc.renderSize(0, dpi), { width: ew, height: eh }, `${w}x${h}@${dpi}`);
        assert.deepEqual(rotated.renderSize(0, dpi), { width: eh, height: ew }, `${w}x${h} rot@${dpi}`);
      });
      doc.free();
      rotated.free();
    }
  });

  it("renders Letter at 150 dpi to 1275x1650 through every render path", () => {
    const doc = open(createBlank(612, 792));
    const { width, height } = doc.renderSize(0, 150);
    assert.deepEqual([width, height], [1275, 1650]);
    const r = doc.render(0, 150);
    assert.deepEqual([r.width, r.height, r.data.length], [1275, 1650, 1275 * 1650 * 4]);
    const v = doc.renderView(0, 150);
    assert.deepEqual([v.width, v.height], [1275, 1650]);
    const out = new Uint8Array(width * height * 4);
    const into = doc.renderInto(0, 150, out);
    assert.deepEqual([into.width, into.height, into.data.length], [1275, 1650, out.length]);
    doc.free();
  });
  describe("draw", () => {
    const RED_PNG = Uint8Array.from(
      Buffer.from(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC",
        "base64",
      ),
    );

    /** RGB at upright pixel (x, y) of `page` rendered at 72 dpi. */
    function pixel(doc, page, x, y) {
      const { width, data } = doc.render(page, 72);
      const i = (y * width + x) * 4;
      return [data[i], data[i + 1], data[i + 2]];
    }
    function assertPixel(doc, page, x, y, want, tol = 6) {
      const got = pixel(doc, page, x, y);
      assert.ok(
        got.every((c, k) => Math.abs(c - want[k]) <= tol),
        `pixel (${x},${y}) page ${page}: got ${got}, want ${want}`,
      );
    }
    const WHITE = [255, 255, 255];

    it("draws shapes, arrow, highlight, step circle, text and image across pages in one save", () => {
      const two = merge([createBlank(400, 300), createBlank(400, 300)]);
      const doc = open(two);
      let out;
      try {
        out = doc.draw([
          { page: 0, kind: "path", ops: [["rect", 20, 20, 60, 40]], fill: [1, 0, 0] },
          { page: 0, kind: "path", ops: [["rect", 120, 20, 60, 40]], stroke: [0, 0, 1], width: 6 },
          { page: 0, kind: "path", ops: [["ellipse", 220, 20, 80, 80]], fill: [0, 0.6, 0], stroke: [0, 0, 0] },
          // arrow: shaft + head
          {
            page: 0,
            kind: "path",
            ops: [["M", 20, 200], ["L", 120, 200], ["M", 100, 190], ["L", 120, 200], ["L", 100, 210]],
            stroke: [0, 0, 0],
            width: 4,
            cap: "round",
            join: "round",
          },
          // highlight over text
          { page: 0, kind: "text", text: "HIGHLIGHT ME", x: 20, y: 250, size: 30 },
          {
            page: 0,
            kind: "path",
            ops: [["rect", 20, 250, 200, 36]],
            fill: [1, 1, 0],
            blend: "multiply",
            opacity: 1,
          },
          // numbered step circle
          { page: 1, kind: "path", ops: [["ellipse", 40, 40, 30, 30]], fill: [0.1, 0.3, 0.9] },
          { page: 1, kind: "text", text: "1", x: 50, y: 46, size: 18, color: [1, 1, 1] },
          { page: 1, kind: "image", bytes: RED_PNG, x: 100, y: 40, w: 30, h: 30 },
          { page: 1, kind: "image", bytes: RED_PNG, x: 150, y: 40, w: 30, h: 30 },
          { page: 1, kind: "path", ops: [["rect", 200, 40, 40, 40]], fill: [0, 0, 0], opacity: 0.5 },
        ]);
      } finally {
        doc.free();
      }
      const result = open(out);
      try {
        assert.equal(result.pageCount, 2);
        assertPixel(result, 0, 50, 40, [255, 0, 0]);
        assertPixel(result, 0, 150, 40, WHITE); // stroke-only rect is hollow
        assertPixel(result, 0, 122, 40, [0, 0, 255]);
        assertPixel(result, 0, 260, 60, [0, 153, 0]);
        assertPixel(result, 0, 222, 22, WHITE); // ellipse bbox corner
        assertPixel(result, 0, 70, 200, [0, 0, 0]); // arrow shaft
        assertPixel(result, 0, 25, 252, [255, 255, 0]); // highlight on white (above the glyphs)
        assert.ok(result.search("HIGHLIGHT ME").length > 0);
        assertPixel(result, 1, 45, 55, [26, 77, 230]);
        assertPixel(result, 1, 115, 55, [255, 0, 0]);
        assertPixel(result, 1, 165, 55, [255, 0, 0]);
        assertPixel(result, 1, 220, 60, [128, 128, 128], 8);
        assertPixel(result, 1, 60, 200, WHITE);
        // the same image used twice is embedded once
        assert.equal(Buffer.from(out).toString("latin1").split("/Subtype /Image").length - 1, 1);
      } finally {
        result.free();
      }
    });

    it("places items like stampText/stampImage on rotated pages", () => {
      const rotated = open(createBlank(400, 300)).rotatePages([{ page: 0, degrees: 90 }]);
      const base = open(rotated);
      const stamp = { text: "Same spot", x: 30, y: 40, size: 24, color: [0.8, 0.1, 0.1] };
      const viaStamp = open(base.stampText(0, stamp));
      const viaDraw = open(base.draw([{ kind: "text", page: 0, ...stamp }]));
      try {
        const a = viaStamp.render(0, 72);
        const b = viaDraw.render(0, 72);
        assert.ok(Buffer.from(a.data).equals(Buffer.from(b.data)));
        const img = open(base.draw([{ kind: "path", page: 0, ops: [["rect", 20, 20, 40, 40]], fill: [1, 0, 0] }]));
        assertPixel(img, 0, 40, 40, [255, 0, 0]);
        assertPixel(img, 0, 70, 40, WHITE);
        img.free();
      } finally {
        base.free();
        viaStamp.free();
        viaDraw.free();
      }
    });

    it("embeds a Unicode font for text items", { skip: !existsSync(DEJAVU) }, () => {
      const font = new Uint8Array(readFileSync(DEJAVU));
      const doc = open(createBlank(400, 300));
      const out = doc.draw([{ kind: "text", page: 0, text: UNICODE_SAMPLE, x: 20, y: 60, size: 20, font }]);
      const result = open(out);
      try {
        assertUnicodeFound(result);
      } finally {
        doc.free();
        result.free();
      }
    });

    it("rejects invalid items with typed errors", () => {
      const doc = open(createBlank(400, 300));
      const rect = { page: 0, kind: "path", ops: [["rect", 1, 1, 5, 5]], fill: [1, 0, 0] };
      const invalid = (items) =>
        assert.throws(
          () => doc.draw(items),
          (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
        );
      try {
        invalid([]);
        invalid("nope");
        invalid([{ ...rect, ops: [] }]);
        invalid([{ ...rect, ops: [["L", 1, 1]] }]);
        invalid([{ ...rect, ops: [["M", 1]] }]);
        invalid([{ ...rect, ops: [["M", Number.NaN, 1]] }]);
        invalid([{ ...rect, width: -1 }]);
        invalid([{ ...rect, width: Number.POSITIVE_INFINITY }]);
        invalid([{ ...rect, opacity: 1.5 }]);
        invalid([{ ...rect, fill: undefined }]);
        invalid([{ ...rect, kind: "star" }]);
        invalid([{ kind: "image", page: 0, bytes: RED_PNG, x: 0, y: 0, w: 0, h: 5 }]);
        assert.throws(
          () => doc.draw([{ ...rect, page: 5 }]),
          (err) => err instanceof QuireEngineError && err.code === "page-out-of-range",
        );
      } finally {
        doc.free();
      }
    });
  });
  describe("fromImages", () => {
    const invalid = (fn, code, pattern) =>
      assert.throws(
        fn,
        (err) =>
          err instanceof QuireEngineError &&
          err.code === code &&
          (pattern === undefined || pattern.test(err.message)),
      );

    it("makes one page per image, in order, sized by dpi", () => {
      const pdf = fromImages([solidPng(96, 48), solidPng(48, 96, [0, 0, 255])]);
      assert.ok(pdf instanceof Uint8Array);
      const doc = open(pdf);
      try {
        assert.equal(doc.pageCount, 2);
        assert.deepEqual(doc.pageSize(0), { width: 72, height: 36 });
        assert.deepEqual(doc.pageSize(1), { width: 36, height: 72 });
        const { width, data } = doc.render(1, 72);
        assert.deepEqual(Array.from(data.slice(((20 * width) + 10) * 4, ((20 * width) + 10) * 4 + 3)), [0, 0, 255]);
      } finally {
        doc.free();
      }
      const same = fromImages([solidPng(10, 10)], { dpi: 72, compress: true });
      const small = open(same);
      assert.equal(small.pageSize(0).width, 10);
      small.free();
    });

    it("accepts ArrayBuffer input and fits fixed paper with a margin", () => {
      const png = solidPng(200, 100);
      const buffer = png.buffer.slice(png.byteOffset, png.byteOffset + png.byteLength);
      const doc = open(fromImages([buffer], { pageSize: "A4", margin: 36 }));
      try {
        const { width, height } = doc.pageSize(0);
        assert.ok(Math.abs(width - 841.89) < 0.02 && Math.abs(height - 595.28) < 0.02);
        const img = doc.render(0, 72);
        const at = (x, y) => Array.from(img.data.slice((y * img.width + x) * 4, (y * img.width + x) * 4 + 3));
        assert.deepEqual(at(10, 10), [255, 255, 255]);
        assert.deepEqual(at(420, 300), [255, 0, 0]);
      } finally {
        doc.free();
      }
    });

    it("takes a custom [width, height] page size and turns it to match the image", () => {
      const doc = open(fromImages([solidPng(20, 40)], { pageSize: [300, 200] }));
      try {
        assert.deepEqual(doc.pageSize(0), { width: 200, height: 300 });
      } finally {
        doc.free();
      }
    });

    it("rejects bad input with stable error codes", () => {
      invalid(() => fromImages([]), "invalid-argument");
      invalid(() => fromImages("nope"), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2), "text"]), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2)], { pageSize: "tabloid" }), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2)], { pageSize: [1, 2, 3] }), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2)], { margin: -1 }), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2)], { margin: "1" }), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2)], { dpi: 0 }), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2)], { pageSize: [0, 100] }), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2)], { pageSize: "a4", margin: 500 }), "invalid-argument");
      invalid(() => fromImages([solidPng(2, 2), Uint8Array.of(1, 2, 3)]), "unsupported", /image 1:/);
      invalid(
        () => fromImages([solidPng(8, 8).subarray(0, 40)]),
        "invalid-argument",
        /image 0:/,
      );
      invalid(
        () => fromImages([Uint8Array.of(0x49, 0x49, 0x2a, 0x00, 8, 0, 0, 0)]),
        "unsupported",
        /TIFF/,
      );
    });
  });
});
