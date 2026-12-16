import { init, open } from "./index.js";

const docs = new Map();
let nextDocId = 1;
let ready = null;

async function ensureReady() {
  if (!ready) ready = init();
  await ready;
}

self.addEventListener("message", async (event) => {
  const { id, op, docId, payload } = event.data;
  try {
    await ensureReady();
    switch (op) {
      case "open": {
        const doc = open(payload.data, payload.options);
        const assignedId = nextDocId++;
        docs.set(assignedId, doc);
        self.postMessage({ id, ok: true, result: { docId: assignedId, pageCount: doc.pageCount } });
        break;
      }
      case "pageSize": {
        const doc = docs.get(docId);
        if (!doc) throw new Error(`Unknown document id: ${docId}`);
        const size = doc.pageSize(payload.page);
        self.postMessage({ id, ok: true, result: size });
        break;
      }
      case "render": {
        const doc = docs.get(docId);
        if (!doc) throw new Error(`Unknown document id: ${docId}`);
        const rendered = doc.render(payload.page, payload.dpi);
        self.postMessage(
          { id, ok: true, result: rendered },
          [rendered.data.buffer],
        );
        break;
      }
      case "text": {
        const doc = docs.get(docId);
        if (!doc) throw new Error(`Unknown document id: ${docId}`);
        const items = doc.text(payload.page);
        self.postMessage({ id, ok: true, result: items });
        break;
      }
      case "free": {
        const doc = docs.get(docId);
        if (doc) {
          doc.free();
          docs.delete(docId);
        }
        self.postMessage({ id, ok: true, result: null });
        break;
      }
      default:
        throw new Error(`Unknown worker op: ${op}`);
    }
  } catch (err) {
    self.postMessage({
      id,
      ok: false,
      code: err && typeof err === "object" && "code" in err ? err.code : "internal",
      error: err instanceof Error ? err.message : String(err),
    });
  }
});
