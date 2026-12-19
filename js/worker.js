import { createBlank, fromImages, init, merge, open } from "./index.js";

const docs = new Map();
let nextDocId = 1;
let ready = null;

async function ensureReady() {
  if (!ready) ready = init();
  await ready;
}

function requireDoc(docId) {
  const doc = docs.get(docId);
  if (!doc) throw new Error(`Unknown document id: ${docId}`);
  return doc;
}

function replyBytes(id, bytes) {
  self.postMessage({ id, ok: true, result: bytes }, [bytes.buffer]);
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
      case "merge": {
        replyBytes(id, merge(payload.inputs, payload.options));
        break;
      }
      case "fromImages": {
        replyBytes(id, fromImages(payload.images, payload.options));
        break;
      }
      case "createBlank": {
        replyBytes(id, createBlank(payload?.width, payload?.height));
        break;
      }
      case "pageSize": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).pageSize(payload.page) });
        break;
      }
      case "render": {
        const rendered = requireDoc(docId).render(payload.page, payload.dpi);
        self.postMessage({ id, ok: true, result: rendered }, [rendered.data.buffer]);
        break;
      }
      case "renderAll": {
        const pages = requireDoc(docId).renderAll(payload.dpi, payload.options);
        self.postMessage({ id, ok: true, result: pages }, pages.map((p) => p.data.buffer));
        break;
      }
      case "renderInto": {
        // `payload.buffer` was transferred in; render into it and transfer it straight back.
        const { buffer, byteOffset, byteLength, page, dpi } = payload;
        const view = new Uint8Array(buffer, byteOffset, byteLength);
        const { width, height, data } = requireDoc(docId).renderInto(page, dpi, view);
        self.postMessage(
          { id, ok: true, result: { width, height, buffer, byteOffset, length: data.length } },
          [buffer],
        );
        break;
      }
      case "text": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).text(payload.page) });
        break;
      }
      case "metadata": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).metadata() });
        break;
      }
      case "outline": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).outline() });
        break;
      }
      case "search": {
        self.postMessage({
          id,
          ok: true,
          result: requireDoc(docId).search(payload.query, payload.options),
        });
        break;
      }
      case "formFields": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).formFields() });
        break;
      }
      case "annotations": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).annotations(payload.page) });
        break;
      }
      case "save": {
        replyBytes(id, requireDoc(docId).save(payload?.options));
        break;
      }
      case "saveToTarget": {
        const result = requireDoc(docId).saveToTarget(payload.options);
        self.postMessage({ id, ok: true, result }, [result.bytes.buffer]);
        break;
      }
      case "extractPages": {
        replyBytes(id, requireDoc(docId).extractPages(payload.pages, payload.options));
        break;
      }
      case "deletePages": {
        replyBytes(id, requireDoc(docId).deletePages(payload.pages, payload.options));
        break;
      }
      case "rotatePages": {
        replyBytes(id, requireDoc(docId).rotatePages(payload.rotations, payload.options));
        break;
      }
      case "cropPage": {
        replyBytes(id, requireDoc(docId).cropPage(payload.page, payload.rect, payload.options));
        break;
      }
      case "insertBlankPage": {
        replyBytes(
          id,
          requireDoc(docId).insertBlankPage(payload.at, payload.width, payload.height, payload.options),
        );
        break;
      }
      case "setMetadata": {
        replyBytes(id, requireDoc(docId).setMetadata(payload.meta, payload.options));
        break;
      }
      case "setOutline": {
        replyBytes(id, requireDoc(docId).setOutline(payload.items, payload.options));
        break;
      }
      case "fillForm": {
        replyBytes(id, requireDoc(docId).fillForm(payload.values, payload.options));
        break;
      }
      case "addAnnotation": {
        replyBytes(id, requireDoc(docId).addAnnotation(payload.page, payload.annot, payload.options));
        break;
      }
      case "deleteAnnotation": {
        replyBytes(
          id,
          requireDoc(docId).deleteAnnotation(payload.page, payload.annotIndex, payload.options),
        );
        break;
      }
      case "stampText": {
        replyBytes(id, requireDoc(docId).stampText(payload.page, payload.stamp, payload.options));
        break;
      }
      case "stampImage": {
        replyBytes(id, requireDoc(docId).stampImage(payload.page, payload.stamp, payload.options));
        break;
      }
      case "draw": {
        replyBytes(id, requireDoc(docId).draw(payload.items, payload.options));
        break;
      }
      case "redact": {
        replyBytes(id, requireDoc(docId).redact(payload.redactions, payload.options));
        break;
      }
      case "pageLabels": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).pageLabels() });
        break;
      }
      case "pageLabel": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).pageLabel(payload.page) });
        break;
      }
      case "setPageLabels": {
        replyBytes(id, requireDoc(docId).setPageLabels(payload.ranges, payload.options));
        break;
      }
      case "attachments": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).attachments() });
        break;
      }
      case "attachmentBytes": {
        replyBytes(id, requireDoc(docId).attachmentBytes(payload.name));
        break;
      }
      case "addAttachment": {
        replyBytes(
          id,
          requireDoc(docId).addAttachment(payload.name, payload.data, payload.options),
        );
        break;
      }
      case "removeAttachment": {
        replyBytes(id, requireDoc(docId).removeAttachment(payload.name, payload.options));
        break;
      }
      case "encrypt": {
        replyBytes(id, requireDoc(docId).encrypt(payload.encryptOptions, payload.options));
        break;
      }
      case "signatures": {
        self.postMessage({ id, ok: true, result: requireDoc(docId).signatures() });
        break;
      }
      case "clearCache": {
        requireDoc(docId).clearCache();
        self.postMessage({ id, ok: true, result: null });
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
