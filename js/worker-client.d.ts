import type {
  AddAttachmentOptions,
  AnnotationInfo,
  AttachmentInfo,
  EncryptOptions,
  FillFormOptions,
  FormField,
  ImageStamp,
  MergeInput,
  Metadata,
  NewAnnotation,
  OpenOptions,
  OutlineItem,
  PageLabelRange,
  PageLabelStyle,
  PageRedaction,
  PageSize,
  RedactOptions,
  RenderedPage,
  SaveDocumentOptions,
  SaveOptions,
  SaveToTargetOptions,
  SaveToTargetResult,
  SearchMatch,
  SignatureInfo,
  TextItem,
  TextStamp,
} from "./index.d.ts";

export interface WorkerDocumentHandle {
  readonly pageCount: number;
  pageSize(page: number): Promise<PageSize>;
  render(page: number, dpi?: number): Promise<RenderedPage>;
  text(page: number): Promise<TextItem[]>;
  metadata(): Promise<Metadata>;
  outline(): Promise<OutlineItem[]>;
  search(query: string, options?: { caseSensitive?: boolean }): Promise<SearchMatch[]>;
  formFields(): Promise<FormField[]>;
  annotations(page: number): Promise<AnnotationInfo[]>;
  save(options?: SaveDocumentOptions): Promise<Uint8Array>;
  saveToTarget(options: SaveToTargetOptions): Promise<SaveToTargetResult>;
  extractPages(pages: number[], options?: SaveOptions): Promise<Uint8Array>;
  reorderPages(order: number[], options?: SaveOptions): Promise<Uint8Array>;
  deletePages(pagesToDelete: number[], options?: SaveOptions): Promise<Uint8Array>;
  rotatePages(rotations: Array<{ page: number; degrees: number }>, options?: SaveOptions): Promise<Uint8Array>;
  cropPage(page: number, rect: [number, number, number, number], options?: SaveOptions): Promise<Uint8Array>;
  insertBlankPage(at: number, width: number, height: number, options?: SaveOptions): Promise<Uint8Array>;
  setMetadata(meta: Partial<Metadata>, options?: SaveOptions): Promise<Uint8Array>;
  setOutline(items: OutlineItem[], options?: SaveOptions): Promise<Uint8Array>;
  fillForm(values: Record<string, string>, options?: FillFormOptions): Promise<Uint8Array>;
  addAnnotation(page: number, annot: NewAnnotation, options?: SaveOptions): Promise<Uint8Array>;
  deleteAnnotation(page: number, annotIndex: number, options?: SaveOptions): Promise<Uint8Array>;
  stampText(page: number, stamp: TextStamp, options?: SaveOptions): Promise<Uint8Array>;
  stampImage(page: number, stamp: ImageStamp, options?: SaveOptions): Promise<Uint8Array>;
  redact(redactions: PageRedaction[], options?: RedactOptions): Promise<Uint8Array>;
  pageLabels(): Promise<Array<{ page: number; style: PageLabelStyle; prefix: string | null; start: number }>>;
  pageLabel(page: number): Promise<string>;
  setPageLabels(ranges: PageLabelRange[], options?: SaveOptions): Promise<Uint8Array>;
  attachments(): Promise<AttachmentInfo[]>;
  attachmentBytes(name: string): Promise<Uint8Array>;
  addAttachment(name: string, data: Uint8Array | ArrayBuffer, options?: AddAttachmentOptions): Promise<Uint8Array>;
  removeAttachment(name: string, options?: SaveOptions): Promise<Uint8Array>;
  encrypt(encryptOptions: EncryptOptions, options?: SaveOptions): Promise<Uint8Array>;
  signatures(): Promise<SignatureInfo[]>;
  free(): Promise<void>;
}

export declare class EngineWorkerClient {
  constructor(workerUrl?: string | URL);
  open(data: Uint8Array | ArrayBuffer, options?: OpenOptions): Promise<WorkerDocumentHandle>;
  merge(inputs: MergeInput[], options?: SaveOptions): Promise<Uint8Array>;
  createBlank(width?: number, height?: number): Promise<Uint8Array>;
  terminate(): void;
}
