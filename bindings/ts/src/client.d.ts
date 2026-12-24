import type {
  AppConfigDto,
  BlockDto,
  DocumentDetail,
  DocumentSummary,
  DownloadLocalModelRequest,
  FetchModelsRequest,
  FetchModelsResponse,
  ImportUrlRequest,
  LlmActionResponse,
  LocalLlamaStatus,
  LocalModelInfo,
  PageSummary,
  PortableDocumentState,
  RevisionDto,
  SearchHitDto,
  SettingsDto,
  StartLocalLlamaRequest,
  TestLlmResponse,
  UpdateBlockRequest,
  UpdateDocumentMetaRequest,
  UpdatePageRequest,
  UpdateSettingsRequest,
} from "../generated/index";

export interface AksharClientOptions {
  /** Base URL of `akshar serve` (default `""` for same-origin browser usage). */
  baseUrl?: string;
  /** Optional Bearer token for admin/private endpoints. */
  adminToken?: string;
  /** Custom `fetch` implementation for testing or non-global runtimes. */
  fetchImpl?: typeof fetch;
}

export interface SearchBlocksOptions {
  limit?: number;
  fuzzy?: boolean;
  regex?: boolean;
  caseSensitive?: boolean;
  wholeWord?: boolean;
}

export type BlockLlmAction = "vision-ocr" | "clean-typos" | "translate";

export class AksharApiError extends Error {
  readonly status: number;
  readonly body: string;
  readonly url: string;
  constructor(status: number, body: string, url: string);
}

export class AksharClient {
  readonly baseUrl: string;
  readonly adminToken: string;
  constructor(options?: AksharClientOptions);
  getConfig(): Promise<AppConfigDto>;
  getSettings(): Promise<SettingsDto>;
  updateSettings(req: UpdateSettingsRequest): Promise<SettingsDto>;
  testSettings(): Promise<TestLlmResponse>;
  fetchAvailableModels(req: FetchModelsRequest): Promise<FetchModelsResponse>;
  getLocalModels(): Promise<LocalLlamaStatus>;
  downloadLocalModel(req: DownloadLocalModelRequest): Promise<LocalModelInfo>;
  startLocalLlama(req: StartLocalLlamaRequest): Promise<LocalLlamaStatus>;
  stopLocalLlama(): Promise<LocalLlamaStatus>;
  listDocuments(domain?: string): Promise<DocumentSummary[]>;
  getDocument(id: string): Promise<DocumentDetail>;
  importDocumentFromUrl(req: ImportUrlRequest): Promise<DocumentSummary>;
  importDocumentState(state: PortableDocumentState): Promise<DocumentSummary>;
  exportDocumentState(id: string): Promise<PortableDocumentState>;
  updateDocument(id: string, req: UpdateDocumentMetaRequest): Promise<DocumentSummary>;
  updatePage(id: string, pageNumber: number, req: UpdatePageRequest): Promise<PageSummary>;
  pageImageUrl(id: string, pageNumber: number): string;
  updateBlock(blockId: string, req: UpdateBlockRequest): Promise<BlockDto>;
  listRevisions(blockId: string): Promise<RevisionDto[]>;
  rollbackRevision(blockId: string, revId: string): Promise<BlockDto>;
  runLlmAction(blockId: string, action: BlockLlmAction): Promise<LlmActionResponse>;
  searchBlocks(query: string, opts?: SearchBlocksOptions): Promise<SearchHitDto[]>;
}
