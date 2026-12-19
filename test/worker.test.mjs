import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

// Minimal browser-like Web Worker + file:// fetch harness so we test the real
// `pkg/worker-client.js` <-> `pkg/worker.js` RPC bridge end-to-end in Node.
const origFetch = globalThis.fetch;
globalThis.fetch = async (input, init) => {
  const url = input instanceof URL ? input : new URL(String(input));
  if (url.protocol === "file:") {
    const bytes = await readFile(fileURLToPath(url));
    return new Response(bytes, {
      status: 200,
      headers: { "content-type": "application/wasm" },
    });
  }
  return origFetch(input, init);
};

class ShimWorker {
  #port;
  #ready;
  #closed = false;

  constructor(workerUrl) {
    const channel = new MessageChannel();
    this.#port = channel.port1;
    const workerPort = channel.port2;
    this.#port.start();
    workerPort.start();

    const workerSelf = {
      addEventListener: (type, fn) => workerPort.addEventListener(type, fn),
      postMessage: (msg, transfer) => workerPort.postMessage(msg, transfer),
    };
    globalThis.self = workerSelf;
    this.#ready = import(`${workerUrl.href}?t=${Date.now()}`);
  }

  addEventListener(type, fn) {
    this.#port.addEventListener(type, fn);
  }

  postMessage(msg, transfer) {
    if (this.#closed) return;
    this.#ready.then(() => {
      if (!this.#closed) this.#port.postMessage(msg, transfer);
    });
  }

  terminate() {
    this.#closed = true;
    this.#port.close();
  }
}

globalThis.Worker = ShimWorker;

const { EngineWorkerClient } = await import("../pkg/worker-client.js");
const { QuireEngineError } = await import("../pkg/index.js");
const { containsText, photoPdf, solidPng } = await import("./image-pdf.mjs");

const DEJAVU = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
const UNICODE_SAMPLE = "Héllo Привет Ωμέγα";

describe("EngineWorkerClient + worker.js RPC E2E", () => {
  it("runs createBlank, stampText, search, render, labels, attachments, encrypt, and redact via Worker RPC", async () => {
    const client = new EngineWorkerClient();
    try {
      const blank = await client.createBlank(400, 300);
      assert.ok(blank instanceof Uint8Array && blank.length > 50);

      const doc = await client.open(blank);
      assert.equal(doc.pageCount, 1);
      const sz = await doc.pageSize(0);
      assert.ok(Math.abs(sz.width - 400) < 0.1);

      const stampedBytes = await doc.stampText(0, {
        text: "Worker SECRET Hello",
        x: 40,
        y: 80,
        size: 16,
      });
      await doc.free();

      const stamped = await client.open(stampedBytes);
      const hits = await stamped.search("SECRET", { caseSensitive: true });
      assert.equal(hits.length, 1);

      const rendered = await stamped.render(0, 72);
      await stamped.clearCache();
      const again = await stamped.render(0, 72);
      assert.deepEqual(again.data, rendered.data);
      assert.equal(rendered.width, 400);
      assert.equal(rendered.height, 300);
      assert.equal(rendered.data.length, 400 * 300 * 4);

      const labeledBytes = await stamped.setPageLabels([{ page: 0, style: "R", start: 4 }]);
      const labeled = await client.open(labeledBytes);
      assert.equal(await labeled.pageLabel(0), "IV");

      const payload = new TextEncoder().encode("worker-att");
      const withAttBytes = await labeled.addAttachment("w.txt", payload, {
        mime: "text/plain",
        description: "from worker",
      });
      const withAtt = await client.open(withAttBytes);
      assert.equal((await withAtt.attachments()).length, 1);
      assert.deepEqual(await withAtt.attachmentBytes("w.txt"), payload);

      const encBytes = await withAtt.encrypt(
        { userPassword: "u", ownerPassword: "o", permissions: { print: false } },
        { compress: true },
      );
      await assert.rejects(
        () => client.open(encBytes),
        (err) => err instanceof QuireEngineError && err.code === "password",
      );
      const dec = await client.open(encBytes, { password: "u" });
      assert.equal(dec.pageCount, 1);

      const h = hits[0];
      const redactedBytes = await stamped.redact([{ page: 0, rects: [[h.x, h.y, h.w, h.h]] }]);
      const redacted = await client.open(redactedBytes);
      assert.equal((await redacted.search("SECRET")).length, 0);
      assert.equal((await redacted.search("Worker")).length, 1);

      await Promise.all([
        stamped.free(),
        labeled.free(),
        withAtt.free(),
        dec.free(),
        redacted.free(),
      ]);
    } finally {
      client.terminate();
    }
  });

  it("embeds a Unicode TrueType font through Worker RPC (stamp, FreeText, invalid font)", {
    skip: !existsSync(DEJAVU) && `${DEJAVU} not found`,
  }, async () => {
    const font = new Uint8Array(await readFile(DEJAVU));
    const client = new EngineWorkerClient();
    try {
      const doc = await client.open(await client.createBlank(400, 300));
      const stampedBytes = await doc.stampText(0, { text: UNICODE_SAMPLE, x: 20, y: 60, size: 20, font });
      const freetextBytes = await doc.addAnnotation(0, {
        kind: "freetext",
        rect: [20, 120, 300, 30],
        text: UNICODE_SAMPLE,
        font: font.buffer.slice(0),
      });
      // The font is copied (not transferred): the caller's buffer stays usable.
      assert.equal(font.byteLength > 0, true);
      await assert.rejects(
        () => doc.stampText(0, { text: "x", x: 0, y: 0, font: new Uint8Array([1, 2, 3]) }),
        (err) => err instanceof QuireEngineError && err.code === "invalid-font",
      );
      await doc.free();

      const stamped = await client.open(stampedBytes);
      for (const needle of [UNICODE_SAMPLE, "Привет", "Ωμέγα"]) {
        assert.ok((await stamped.search(needle, { caseSensitive: true })).length > 0, needle);
      }
      const rendered = await stamped.render(0, 72);
      assert.equal(rendered.width, 400);
      const freetext = await client.open(freetextBytes);
      assert.equal((await freetext.annotations(0))[0].contents, UNICODE_SAMPLE);
      await Promise.all([stamped.free(), freetext.free()]);
    } finally {
      client.terminate();
    }
  });

  it("runs save({ images }) and saveToTarget via Worker RPC and transfers the bytes", async () => {
    const client = new EngineWorkerClient();
    try {
      const doc = await client.open(photoPdf(800, 144));
      const lossless = await doc.save({ compress: true });
      const lossy = await doc.save({ compress: true, images: { quality: 70, maxDpi: 100 } });
      assert.ok(lossy instanceof Uint8Array && lossy.length * 3 < lossless.length);
      assert.ok(containsText(lossy, "/DCTDecode"));

      const fit = await doc.saveToTarget({ target: Math.floor(lossless.length / 4) });
      assert.equal(fit.fits, true);
      assert.ok(fit.step >= 1 && fit.bytes instanceof Uint8Array);
      assert.ok(fit.bytes.length <= lossless.length / 4);

      const none = await doc.saveToTarget({ target: 50 });
      assert.deepEqual([none.fits, none.step >= 1], [false, true]);

      const lossy2 = await client.open(fit.bytes);
      assert.equal(lossy2.pageCount, 1);
      assert.equal((await lossy2.render(0, 72)).width, 400);
      await Promise.all([doc.free(), lossy2.free()]);
    } finally {
      client.terminate();
    }
  });

  it("renderInto transfers a caller buffer to the worker and back, reusing it across pages", async () => {
    const client = new EngineWorkerClient();
    try {
      const blank = await client.createBlank(400, 300);
      const stamped = await (await client.open(blank)).stampText(0, {
        text: "Worker renderInto",
        x: 40,
        y: 80,
        size: 18,
        color: [0.1, 0.4, 0.8],
      });
      const doc = await client.open(stamped);

      let out = new Uint8Array(833 * 625 * 4 + 16); // room for 150 dpi
      for (const dpi of [72, 150, 96, 150]) {
        const expected = await doc.render(0, dpi);
        const prior = out;
        const result = await doc.renderInto(0, dpi, out);
        assert.equal(prior.length, 0, "the transferred input buffer is detached");
        assert.equal(result.width, expected.width);
        assert.equal(result.height, expected.height);
        assert.equal(result.data.length, expected.data.length);
        assert.ok(Buffer.from(result.data).equals(Buffer.from(expected.data)), `dpi ${dpi}`);
        out = new Uint8Array(result.data.buffer); // hand the same memory to the next call
      }

      const clamped = await doc.renderInto(0, 72, new Uint8ClampedArray(400 * 300 * 4));
      assert.ok(clamped.data instanceof Uint8ClampedArray);
      assert.equal(clamped.data.length, 400 * 300 * 4);

      await assert.rejects(
        () => doc.renderInto(0, 150, new Uint8Array(10)),
        (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
      );
      await assert.rejects(
        () => doc.renderInto(0, 72, new Uint8Array(new SharedArrayBuffer(400 * 300 * 4))),
        (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
      );
      await doc.free();
    } finally {
      client.terminate();
    }
  });
  it("renderAll renders several pages in one round trip and transfers the buffers", async () => {
    const client = new EngineWorkerClient();
    try {
      const merged = await client.merge([await client.createBlank(400, 300), await client.createBlank(200, 100)]);
      const doc = await client.open(merged);
      const all = await doc.renderAll(72);
      assert.deepEqual(
        all.map(({ page, width, height }) => ({ page, width, height })),
        [
          { page: 0, width: 400, height: 300 },
          { page: 1, width: 200, height: 100 },
        ],
      );
      const one = await doc.render(1, 72);
      assert.ok(Buffer.from(all[1].data).equals(Buffer.from(one.data)));
      assert.deepEqual((await doc.renderAll(72, { pages: [1] })).map((p) => p.page), [1]);
      await assert.rejects(
        () => doc.renderAll(72, { pages: [5] }),
        (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
      );
      await doc.free();
    } finally {
      client.terminate();
    }
  });

  it("draws paths, text and images through Worker RPC", async () => {
    const client = new EngineWorkerClient();
    try {
      const doc = await client.open(await client.createBlank(400, 300));
      const png = Uint8Array.from(
        Buffer.from(
          "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC",
          "base64",
        ),
      );
      const out = await doc.draw([
        { page: 0, kind: "path", ops: [["rect", 20, 20, 60, 40]], fill: [1, 0, 0] },
        { page: 0, kind: "text", text: "Worker draw", x: 20, y: 100, size: 20 },
        { page: 0, kind: "image", bytes: png, x: 200, y: 20, w: 30, h: 30 },
        { page: 0, kind: "image", bytes: png, x: 250, y: 20, w: 30, h: 30 },
      ]);
      const drawn = await client.open(out);
      const { width, data } = await drawn.render(0, 72);
      const at = (x, y) => Array.from(data.slice((y * width + x) * 4, (y * width + x) * 4 + 3));
      assert.deepEqual(at(50, 40), [255, 0, 0]);
      assert.deepEqual(at(215, 35), [255, 0, 0]);
      assert.deepEqual(at(265, 35), [255, 0, 0]);
      assert.ok((await drawn.search("Worker draw")).length > 0);
      await assert.rejects(
        () => doc.draw([]),
        (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
      );
    } finally {
      client.terminate();
    }
  });
  it("runs fromImages via Worker RPC and returns transferred bytes", async () => {
    const client = new EngineWorkerClient();
    try {
      const pngs = [solidPng(144, 72), solidPng(72, 144, [0, 255, 0])];
      const before = pngs.map((p) => p.byteLength);
      const pdf = await client.fromImages(pngs, { dpi: 72 });
      assert.ok(pdf instanceof Uint8Array && pdf.length > 50);
      // Inputs are copied, not detached.
      assert.deepEqual(pngs.map((p) => p.byteLength), before);
      const doc = await client.open(pdf);
      assert.equal(doc.pageCount, 2);
      assert.deepEqual(await doc.pageSize(0), { width: 144, height: 72 });
      assert.deepEqual(await doc.pageSize(1), { width: 72, height: 144 });
      await doc.free();

      const a4 = await client.open(await client.fromImages([pngs[0].buffer.slice(0)], { pageSize: "a4" }));
      const { width, height } = await a4.pageSize(0);
      assert.ok(Math.abs(width - 841.89) < 0.02 && Math.abs(height - 595.28) < 0.02);
      await a4.free();

      await assert.rejects(
        () => client.fromImages([]),
        (err) => err instanceof QuireEngineError && err.code === "invalid-argument",
      );
      await assert.rejects(
        () => client.fromImages([pngs[0], Uint8Array.of(1, 2, 3, 4)]),
        (err) => err instanceof QuireEngineError && err.code === "unsupported" && /image 1:/.test(err.message),
      );
    } finally {
      client.terminate();
    }
  });
});
