#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""
Automated WCAG 2.1 Level AA Chrome CDP Accessibility Auditor for `akshar`.
Zero external Python or Node.js dependencies (pure Python 3 stdlib).

Supports:
  1. --static-dir target/static-dist (auto-serves the static Wasm SPA locally)
  2. --app-url http://127.0.0.1:8794 (audits a running akshar server or dev URL)
  3. --summary-out <path> (writes a structured Markdown report, e.g. $GITHUB_STEP_SUMMARY)

Audits 6 core application states at 1280x900:
  1. Library Dashboard (/)
  2. AI Settings Modal
  3. Keyboard Shortcuts Modal
  4. Wasm Scratchpad (/scratchpad)
  5. Split-Pane Workbench (/doc/:id, via synthetic Nepal Rajpatra PDF)
  6. Report Rendering Issue Modal
"""

from __future__ import annotations

import argparse
import base64
import functools
import http.server
import json
import mimetypes
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path


class CdpClient:
    """Minimal RFC 6455 WebSocket Chrome DevTools Protocol client."""

    def __init__(self, ws_url: str, timeout: float = 25.0):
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
        msg: dict = {"id": req_id, "method": method}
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
                args = [
                    a.get("value") or a.get("description") or ""
                    for a in params.get("args", [])
                ]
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

    def wait_for(self, js_predicate: str, timeout: float = 15.0, label: str = "condition"):
        deadline = time.time() + timeout
        last_val = None
        while time.time() < deadline:
            last_val = self.eval_js(js_predicate)
            if last_val:
                return last_val
            time.sleep(0.15)
        raise AssertionError(f"Timed out waiting for {label} (last={last_val!r})")

    def press_key(self, key: str, code: str, key_code: int, shift: bool = False):
        modifiers = 8 if shift else 0
        self.send(
            "Input.dispatchKeyEvent",
            {
                "type": "rawKeyDown",
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": key_code,
                "nativeVirtualKeyCode": key_code,
                "modifiers": modifiers,
            },
        )
        self.send(
            "Input.dispatchKeyEvent",
            {
                "type": "keyUp",
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": key_code,
                "nativeVirtualKeyCode": key_code,
                "modifiers": modifiers,
            },
        )
        time.sleep(0.06)

    def press_tab(self, shift: bool = False):
        self.press_key("Tab", "Tab", 9, shift=shift)

    def press_escape(self):
        self.press_key("Escape", "Escape", 27, shift=False)


class SpaHttpHandler(http.server.SimpleHTTPRequestHandler):
    """Static HTTP handler with Wasm MIME types and client-side SPA route fallback."""

    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "application/javascript; charset=utf-8",
        ".mjs": "application/javascript; charset=utf-8",
        ".css": "text/css; charset=utf-8",
        ".svg": "image/svg+xml",
        ".ttf": "font/ttf",
        ".woff2": "font/woff2",
        ".json": "application/json",
    }

    def log_message(self, format: str, *args):
        return

    def do_GET(self):
        parsed = urllib.parse.urlsplit(self.path)
        rel = parsed.path.lstrip("/")
        target = Path(self.directory) / rel
        if rel and not target.exists() and "." not in Path(rel).name:
            self.path = "/index.html"
        try:
            super().do_GET()
        except (BrokenPipeError, ConnectionResetError):
            pass


def start_static_server(static_dir: Path) -> tuple[http.server.ThreadingHTTPServer, str]:
    if not (static_dir / "index.html").exists():
        raise FileNotFoundError(
            f"Static bundle not found at {static_dir} (missing index.html). "
            "Build first with `cargo xtask build-static --public-url /`."
        )
    mimetypes.add_type("application/wasm", ".wasm")
    handler = functools.partial(SpaHttpHandler, directory=str(static_dir))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, f"http://127.0.0.1:{port}"


def find_local_chrome() -> str:
    candidates = [
        os.environ.get("CHROME_BIN"),
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        shutil.which("google-chrome"),
        shutil.which("google-chrome-stable"),
        shutil.which("chromium"),
        shutil.which("chromium-browser"),
    ]
    for c in candidates:
        if c and os.path.exists(c):
            return c
    raise RuntimeError("No Chrome/Chromium binary found and no --cdp-url provided.")


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def fetch_json(url: str):
    req = urllib.request.Request(url, method="GET")
    with urllib.request.urlopen(req, timeout=10) as resp:
        return json.loads(resp.read().decode("utf-8"))


def create_cdp_target(cdp_base: str, url: str) -> tuple[str, str | None]:
    encoded = urllib.parse.quote(url, safe=":/?&=%")
    req = urllib.request.Request(f"{cdp_base}/json/new?{encoded}", method="PUT")
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            info = json.loads(resp.read().decode("utf-8"))
            return info["webSocketDebuggerUrl"], info.get("id")
    except Exception:
        targets = fetch_json(f"{cdp_base}/json/list")
        for t in targets:
            if t.get("type") == "page" and "webSocketDebuggerUrl" in t:
                return t["webSocketDebuggerUrl"], t.get("id")
        raise


def close_cdp_target(cdp_base: str, target_id: str | None):
    if not target_id:
        return
    try:
        req = urllib.request.Request(f"{cdp_base}/json/close/{target_id}", method="GET")
        with urllib.request.urlopen(req, timeout=5):
            pass
    except Exception:
        pass


def generate_synthetic_rajpatra_pdf(cdp_base: str, out_path: Path) -> Path:
    """Generate a synthetic public-domain Nepal Rajpatra PDF using Chrome printToPDF."""
    html = """<!DOCTYPE html>
<html lang="ne">
<head>
<meta charset="utf-8" />
<style>
  body { font-family: sans-serif; margin: 48px; color: #111; line-height: 1.6; }
  h1 { text-align: center; font-size: 20pt; margin-bottom: 6px; }
  h2 { text-align: center; font-size: 13pt; font-weight: 600; margin-top: 0; }
  p { font-size: 11.5pt; margin: 12px 0; }
</style>
</head>
<body>
  <h1>Nepal Rajpatra — Synthetic Public-Domain Notice</h1>
  <h2>Part 3 · Vol. 74 · Kathmandu · 2081/04/15 BS</h2>
  <p>Ministry of Law, Justice and Parliamentary Affairs hereby publishes this synthetic sample gazette notice for automated accessibility verification.</p>
  <p>Section 1: Short Title and Commencement — This synthetic notice applies to automated WCAG 2.1 AA testing of the akshar split-pane workbench.</p>
  <p>Section 2: Reference Date — Effective from 2081/04/15 BS (2024-07-30 AD) across all public archival test fixtures.</p>
</body>
</html>"""
    data_url = "data:text/html;charset=utf-8," + urllib.parse.quote(html)
    ws_url, target_id = create_cdp_target(cdp_base, "about:blank")
    cdp = CdpClient(ws_url)
    try:
        cdp.send("Page.enable")
        cdp.send("Runtime.enable")
        cdp.send("Page.navigate", {"url": data_url})
        cdp.wait_for("document.readyState === 'complete' && document.body.innerText.includes('Nepal Rajpatra')", label="Synthetic Rajpatra HTML load")
        pdf_res = cdp.send(
            "Page.printToPDF",
            {
                "printBackground": True,
                "preferCSSPageSize": False,
                "paperWidth": 8.27,
                "paperHeight": 11.69,
            },
        )
        out_path.write_bytes(base64.b64decode(pdf_res["data"]))
        return out_path
    finally:
        cdp.close()
        close_cdp_target(cdp_base, target_id)


# Embedded browser-side WCAG 2.1 AA audit script (pure JS, zero external libs)
AUDIT_JS = r"""
((rootSelector, isModal) => {
  const root = rootSelector ? document.querySelector(rootSelector) : document.body;
  if (!root) {
    return { error: `Root not found: ${rootSelector}` };
  }

  const violations = {
    landmarks: [],
    names: [],
    contrast: [],
  };

  function cssPath(el) {
    if (!el || el.nodeType !== 1) return String(el);
    const tid = el.getAttribute && el.getAttribute("data-testid");
    if (tid) return `${el.tagName.toLowerCase()}[data-testid="${tid}"]`;
    if (el.id) return `${el.tagName.toLowerCase()}#${el.id}`;
    const cls = (typeof el.className === "string" ? el.className : "").trim().split(/\s+/).filter(Boolean).slice(0, 2).join(".");
    return cls ? `${el.tagName.toLowerCase()}.${cls}` : el.tagName.toLowerCase();
  }

  function isHiddenOrClipped(el) {
    let cur = el;
    while (cur && cur.nodeType === 1) {
      const st = getComputedStyle(cur);
      if (st.display === "none" || st.visibility === "hidden" || parseFloat(st.opacity) === 0) {
        return true;
      }
      if (cur.hasAttribute("hidden")) return true;
      cur = cur.parentElement;
    }
    const r = el.getBoundingClientRect();
    if (r.width === 0 || r.height === 0) return true;
    // Skip visually-hidden sr-only nodes and offscreen unfocused skip link
    const st = getComputedStyle(el);
    if (r.width <= 1 && r.height <= 1 && st.overflow === "hidden") return true;
    if (r.bottom <= 0 || r.right <= 0) return true;
    return false;
  }

  function isAriaHidden(el) {
    let cur = el;
    while (cur && cur.nodeType === 1) {
      if (cur.getAttribute("aria-hidden") === "true") return true;
      cur = cur.parentElement;
    }
    return false;
  }

  function visibleText(el) {
    let acc = "";
    for (const node of el.childNodes) {
      if (node.nodeType === Node.TEXT_NODE) {
        acc += node.textContent || "";
      } else if (node.nodeType === Node.ELEMENT_NODE) {
        if (node.getAttribute("aria-hidden") === "true") continue;
        const st = getComputedStyle(node);
        if (st.display === "none" || st.visibility === "hidden") continue;
        if (node.tagName === "IMG") {
          acc += " " + (node.getAttribute("alt") || "");
        } else {
          acc += " " + visibleText(node);
        }
      }
    }
    return acc.replace(/\s+/g, " ").trim();
  }

  function getAccessibleName(el) {
    const labelledBy = el.getAttribute("aria-labelledby");
    if (labelledBy) {
      const txt = labelledBy.trim().split(/\s+/)
        .map(id => document.getElementById(id))
        .filter(Boolean)
        .map(n => (n.textContent || "").trim())
        .join(" ")
        .trim();
      if (txt) return { name: txt, explicit: true };
    }
    const ariaLabel = (el.getAttribute("aria-label") || "").trim();
    if (ariaLabel) return { name: ariaLabel, explicit: true };

    const tag = el.tagName.toUpperCase();
    if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") {
      if (el.id) {
        const lbl = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
        if (lbl) {
          const t = (lbl.textContent || "").trim();
          if (t) return { name: t, explicit: true };
        }
      }
      const parentLbl = el.closest("label");
      if (parentLbl) {
        const clone = parentLbl.cloneNode(true);
        clone.querySelectorAll("input, select, textarea").forEach(n => n.remove());
        const t = (clone.textContent || "").replace(/\s+/g, " ").trim();
        if (t) return { name: t, explicit: true };
      }
      return { name: "", explicit: false };
    }

    const txt = visibleText(el);
    return { name: txt, explicit: false };
  }

  // 1. Document & Landmarks & Headings
  if (!isModal) {
    const htmlLang = (document.documentElement.getAttribute("lang") || "").trim();
    if (!htmlLang) violations.landmarks.push("Missing non-empty <html lang> attribute");
    if (!(document.title || "").trim()) violations.landmarks.push("Missing non-empty <title>");
    if (!document.querySelector("header")) violations.landmarks.push("Missing <header> landmark");
    const nav = document.querySelector("nav");
    if (!nav) {
      violations.landmarks.push("Missing <nav> landmark");
    } else if (!(nav.getAttribute("aria-label") || nav.getAttribute("aria-labelledby"))) {
      violations.landmarks.push("<nav> missing aria-label or aria-labelledby");
    }
    const main = document.querySelector("main#main-content");
    if (!main) violations.landmarks.push("Missing <main id=\"main-content\"> landmark");
    const skip = document.querySelector('a[href="#main-content"]');
    if (!skip || !(skip.textContent || "").trim()) {
      violations.landmarks.push("Missing skip-to-main-content link (a[href=\"#main-content\"])");
    }

    // Heading hierarchy across document (excluding aria-hidden / display:none)
    const headings = Array.from(document.querySelectorAll("h1, h2, h3, h4, h5, h6")).filter(h => {
      if (isAriaHidden(h)) return false;
      let cur = h;
      while (cur && cur.nodeType === 1) {
        const st = getComputedStyle(cur);
        if (st.display === "none" || st.visibility === "hidden") return false;
        cur = cur.parentElement;
      }
      return true;
    });
    const h1Count = headings.filter(h => h.tagName === "H1").length;
    if (h1Count !== 1) {
      violations.landmarks.push(`Expected exactly 1 <h1> per view, found ${h1Count}`);
    }
    let prevLevel = 0;
    for (const h of headings) {
      const level = parseInt(h.tagName.slice(1), 10);
      if (prevLevel > 0 && level > prevLevel + 1) {
        violations.landmarks.push(`Skipped heading level: h${prevLevel} -> h${level} (${(h.textContent || "").trim().slice(0, 40)})`);
      }
      prevLevel = level;
    }
  } else {
    // Modal dialog semantics
    if (root.getAttribute("role") !== "dialog") {
      violations.landmarks.push(`Modal ${cssPath(root)} missing role="dialog"`);
    }
    if (root.getAttribute("aria-modal") !== "true") {
      violations.landmarks.push(`Modal ${cssPath(root)} missing aria-modal="true"`);
    }
    const labelledBy = (root.getAttribute("aria-labelledby") || "").trim();
    const titleEl = labelledBy ? document.getElementById(labelledBy) : null;
    if (!titleEl || !(titleEl.textContent || "").trim()) {
      violations.landmarks.push(`Modal ${cssPath(root)} missing valid aria-labelledby heading`);
    }
    // Heading levels inside modal (h2 -> h3, no skips)
    const headings = Array.from(root.querySelectorAll("h1, h2, h3, h4, h5, h6")).filter(h => !isAriaHidden(h));
    let prevLevel = 0;
    for (const h of headings) {
      const level = parseInt(h.tagName.slice(1), 10);
      if (prevLevel > 0 && level > prevLevel + 1) {
        violations.landmarks.push(`Skipped modal heading level: h${prevLevel} -> h${level}`);
      }
      prevLevel = level;
    }
  }

  // 2. Accessible Names, Form Labels, Images
  const interactiveSel = 'button, a[href], [role="button"]';
  const wordRe = /[A-Za-z0-9\u0900-\u097F]/;
  for (const el of root.querySelectorAll(interactiveSel)) {
    if (isAriaHidden(el)) continue;
    // Skip elements hidden by display/visibility/0-size (except skip-link checked above)
    if (el.classList.contains("skip-link")) continue;
    const r = el.getBoundingClientRect();
    let hidden = false;
    let cur = el;
    while (cur && cur.nodeType === 1) {
      const st = getComputedStyle(cur);
      if (st.display === "none" || st.visibility === "hidden") { hidden = true; break; }
      cur = cur.parentElement;
    }
    if (hidden || (r.width === 0 && r.height === 0)) continue;

    const { name } = getAccessibleName(el);
    if (!name || !wordRe.test(name)) {
      violations.names.push(`Interactive element ${cssPath(el)} has missing/symbol-only accessible name (${JSON.stringify(name)})`);
    }
    if (el.getAttribute("role") === "button" && el.tagName !== "BUTTON") {
      const ti = el.getAttribute("tabindex");
      if (ti === null || parseInt(ti, 10) < 0) {
        violations.names.push(`role="button" element ${cssPath(el)} is not keyboard-focusable (missing tabindex="0")`);
      }
    }
  }

  for (const el of root.querySelectorAll('input:not([type="hidden"]), select, textarea')) {
    if (isAriaHidden(el)) continue;
    let hidden = false;
    let cur = el;
    while (cur && cur.nodeType === 1) {
      const st = getComputedStyle(cur);
      if (st.display === "none" || st.visibility === "hidden") { hidden = true; break; }
      cur = cur.parentElement;
    }
    if (hidden) continue;
    const { name } = getAccessibleName(el);
    if (!name) {
      violations.names.push(`Form control ${cssPath(el)} missing <label> or aria-label`);
    }
  }

  for (const img of root.querySelectorAll("img")) {
    if (isAriaHidden(img)) continue;
    const role = img.getAttribute("role");
    if (role === "presentation" || role === "none") continue;
    if (isHiddenOrClipped(img)) continue;
    const alt = (img.getAttribute("alt") || "").trim();
    if (!alt) {
      violations.names.push(`Image ${cssPath(img)} missing non-empty alt text`);
    }
  }

  // 3. Exact WCAG 2.1 AA Color Contrast
  function parseRgba(str) {
    if (!str) return null;
    const m = str.match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)/i);
    if (m) {
      return [parseFloat(m[1]), parseFloat(m[2]), parseFloat(m[3]), m[4] === undefined ? 1.0 : parseFloat(m[4])];
    }
    return null;
  }

  function parseGradientColors(bgImage) {
    if (!bgImage || bgImage === "none" || !bgImage.includes("gradient")) return [];
    const matches = bgImage.match(/rgba?\([^)]+\)/gi) || [];
    return matches.map(parseRgba).filter(Boolean);
  }

  function composite(fg, bg) {
    const a = fg[3];
    return [
      fg[0] * a + bg[0] * (1 - a),
      fg[1] * a + bg[1] * (1 - a),
      fg[2] * a + bg[2] * (1 - a),
      1.0,
    ];
  }

  function relLum(rgb) {
    const lin = c => {
      const s = c / 255.0;
      return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    };
    return 0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2]);
  }

  function contrastRatio(fg, bg) {
    const l1 = relLum(fg);
    const l2 = relLum(bg);
    const hi = Math.max(l1, l2);
    const lo = Math.min(l1, l2);
    return (hi + 0.05) / (lo + 0.05);
  }

  function resolveEffectiveBackgrounds(el) {
    const layers = [];
    let cur = el;
    while (cur && cur.nodeType === 1) {
      const st = getComputedStyle(cur);
      const gradColors = parseGradientColors(st.backgroundImage);
      const bg = parseRgba(st.backgroundColor);
      if (gradColors.length > 0) {
        layers.push({ kind: "gradient", colors: gradColors });
      } else if (bg && bg[3] > 0) {
        layers.push({ kind: "solid", color: bg });
      }
      cur = cur.parentElement;
    }
    // Composite from root (white base) down to element
    let bases = [[255, 255, 255, 1.0]];
    for (let i = layers.length - 1; i >= 0; i--) {
      const layer = layers[i];
      if (layer.kind === "solid") {
        bases = bases.map(b => composite(layer.color, b));
      } else {
        const next = [];
        for (const b of bases) {
          for (const gc of layer.colors) {
            next.push(composite(gc, b));
          }
        }
        bases = next.slice(0, 6);
      }
    }
    return bases;
  }

  function effectiveOpacity(el) {
    let op = 1.0;
    let cur = el;
    while (cur && cur.nodeType === 1) {
      op *= parseFloat(getComputedStyle(cur).opacity || "1");
      cur = cur.parentElement;
    }
    return op;
  }

  let checkedTextNodes = 0;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const visitedEls = new Set();
  while (walker.nextNode()) {
    const tn = walker.currentNode;
    const raw = (tn.textContent || "").trim();
    if (!raw) continue;
    const el = tn.parentElement;
    if (!el || visitedEls.has(el)) continue;
    visitedEls.add(el);
    if (isAriaHidden(el)) continue;
    if (isHiddenOrClipped(el)) continue;
    // WCAG 1.4.3 explicitly exempts disabled/inactive UI components
    if (el.closest(':disabled, [aria-disabled="true"]')) continue;
    // Skip elements inside modal-backdrop outside the modal when a modal is open
    if (!isModal && el.closest(".modal-backdrop")) continue;

    const st = getComputedStyle(el);
    const fgRaw = parseRgba(st.color);
    if (!fgRaw) continue;
    const op = effectiveOpacity(el);
    if (op <= 0.01) continue;

    const bgs = resolveEffectiveBackgrounds(el);
    const fgEffective = [fgRaw[0], fgRaw[1], fgRaw[2], fgRaw[3] * op];

    const fontSizePx = parseFloat(st.fontSize) || 16.0;
    const fontWeight = parseInt(st.fontWeight, 10) || (st.fontWeight === "bold" ? 700 : 400);
    const isLarge = fontSizePx >= 24.0 || (fontSizePx >= 18.66 && fontWeight >= 700);
    const minRatio = isLarge ? 3.0 : 4.5;

    let worst = Infinity;
    let worstBg = bgs[0];
    for (const bg of bgs) {
      const compFg = composite(fgEffective, bg);
      const ratio = contrastRatio(compFg, bg);
      if (ratio < worst) {
        worst = ratio;
        worstBg = bg;
      }
    }
    checkedTextNodes++;
    if (worst + 0.01 < minRatio) {
      violations.contrast.push(
        `${cssPath(el)} text=${JSON.stringify(raw.slice(0, 36))} ratio=${worst.toFixed(2)}:1 (min ${minRatio}:1, ${fontSizePx.toFixed(1)}px w${fontWeight}, fg=${st.color}, bg=rgb(${worstBg.slice(0,3).map(Math.round).join(",")}))`
      );
    }
  }

  return {
    violations,
    stats: {
      checkedTextNodes,
    },
  };
})
"""


FOCUS_INSPECT_JS = r"""
(() => {
  const el = document.activeElement;
  if (!el || el === document.body || el === document.documentElement) {
    return { tag: el ? el.tagName : null, isBody: true, visibleFocus: false };
  }
  const st = getComputedStyle(el);
  const outlineWidth = parseFloat(st.outlineWidth) || 0;
  const hasOutline = st.outlineStyle !== "none" && outlineWidth >= 2.0;
  const hasShadow = st.boxShadow && st.boxShadow !== "none";
  const tid = el.getAttribute("data-testid") || "";
  const href = el.getAttribute("href") || "";
  return {
    tag: el.tagName,
    id: el.id || "",
    testid: tid,
    href,
    role: el.getAttribute("role") || "",
    isBody: false,
    outlineStyle: st.outlineStyle,
    outlineWidth,
    outlineColor: st.outlineColor,
    boxShadow: st.boxShadow,
    visibleFocus: hasOutline || hasShadow,
    inDialog: !!el.closest('[role="dialog"]'),
    key: `${el.tagName}#${el.id}[data-testid=${tid}][href=${href}]:${(el.textContent || "").trim().slice(0, 20)}`,
  };
})()
"""


@dataclass
class StateResult:
    name: str
    landmarks_violations: list[str] = field(default_factory=list)
    names_violations: list[str] = field(default_factory=list)
    keyboard_violations: list[str] = field(default_factory=list)
    contrast_violations: list[str] = field(default_factory=list)
    checked_text_nodes: int = 0
    tabbed_elements: int = 0

    @property
    def total_violations(self) -> int:
        return (
            len(self.landmarks_violations)
            + len(self.names_violations)
            + len(self.keyboard_violations)
            + len(self.contrast_violations)
        )


def audit_page_state(
    cdp: CdpClient,
    state_name: str,
    tab_steps: int = 8,
    check_skip_link: bool = True,
) -> StateResult:
    res = StateResult(name=state_name)
    raw = cdp.eval_js(f"({AUDIT_JS})(null, false)")
    if "error" in raw:
        res.landmarks_violations.append(raw["error"])
        return res

    res.landmarks_violations.extend(raw["violations"]["landmarks"])
    res.names_violations.extend(raw["violations"]["names"])
    res.contrast_violations.extend(raw["violations"]["contrast"])
    res.checked_text_nodes = int(raw["stats"]["checkedTextNodes"])

    # Reset focus to document.body and test real CDP Tab navigation & :focus-visible
    cdp.eval_js(
        """(() => {
            if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
            window.scrollTo(0, 0);
        })()"""
    )
    time.sleep(0.05)

    seen_keys: set[str] = set()
    for step in range(tab_steps):
        cdp.press_tab(shift=False)
        info = cdp.eval_js(FOCUS_INSPECT_JS)
        if step == 0 and check_skip_link:
            if info.get("testid") != "skip-link" and info.get("href") != "#main-content":
                res.keyboard_violations.append(
                    f"First Tab did not focus skip-to-main-content link (focused: {info})"
                )
        if info.get("isBody"):
            res.keyboard_violations.append(f"Tab step {step + 1} lost focus to body")
            continue
        seen_keys.add(info["key"])
        if not info.get("visibleFocus"):
            res.keyboard_violations.append(
                f"Focused element at Tab step {step + 1} lacks visible :focus-visible ring "
                f"(outline={info.get('outlineStyle')} {info.get('outlineWidth')}px, "
                f"boxShadow={info.get('boxShadow')}, el={info.get('key')})"
            )

    res.tabbed_elements = len(seen_keys)
    if len(seen_keys) < min(3, tab_steps):
        res.keyboard_violations.append(
            f"Keyboard focus appears trapped or stalled: only {len(seen_keys)} distinct elements across {tab_steps} Tab presses"
        )
    return res


def audit_modal_state(
    cdp: CdpClient,
    state_name: str,
    modal_selector: str,
    tab_steps: int = 6,
) -> StateResult:
    res = StateResult(name=state_name)
    raw = cdp.eval_js(f"({AUDIT_JS})({json.dumps(modal_selector)}, true)")
    if "error" in raw:
        res.landmarks_violations.append(raw["error"])
        return res

    res.landmarks_violations.extend(raw["violations"]["landmarks"])
    res.names_violations.extend(raw["violations"]["names"])
    res.contrast_violations.extend(raw["violations"]["contrast"])
    res.checked_text_nodes = int(raw["stats"]["checkedTextNodes"])

    # Verify focus moved inside modal on open
    focus_in_modal = cdp.eval_js(
        f"""(() => {{
            const m = document.querySelector({json.dumps(modal_selector)});
            return !!(m && document.activeElement && m.contains(document.activeElement));
        }})()"""
    )
    if not focus_in_modal:
        res.keyboard_violations.append(
            f"Opening {modal_selector} did not move focus inside dialog"
        )

    # Verify real Tab and Shift+Tab keep focus trapped inside dialog with visible focus rings
    seen_keys: set[str] = set()
    for step in range(tab_steps):
        cdp.press_tab(shift=False)
        info = cdp.eval_js(FOCUS_INSPECT_JS)
        still_inside = cdp.eval_js(
            f"""(() => {{
                const m = document.querySelector({json.dumps(modal_selector)});
                return !!(m && document.activeElement && m.contains(document.activeElement));
            }})()"""
        )
        if not still_inside:
            res.keyboard_violations.append(
                f"Focus escaped {modal_selector} on Tab step {step + 1} (active={info.get('key')})"
            )
            break
        seen_keys.add(info["key"])
        if not info.get("visibleFocus"):
            res.keyboard_violations.append(
                f"Modal element lacks visible :focus-visible ring at Tab step {step + 1}: {info.get('key')}"
            )

    # Verify Shift+Tab also stays inside dialog
    for step in range(2):
        cdp.press_tab(shift=True)
        still_inside = cdp.eval_js(
            f"""(() => {{
                const m = document.querySelector({json.dumps(modal_selector)});
                return !!(m && document.activeElement && m.contains(document.activeElement));
            }})()"""
        )
        if not still_inside:
            res.keyboard_violations.append(
                f"Focus escaped {modal_selector} on Shift+Tab step {step + 1}"
            )
            break

    res.tabbed_elements = len(seen_keys)

    # Verify Escape closes the modal
    cdp.press_escape()
    try:
        cdp.wait_for(
            f"!document.querySelector({json.dumps(modal_selector)})",
            timeout=5.0,
            label=f"Escape closes {modal_selector}",
        )
    except AssertionError:
        res.keyboard_violations.append(f"Pressing Escape did not close {modal_selector}")

    return res


def upload_pdf_to_dashboard(cdp: CdpClient, pdf_path: Path):
    """Upload a PDF into the Dashboard file input using CDP DOM.setFileInputFiles."""
    cdp.send("DOM.enable")
    doc_node = cdp.send("DOM.getDocument", {"depth": -1})["root"]["nodeId"]
    input_node = cdp.send(
        "DOM.querySelector",
        {"nodeId": doc_node, "selector": 'input[type="file"]'},
    ).get("nodeId")
    if not input_node:
        raise RuntimeError("Could not locate Dashboard <input type='file'> for PDF upload")
    cdp.send(
        "DOM.setFileInputFiles",
        {"nodeId": input_node, "files": [str(pdf_path.resolve())]},
    )


def format_markdown_summary(
    results: list[StateResult],
    console_errors: list[str],
    exceptions: list[str],
) -> str:
    total_v = sum(r.total_violations for r in results) + len(console_errors) + len(exceptions)
    status_badge = "PASS (0 violations)" if total_v == 0 else f"FAIL ({total_v} violation(s))"
    lines = [
        f"## WCAG 2.1 Level AA Accessibility Audit — {status_badge}",
        "",
        "| View / Modal State | Landmarks & Headings | Names & Labels | Keyboard & Focus | Contrast (AA) | Text Nodes | Tab Stops | Result |",
        "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |",
    ]
    for r in results:
        res_cell = "PASS" if r.total_violations == 0 else f"FAIL ({r.total_violations})"
        lines.append(
            f"| {r.name} | {len(r.landmarks_violations)} | {len(r.names_violations)} | "
            f"{len(r.keyboard_violations)} | {len(r.contrast_violations)} | "
            f"{r.checked_text_nodes} | {r.tabbed_elements} | {res_cell} |"
        )
    lines.append("")
    lines.append(
        f"- **Uncaught JS/Wasm Exceptions:** {len(exceptions)} | **Console Errors:** {len(console_errors)}"
    )

    if total_v > 0:
        lines.append("")
        lines.append("### Violation Details")
        for r in results:
            if r.total_violations == 0:
                continue
            lines.append(f"\n#### {r.name}")
            for cat, items in [
                ("Landmarks & Headings", r.landmarks_violations),
                ("Accessible Names & Labels", r.names_violations),
                ("Keyboard & Focus", r.keyboard_violations),
                ("Color Contrast (WCAG 2.1 AA)", r.contrast_violations),
            ]:
                for item in items:
                    lines.append(f"- **[{cat}]** {item}")
        for err in exceptions:
            lines.append(f"- **[JS Exception]** {err}")
        for err in console_errors:
            lines.append(f"- **[Console Error]** {err}")

    return "\n".join(lines) + "\n"


def run_audit(
    app_url: str | None,
    static_dir: str | None,
    cdp_url: str | None,
    summary_out: str | None,
) -> int:
    http_server = None
    chrome_proc = None
    tmp_dir = tempfile.mkdtemp(prefix="akshar-a11y-")
    tmp_profile = os.path.join(tmp_dir, "chrome-profile")
    os.makedirs(tmp_profile, exist_ok=True)

    try:
        if static_dir:
            http_server, base_url = start_static_server(Path(static_dir))
            print(f"[A11Y] Serving static Wasm bundle {static_dir} at {base_url}")
        elif app_url:
            base_url = app_url.rstrip("/")
            print(f"[A11Y] Auditing live app at {base_url}")
        else:
            raise ValueError("Provide either --static-dir or --app-url")

        if cdp_url:
            cdp_base = cdp_url.rstrip("/")
        else:
            chrome_bin = find_local_chrome()
            port = pick_free_port()
            chrome_args = [
                chrome_bin,
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-dev-shm-usage",
                f"--user-data-dir={tmp_profile}",
                f"--remote-debugging-port={port}",
                "--window-size=1280,900",
                "about:blank",
            ]
            if sys.platform.startswith("linux"):
                chrome_args.insert(1, "--no-sandbox")
            chrome_proc = subprocess.Popen(
                chrome_args,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            cdp_base = f"http://127.0.0.1:{port}"
            deadline = time.time() + 15.0
            while time.time() < deadline:
                try:
                    fetch_json(f"{cdp_base}/json/version")
                    break
                except Exception:
                    time.sleep(0.2)
            else:
                raise RuntimeError("Headless Chrome failed to open CDP port")

        # Generate a synthetic public-domain Nepal Rajpatra PDF for Workbench & Issue Modal audits
        synthetic_pdf = generate_synthetic_rajpatra_pdf(
            cdp_base, Path(tmp_dir) / "synthetic-nepal-rajpatra.pdf"
        )
        print(f"[A11Y] Generated synthetic Nepal Rajpatra PDF ({synthetic_pdf.stat().st_size} bytes)")

        ws_url, _ = create_cdp_target(cdp_base, base_url)
        cdp = CdpClient(ws_url)
        cdp.send("Page.enable")
        cdp.send("Runtime.enable")
        cdp.send(
            "Emulation.setDeviceMetricsOverride",
            {"width": 1280, "height": 900, "deviceScaleFactor": 1, "mobile": False},
        )
        cdp.send("Page.navigate", {"url": base_url + "/"})

        results: list[StateResult] = []

        # 1. Library Dashboard (/)
        cdp.wait_for(
            '!!document.querySelector(\'[data-testid="fts-search-input"]\')',
            timeout=20.0,
            label="Dashboard mount",
        )
        time.sleep(0.3)
        results.append(audit_page_state(cdp, "1. Library Dashboard (/)", tab_steps=8, check_skip_link=True))

        # 2. AI Settings Modal
        cdp.eval_js('document.querySelector(\'[data-testid="open-settings-btn"]\').click()')
        cdp.wait_for(
            '!!document.querySelector(\'[data-testid="settings-modal"]\')',
            label="Settings modal open",
        )
        time.sleep(0.15)
        results.append(
            audit_modal_state(cdp, "2. AI Settings Modal", '[data-testid="settings-modal"]', tab_steps=6)
        )

        # 3. Keyboard Shortcuts Modal
        cdp.eval_js('document.querySelector(\'[data-testid="open-shortcuts-btn"]\').click()')
        cdp.wait_for(
            '!!document.querySelector(\'[data-testid="shortcuts-modal"]\')',
            label="Shortcuts modal open",
        )
        time.sleep(0.15)
        results.append(
            audit_modal_state(cdp, "3. Keyboard Shortcuts Modal", '[data-testid="shortcuts-modal"]', tab_steps=3)
        )

        # 4. Wasm Scratchpad (/scratchpad)
        cdp.eval_js('document.querySelector(\'[data-testid="nav-scratchpad"]\').click()')
        cdp.wait_for(
            '!!document.querySelector(\'[data-testid="scratchpad-romanized-input"]\')',
            label="Scratchpad mount",
        )
        time.sleep(0.25)
        results.append(audit_page_state(cdp, "4. Wasm Scratchpad (/scratchpad)", tab_steps=8, check_skip_link=True))

        # 5. Ingest synthetic Nepal Rajpatra PDF & audit Split-Pane Workbench (/doc/:id)
        cdp.eval_js('document.querySelector(\'[data-testid="nav-library"]\').click()')
        cdp.wait_for(
            '!!document.querySelector(\'[data-testid="fts-search-input"]\')',
            label="Return to Dashboard",
        )
        time.sleep(0.2)
        if not cdp.eval_js('!!document.querySelector(\'[data-testid="open-doc-btn"]\')'):
            upload_pdf_to_dashboard(cdp, synthetic_pdf)
            cdp.wait_for(
                '!!document.querySelector(\'[data-testid="open-doc-btn"]\')',
                timeout=25.0,
                label="Synthetic PDF ingestion",
            )
        cdp.eval_js('document.querySelector(\'[data-testid="open-doc-btn"]\').click()')
        cdp.wait_for(
            '!!document.querySelector(\'[data-testid="page-indicator"]\') && document.querySelectorAll(\'[data-testid="prose-block"]\').length > 0',
            timeout=20.0,
            label="Workbench mount & blocks",
        )
        cdp.wait_for(
            '(() => { const img = document.querySelector(\'[data-testid="pdf-page-img"]\'); return !!(img && img.complete && img.naturalWidth > 0); })()',
            timeout=20.0,
            label="Workbench PDF page image render",
        )
        time.sleep(0.25)
        results.append(audit_page_state(cdp, "5. Split-Pane Workbench (/doc/:id)", tab_steps=10, check_skip_link=True))

        # 6. Report Rendering Issue Modal
        cdp.eval_js('document.querySelector(\'[data-testid="workbench-report-issue-btn"]\').click()')
        cdp.wait_for(
            '!!document.querySelector(\'[data-testid="issue-report-modal"]\')',
            label="Report Rendering Issue modal open",
        )
        time.sleep(0.25)
        results.append(
            audit_modal_state(
                cdp,
                "6. Report Rendering Issue Modal",
                '[data-testid="issue-report-modal"]',
                tab_steps=8,
            )
        )

        summary_md = format_markdown_summary(results, cdp.console_errors, cdp.exceptions)
        print("\n" + summary_md)
        if summary_out:
            Path(summary_out).parent.mkdir(parents=True, exist_ok=True)
            with open(summary_out, "a", encoding="utf-8") as f:
                f.write(summary_md)

        total_violations = (
            sum(r.total_violations for r in results)
            + len(cdp.console_errors)
            + len(cdp.exceptions)
        )
        cdp.close()
        return 0 if total_violations == 0 else 1
    finally:
        if http_server is not None:
            http_server.shutdown()
            http_server.server_close()
        if chrome_proc is not None:
            chrome_proc.terminate()
            try:
                chrome_proc.wait(timeout=3)
            except Exception:
                chrome_proc.kill()
        if os.path.exists(tmp_dir):
            shutil.rmtree(tmp_dir, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(
        description="Automated WCAG 2.1 Level AA Chrome CDP Accessibility Auditor for akshar"
    )
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument(
        "--static-dir",
        help="Path to built static Wasm directory (e.g. target/static-dist)",
    )
    group.add_argument(
        "--app-url",
        help="Running akshar server base URL (e.g. http://127.0.0.1:8794)",
    )
    parser.add_argument(
        "--cdp-url",
        default=None,
        help="Optional existing Chrome CDP HTTP endpoint (e.g. http://127.0.0.1:9222)",
    )
    parser.add_argument(
        "--summary-out",
        default=None,
        help="Optional file path to append the Markdown audit table (e.g. $GITHUB_STEP_SUMMARY)",
    )
    args = parser.parse_args()
    sys.exit(run_audit(args.app_url, args.static_dir, args.cdp_url, args.summary_out))


if __name__ == "__main__":
    main()
