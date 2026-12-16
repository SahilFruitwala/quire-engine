export type EngineErrorCode =
  | "password"
  | "encrypted"
  | "invalid-pdf"
  | "page-out-of-range"
  | "invalid-argument"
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

export interface PageSize {
  width: number;
  height: number;
}

export interface RenderedPage {
  width: number;
  height: number;
  /** Unpremultiplied RGBA8 pixels (`width * height * 4` bytes). */
  data: Uint8Array;
}

export interface TextItem {
  str: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export declare class EngineDocument {
  readonly pageCount: number;
  pageSize(page: number): PageSize;
  render(page: number, dpi?: number): RenderedPage;
  text(page: number): TextItem[];
  free(): void;
  [Symbol.dispose](): void;
}

export declare function init(input?: RequestInfo | URL | Response | BufferSource | WebAssembly.Module): Promise<void>;
export declare function open(data: Uint8Array | ArrayBuffer, options?: OpenOptions): EngineDocument;
