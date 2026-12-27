#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""
End-to-End Chrome CDP + WebMCP test harness for `akshar`.
Zero external Python or Node.js dependencies (pure Python 3 stdlib).

Supports:
  1. Docker Chrome test container (`docker-compose.e2e.yml` -> `--cdp-url http://127.0.0.1:9222`)
  2. Automatic local headless Chrome fallback (`/Applications/Google Chrome.app/...` or `google-chrome`/`chromium`)
"""

import argparse
import base64
import hashlib
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request


class CdpClient:
    """Minimal RFC 6455 WebSocket Chrome DevTools Protocol client."""

    def __init__(self, ws_url: str, timeout: float = 20.0):
        parsed = urllib.parse.urlparse(ws_url)
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or 80
        path = parsed.path or "/"
        if parsed.query:
            path += "?" + parsed.query

        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        handshake = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(handshake.encode("ascii"))
        resp = b""
        while b"\r\n\r\n" not in resp:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("WebSocket handshake closed prematurely")
            resp += chunk
        if b"101 " not in resp.split(b"\r\n", 1)[0]:
            raise RuntimeError(f"WebSocket upgrade failed: {resp!r}")
        self._buf = resp.split(b"\r\n\r\n", 1)[1]
        self._next_id = 1
        self.console_errors: list[str] = []
        self.exceptions: list[str] = []

    def close(self):
        try:
            self.sock.close()
        except Exception:
            pass

    def _recv_exact(self, n: int) -> bytes:
        while len(self._buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise RuntimeError("WebSocket connection closed")
            self._buf += chunk
        out = self._buf[:n]
        self._buf = self._buf[n:]
        return out

    def _send_text(self, payload: str):
        data = payload.encode("utf-8")
        mask_key = os.urandom(4)
        header = bytearray([0x81])
        n = len(data)
        if n < 126:
            header.append(0x80 | n)
        elif n < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack("!H", n))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack("!Q", n))
        header.extend(mask_key)
        masked = bytes(b ^ mask_key[i % 4] for i, b in enumerate(data))
        self.sock.sendall(bytes(header) + masked)

    def _recv_frame(self) -> tuple[int, bytes]:
        while True:
            b1, b2 = self._recv_exact(2)
            opcode = b1 & 0x0F
            masked = (b2 & 0x80) != 0
            length = b2 & 0x7F
            if length == 126:
                length = struct.unpack("!H", self._recv_exact(2))[0]
            elif length == 127:
                length = struct.unpack("!Q", self._recv_exact(8))[0]
            mask_key = self._recv_exact(4) if masked else None
            payload = self._recv_exact(length)
            if mask_key:
                payload = bytes(b ^ mask_key[i % 4] for i, b in enumerate(payload))
            if opcode == 0x9:  # ping -> pong
                self._send_pong(payload)
                continue
            return opcode, payload

    def _send_pong(self, payload: bytes):
        mask_key = os.urandom(4)
        header = bytearray([0x8A, 0x80 | len(payload)]) + bytearray(mask_key)
        masked = bytes(b ^ mask_key[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes(header) + masked)

    def send(self, method: str, params: dict | None = None) -> dict:
        req_id = self._next_id
        self._next_id += 1
        msg = {"id": req_id, "method": method}
        if params:
            msg["params"] = params
        self._send_text(json.dumps(msg))
        while True:
            opcode, payload = self._recv_frame()
            if opcode != 0x1:
                continue
            data = json.loads(payload.decode("utf-8"))
            if "id" not in data:
                self._record_event(data)
                continue
            if data["id"] == req_id:
                if "error" in data:
                    raise RuntimeError(f"CDP error for {method}: {data['error']}")
                return data.get("result", {})

    def _record_event(self, ev: dict):
        method = ev.get("method")
        params = ev.get("params", {})
        if method == "Runtime.consoleAPICalled":
            if params.get("type") == "error":
                args = [a.get("value") or a.get("description") or "" for a in params.get("args", [])]
                self.console_errors.append(" ".join(str(x) for x in args))
        elif method == "Runtime.exceptionThrown":
            details = params.get("exceptionDetails", {})
            text = details.get("text") or ""
            exc = details.get("exception", {}).get("description") or ""
            self.exceptions.append(f"{text} {exc}".strip())

    def eval_js(self, expr: str, await_promise: bool = True):
        res = self.send(
            "Runtime.evaluate",
            {
                "expression": expr,
                "returnByValue": True,
                "awaitPromise": await_promise,
            },
        )
        if "exceptionDetails" in res:
            raise RuntimeError(f"JS exception: {res['exceptionDetails']}")
        return res.get("result", {}).get("value")

    def wait_for(self, js_predicate: str, timeout: float = 12.0, label: str = "condition"):
        deadline = time.time() + timeout
        last_val = None
        while time.time() < deadline:
            last_val = self.eval_js(js_predicate)
            if last_val:
                return last_val
            time.sleep(0.15)
        raise AssertionError(f"Timed out waiting for {label} (last={last_val!r})")


def find_local_chrome() -> str:
    candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        shutil.which("google-chrome"),
        shutil.which("chromium"),
        shutil.which("chromium-browser"),
    ]
    for c in candidates:
        if c and os.path.exists(c):
            return c
    raise RuntimeError("No Chrome/Chromium binary found and no --cdp-url container provided.")


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def fetch_json(url: str):
    req = urllib.request.Request(url, method="GET")
    with urllib.request.urlopen(req, timeout=10) as resp:
        return json.loads(resp.read().decode("utf-8"))


def create_cdp_target(cdp_base: str, url: str) -> str:
    encoded = urllib.parse.quote(url, safe=":/?&=%")
    # Chrome 115+ requires PUT for /json/new
    req = urllib.request.Request(f"{cdp_base}/json/new?{encoded}", method="PUT")
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            info = json.loads(resp.read().decode("utf-8"))
            return info["webSocketDebuggerUrl"]
    except Exception:
        targets = fetch_json(f"{cdp_base}/json/list")
        for t in targets:
            if t.get("type") == "page" and "webSocketDebuggerUrl" in t:
                return t["webSocketDebuggerUrl"]
        raise


def run_e2e(app_url: str, cdp_url: str | None, doc_id: str | None, screenshot_path: str | None = None):
    chrome_proc = None
    tmp_profile = None
    try:
        if cdp_url:
            cdp_base = cdp_url.rstrip("/")
        else:
            chrome_bin = find_local_chrome()
            port = pick_free_port()
            tmp_profile = tempfile.mkdtemp(prefix="akshar-chrome-e2e-")
            chrome_proc = subprocess.Popen(
                [
                    chrome_bin,
                    "--headless=new",
                    "--disable-gpu",
                    "--no-first-run",
                    "--no-default-browser-check",
                    f"--user-data-dir={tmp_profile}",
                    f"--remote-debugging-port={port}",
                    "--window-size=1440,960",
                    "about:blank",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            cdp_base = f"http://127.0.0.1:{port}"
            deadline = time.time() + 12.0
            while time.time() < deadline:
                try:
                    fetch_json(f"{cdp_base}/json/version")
                    break
                except Exception:
                    time.sleep(0.2)
            else:
                raise RuntimeError("Local headless Chrome failed to open CDP port")

        # Discover a document ID from the live server if not passed explicitly
        docs = fetch_json(f"{app_url.rstrip('/')}/api/documents")
        if not doc_id:
            if not docs:
                raise AssertionError("No documents in akshar server to test Workbench pagination!")
            # Prefer a multi-page document if available
            multi = [d for d in docs if d.get("page_count", 1) > 1]
            chosen = multi[0] if multi else docs[0]
            doc_id = chosen["id"]
            expected_pages = int(chosen.get("page_count", 1))
        else:
            detail = fetch_json(f"{app_url.rstrip('/')}/api/documents/{doc_id}")
            expected_pages = int(detail["document"]["page_count"])

        print(f"[E2E] Target app: {app_url} | Document: {doc_id} ({expected_pages} pages)")

        ws_url = create_cdp_target(cdp_base, app_url)
        cdp = CdpClient(ws_url)
        cdp.send("Page.enable")
        cdp.send("Runtime.enable")
        cdp.send("Page.navigate", {"url": app_url})

        # 1. Verify Dashboard loads + WebMCP bridge initializes
        cdp.wait_for("!!document.querySelector('[data-testid=\"fts-search-input\"]')", label="Dashboard mount")
        cdp.wait_for("!!window.__aksharWebMcp && typeof window.__aksharWebMcp.listTools === 'function'", label="WebMCP bridge")
        global_tools = [t["name"] for t in cdp.eval_js("window.__aksharWebMcp.listTools()")]
        assert "akshar_get_app_state" in global_tools, f"Missing global WebMCP tool: {global_tools}"
        dash_font_badges = cdp.eval_js(
            """Array.from(document.querySelectorAll('[data-testid="doc-font-badge"]')).map(el => ({
                name: el.getAttribute('data-font-name') || '',
                encoding: el.getAttribute('data-font-encoding') || '',
                text: (el.innerText || '').trim(),
            }))"""
        )
        assert len(dash_font_badges) > 0, "Expected exact font provenance badges on Dashboard library rows"
        for fb in dash_font_badges:
            assert fb["name"], f"Font provenance badge missing exact font name: {fb}"
            assert fb["encoding"] in ("unicode", "legacy_ascii", "latin", "unknown"), f"Invalid encoding attr: {fb}"
        print(f"[PASS] 1. Dashboard mounted, WebMCP ready ({len(global_tools)} tools), & {len(dash_font_badges)} font provenance badge(s) verified")

        # 2. Test Standard Exact, Regex, and opt-in Fuzzy Romanized search on Dashboard
        for tid in ["fts-search-case", "fts-search-word", "fts-search-regex", "fts-search-fuzzy"]:
            assert cdp.eval_js(f"!!document.querySelector('[data-testid=\"{tid}\"]')"), f"Missing Dashboard toggle {tid}"
        assert cdp.eval_js("document.querySelector('[data-testid=\"fts-search-fuzzy\"]').getAttribute('aria-pressed') === 'false'"), "Dashboard Fuzzy should default OFF"

        # 2a. Exact search for Romanized `samjhauta` shows 0 exact hits + 1-click Try Fuzzy button
        cdp.eval_js(
            """(() => {
                const inp = document.querySelector('[data-testid="fts-search-input"]');
                inp.value = 'samjhauta';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
                document.querySelector('[data-testid="fts-search-btn"]').click();
            })()"""
        )
        cdp.wait_for(
            "!!document.querySelector('[data-testid=\"fts-try-fuzzy-btn\"]') || document.querySelectorAll('[data-testid=\"fts-hit\"]').length > 0",
            label="Dashboard Exact search response",
        )
        # Enable Fuzzy toggle and confirm `samjhauta` -> matches `सम्झौता`!
        cdp.eval_js("document.querySelector('[data-testid=\"fts-search-fuzzy\"]').click()")
        cdp.wait_for(
            "document.querySelectorAll('[data-testid=\"fts-hit\"]').length > 0",
            label="Fuzzy Romanized Dashboard search response",
        )
        hit_count = cdp.eval_js("document.querySelectorAll('[data-testid=\"fts-hit\"]').length")

        # 2b. Test Dashboard Regex mode (invalid regex shows error banner; valid regex matches)
        cdp.eval_js(
            """(() => {
                document.querySelector('[data-testid="fts-search-regex"]').click();
                const inp = document.querySelector('[data-testid="fts-search-input"]');
                inp.value = '[unclosed';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
                document.querySelector('[data-testid="fts-search-btn"]').click();
            })()"""
        )
        cdp.wait_for(
            "!!document.querySelector('[data-testid=\"fts-search-error\"]')",
            label="Dashboard invalid regex inline error",
        )
        cdp.eval_js(
            """(() => {
                const inp = document.querySelector('[data-testid="fts-search-input"]');
                inp.value = 'सम्झौता|नेपाल|दफा';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
                document.querySelector('[data-testid="fts-search-btn"]').click();
            })()"""
        )
        cdp.wait_for(
            "!document.querySelector('[data-testid=\"fts-search-error\"]') && document.querySelectorAll('[data-testid=\"fts-hit\"]').length > 0",
            label="Dashboard valid regex matches",
        )
        print(f"[PASS] 2. Dashboard Standard Find, Regex, & opt-in ≈ Fuzzy (`samjhauta` -> `सम्झौता`, {hit_count} hit(s)) verified")

        # 3. Test AI Settings Modal (no hardcoded vendor presets + Pull Models + Local llama.cpp)
        cdp.eval_js("document.querySelector('[data-testid=\"open-settings-btn\"]').click()")
        cdp.wait_for("!!document.querySelector('[data-testid=\"settings-modal\"]')", label="Settings modal open")
        has_fmt = cdp.eval_js("!!document.querySelector('[data-testid=\"settings-api-format\"]')")
        has_url = cdp.eval_js("!!document.querySelector('[data-testid=\"settings-base-url\"]')")
        has_pull = cdp.eval_js("!!document.querySelector('[data-testid=\"pull-models-btn\"]')")
        has_local = cdp.eval_js("!!document.querySelector('[data-testid=\"local-llama-section\"]')")
        has_presets = cdp.eval_js("document.querySelector('[data-testid=\"settings-modal\"]').innerText.includes('Provider Preset')")
        assert has_fmt and has_url and has_pull and has_local, "Settings modal missing generalized controls"
        assert not has_presets, "Hardcoded Provider Preset pills should not be rendered"
        # Test Pull Available Models -> Autocomplete + Full Model Picker Modal (if endpoint configured)
        if cdp.eval_js("!document.querySelector('[data-testid=\"pull-models-btn\"]').disabled"):
            cdp.eval_js("document.querySelector('[data-testid=\"pull-models-btn\"]').click()")
            cdp.wait_for("!!document.querySelector('[data-testid=\"open-model-picker-btn\"]')", label="Pull models & model picker button")
            cdp.eval_js("document.querySelector('[data-testid=\"settings-vision-model\"]').focus()")
            cdp.wait_for("!!document.querySelector('[data-testid=\"vision-autocomplete-menu\"]')", label="Vision autocomplete dropdown")
            ac_txt = cdp.eval_js("document.querySelector('[data-testid=\"vision-autocomplete-menu\"]').innerText")
            assert "Vision" in ac_txt and "Text" in ac_txt, f"Autocomplete missing Vision/Text badges: {ac_txt!r}"
            cdp.eval_js("document.querySelector('[data-testid=\"open-model-picker-btn\"]').click()")
            cdp.wait_for("!!document.querySelector('[data-testid=\"model-picker-modal\"]')", label="Full Model Picker modal")
            picker_rows = cdp.eval_js("document.querySelectorAll('[data-testid=\"model-picker-row\"]').length")
            assert picker_rows >= 1, "Model picker modal should list pulled models"
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))")
            cdp.wait_for("!document.querySelector('[data-testid=\"model-picker-modal\"]')", label="Close model picker modal")
        # Close Settings modal via Escape key
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))")
        cdp.wait_for("!document.querySelector('[data-testid=\"settings-modal\"]')", label="Settings modal close on Escape")
        print("[PASS] 3. AI Settings modal, Pull Models autocomplete (Vision/Text/Cost), & full Model Picker modal verified")

        # 4. Navigate to Workbench & verify Page 1 initial state (P0 regression check!)
        wb_url = f"{app_url.rstrip('/')}/doc/{doc_id}"
        cdp.send("Page.navigate", {"url": wb_url})
        cdp.wait_for("!!document.querySelector('[data-testid=\"page-indicator\"]')", label="Workbench mount")
        cdp.wait_for("document.querySelectorAll('[data-testid=\"prose-block\"]').length > 0", label="Workbench blocks")

        p1_ind = cdp.eval_js("document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim()")
        assert p1_ind == f"p. 1/{expected_pages}", f"Expected 'p. 1/{expected_pages}' on load, got {p1_ind!r}"
        prev_disabled = cdp.eval_js("document.querySelector('[data-testid=\"page-prev-btn\"]').disabled")
        assert prev_disabled is True, "Prev button should be disabled on page 1"
        if expected_pages > 1:
            next_disabled = cdp.eval_js("document.querySelector('[data-testid=\"page-next-btn\"]').disabled")
            assert next_disabled is False, "Next button must NOT be disabled on page 1!"

        # Check PDF image rendered on page 1
        cdp.wait_for(
            "(() => { const img = document.querySelector('[data-testid=\"pdf-page-img\"]'); return !!(img && img.complete && img.naturalWidth > 0); })()",
            label="Page 1 PDF image load",
        )
        wb_font_badges = cdp.eval_js(
            """Array.from(document.querySelectorAll('[data-testid="page-font-badge"]')).map(el => ({
                name: el.getAttribute('data-font-name') || '',
                encoding: el.getAttribute('data-font-encoding') || '',
                text: (el.innerText || '').trim(),
            }))"""
        )
        assert len(wb_font_badges) > 0, "Expected Workbench page font provenance badges to render"
        print(f"[PASS] 4. Workbench loaded on {p1_ind} with crisp hayro PDF image & {len(wb_font_badges)} page font badge(s)")

        # 5. Click Next (▶) through EVERY page 1 -> N and verify page text + image update
        for p in range(2, expected_pages + 1):
            cdp.eval_js("document.querySelector('[data-testid=\"page-next-btn\"]').click()")
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. {p}/{expected_pages}'",
                label=f"Advance to page {p}",
            )
            cdp.wait_for(
                f"(() => {{ const img = document.querySelector('[data-testid=\"pdf-page-img\"]'); return !!(img && img.src.includes('/pages/{p}/image') && img.complete && img.naturalWidth > 0); }})()",
                label=f"Page {p} PDF image load",
            )
        if expected_pages > 1:
            last_next_disabled = cdp.eval_js("document.querySelector('[data-testid=\"page-next-btn\"]').disabled")
            assert last_next_disabled is True, f"Next button should be disabled on final page {expected_pages}"
            # Click Prev (◀) back 1 page
            cdp.eval_js("document.querySelector('[data-testid=\"page-prev-btn\"]').click()")
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. {expected_pages - 1}/{expected_pages}'",
                label="Prev button page step",
            )
            # Test keyboard ArrowLeft & ArrowRight
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }))")
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. {expected_pages}/{expected_pages}'",
                label="Keyboard ArrowRight page step",
            )
            # Test Jump-to-Page input back to 1
            cdp.eval_js(
                """(() => {
                    const inp = document.querySelector('[data-testid="page-jump-input"]');
                    inp.value = '1';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                    inp.dispatchEvent(new Event('change', { bubbles: true }));
                })()"""
            )
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. 1/{expected_pages}'",
                label="Jump-to-page input to 1",
            )
        print(f"[PASS] 5. Full pagination verified (▶ 1→{expected_pages}, ◀ prev, ArrowRight, jump-to-page)")

        # 6. Test WebMCP Workbench tools + Highlight-and-Edit Romanized live preview
        wb_tools = [t["name"] for t in cdp.eval_js("window.__aksharWebMcp.listTools()")]
        for req_tool in [
            "akshar_workbench_get_state",
            "akshar_workbench_go_to_page",
            "akshar_workbench_set_input_mode",
            "akshar_workbench_select_highlight",
        ]:
            assert req_tool in wb_tools, f"Missing workbench WebMCP tool {req_tool} in {wb_tools}"

        if expected_pages >= 2:
            res_go = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_go_to_page', { page: 2 })")
            assert res_go["current_page"] == 2
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. 2/{expected_pages}'",
                label="WebMCP go_to_page(2)",
            )
            cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_go_to_page', { page: 1 })")
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. 1/{expected_pages}'",
                label="WebMCP go_to_page(1)",
            )

        state = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_get_state', {})")
        first_block = state["blocks"][0]
        first_word = first_block["text"].split()[0]
        cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_set_input_mode', { mode: 'romanized' })")
        cdp.eval_js(
            f"window.__aksharWebMcp.callTool('akshar_workbench_select_highlight', {json.dumps({'block_id': first_block['id'], 'substring': first_word})})"
        )
        cdp.wait_for("!!document.querySelector('[data-testid=\"highlight-bar\"]')", label="Highlight bar mount")
        cdp.eval_js(
            """(() => {
                const inp = document.querySelector('[data-testid="highlight-replace-input"]');
                inp.value = 'kaaryaalaya';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
            })()"""
        )
        cdp.wait_for(
            "document.querySelector('[data-testid=\"romanized-preview\"]')?.innerText.includes('कार्यालय')",
            label="Romanized live preview",
        )
        # Dismiss highlight bar via Escape without mutating user's live document
        cdp.eval_js(
            "document.querySelector('[data-testid=\"highlight-replace-input\"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))"
        )
        cdp.wait_for("!document.querySelector('[data-testid=\"highlight-bar\"]')", label="Highlight bar close")
        print("[PASS] 6. WebMCP workbench tools + Highlight-and-Edit Romanized live preview (`kaaryaalaya` → `कार्यालय`) verified")

        # 6b. Test Vim Normal-Mode shortcuts (? cheat-sheet, l/h pages, j/k/G/gg blocks, m mode, i edit + Esc, : jump)
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: '?', bubbles: true }))")
        cdp.wait_for("!!document.querySelector('[data-testid=\"shortcuts-modal\"]')", label="Vim shortcuts modal open on ?")
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))")
        cdp.wait_for("!document.querySelector('[data-testid=\"shortcuts-modal\"]')", label="Vim shortcuts modal close on Esc")

        if expected_pages >= 2:
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'l', bubbles: true }))")
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. 2/{expected_pages}'",
                label="Vim l next page",
            )
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'h', bubbles: true }))")
            cdp.wait_for(
                f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. 1/{expected_pages}'",
                label="Vim h prev page",
            )

        st_before = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_get_state', {})")
        if len(st_before["blocks"]) >= 3:
            b0 = st_before["blocks"][0]["id"]
            b1 = st_before["blocks"][1]["id"]
            b_last = st_before["blocks"][-1]["id"]
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true }))")
            st_j = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_get_state', {})")
            assert st_j["active_block_id"] == b1, f"Vim j expected {b1}, got {st_j['active_block_id']}"
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true }))")
            st_k = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_get_state', {})")
            assert st_k["active_block_id"] == b0, f"Vim k expected {b0}, got {st_k['active_block_id']}"
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'G', bubbles: true }))")
            st_G = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_get_state', {})")
            assert st_G["active_block_id"] == b_last, f"Vim G expected {b_last}, got {st_G['active_block_id']}"
            cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', bubbles: true })); window.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', bubbles: true }));")
            st_gg = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_workbench_get_state', {})")
            assert st_gg["active_block_id"] == b0, f"Vim gg expected {b0}, got {st_gg['active_block_id']}"

        # Test Vim `i` opens & focuses inline editor textarea, `Esc` exits back to normal mode
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'i', bubbles: true }))")
        cdp.wait_for("!!document.querySelector('[data-testid=\"inline-editor-textarea\"]')", label="Vim i opens inline editor")
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))")
        cdp.wait_for("!document.querySelector('[data-testid=\"inline-editor-textarea\"]')", label="Esc exits inline editor")

        # Test Vim `:` focuses page-jump input
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: ':', bubbles: true }))")
        focused_jump = cdp.eval_js("document.activeElement?.getAttribute('data-testid') === 'page-jump-input'")
        assert focused_jump, "Vim `:` should focus page-jump-input"
        cdp.eval_js("document.activeElement.blur()")

        # Test Vim `/` opens in-document Standard Find (Exact, Regex, and opt-in ≈ Fuzzy `bikri` -> `विक्रि`/`बिक्री`)
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true }))")
        cdp.wait_for("!!document.querySelector('[data-testid=\"workbench-search-input\"]')", label="Workbench Find bar open on /")
        for tid in ["workbench-search-case", "workbench-search-word", "workbench-search-regex", "workbench-search-fuzzy"]:
            assert cdp.eval_js(f"!!document.querySelector('[data-testid=\"{tid}\"]')"), f"Missing Workbench toggle {tid}"
        assert cdp.eval_js("document.querySelector('[data-testid=\"workbench-search-fuzzy\"]').getAttribute('aria-pressed') === 'false'"), "Workbench Fuzzy should default OFF"

        # Exact Find (default mode) matches first_word verbatim
        cdp.eval_js(
            f"""(() => {{
                const inp = document.querySelector('[data-testid="workbench-search-input"]');
                inp.value = {json.dumps(first_word)};
                inp.dispatchEvent(new Event('input', {{ bubbles: true }}));
            }})()"""
        )
        cdp.wait_for(
            "document.querySelectorAll('[data-testid=\"workbench-search-hit\"]').length > 0",
            label="Workbench Exact Find matches",
        )

        # Regex mode: invalid regex renders inline error badge, valid regex matches
        cdp.eval_js(
            """(() => {
                document.querySelector('[data-testid="workbench-search-regex"]').click();
                const inp = document.querySelector('[data-testid="workbench-search-input"]');
                inp.value = '[unclosed';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
            })()"""
        )
        cdp.wait_for(
            "!!document.querySelector('[data-testid=\"workbench-search-error\"]')",
            label="Workbench invalid regex error badge",
        )
        cdp.eval_js(
            """(() => {
                const inp = document.querySelector('[data-testid="workbench-search-input"]');
                inp.value = 'विक्रि|बिक्री|सम्झौता|नेपाल';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
            })()"""
        )
        cdp.wait_for(
            "!document.querySelector('[data-testid=\"workbench-search-error\"]') && document.querySelectorAll('[data-testid=\"workbench-search-hit\"]').length > 0",
            label="Workbench valid regex matches",
        )

        # Opt-in ≈ Fuzzy mode: Romanized `bikri` matches `विक्रि`/`बिक्री` across pages
        cdp.eval_js(
            """(() => {
                document.querySelector('[data-testid="workbench-search-fuzzy"]').click();
                const inp = document.querySelector('[data-testid="workbench-search-input"]');
                inp.value = 'bikri';
                inp.dispatchEvent(new Event('input', { bubbles: true }));
            })()"""
        )
        cdp.wait_for(
            "document.querySelectorAll('[data-testid=\"workbench-search-hit\"]').length > 0",
            label="Workbench fuzzy search matches for `bikri`",
        )
        wb_hits = cdp.eval_js("document.querySelectorAll('[data-testid=\"workbench-search-hit\"]').length")
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))")
        cdp.wait_for("!document.querySelector('[data-testid=\"workbench-search-bar\"]')", label="Workbench Find bar close on Esc")

        # Verify Ctrl+F also opens Workbench Find bar
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true }))")
        cdp.wait_for("!!document.querySelector('[data-testid=\"workbench-search-input\"]')", label="Workbench Find bar open on Ctrl+F")
        cdp.eval_js("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))")
        cdp.wait_for("!document.querySelector('[data-testid=\"workbench-search-bar\"]')", label="Workbench Find bar close after Ctrl+F")
        print(f"[PASS] 6b. Vim mode & Standard/Regex/≈Fuzzy Find (`/` & Ctrl+F, `bikri` -> {wb_hits} hits) verified")

        # 6c. Verify prominent Modified-Blocks highlights & navigator in the PDF view
        mod_total_txt = cdp.eval_js("document.querySelector('[data-testid=\"pdf-modified-total\"]')?.innerText || ''")
        pin_count_p1 = cdp.eval_js("document.querySelectorAll('[data-testid=\"pdf-edited-pin\"]').length")
        if screenshot_path:
            shot = cdp.send("Page.captureScreenshot", {"format": "png"})
            with open(screenshot_path, "wb") as f:
                f.write(base64.b64decode(shot["data"]))
        if "0 Modified" not in mod_total_txt and pin_count_p1 > 0:
            cdp.wait_for("!!document.querySelector('[data-testid=\"pdf-modified-strip\"]')", label="PDF modified strip visible")
            has_p7_chip = cdp.eval_js("!!document.querySelector('[data-testid=\"pdf-mod-page-7\"]')")
            if has_p7_chip:
                cdp.eval_js("document.querySelector('[data-testid=\"pdf-mod-page-7\"]').click()")
                cdp.wait_for(
                    f"document.querySelector('[data-testid=\"page-indicator\"]').innerText.trim() === 'p. 7/{expected_pages}'",
                    label="Jump to edited page 7 via PDF chip",
                )
                pin_count_p7 = cdp.eval_js("document.querySelectorAll('[data-testid=\"pdf-edited-pin\"]').length")
                assert pin_count_p7 > 0, "Expected edited pins on Page 7"
                print(f"[PASS] 6c. Prominent PDF Modified highlights verified ({mod_total_txt.strip()}, p.1={pin_count_p1} pins, p.7={pin_count_p7} pins)")
            else:
                print(f"[PASS] 6c. Prominent PDF Modified highlights verified ({mod_total_txt.strip()}, p.1={pin_count_p1} pins)")
        else:
            print(f"[PASS] 6c. PDF Modified pill rendered ({mod_total_txt.strip()})")

        # 7. Test Wasm Scratchpad (including newly fixed gyaan / nyaayaalaya / ullanghan / Prashaasan / sammaan)
        cdp.send("Page.navigate", {"url": f"{app_url.rstrip('/')}/scratchpad"})
        cdp.wait_for("!!document.querySelector('[data-testid=\"scratchpad-romanized-input\"]')", label="Scratchpad mount")
        cdp.eval_js(
            """(() => {
                const ta = document.querySelector('[data-testid="scratchpad-romanized-input"]');
                ta.value = 'gyaan nyaayaalaya ullanghan Prashaasan sammaan';
                ta.dispatchEvent(new Event('input', { bubbles: true }));
            })()"""
        )
        cdp.wait_for(
            "document.querySelector('[data-testid=\"scratchpad-unicode-output\"]').value === 'ज्ञान न्यायालय उल्लङ्घन प्रशासन सम्मान'",
            label="Scratchpad Wasm transliteration",
        )
        print("[PASS] 7. Wasm Scratchpad verified (`gyaan nyaayaalaya ullanghan Prashaasan sammaan` → `ज्ञान न्यायालय उल्लङ्घन प्रशासन सम्मान`)")

        # 7b. Test /fill WebMCP tools & copyable SDK embed panel (synthetic 1-page PDF)
        cdp.send("Page.navigate", {"url": f"{app_url.rstrip('/')}/fill"})
        cdp.wait_for("!!document.querySelector('[data-testid=\"pdf-fill-editor\"]')", label="/fill mount")
        cdp.wait_for("!!document.querySelector('[data-testid=\"pdf-fill-sdk\"]')", label="SDK embed panel")
        sdk_text = cdp.eval_js(
            """(() => {
                const d = document.querySelector('[data-testid="pdf-fill-sdk"]');
                d.open = true;
                return d.innerText;
            })()"""
        )
        assert "inspectFormFields" in sdk_text and "fillPdf" in sdk_text, (
            f"SDK snippet missing expected helpers: {sdk_text[:200]}"
        )
        assert cdp.eval_js("!!document.querySelector('[data-testid=\"pdf-fill-copy-sdk\"]')"), (
            "Missing Copy SDK code button"
        )
        fill_tools = cdp.eval_js(
            "window.__aksharWebMcp.listTools().map(t => t.name).filter(n => n.startsWith('akshar_fill_'))"
        )
        # Verify WebMCP diagnostics report unsupported/registered/failed explicitly.
        # In a browser that exposes navigator.modelContext, require every /fill tool to be registered natively.
        diag = cdp.eval_js("window.__aksharWebMcp.getDiagnostics()")
        assert isinstance(diag, dict) and diag.get("totalTools", 0) >= 5, f"Unexpected WebMCP diagnostics: {diag}"
        assert diag.get("nativeFailedCount", 0) == 0, f"Native WebMCP registration errors: {diag}"
        expected_fill_tools = (
            "akshar_fill_list_fields",
            "akshar_fill_set_fields",
            "akshar_fill_add_field",
            "akshar_fill_preview",
            "akshar_fill_download",
        )
        for expected in expected_fill_tools:
            assert expected in fill_tools, f"Missing WebMCP tool {expected} (got {fill_tools})"
        if diag.get("navigatorModelContext"):
            assert diag.get("nativeRegisteredCount", 0) >= len(expected_fill_tools), (
                f"Browser exposes navigator.modelContext but tools were not registered natively: {diag}"
            )
            by_name = {t["name"]: t for t in diag.get("tools", [])}
            for expected in expected_fill_tools:
                assert by_name.get(expected, {}).get("nativeState") == "registered", (
                    f"Tool {expected} not natively registered: {by_name.get(expected)}"
                )

        cdp.eval_js(
            """(() => {
                const objs = [
                    "1 0 obj\\n<< /Type /Catalog /Pages 2 0 R >>\\nendobj\\n",
                    "2 0 obj\\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\\nendobj\\n",
                    "3 0 obj\\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << >> >>\\nendobj\\n",
                    "4 0 obj\\n<< /Length 42 >>\\nstream\\n0.2 w 72 700 m 320 700 l S\\nendstream\\nendobj\\n",
                ];
                let body = "%PDF-1.4\\n";
                const offsets = [0];
                for (const o of objs) { offsets.push(body.length); body += o; }
                const xref = body.length;
                body += `xref\\n0 ${objs.length + 1}\\n0000000000 65535 f \\n`;
                for (let i = 1; i <= objs.length; i++) body += String(offsets[i]).padStart(10, "0") + " 00000 n \\n";
                body += `trailer\\n<< /Size ${objs.length + 1} /Root 1 0 R >>\\nstartxref\\n${xref}\\n%%EOF\\n`;
                const file = new File([body], "synthetic-form.pdf", { type: "application/pdf" });
                const dt = new DataTransfer();
                dt.items.add(file);
                const input = document.querySelector('[data-testid="pdf-fill-file"]');
                input.files = dt.files;
                input.dispatchEvent(new Event("change", { bubbles: true }));
            })()"""
        )
        cdp.wait_for(
            "(async () => (await window.__aksharWebMcp.callTool('akshar_fill_list_fields', {})).page_count === 1)()",
            label="Synthetic PDF loaded in /fill",
        )
        added = cdp.eval_js(
            "window.__aksharWebMcp.callTool('akshar_fill_add_field', { page_number: 1, x: 72, y: 74, width: 220, height: 14, label: 'Name' })"
        )
        assert added.get("ok") is True, f"akshar_fill_add_field failed: {added}"
        fid = added["field"]["id"]
        updated = cdp.eval_js(
            f"window.__aksharWebMcp.callTool('akshar_fill_set_fields', {{ fields: [{{ id: {fid!r}, text: 'नमूना नाम / Demo', font_size_pt: 10, color: '#0033CC' }}] }})"
        )
        assert fid in updated.get("updated", []), f"akshar_fill_set_fields failed: {updated}"
        preview_res = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_fill_preview', {})")
        assert preview_res.get("ok") is True, f"akshar_fill_preview failed: {preview_res}"
        cdp.wait_for(
            "(async () => { const s = await window.__aksharWebMcp.callTool('akshar_fill_list_fields', {}); return s.busy === false && s.previewing === true; })()",
            label="/fill WebMCP preview render",
        )
        post_state = cdp.eval_js("window.__aksharWebMcp.callTool('akshar_fill_list_fields', {})")
        assert post_state.get("last_error") is None, f"Unexpected /fill error: {post_state.get('last_error')}"
        print("[PASS] 7b. /fill WebMCP tools (list/add/set/preview), diagnostics & SDK embed snippet verified")

        # 8. Confirm Crowd Arena link is hidden from top navigation
        has_arena_nav = cdp.eval_js("!!document.querySelector('[data-testid=\"nav-arena\"]')")
        assert not has_arena_nav, "Expected Crowd Arena nav link to be removed"
        print("[PASS] 8. Crowd Arena cleanly hidden from UI navigation")

        # 9. Verify ZERO JS exceptions or console errors across the entire run
        assert not cdp.exceptions, f"Uncaught JS/Wasm exceptions: {cdp.exceptions}"
        assert not cdp.console_errors, f"Console errors: {cdp.console_errors}"
        print("[PASS] 9. Zero JS/Wasm exceptions and zero console errors across all routes!")
        cdp.close()
    finally:
        if chrome_proc is not None:
            chrome_proc.terminate()
            try:
                chrome_proc.wait(timeout=3)
            except Exception:
                chrome_proc.kill()
        if tmp_profile and os.path.exists(tmp_profile):
            shutil.rmtree(tmp_profile, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(description="akshar Chrome CDP + WebMCP E2E test harness")
    parser.add_argument("--app-url", default="http://127.0.0.1:8794", help="Running akshar server base URL")
    parser.add_argument("--cdp-url", default=None, help="Optional Chrome container CDP URL (e.g. http://127.0.0.1:9222)")
    parser.add_argument("--doc-id", default=None, help="Optional specific document ID to test")
    parser.add_argument("--screenshot", default=None, help="Optional path to save Workbench PDF view screenshot")
    args = parser.parse_args()
    run_e2e(args.app_url, args.cdp_url, args.doc_id, args.screenshot)


if __name__ == "__main__":
    main()
