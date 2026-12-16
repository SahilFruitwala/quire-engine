import { describe, it } from "node:test";
import assert from "node:assert/strict";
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
});
