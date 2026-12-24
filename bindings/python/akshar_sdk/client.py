"""Zero-dependency stdlib (`urllib.request`) client for the `akshar serve` HTTP API.

Mirrors `bindings/ts/src/client.js` method-for-method with full static typing
against DTOs generated directly from `crates/akshar-types` (`akshar_sdk.models`).
"""

from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Literal, cast

from . import models

LlmAction = Literal["vision-ocr", "clean-typos", "translate"]


class AksharApiError(RuntimeError):
    """Raised when `akshar serve` returns a non-2xx HTTP status."""

    def __init__(self, status: int, body: str, url: str) -> None:
        super().__init__(f"akshar API HTTP {status} for {url}: {body}")
        self.status = status
        self.body = body
        self.url = url


class AksharClient:
    """Synchronous stdlib HTTP client for a running `akshar serve` instance."""

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8794",
        admin_token: str = "",
        timeout: float = 30.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.admin_token = admin_token
        self.timeout = timeout

    def _request(
        self,
        path: str,
        *,
        method: str = "GET",
        payload: Any | None = None,
    ) -> Any:
        url = f"{self.base_url}{path}"
        headers: dict[str, str] = {}
        data: bytes | None = None
        if self.admin_token:
            headers["Authorization"] = f"Bearer {self.admin_token}"
        if payload is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(payload).encode("utf-8")

        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                raw = resp.read().decode("utf-8")
                ct = resp.headers.get("Content-Type", "")
                if "application/json" in ct:
                    return json.loads(raw)
                return raw
        except urllib.error.HTTPError as exc:
            body = exc.read().decode("utf-8", errors="replace")
            raise AksharApiError(exc.code, body, url) from exc

    def get_config(self) -> models.AppConfigDto:
        return cast(models.AppConfigDto, self._request("/api/config"))

    def get_settings(self) -> models.SettingsDto:
        return cast(models.SettingsDto, self._request("/api/settings"))

    def update_settings(self, req: models.UpdateSettingsRequest) -> models.SettingsDto:
        return cast(models.SettingsDto, self._request("/api/settings", method="PUT", payload=req))

    def test_settings(self) -> models.TestLlmResponse:
        return cast(models.TestLlmResponse, self._request("/api/settings/test", method="POST"))

    def fetch_available_models(
        self, req: models.FetchModelsRequest
    ) -> models.FetchModelsResponse:
        return cast(
            models.FetchModelsResponse,
            self._request("/api/settings/models", method="POST", payload=req),
        )

    def get_local_models(self) -> models.LocalLlamaStatus:
        return cast(models.LocalLlamaStatus, self._request("/api/local-models"))

    def download_local_model(
        self, req: models.DownloadLocalModelRequest
    ) -> models.LocalModelInfo:
        return cast(
            models.LocalModelInfo,
            self._request("/api/local-models/download", method="POST", payload=req),
        )

    def start_local_llama(
        self, req: models.StartLocalLlamaRequest
    ) -> models.LocalLlamaStatus:
        return cast(
            models.LocalLlamaStatus,
            self._request("/api/local-models/start", method="POST", payload=req),
        )

    def stop_local_llama(self) -> models.LocalLlamaStatus:
        return cast(models.LocalLlamaStatus, self._request("/api/local-models/stop", method="POST"))

    def list_documents(self, domain: str | None = None) -> list[models.DocumentSummary]:
        query = f"?domain={urllib.parse.quote(domain)}" if domain else ""
        return cast(list[models.DocumentSummary], self._request(f"/api/documents{query}"))

    def get_document(self, doc_id: str) -> models.DocumentDetail:
        return cast(
            models.DocumentDetail,
            self._request(f"/api/documents/{urllib.parse.quote(doc_id, safe='')}"),
        )

    def import_document_from_url(
        self, req: models.ImportUrlRequest
    ) -> models.DocumentSummary:
        return cast(
            models.DocumentSummary,
            self._request("/api/documents/import-url", method="POST", payload=req),
        )

    def import_document_state(
        self, state: models.PortableDocumentState
    ) -> models.DocumentSummary:
        return cast(
            models.DocumentSummary,
            self._request("/api/documents/import-state", method="POST", payload=state),
        )

    def export_document_state(self, doc_id: str) -> models.PortableDocumentState:
        return cast(
            models.PortableDocumentState,
            self._request(f"/api/documents/{urllib.parse.quote(doc_id, safe='')}/state.json"),
        )

    def update_document(
        self, doc_id: str, req: models.UpdateDocumentMetaRequest
    ) -> models.DocumentSummary:
        return cast(
            models.DocumentSummary,
            self._request(
                f"/api/documents/{urllib.parse.quote(doc_id, safe='')}",
                method="PATCH",
                payload=req,
            ),
        )

    def update_page(
        self, doc_id: str, page_number: int, req: models.UpdatePageRequest
    ) -> models.PageSummary:
        return cast(
            models.PageSummary,
            self._request(
                f"/api/documents/{urllib.parse.quote(doc_id, safe='')}/pages/{page_number}",
                method="PATCH",
                payload=req,
            ),
        )

    def page_image_url(self, doc_id: str, page_number: int) -> str:
        return (
            f"{self.base_url}/api/documents/{urllib.parse.quote(doc_id, safe='')}"
            f"/pages/{page_number}/image"
        )

    def update_block(
        self, block_id: str, req: models.UpdateBlockRequest
    ) -> models.BlockDto:
        return cast(
            models.BlockDto,
            self._request(
                f"/api/blocks/{urllib.parse.quote(block_id, safe='')}",
                method="PATCH",
                payload=req,
            ),
        )

    def list_revisions(self, block_id: str) -> list[models.RevisionDto]:
        return cast(
            list[models.RevisionDto],
            self._request(f"/api/blocks/{urllib.parse.quote(block_id, safe='')}/revisions"),
        )

    def rollback_revision(self, block_id: str, rev_id: str) -> models.BlockDto:
        return cast(
            models.BlockDto,
            self._request(
                f"/api/blocks/{urllib.parse.quote(block_id, safe='')}/rollback/"
                f"{urllib.parse.quote(rev_id, safe='')}",
                method="POST",
            ),
        )

    def run_llm_action(
        self, block_id: str, action: LlmAction
    ) -> models.LlmActionResponse:
        return cast(
            models.LlmActionResponse,
            self._request(
                f"/api/blocks/{urllib.parse.quote(block_id, safe='')}/{action}",
                method="POST",
            ),
        )

    def search_blocks(
        self,
        query: str,
        *,
        limit: int | None = None,
        fuzzy: bool | None = None,
        regex: bool | None = None,
        case_sensitive: bool | None = None,
        whole_word: bool | None = None,
    ) -> list[models.SearchHitDto]:
        params: dict[str, str] = {"q": query}
        if limit is not None:
            params["limit"] = str(limit)
        if fuzzy is not None:
            params["fuzzy"] = str(fuzzy).lower()
        if regex is not None:
            params["regex"] = str(regex).lower()
        if case_sensitive is not None:
            params["case_sensitive"] = str(case_sensitive).lower()
        if whole_word is not None:
            params["whole_word"] = str(whole_word).lower()
        return cast(
            list[models.SearchHitDto],
            self._request(f"/api/search?{urllib.parse.urlencode(params)}"),
        )
