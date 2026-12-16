import type { OpenOptions, PageSize, RenderedPage, TextItem } from "./index.d.ts";

export interface WorkerDocumentHandle {
  readonly pageCount: number;
  pageSize(page: number): Promise<PageSize>;
  render(page: number, dpi?: number): Promise<RenderedPage>;
  text(page: number): Promise<TextItem[]>;
  free(): Promise<void>;
}

export declare class EngineWorkerClient {
  constructor(workerUrl?: string | URL);
  open(data: Uint8Array | ArrayBuffer, options?: OpenOptions): Promise<WorkerDocumentHandle>;
  terminate(): void;
}
