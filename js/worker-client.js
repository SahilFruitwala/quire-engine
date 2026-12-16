import { QuireEngineError } from "./index.js";

/**
 * Lightweight Web Worker client for `quire-engine` (e.g. thumbnail rendering off the main thread).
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
      text: (page) => this.#call("text", docId, { page }),
      free: () => this.#call("free", docId, null),
    };
  }

  terminate() {
    this.#worker.terminate();
    for (const { reject } of this.#pending.values()) {
      reject(new Error("EngineWorkerClient terminated"));
    }
    this.#pending.clear();
  }
}
