/**
 * Zero-dependency ESM client for the `akshar serve` HTTP API.
 * Works directly in browsers, Node 18+, Deno, Bun, Vite, and TypeScript projects
 * with no build step required.
 */

export class AksharApiError extends Error {
  /**
   * @param {number} status
   * @param {string} body
   * @param {string} url
   */
  constructor(status, body, url) {
    super(`akshar API HTTP ${status} for ${url}: ${body}`);
    this.name = "AksharApiError";
    this.status = status;
    this.body = body;
    this.url = url;
  }
}

export class AksharClient {
  /**
   * @param {{ baseUrl?: string, adminToken?: string, fetchImpl?: typeof fetch }} [options]
   */
  constructor(options = {}) {
    this.baseUrl = (options.baseUrl ?? "").replace(/\/+$/, "");
    this.adminToken = options.adminToken ?? "";
    this.fetchImpl = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
  }

  /**
   * @param {string} path
   * @param {RequestInit} [init]
   */
  async _request(path, init = {}) {
    const url = `${this.baseUrl}${path}`;
    const headers = new Headers(init.headers ?? undefined);
    if (this.adminToken && !headers.has("authorization")) {
      headers.set("authorization", `Bearer ${this.adminToken}`);
    }
    const resp = await this.fetchImpl(url, { ...init, headers });
    if (!resp.ok) {
      const body = await resp.text().catch(() => "");
      throw new AksharApiError(resp.status, body, url);
    }
    const ct = resp.headers.get("content-type") ?? "";
    if (ct.includes("application/json")) {
      return resp.json();
    }
    return resp.text();
  }

  /** @param {string} path @param {unknown} payload @param {string} [method] */
  _json(path, payload, method = "POST") {
    return this._request(path, {
      method,
      headers: { "content-type": "application/json" },
      body: JSON.stringify(payload),
    });
  }

  getConfig() {
    return this._request("/api/config");
  }

  getSettings() {
    return this._request("/api/settings");
  }

  /** @param {import("../generated/index.ts").UpdateSettingsRequest} req */
  updateSettings(req) {
    return this._json("/api/settings", req, "PUT");
  }

  testSettings() {
    return this._request("/api/settings/test", { method: "POST" });
  }

  /** @param {import("../generated/index.ts").FetchModelsRequest} req */
  fetchAvailableModels(req) {
    return this._json("/api/settings/models", req, "POST");
  }

  getLocalModels() {
    return this._request("/api/local-models");
  }

  /** @param {import("../generated/index.ts").DownloadLocalModelRequest} req */
  downloadLocalModel(req) {
    return this._json("/api/local-models/download", req, "POST");
  }

  /** @param {import("../generated/index.ts").StartLocalLlamaRequest} req */
  startLocalLlama(req) {
    return this._json("/api/local-models/start", req, "POST");
  }

  stopLocalLlama() {
    return this._request("/api/local-models/stop", { method: "POST" });
  }

  /** @param {string} [domain] */
  listDocuments(domain) {
    const q = domain ? `?domain=${encodeURIComponent(domain)}` : "";
    return this._request(`/api/documents${q}`);
  }

  /** @param {string} id */
  getDocument(id) {
    return this._request(`/api/documents/${encodeURIComponent(id)}`);
  }

  /** @param {import("../generated/index.ts").ImportUrlRequest} req */
  importDocumentFromUrl(req) {
    return this._json("/api/documents/import-url", req, "POST");
  }

  /** @param {import("../generated/index.ts").PortableDocumentState} state */
  importDocumentState(state) {
    return this._json("/api/documents/import-state", state, "POST");
  }

  /** @param {string} id */
  exportDocumentState(id) {
    return this._request(`/api/documents/${encodeURIComponent(id)}/state.json`);
  }

  /**
   * @param {string} id
   * @param {import("../generated/index.ts").UpdateDocumentMetaRequest} req
   */
  updateDocument(id, req) {
    return this._json(`/api/documents/${encodeURIComponent(id)}`, req, "PATCH");
  }

  /**
   * @param {string} id
   * @param {number} pageNumber
   * @param {import("../generated/index.ts").UpdatePageRequest} req
   */
  updatePage(id, pageNumber, req) {
    return this._json(
      `/api/documents/${encodeURIComponent(id)}/pages/${pageNumber}`,
      req,
      "PATCH",
    );
  }

  /**
   * @param {string} id
   * @param {number} pageNumber
   */
  pageImageUrl(id, pageNumber) {
    return `${this.baseUrl}/api/documents/${encodeURIComponent(id)}/pages/${pageNumber}/image`;
  }

  /**
   * @param {string} blockId
   * @param {import("../generated/index.ts").UpdateBlockRequest} req
   */
  updateBlock(blockId, req) {
    return this._json(`/api/blocks/${encodeURIComponent(blockId)}`, req, "PATCH");
  }

  /** @param {string} blockId */
  listRevisions(blockId) {
    return this._request(`/api/blocks/${encodeURIComponent(blockId)}/revisions`);
  }

  /**
   * @param {string} blockId
   * @param {string} revId
   */
  rollbackRevision(blockId, revId) {
    return this._request(
      `/api/blocks/${encodeURIComponent(blockId)}/rollback/${encodeURIComponent(revId)}`,
      { method: "POST" },
    );
  }

  /**
   * @param {string} blockId
   * @param {"vision-ocr" | "clean-typos" | "translate"} action
   */
  runLlmAction(blockId, action) {
    return this._request(
      `/api/blocks/${encodeURIComponent(blockId)}/${action}`,
      { method: "POST" },
    );
  }

  /**
   * @param {string} query
   * @param {{ limit?: number, fuzzy?: boolean, regex?: boolean, caseSensitive?: boolean, wholeWord?: boolean }} [opts]
   */
  searchBlocks(query, opts = {}) {
    const params = new URLSearchParams({ q: query });
    if (opts.limit !== undefined) params.set("limit", String(opts.limit));
    if (opts.fuzzy !== undefined) params.set("fuzzy", String(opts.fuzzy));
    if (opts.regex !== undefined) params.set("regex", String(opts.regex));
    if (opts.caseSensitive !== undefined) {
      params.set("case_sensitive", String(opts.caseSensitive));
    }
    if (opts.wholeWord !== undefined) {
      params.set("whole_word", String(opts.wholeWord));
    }
    return this._request(`/api/search?${params.toString()}`);
  }
}
