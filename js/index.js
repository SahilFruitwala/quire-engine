import initWasm, { WasmDocument, WasmImageList, WasmMerger, createBlankPdf, wasmMemory } from "./quire_engine.js";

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
  throw new QuireEngineError("invalid-argument", "expected a Uint8Array or ArrayBuffer");
}

/** Normalise an optional font (`Uint8Array | ArrayBuffer`) to `Uint8Array | undefined`. */
function optionalBytes(data) {
  return data === undefined || data === null ? undefined : toBytes(data);
}

let memoryObject = null;

/** Current `ArrayBuffer` of the module's linear memory (replaced whenever memory grows). */
function wasmBuffer() {
  memoryObject ??= wasmMemory();
  return memoryObject.buffer;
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

  /** Upright page size in PDF points (1 pt = 1/72 in) for 0-based `page`. */
  pageSize(page) {
    try {
      const dims = this.#assertOpen().pageSize(page);
      return { width: dims[0], height: dims[1] };
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Render 0-based `page` at `dpi` (default 150) to straight RGBA8 pixels. */
  render(page, dpi = 150) {
    // Render into the document's reusable buffer (no per-call allocation or zero-fill in WASM) and
    // copy the pixels out once. The result is a fresh, caller-owned `Uint8Array`.
    const info = this.#renderToBuffer(page, dpi, undefined);
    return {
      width: info[2],
      height: info[3],
      data: new Uint8Array(wasmBuffer(), info[0], info[1]).slice(),
    };
  }

  /**
   * Render several pages at `dpi` (default 150): every page in order, or the 0-based `pages` given
   * (any order, repeats allowed). Returns `[{ page, width, height, data }]`, one caller-owned RGBA8
   * buffer per page, as `render` makes them. The page list is checked before anything is drawn.
   * Every bitmap is held at once (a Letter page at 150 dpi is 8.4 MB), so call `render` in a loop
   * for long documents.
   */
  renderAll(dpi = 150, options) {
    const total = this.pageCount;
    let pages;
    if (options?.pages === undefined) {
      pages = Array.from({ length: total }, (_, i) => i);
    } else {
      if (!Array.isArray(options.pages)) {
        throw new QuireEngineError("invalid-argument", "pages must be an array of page indices");
      }
      pages = options.pages;
      for (const p of pages) {
        if (!Number.isInteger(p) || p < 0 || p >= total) {
          throw new QuireEngineError("invalid-argument", `page ${p} is out of range (0..${total - 1})`);
        }
      }
    }
    return pages.map((page) => ({ page, ...this.render(page, dpi) }));
  }

  /**
   * Render 0-based `page` at `dpi` (default 150) without copying the pixels out of WASM memory.
   *
   * `data` is a `Uint8ClampedArray` VIEW over the module's linear memory, backed by a buffer the
   * document reuses. It is only valid until the next call into the engine: the next `renderView` /
   * `renderInto` on this document overwrites it, and any engine call that grows WASM memory detaches
   * it (its length becomes 0). Consume it immediately (for example `new ImageData(data, width, height)`
   * then `putImageData`, or `createImageBitmap`) or copy it with `data.slice()`. Use `render()` for
   * pixels you want to keep.
   */
  renderView(page, dpi = 150) {
    const info = this.#renderToBuffer(page, dpi, undefined);
    return {
      width: info[2],
      height: info[3],
      data: new Uint8ClampedArray(wasmBuffer(), info[0], info[1]),
    };
  }

  /**
   * Render 0-based `page` at `dpi` (default 150) into a caller-provided, reusable `out` buffer
   * (`Uint8Array`, `Uint8ClampedArray`, `ImageData.data`, any other `ArrayBufferView`, or
   * `ArrayBuffer`), so a viewer allocates no new pixel array per page. `out` must hold at least
   * `width * height * 4` bytes (see `renderSize`); otherwise an `invalid-argument` error is thrown
   * before any drawing. Returns `{ width, height, data }` where `data` is a view of the first
   * `width * height * 4` bytes of `out` (the same kind of typed array as `out`; plain `Uint8Array` for
   * an `ArrayBuffer`). Unlike `renderView`, the result is yours to keep.
   */
  renderInto(page, dpi, out) {
    let bytes;
    if (out instanceof ArrayBuffer) bytes = new Uint8Array(out);
    else if (ArrayBuffer.isView(out)) bytes = new Uint8Array(out.buffer, out.byteOffset, out.byteLength);
    else throw new QuireEngineError("invalid-argument", "out must be a typed array or ArrayBuffer");
    const info = this.#renderToBuffer(page, dpi ?? 150, bytes.byteLength);
    const len = info[1];
    bytes.set(new Uint8Array(wasmBuffer(), info[0], len));
    const data =
      out instanceof Uint8ClampedArray
        ? new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, len)
        : new Uint8Array(bytes.buffer, bytes.byteOffset, len);
    return { width: info[2], height: info[3], data };
  }

  /** Pixel size `{ width, height }` that `render` / `renderView` / `renderInto` produce for `page` at `dpi`. */
  renderSize(page, dpi = 150) {
    try {
      const dims = this.#assertOpen().renderSize(page, dpi);
      return { width: dims[0], height: dims[1] };
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Free the reusable render buffer behind `renderView` / `renderInto` (the next call allocates again). */
  releaseRenderBuffer() {
    this.#assertOpen().releaseRenderBuffer();
  }

  /**
   * Drop the document's cached fonts, glyph bitmaps and text boxes. They are rebuilt on demand and
   * never change output; call this after a burst of rendering to give the memory back to the engine.
   */
  clearCache() {
    this.#assertOpen().clearCache();
  }

  #renderToBuffer(page, dpi, maxBytes) {
    const handle = this.#assertOpen();
    try {
      return handle.renderToBuffer(page, dpi, maxBytes);
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Extract positioned text runs for 0-based `page` in upright page points (top-left origin). */
  text(page) {
    try {
      return JSON.parse(this.#assertOpen().textJson(page));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Read `/Info` metadata. */
  metadata() {
    return JSON.parse(this.#assertOpen().metadataJson());
  }

  /** Read `/Outlines` bookmark tree. */
  outline() {
    return JSON.parse(this.#assertOpen().outlineJson());
  }

  /** Document-wide text search returning `{ page, str, x, y, w, h }[]`. */
  search(query, options) {
    try {
      return JSON.parse(this.#assertOpen().searchJson(query, Boolean(options?.caseSensitive)));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** List AcroForm fields. */
  formFields() {
    return JSON.parse(this.#assertOpen().formFieldsJson());
  }

  /** List annotations on 0-based `page`. */
  annotations(page) {
    try {
      return JSON.parse(this.#assertOpen().annotationsJson(page));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Save / rewrite PDF cleanly (optionally with lossless Flate compression).
   *
   * With `options.images`, images are also recompressed lossily: downsampled to `maxDpi`
   * (default 150; `0`/`null` disables), JPEG-encoded at `quality` (default 75), optionally
   * converted to gray, turned into 1-bit when they are scanned two-tone pages (`bilevel` dpi),
   * and quality-tuned by `minSsim` (thousandths) down to `minQuality` (default 30). An image is
   * only replaced when the result is smaller.
   */
  save(options) {
    try {
      const doc = this.#assertOpen();
      const images = options?.images;
      if (!images) return doc.save(Boolean(options?.compress));
      const num = (v) => (v === undefined || v === null ? 0 : Math.max(0, Math.round(Number(v))));
      return doc.saveWithImages(
        Boolean(options?.compress),
        images.quality === undefined ? 75 : Math.min(100, Math.max(1, Math.round(images.quality))),
        images.maxDpi === undefined ? 150 : num(images.maxDpi),
        Boolean(images.grayscale),
        num(images.bilevel),
        num(images.minSsim),
        images.minQuality === undefined ? 30 : Math.min(100, Math.max(1, Math.round(images.minQuality))),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Save with the gentlest settings that fit `options.target` bytes: lossless compress first,
   * then increasingly lossy image recompression (5 steps). `step` is `null` for lossless or the
   * 1-based ladder step; when nothing fits, the smallest output is returned with `fits: false`.
   * `grayscale` converts colour images in every try (and skips the lossless step).
   */
  saveToTarget(options) {
    try {
      const target = Number(options?.target);
      if (!Number.isFinite(target) || target < 0) {
        throw new QuireEngineError("invalid-argument", "target must be a non-negative number of bytes");
      }
      const result = this.#assertOpen().saveToTarget(target, Boolean(options?.grayscale));
      try {
        const step = result.step;
        return { bytes: result.takeBytes(), step: step === undefined ? null : step, fits: result.fits };
      } finally {
        result.free();
      }
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Extract or reorder 0-based `pages` into a new PDF. */
  extractPages(pages, options) {
    try {
      return this.#assertOpen().extractPages(Uint32Array.from(pages), Boolean(options?.compress));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Reorder pages according to 0-based `order` into a new PDF. */
  reorderPages(order, options) {
    return this.extractPages(order, options);
  }

  /** Delete 0-based `pages` and return a new PDF. */
  deletePages(pagesToDelete, options) {
    const drop = new Set(pagesToDelete);
    const keep = [];
    const total = this.pageCount;
    for (let i = 0; i < total; i++) {
      if (!drop.has(i)) keep.push(i);
    }
    return this.extractPages(keep, options);
  }

  /** Rotate pages (`Array<{ page: number, degrees: number }>`) and return a new PDF. */
  rotatePages(rotations, options) {
    const pages = new Uint32Array(rotations.length);
    const degrees = new Int32Array(rotations.length);
    for (let i = 0; i < rotations.length; i++) {
      pages[i] = rotations[i].page;
      degrees[i] = rotations[i].degrees;
    }
    try {
      return this.#assertOpen().rotatePages(pages, degrees, Boolean(options?.compress));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Crop 0-based `page` to upright top-left `[x, y, w, h]` points and return a new PDF. */
  cropPage(page, rect, options) {
    try {
      return this.#assertOpen().cropPage(
        page,
        rect[0],
        rect[1],
        rect[2],
        rect[3],
        Boolean(options?.compress),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Insert a blank page of `width x height` points at 0-based index `at`. */
  insertBlankPage(at, width, height, options) {
    try {
      return this.#assertOpen().insertBlankPage(at, width, height, Boolean(options?.compress));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Partially update `/Info` (omitted/undefined/null = unchanged, "" = remove) and return a new PDF. */
  setMetadata(meta, options) {
    try {
      return this.#assertOpen().setMetadata(
        meta?.title ?? undefined,
        meta?.author ?? undefined,
        meta?.subject ?? undefined,
        meta?.keywords ?? undefined,
        meta?.creator ?? undefined,
        meta?.producer ?? undefined,
        Boolean(options?.compress),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Replace the `/Outlines` bookmark tree and return a new PDF. */
  setOutline(items, options) {
    const titles = [];
    const pages = [];
    const depths = [];
    const walk = (nodes, depth) => {
      for (const node of nodes ?? []) {
        titles.push(String(node.title ?? ""));
        pages.push(typeof node.page === "number" ? node.page : -1);
        depths.push(depth);
        if (Array.isArray(node.children) && node.children.length > 0) {
          walk(node.children, depth + 1);
        }
      }
    };
    walk(items, 0);
    try {
      return this.#assertOpen().setOutline(
        titles,
        Int32Array.from(pages),
        Uint32Array.from(depths),
        Boolean(options?.compress),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Fill AcroForm fields (`Record<string, string>`), optionally flattening them into page content. */
  fillForm(values, options) {
    const entries = Object.entries(values ?? {});
    const names = entries.map(([k]) => k);
    const vals = entries.map(([, v]) => String(v));
    try {
      return this.#assertOpen().fillForm(
        names,
        vals,
        Boolean(options?.flatten),
        Boolean(options?.compress),
        optionalBytes(options?.font),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Add an annotation (`highlight`, `underline`, `strikeout`, `note`, `square`, `freetext`, or `ink`) to `page`. */
  addAnnotation(page, annot, options) {
    const compress = Boolean(options?.compress);
    const [r, g, b] = annot.color ?? [1, 0.85, 0];
    try {
      if (annot.kind === "ink") {
        const strokes = annot.strokes ?? [];
        const lengths = new Uint32Array(strokes.length);
        let totalPts = 0;
        for (let i = 0; i < strokes.length; i++) {
          lengths[i] = strokes[i].length;
          totalPts += strokes[i].length;
        }
        const flat = new Float32Array(totalPts * 2);
        let offset = 0;
        for (const stroke of strokes) {
          for (const [px, py] of stroke) {
            flat[offset++] = px;
            flat[offset++] = py;
          }
        }
        return this.#assertOpen().addInkAnnotation(
          page,
          lengths,
          flat,
          r,
          g,
          b,
          annot.width ?? 2,
          compress,
        );
      }
      const [x, y, w, h] = annot.rect ?? [annot.x ?? 0, annot.y ?? 0, 20, 20];
      return this.#assertOpen().addSimpleAnnotation(
        page,
        annot.kind,
        x,
        y,
        w,
        h,
        r,
        g,
        b,
        annot.text ?? annot.contents ?? undefined,
        annot.fontSize ?? annot.borderWidth ?? 12,
        compress,
        optionalBytes(annot.font),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Delete annotation at `annotIndex` on 0-based `page`. */
  deleteAnnotation(page, annotIndex, options) {
    try {
      return this.#assertOpen().deleteAnnotation(page, annotIndex, Boolean(options?.compress));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Draw a text stamp (or watermark) directly onto 0-based `page`. */
  stampText(page, stamp, options) {
    const [r, g, b] = stamp.color ?? [0, 0, 0];
    try {
      return this.#assertOpen().stampText(
        page,
        stamp.text,
        stamp.x,
        stamp.y,
        stamp.size ?? 12,
        r,
        g,
        b,
        stamp.opacity ?? 1,
        stamp.rotation ?? 0,
        Boolean(options?.compress),
        optionalBytes(stamp.font),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /** Embed a JPEG or PNG image onto 0-based `page` at upright `[x, y, w, h]`. */
  stampImage(page, stamp, options) {
    try {
      return this.#assertOpen().stampImage(
        page,
        toBytes(stamp.bytes),
        stamp.x,
        stamp.y,
        stamp.w,
        stamp.h,
        Boolean(options?.compress),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Draw many items (vector paths, text, images) onto many pages and save once. Items on a page
   * are painted in array order (later on top). See the `DrawItem` type for the item shapes.
   * @param {import("./index.js").DrawItem[]} items
   * @param {{ compress?: boolean }} [options]
   */
  draw(items, options) {
    try {
      if (!Array.isArray(items)) {
        throw new QuireEngineError("invalid-argument", "draw items must be an array");
      }
      // Image and font bytes are not put in the JSON: they are concatenated into one blob and
      // referenced by [offset, length], and a buffer used by several items is copied once.
      const chunks = [];
      const ranges = new Map();
      let total = 0;
      const place = (data) => {
        const bytes = toBytes(data);
        let range = ranges.get(bytes);
        if (!range) {
          range = [total, bytes.length];
          ranges.set(bytes, range);
          chunks.push(bytes);
          total += bytes.length;
        }
        return range;
      };
      const wire = items.map((item) => {
        if (item === null || typeof item !== "object") {
          throw new QuireEngineError("invalid-argument", "each draw item must be an object");
        }
        if (item.kind === "image") {
          const { bytes, ...rest } = item;
          return { ...rest, blob: place(bytes) };
        }
        if (item.kind === "text" && item.font !== undefined && item.font !== null) {
          const { font, ...rest } = item;
          return { ...rest, fontBlob: place(font) };
        }
        return item;
      });
      // JSON.stringify turns NaN/Infinity into null; send them as strings so the engine rejects them.
      const json = JSON.stringify(wire, (_key, value) =>
        typeof value === "number" && !Number.isFinite(value) ? String(value) : value,
      );
      const blob = new Uint8Array(total);
      let at = 0;
      for (const chunk of chunks) {
        blob.set(chunk, at);
        at += chunk.length;
      }
      return this.#assertOpen().draw(json, blob, Boolean(options?.compress));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Truly redact rectangular regions on one or more pages: strips underlying text, blanks covered
   * image samples, removes intersecting vector paths, then paints opaque boxes.
   * @param {Array<{ page: number, rects: Array<[number, number, number, number]> }>} redactions
   * @param {{ color?: [number, number, number], compress?: boolean, images?: boolean, vectors?: boolean }} [options]
   */
  redact(redactions, options) {
    const pageList = [];
    const rectList = [];
    for (const entry of redactions) {
      for (const rect of entry.rects) {
        pageList.push(entry.page);
        rectList.push(rect[0], rect[1], rect[2], rect[3]);
      }
    }
    const [r, g, b] = options?.color ?? [0, 0, 0];
    try {
      return this.#assertOpen().redact(
        Uint32Array.from(pageList),
        Float32Array.from(rectList),
        r,
        g,
        b,
        Boolean(options?.compress),
        options?.images !== false,
        options?.vectors !== false,
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Read `/PageLabels` ranges.
   * @returns {Array<{ page: number, style: string, prefix: string | null, start: number }>}
   */
  pageLabels() {
    return JSON.parse(this.#assertOpen().pageLabelsJson());
  }

  /**
   * Format the display page label for a 0-based page index.
   * @param {number} page
   * @returns {string}
   */
  pageLabel(page) {
    try {
      return this.#assertOpen().pageLabel(page);
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Replace `/PageLabels` ranges and return new PDF bytes.
   * @param {Array<{ page: number, style?: string, prefix?: string | null, start?: number }>} ranges
   * @param {{ compress?: boolean }} [options]
   * @returns {Uint8Array}
   */
  setPageLabels(ranges, options) {
    const pages = Uint32Array.from(ranges.map((r) => r.page));
    const styles = ranges.map((r) => r.style ?? "D");
    const prefixes = ranges.map((r) => r.prefix ?? "");
    const starts = Uint32Array.from(ranges.map((r) => r.start ?? 1));
    try {
      return this.#assertOpen().setPageLabels(pages, styles, prefixes, starts, Boolean(options?.compress));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * List embedded file attachments from `/Names /EmbeddedFiles`.
   * @returns {Array<{ name: string, filename: string, description: string | null, mime: string | null, size: number }>}
   */
  attachments() {
    return JSON.parse(this.#assertOpen().attachmentsJson());
  }

  /**
   * Extract raw bytes of a named embedded file attachment.
   * @param {string} name
   * @returns {Uint8Array}
   */
  attachmentBytes(name) {
    try {
      return this.#assertOpen().attachmentBytes(name);
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Add or replace an embedded file attachment and return new PDF bytes.
   * @param {string} name
   * @param {Uint8Array | ArrayBuffer} data
   * @param {{ mime?: string, description?: string, compress?: boolean }} [options]
   * @returns {Uint8Array}
   */
  addAttachment(name, data, options) {
    try {
      return this.#assertOpen().addAttachment(
        name,
        toBytes(data),
        options?.mime ?? undefined,
        options?.description ?? undefined,
        Boolean(options?.compress),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Remove a named embedded file attachment and return new PDF bytes.
   * @param {string} name
   * @param {{ compress?: boolean }} [options]
   * @returns {Uint8Array}
   */
  removeAttachment(name, options) {
    try {
      return this.#assertOpen().removeAttachment(name, Boolean(options?.compress));
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Save the document encrypted with AES-128 (Standard Security Handler V=4/R=4).
   * @param {{ userPassword?: string, ownerPassword?: string, permissions?: { print?: boolean, modify?: boolean, copy?: boolean, annotate?: boolean } }} encryptOptions
   * @param {{ compress?: boolean }} [saveOptions]
   * @returns {Uint8Array}
   */
  encrypt(encryptOptions, saveOptions) {
    const perms = encryptOptions?.permissions ?? {};
    try {
      return this.#assertOpen().encrypt(
        encryptOptions?.userPassword ?? "",
        encryptOptions?.ownerPassword ?? "",
        perms.print ?? true,
        perms.modify ?? true,
        perms.copy ?? true,
        perms.annotate ?? true,
        Boolean(saveOptions?.compress),
      );
    } catch (err) {
      throw wrapWasmError(err);
    }
  }

  /**
   * Inspect digital signature fields (`/FT /Sig`) in the document.
   * @returns {Array<{ fieldName: string, signed: boolean, filter: string | null, subFilter: string | null, signerName: string | null, reason: string | null, location: string | null, signingTime: string | null, byteRange: [number, number, number, number] | null, coversWholeDocument: boolean, contentsLen: number }>}
   */
  signatures() {
    return JSON.parse(this.#assertOpen().signaturesJson());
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

/**
 * Merge pages from multiple PDF byte buffers into a single clean PDF.
 * @param {Array<Uint8Array | ArrayBuffer | { data: Uint8Array | ArrayBuffer, password?: string, pages?: number[] }>} inputs
 * @param {{ compress?: boolean }} [options]
 * @returns {Uint8Array}
 */
export function merge(inputs, options) {
  if (!initialized) {
    throw new QuireEngineError("not-initialized", "quire-engine is not initialized; call await init() first");
  }
  const merger = new WasmMerger();
  try {
    for (const item of inputs) {
      if (item instanceof Uint8Array || item instanceof ArrayBuffer || ArrayBuffer.isView(item)) {
        merger.addBytes(toBytes(item), undefined, undefined);
      } else {
        const pages = item.pages ? Uint32Array.from(item.pages) : undefined;
        merger.addBytes(toBytes(item.data), item.password ?? undefined, pages);
      }
    }
    return merger.finish(Boolean(options?.compress));
  } catch (err) {
    throw wrapWasmError(err);
  } finally {
    merger.free();
  }
}

/**
 * Create a brand-new single-page blank PDF of `width x height` points (default US Letter 612x792).
 * @param {number} [width=612]
 * @param {number} [height=792]
 * @returns {Uint8Array}
 */
export function createBlank(width = 612, height = 792) {
  if (!initialized) {
    throw new QuireEngineError("not-initialized", "quire-engine is not initialized; call await init() first");
  }
  try {
    return createBlankPdf(width, height);
  } catch (err) {
    throw wrapWasmError(err);
  }
}

const PAPER_SIZES = new Set(["a4", "a3", "a5", "letter", "legal"]);

/**
 * Build a PDF with one page per image, in order. JPEG and PNG (plus BMP and GIF) are detected
 * by their signature; JPEGs are embedded without re-encoding. EXIF orientation is applied.
 * @param {Array<Uint8Array | ArrayBuffer>} images
 * @param {{ pageSize?: "image" | "a4" | "a3" | "a5" | "letter" | "legal" | [number, number], margin?: number, dpi?: number, compress?: boolean }} [options]
 *   `pageSize` defaults to `"image"` (the image's own size at its resolution, or `dpi`). A paper
 *   size or `[width, height]` in points is turned to match each image and the image is fitted
 *   inside `margin` (points, default 0). `dpi` (default 96) applies to images without a resolution.
 * @returns {Uint8Array}
 */
export function fromImages(images, options) {
  if (!initialized) {
    throw new QuireEngineError("not-initialized", "quire-engine is not initialized; call await init() first");
  }
  if (!Array.isArray(images)) {
    throw new QuireEngineError("invalid-argument", "images must be an array");
  }
  if (images.length === 0) {
    throw new QuireEngineError("invalid-argument", "at least one image is required");
  }
  const opts = options ?? {};
  let pageSize = "image";
  let width = 0;
  let height = 0;
  if (opts.pageSize !== undefined && opts.pageSize !== null) {
    if (typeof opts.pageSize === "string") {
      pageSize = opts.pageSize.toLowerCase();
      if (pageSize !== "image" && !PAPER_SIZES.has(pageSize)) {
        throw new QuireEngineError("invalid-argument", `unknown page size "${opts.pageSize}"`);
      }
    } else if (
      Array.isArray(opts.pageSize) &&
      opts.pageSize.length === 2 &&
      opts.pageSize.every((n) => typeof n === "number")
    ) {
      pageSize = "custom";
      [width, height] = opts.pageSize;
    } else {
      throw new QuireEngineError(
        "invalid-argument",
        'pageSize must be "image", a paper name or [width, height]',
      );
    }
  }
  const number = (value, fallback, name) => {
    if (value === undefined || value === null) return fallback;
    if (typeof value !== "number") {
      throw new QuireEngineError("invalid-argument", `${name} must be a number`);
    }
    return value;
  };
  const margin = number(opts.margin, 0, "margin");
  const dpi = number(opts.dpi, 96, "dpi");

  const list = new WasmImageList();
  try {
    for (const image of images) list.add(toBytes(image));
    return list.finish(pageSize, width, height, margin, dpi, Boolean(opts.compress));
  } catch (err) {
    throw wrapWasmError(err);
  } finally {
    list.free();
  }
}
