import initWasm, { WasmDocument } from "./quire_engine.js";

let initialized = false;
let initPromise = null;

/**
 * Initialize the WASM module (browser / bundler).
 * Safe to call multiple times; subsequent calls are no-ops.
 */
export async function init(input) {
  if (initialized) return;
  if (!initPromise) {
    initPromise = initWasm(input).then(() => {
      initialized = true;
    });
  }
  await initPromise;
}

export function _markInitialized() {
  initialized = true;
}

function toBytes(data) {
  if (data instanceof Uint8Array) return data;
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }
  throw new TypeError("open() expects a Uint8Array or ArrayBuffer");
}

export class EngineDocument {
  #handle;

  constructor(handle) {
    this.#handle = handle;
  }

  #assertOpen() {
    if (!this.#handle) {
      throw new Error("EngineDocument has already been freed");
    }
    return this.#handle;
  }

  /** Total number of pages in the document. */
  get pageCount() {
    return this.#assertOpen().pageCount;
  }

  /**
   * Upright page size in PDF points (1 pt = 1/72 in) for 0-based `page`.
   * @returns {{ width: number, height: number }}
   */
  pageSize(page) {
    const dims = this.#assertOpen().pageSize(page);
    return { width: dims[0], height: dims[1] };
  }

  /**
   * Render 0-based `page` at `dpi` (default 150) to straight RGBA8 pixels.
   * @returns {{ width: number, height: number, data: Uint8Array }}
   */
  render(page, dpi = 150) {
    const rendered = this.#assertOpen().render(page, dpi);
    try {
      const width = rendered.width;
      const height = rendered.height;
      const data = rendered.takeData();
      return { width, height, data };
    } finally {
      rendered.free();
    }
  }

  /**
   * Extract positioned text runs for 0-based `page` in upright page points (top-left origin).
   * @returns {Array<{ str: string, x: number, y: number, w: number, h: number }>}
   */
  text(page) {
    const json = this.#assertOpen().textJson(page);
    return JSON.parse(json);
  }

  /** Release WASM memory owned by this document. */
  free() {
    if (this.#handle) {
      this.#handle.free();
      this.#handle = null;
    }
  }

  [Symbol.dispose]() {
    this.free();
  }
}

/**
 * Open a PDF document from bytes.
 * @param {Uint8Array | ArrayBuffer} data
 * @param {{ password?: string }} [options]
 * @returns {EngineDocument}
 */
export function open(data, options) {
  if (!initialized) {
    throw new Error("quire-engine is not initialized; call await init() first");
  }
  const bytes = toBytes(data);
  const password = options?.password ?? undefined;
  return new EngineDocument(new WasmDocument(bytes, password));
}
