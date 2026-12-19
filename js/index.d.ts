export type EngineErrorCode =
  | "password"
  | "encrypted"
  | "invalid-pdf"
  | "page-out-of-range"
  | "invalid-argument"
  | "invalid-font"
  | "unsupported"
  | "freed"
  | "not-initialized"
  | "internal";

export declare class QuireEngineError extends Error {
  readonly name: "QuireEngineError";
  readonly code: EngineErrorCode;
  constructor(code: EngineErrorCode, message: string);
}

export interface OpenOptions {
  password?: string;
}

export interface SaveOptions {
  compress?: boolean;
}

/** Lossy image recompression applied on `save`. */
export interface ImageOptimizeOptions {
  /** JPEG quality 1-100 (with `minSsim`, the highest quality that may be used). Default 75. */
  quality?: number;
  /** Downsample images placed at more than this many pixels per inch. Default 150; `0`/`null` keeps pixel sizes. */
  maxDpi?: number | null;
  /** Convert colour images to DeviceGray. */
  grayscale?: boolean;
  /** Store scanned two-tone images as 1-bit Flate at no more than this dpi (needs a placed size of at least 200 dpi). */
  bilevel?: number | null;
  /** Lowest-quality search target: mean 8x8 luma SSIM in thousandths (955 = 0.955). */
  minSsim?: number | null;
  /** Lowest quality the `minSsim` search may pick. Default 30. */
  minQuality?: number;
}

export interface SaveDocumentOptions extends SaveOptions {
  /** Recompress images lossily; an image is only replaced when the result is smaller. */
  images?: ImageOptimizeOptions;
}

export interface SaveToTargetOptions {
  /** Largest output wanted, in bytes. */
  target: number;
  /** Convert colour images to gray in every try (skips the lossless step). */
  grayscale?: boolean;
}

export interface SaveToTargetResult {
  /** The gentlest result that fits, or the smallest one when nothing fits. */
  bytes: Uint8Array;
  /** `null` = lossless compress; otherwise the 1-based lossy step (1 gentlest ... 5 strongest). */
  step: number | null;
  /** Whether `bytes` is at most `target`. */
  fits: boolean;
}

export interface FillFormOptions extends SaveOptions {
  /** Bake field appearances into page content and remove the interactive form. */
  flatten?: boolean;
  /** Embed this TrueType font for regenerated text-field appearances (full-Unicode values). */
  font?: FontData;
}

export interface PageSize {
  width: number;
  height: number;
}

export interface RenderedPage {
  width: number;
  height: number;
  /** RGBA8 pixels (`width * height * 4` bytes) over an opaque white background, so straight and premultiplied are identical. */
  data: Uint8Array;
}

/** One page of a `renderAll` result. */
export interface RenderedPageAt extends RenderedPage {
  /** 0-based index of the page these pixels show. */
  page: number;
}

export interface RenderAllOptions {
  /** 0-based pages to render, in this order (repeats allowed). Default: every page. */
  pages?: number[];
}

/**
 * Result of `renderView`: `data` is a view over WASM linear memory, valid only until the next call
 * into the engine (the next render on the same document overwrites it; anything that grows WASM
 * memory detaches it). Consume or `slice()` it immediately.
 */
export interface RenderedView {
  width: number;
  height: number;
  /** Straight RGBA8 pixels, `width * height * 4` bytes. Directly usable as `new ImageData(data, width, height)`. */
  data: Uint8ClampedArray;
}

/** Result of `renderInto`: `data` views the first `width * height * 4` bytes of the caller's buffer. */
export interface RenderedInto<T extends Uint8Array | Uint8ClampedArray = Uint8Array> {
  width: number;
  height: number;
  data: T;
}

/** A buffer `renderInto` can fill. */
export type RenderTarget = Uint8Array | Uint8ClampedArray | ArrayBuffer | ArrayBufferView;

export interface TextItem {
  str: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface Metadata {
  title: string | null;
  author: string | null;
  subject: string | null;
  keywords: string | null;
  creator: string | null;
  producer: string | null;
}

export interface OutlineItem {
  title: string;
  page: number | null;
  children: OutlineItem[];
}

export interface SearchMatch extends TextItem {
  page: number;
}

export interface FormField {
  name: string;
  kind: "text" | "checkbox" | "radio" | "button" | "choice" | "signature" | "unknown";
  value: string;
  page: number | null;
  rect: [number, number, number, number] | null;
  readOnly: boolean;
}

export interface AnnotationInfo {
  kind: string;
  rect: [number, number, number, number];
  contents: string;
  uri: string | null;
  destPage: number | null;
}

export type NewAnnotation =
  | { kind: "highlight" | "underline" | "strikeout"; rect: [number, number, number, number]; color?: [number, number, number]; contents?: string }
  | { kind: "note"; x: number; y: number; contents: string; color?: [number, number, number] }
  | { kind: "square" | "rect"; rect: [number, number, number, number]; color?: [number, number, number]; borderWidth?: number }
  | { kind: "freetext"; rect: [number, number, number, number]; text: string; fontSize?: number; color?: [number, number, number]; font?: FontData }
  | { kind: "ink"; strokes: Array<Array<[number, number]>>; color?: [number, number, number]; width?: number };

/**
 * TrueType font bytes (`glyf` outlines; `.ttf` or the first face of a `.ttc`) embedded as a subset so
 * text may contain any character the font covers. Characters missing from the font render as `.notdef`.
 * No text shaping is performed (no ligatures, RTL reordering, or kerning). OpenType/CFF fonts are rejected
 * with an `"invalid-font"` error.
 */
export type FontData = Uint8Array | ArrayBuffer;

export interface TextStamp {
  text: string;
  x: number;
  y: number;
  size?: number;
  color?: [number, number, number];
  /** Opacity in `0..=1` (defaults to `1`). */
  opacity?: number;
  /** Counter-clockwise rotation angle in degrees (defaults to `0`). */
  rotation?: number;
  /** Embed this TrueType font instead of Helvetica for full-Unicode text. */
  font?: FontData;
}

export interface ImageStamp {
  bytes: Uint8Array | ArrayBuffer;
  x: number;
  y: number;
  w: number;
  h: number;
}

/** One path command in upright, top-left-origin page points (Y grows downward). */
export type PathOp =
  | ["M", x: number, y: number]
  | ["L", x: number, y: number]
  | ["C", x1: number, y1: number, x2: number, y2: number, x: number, y: number]
  | ["Z"]
  /** Rectangle with top-left corner `(x, y)`, as one closed subpath. */
  | ["rect", x: number, y: number, w: number, h: number]
  /** Ellipse inscribed in the bounding box `(x, y, w, h)`, as four closed Bezier curves. */
  | ["ellipse", x: number, y: number, w: number, h: number];

/** A stroked and/or filled path. At least one of `fill` or `stroke` (with `width > 0`) is required. */
export interface DrawPath {
  kind: "path";
  /** 0-based page index. */
  page: number;
  /** Must be non-empty and start with `"M"`, `"rect"` or `"ellipse"`. */
  ops: PathOp[];
  /** Stroke colour, RGB components in `0..=1`. */
  stroke?: [number, number, number];
  /** Fill colour, RGB components in `0..=1`. */
  fill?: [number, number, number];
  /** Stroke width in points (default `1`). Must be `>= 0`. */
  width?: number;
  cap?: "butt" | "round" | "square";
  join?: "miter" | "round" | "bevel";
  /** Opacity of stroke and fill, `0..=1` (default `1`). */
  opacity?: number;
  /** `"multiply"` darkens what is underneath, like a highlighter (default `"normal"`). */
  blend?: "normal" | "multiply";
  /** Fill rule (default `"nonzero"`). */
  fillRule?: "nonzero" | "evenodd";
}

/** Text drawn exactly like `stampText` at the same `x`, `y`, `size`. */
export interface DrawText extends TextStamp {
  kind: "text";
  page: number;
}

/** An image drawn exactly like `stampImage` into the upright box `[x, y, w, h]`. */
export interface DrawImage extends ImageStamp {
  kind: "image";
  page: number;
}

/**
 * One item for `EngineDocument.draw`. Coordinates are upright page points with a top-left origin,
 * the same as `stampText` and `stampImage`, so rotated pages and crop boxes need no special handling.
 */
export type DrawItem = DrawPath | DrawText | DrawImage;

export interface PageRedaction {
  page: number;
  rects: Array<[number, number, number, number]>;
}

export interface RedactOptions extends SaveOptions {
  /** Box colour as RGB in 0..1 (default black). */
  color?: [number, number, number];
  /** Blank image samples under redaction rects; undecodable images are dropped (default true). */
  images?: boolean;
  /** Remove painted vector paths/shadings intersecting redaction rects (default true). */
  vectors?: boolean;
}

export type PageLabelStyle = "D" | "R" | "r" | "A" | "a" | "";

export interface PageLabelRange {
  page: number;
  style?: PageLabelStyle;
  prefix?: string | null;
  start?: number;
}

export interface AttachmentInfo {
  name: string;
  filename: string;
  description: string | null;
  mime: string | null;
  size: number;
}

export interface AddAttachmentOptions extends SaveOptions {
  mime?: string;
  description?: string;
}

export interface EncryptPermissions {
  print?: boolean;
  modify?: boolean;
  copy?: boolean;
  annotate?: boolean;
}

export interface EncryptOptions {
  userPassword?: string;
  ownerPassword?: string;
  permissions?: EncryptPermissions;
}

export interface SignatureInfo {
  fieldName: string;
  signed: boolean;
  filter: string | null;
  subFilter: string | null;
  signerName: string | null;
  reason: string | null;
  location: string | null;
  signingTime: string | null;
  byteRange: [number, number, number, number] | null;
  coversWholeDocument: boolean;
  contentsLen: number;
}

/** Options for `fromImages`. */
export interface FromImagesOptions {
  /**
   * `"image"` (default): each page is the image's size (at its own resolution, else `dpi`) plus
   * `margin` on every side; a side over 14,400 pt scales the whole page down. A paper name or
   * `[width, height]` in points: the page is turned to match each image's orientation and the
   * image is scaled to fit inside `margin`, centred.
   */
  pageSize?: "image" | "a4" | "a3" | "a5" | "letter" | "legal" | [number, number];
  /** Blank border on every side, in points. Default 0. */
  margin?: number;
  /** Resolution assumed for images without their own (JFIF density, PNG `pHYs`), in pixels per inch. Default 96. */
  dpi?: number;
  /** Lossless Flate compression of unfiltered streams. */
  compress?: boolean;
}

export type MergeInput =
  | Uint8Array
  | ArrayBuffer
  | { data: Uint8Array | ArrayBuffer; password?: string; pages?: number[] };

export declare class EngineDocument {
  readonly pageCount: number;
  pageSize(page: number): PageSize;
  render(page: number, dpi?: number): RenderedPage;
  /**
   * Render every page (or the 0-based `pages`, in the order given) to caller-owned RGBA8 buffers.
   * All bitmaps are held at once; call `render` in a loop for long documents.
   */
  renderAll(dpi?: number, options?: RenderAllOptions): RenderedPageAt[];
  /** Zero-copy render: `data` is a view into WASM memory, valid only until the next engine call. */
  renderView(page: number, dpi?: number): RenderedView;
  /** Render into a caller-owned, reusable buffer of at least `width * height * 4` bytes (see `renderSize`). */
  renderInto<T extends RenderTarget>(
    page: number,
    dpi: number | undefined,
    out: T,
  ): RenderedInto<T extends Uint8ClampedArray ? Uint8ClampedArray : Uint8Array>;
  /** Pixel size `render` / `renderView` / `renderInto` produce for `page` at `dpi` (default 150). */
  renderSize(page: number, dpi?: number): PageSize;
  /** Free the reusable buffer behind `renderView` / `renderInto`. */
  releaseRenderBuffer(): void;
  /** Drop the document's cached fonts, glyphs and text boxes (rebuilt on demand; output is unaffected). */
  clearCache(): void;
  text(page: number): TextItem[];
  metadata(): Metadata;
  outline(): OutlineItem[];
  search(query: string, options?: { caseSensitive?: boolean }): SearchMatch[];
  formFields(): FormField[];
  annotations(page: number): AnnotationInfo[];
  save(options?: SaveDocumentOptions): Uint8Array;
  saveToTarget(options: SaveToTargetOptions): SaveToTargetResult;
  extractPages(pages: number[], options?: SaveOptions): Uint8Array;
  reorderPages(order: number[], options?: SaveOptions): Uint8Array;
  deletePages(pagesToDelete: number[], options?: SaveOptions): Uint8Array;
  rotatePages(rotations: Array<{ page: number; degrees: number }>, options?: SaveOptions): Uint8Array;
  cropPage(page: number, rect: [number, number, number, number], options?: SaveOptions): Uint8Array;
  insertBlankPage(at: number, width: number, height: number, options?: SaveOptions): Uint8Array;
  /**
   * Partial update of `/Info`. A non-empty string sets that key; an omitted, `undefined` or
   * `null` key is left as it was; an empty string removes it. Other `/Info` entries (dates,
   * custom keys) are preserved and nothing is stamped implicitly.
   */
  setMetadata(meta: Partial<Metadata>, options?: SaveOptions): Uint8Array;
  setOutline(items: OutlineItem[], options?: SaveOptions): Uint8Array;
  fillForm(values: Record<string, string>, options?: FillFormOptions): Uint8Array;
  addAnnotation(page: number, annot: NewAnnotation, options?: SaveOptions): Uint8Array;
  deleteAnnotation(page: number, annotIndex: number, options?: SaveOptions): Uint8Array;
  stampText(page: number, stamp: TextStamp, options?: SaveOptions): Uint8Array;
  stampImage(page: number, stamp: ImageStamp, options?: SaveOptions): Uint8Array;
  /**
   * Draw many items (paths, text, images) onto many pages and save once. Items on one page are
   * painted in array order; each touched page gets one content stream appended, and its original
   * content is isolated in `q ... Q` so its graphics state cannot affect the overlay. Identical
   * image bytes are embedded once. Throws `"invalid-argument"` for an empty list, non-finite
   * numbers, a negative `width`, `opacity` outside `0..=1`, malformed `ops` or a path with
   * nothing to paint, and `"page-out-of-range"` for a bad page.
   */
  draw(items: DrawItem[], options?: SaveOptions): Uint8Array;
  redact(redactions: PageRedaction[], options?: RedactOptions): Uint8Array;
  pageLabels(): Array<{ page: number; style: PageLabelStyle; prefix: string | null; start: number }>;
  pageLabel(page: number): string;
  setPageLabels(ranges: PageLabelRange[], options?: SaveOptions): Uint8Array;
  attachments(): AttachmentInfo[];
  attachmentBytes(name: string): Uint8Array;
  addAttachment(name: string, data: Uint8Array | ArrayBuffer, options?: AddAttachmentOptions): Uint8Array;
  removeAttachment(name: string, options?: SaveOptions): Uint8Array;
  encrypt(encryptOptions: EncryptOptions, options?: SaveOptions): Uint8Array;
  signatures(): SignatureInfo[];
  free(): void;
  [Symbol.dispose](): void;
}

export declare function init(input?: RequestInfo | URL | Response | BufferSource | WebAssembly.Module): Promise<void>;
export declare function open(data: Uint8Array | ArrayBuffer, options?: OpenOptions): EngineDocument;
export declare function merge(inputs: MergeInput[], options?: SaveOptions): Uint8Array;
export declare function createBlank(width?: number, height?: number): Uint8Array;
export declare function fromImages(images: Array<Uint8Array | ArrayBuffer>, options?: FromImagesOptions): Uint8Array;
