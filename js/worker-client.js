import { QuireEngineError } from "./index.js";

/**
 * Copy a font into an exact-length standalone `Uint8Array` so `postMessage` structured-clones only the
 * font bytes (never a larger backing buffer). Deliberately copied rather than transferred: callers
 * typically reuse one font across many calls.
 */
function cloneFont(font) {
  if (font === undefined || font === null) return font;
  if (font instanceof ArrayBuffer) return new Uint8Array(font.slice(0));
  if (ArrayBuffer.isView(font)) {
    return new Uint8Array(font.buffer.slice(font.byteOffset, font.byteOffset + font.byteLength));
  }
  return font; // let the engine report invalid-argument
}

/** Transfer-in / transfer-out render into a caller buffer; see `WorkerDocumentHandle.renderInto`. */
async function renderIntoWorker(call, docId, page, dpi, out) {
  const clamped = out instanceof Uint8ClampedArray;
  let buffer;
  let byteOffset = 0;
  let byteLength;
  if (out instanceof ArrayBuffer) {
    buffer = out;
    byteLength = out.byteLength;
  } else if (ArrayBuffer.isView(out) && out.buffer instanceof ArrayBuffer) {
    ({ buffer, byteOffset, byteLength } = out);
  } else {
    throw new QuireEngineError(
      "invalid-argument",
      "out must be an ArrayBuffer or a view over one (SharedArrayBuffer cannot be transferred)",
    );
  }
  const result = await call("renderInto", docId, { page, dpi, buffer, byteOffset, byteLength }, [buffer]);
  const Ctor = clamped ? Uint8ClampedArray : Uint8Array;
  return {
    width: result.width,
    height: result.height,
    data: new Ctor(result.buffer, result.byteOffset, result.length),
  };
}

/**
 * Off-main-thread Web Worker client for `quire-engine`.
 */
export class EngineWorkerClient {
  #worker;
  #pending = new Map();
  #nextId = 1;

  constructor(workerUrl = new URL("./worker.js", import.meta.url)) {
    this.#worker = new Worker(workerUrl, { type: "module" });
    this.#worker.addEventListener("message", (event) => {
      const { id, ok, result, code, error } = event.data;
      const entry = this.#pending.get(id);
      if (!entry) return;
      this.#pending.delete(id);
      if (ok) entry.resolve(result);
      else entry.reject(new QuireEngineError(code || "internal", error));
    });
  }

  #call(op, docId, payload, transfer = []) {
    return new Promise((resolve, reject) => {
      const id = this.#nextId++;
      this.#pending.set(id, { resolve, reject });
      this.#worker.postMessage({ id, op, docId, payload }, transfer);
    });
  }

  async open(data, options) {
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    const { docId, pageCount } = await this.#call("open", null, { data: bytes, options });
    return {
      pageCount,
      pageSize: (page) => this.#call("pageSize", docId, { page }),
      render: (page, dpi = 150) => this.#call("render", docId, { page, dpi }),
      renderAll: (dpi = 150, options) => this.#call("renderAll", docId, { dpi, options }),
      renderInto: (page, dpi, out) =>
        renderIntoWorker((...args) => this.#call(...args), docId, page, dpi ?? 150, out),
      text: (page) => this.#call("text", docId, { page }),
      metadata: () => this.#call("metadata", docId, null),
      outline: () => this.#call("outline", docId, null),
      search: (query, opts) => this.#call("search", docId, { query, options: opts }),
      formFields: () => this.#call("formFields", docId, null),
      annotations: (page) => this.#call("annotations", docId, { page }),
      save: (opts) => this.#call("save", docId, { options: opts }),
      saveToTarget: (opts) => this.#call("saveToTarget", docId, { options: opts }),
      extractPages: (pages, opts) => this.#call("extractPages", docId, { pages, options: opts }),
      reorderPages: (order, opts) => this.#call("extractPages", docId, { pages: order, options: opts }),
      deletePages: (pages, opts) => this.#call("deletePages", docId, { pages, options: opts }),
      rotatePages: (rotations, opts) => this.#call("rotatePages", docId, { rotations, options: opts }),
      cropPage: (page, rect, opts) => this.#call("cropPage", docId, { page, rect, options: opts }),
      insertBlankPage: (at, width, height, opts) =>
        this.#call("insertBlankPage", docId, { at, width, height, options: opts }),
      setMetadata: (meta, opts) => this.#call("setMetadata", docId, { meta, options: opts }),
      setOutline: (items, opts) => this.#call("setOutline", docId, { items, options: opts }),
      fillForm: (values, opts) =>
        this.#call("fillForm", docId, {
          values,
          options: opts && "font" in opts ? { ...opts, font: cloneFont(opts.font) } : opts,
        }),
      addAnnotation: (page, annot, opts) =>
        this.#call("addAnnotation", docId, {
          page,
          annot: annot && "font" in annot ? { ...annot, font: cloneFont(annot.font) } : annot,
          options: opts,
        }),
      deleteAnnotation: (page, annotIndex, opts) =>
        this.#call("deleteAnnotation", docId, { page, annotIndex, options: opts }),
      stampText: (page, stamp, opts) =>
        this.#call("stampText", docId, {
          page,
          stamp: stamp && "font" in stamp ? { ...stamp, font: cloneFont(stamp.font) } : stamp,
          options: opts,
        }),
      stampImage: (page, stamp, opts) =>
        this.#call("stampImage", docId, { page, stamp, options: opts }),
      draw: (items, opts) => {
        // Copy each distinct image/font buffer once (structured clone keeps identity within a
        // message), so a view never drags its whole backing buffer through postMessage.
        const copies = new Map();
        const copy = (data) => {
          if (data === undefined || data === null) return data;
          if (!copies.has(data)) copies.set(data, cloneFont(data));
          return copies.get(data);
        };
        const sent = Array.isArray(items)
          ? items.map((item) => {
              if (!item || typeof item !== "object") return item;
              if (item.kind === "image") return { ...item, bytes: copy(item.bytes) };
              if (item.kind === "text" && "font" in item) return { ...item, font: copy(item.font) };
              return item;
            })
          : items;
        return this.#call("draw", docId, { items: sent, options: opts });
      },
      redact: (redactions, opts) =>
        this.#call("redact", docId, { redactions, options: opts }),
      pageLabels: () => this.#call("pageLabels", docId, null),
      pageLabel: (page) => this.#call("pageLabel", docId, { page }),
      setPageLabels: (ranges, opts) =>
        this.#call("setPageLabels", docId, { ranges, options: opts }),
      attachments: () => this.#call("attachments", docId, null),
      attachmentBytes: (name) => this.#call("attachmentBytes", docId, { name }),
      addAttachment: (name, data, opts) =>
        this.#call("addAttachment", docId, { name, data, options: opts }),
      removeAttachment: (name, opts) =>
        this.#call("removeAttachment", docId, { name, options: opts }),
      encrypt: (encryptOptions, opts) =>
        this.#call("encrypt", docId, { encryptOptions, options: opts }),
      signatures: () => this.#call("signatures", docId, null),
      clearCache: () => this.#call("clearCache", docId, null),
      free: () => this.#call("free", docId, null),
    };
  }

  merge(inputs, options) {
    return this.#call("merge", null, { inputs, options });
  }

  fromImages(images, options) {
    // Copy each image into an exact-length buffer so a view never drags its whole backing
    // buffer through postMessage; the caller keeps its own bytes.
    const sent = Array.isArray(images) ? images.map(cloneFont) : images;
    return this.#call("fromImages", null, { images: sent, options });
  }

  createBlank(width = 612, height = 792) {
    return this.#call("createBlank", null, { width, height });
  }

  terminate() {
    this.#worker.terminate();
    for (const { reject } of this.#pending.values()) {
      reject(new QuireEngineError("internal", "EngineWorkerClient terminated"));
    }
    this.#pending.clear();
  }
}
