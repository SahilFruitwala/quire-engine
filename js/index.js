import initWasm, { WasmDocument } from "./quire_engine.js";

let initialized = false;
let initPromise = null;

export class QuireEngineError extends Error {
  /** @type {string} */
  code;

  constructor(code, message) {
    super(message);
    this.name = "QuireEngineError";
    this.code = code;
  }
}

function wrapWasmError(err) {
  if (err instanceof QuireEngineError) return err;
  const raw = err instanceof Error ? err.message : String(err);
  const colon = raw.indexOf(":");
  if (colon > 0) {
    const code = raw.slice(0, colon);
    const msg = raw.slice(colon + 1).trim();
    if (/^[a-z-]+$/.test(code)) {
      return new QuireEngineError(code, msg || raw);
    }
  }
  return new QuireEngineError("internal", raw);
}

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
  throw new QuireEngineError("invalid-argument", "open() expects a Uint8Array or ArrayBuffer");
}

export class EngineDocument {
  #handle;

  constructor(handle) {
    this.#handle = handle;
  }

  #assertOpen() {
    if (!this.#handle) {
      throw new QuireEngineError("freed", "EngineDocument has already been freed");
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
    try {
      const dims = this.#assertOpen().pageSize(page);
      return { width: dims[0], height: dims[1] };
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Render 0-based `page` at `dpi` (default 150) to straight RGBA8 pixels.
   * @returns {{ width: number, height: number, data: Uint8Array }}
   */
  render(page, dpi = 150) {
    let rendered;
    try {
      rendered = this.#assertOpen().render(page, dpi);
    } catch (err) {
      throw wrapWasmError(err);
    }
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
    try {
      const json = this.#assertOpen().textJson(page);
      return JSON.parse(json);
    } catch (err) {
      throw wrapWasmError(err);
    }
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
    throw new QuireEngineError("not-initialized", "quire-engine is not initialized; call await init() first");
  }
  const bytes = toBytes(data);
  const password = options?.password ?? undefined;
  try {
    return new EngineDocument(new WasmDocument(bytes, password));
  } catch (err) {
    throw wrapWasmError(err);
  }
}
