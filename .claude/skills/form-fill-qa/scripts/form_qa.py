#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""Drive akshar's /fill and /scratchpad in headless Chrome for exploratory form QA.

Reuses the repository's dependency-free CDP client (tests/e2e_chrome_webmcp.py).
Uses the `akshar_fill_*` WebMCP tools when the build has them, else the DOM test ids.

  form_qa.py --app-url URL inspect FORM.pdf --out DIR
  form_qa.py --app-url URL fill FORM.pdf PLAN.json --out DIR
  form_qa.py --app-url URL probe FORM.pdf [--sample TEXT ...]
  form_qa.py --app-url URL scratchpad --script kannada CASES.json

PLAN.json:  {"set": [{"id": "page-1-field-1", "text": "..."}],
             "add": [{"page_number": 1, "x": 0, "y": 0, "width": 0, "height": 0, "text": "..."}]}
CASES.json: {"<legacy input>": "<expected Unicode>", ...}

Answers must be fictional. Keep PDFs and outputs outside the repository.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "tests"))
from e2e_chrome_webmcp import (  # noqa: E402
    CdpClient,
    create_cdp_target,
    fetch_json,
    find_local_chrome,
    pick_free_port,
)

BRIDGE = "window.__aksharWebMcp"
J = json.dumps


def tid(name: str) -> str:
    return f'[data-testid="{name}"]'


def find_chrome(explicit: str | None) -> str:
    for c in (explicit, os.environ.get("CHROME_BIN"), "/opt/pw-browsers/chromium", shutil.which("chromium")):
        if c and os.path.exists(c):
            return c
    return find_local_chrome()


class App:
    """One headless Chrome page on the app. Use as a context manager."""

    def __init__(self, app_url: str, path: str, chrome: str | None, extra_args: tuple[str, ...] = ()):
        self.tmp = tempfile.TemporaryDirectory(prefix="akshar-form-qa-")
        self.downloads = Path(self.tmp.name) / "dl"
        self.downloads.mkdir()
        port = pick_free_port()
        args = [
            find_chrome(chrome), "--headless=new", "--disable-gpu", "--no-first-run", "--no-sandbox",
            "--disable-component-update", "--disable-background-networking",
            f"--user-data-dir={self.tmp.name}/profile", f"--remote-debugging-port={port}",
            "--window-size=1500,1100", *extra_args, "about:blank",
        ]
        if proxy := os.environ.get("HTTPS_PROXY") or os.environ.get("https_proxy"):
            args.insert(1, f"--proxy-server={proxy}")
        self.proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        base = f"http://127.0.0.1:{port}"
        self._until(lambda: self._try(lambda: fetch_json(f"{base}/json/version")), "Chrome startup")
        self.cdp = CdpClient(create_cdp_target(base, "about:blank"), timeout=120.0)
        for domain in ("Runtime", "Page"):
            self.cdp.send(f"{domain}.enable")
        self.cdp.send("Browser.setDownloadBehavior", {"behavior": "allow", "downloadPath": str(self.downloads)})
        self.cdp.send("Page.navigate", {"url": app_url.rstrip("/") + path})
        self.cdp.wait_for(f"!!{BRIDGE}", timeout=90, label="akshar Wasm bridge")
        time.sleep(1.0)  # page-scoped tools register after mount
        self.tools = set(self.js(f"{BRIDGE}.listTools().map(t => t.name)"))
        self.mcp = "akshar_fill_list_fields" in self.tools

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.cdp.close()
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.tmp.cleanup()

    @staticmethod
    def _try(fn):
        try:
            return fn()
        except Exception:
            return None

    @staticmethod
    def _until(pred, label: str, timeout: float = 60.0):
        end = time.time() + timeout
        while time.time() < end:
            if (v := pred()) is not None and v is not False:
                return v
            time.sleep(0.2)
        raise TimeoutError(label)

    def js(self, expr: str):
        return self.cdp.eval_js(expr)

    def call(self, tool: str, args: object | None = None) -> dict:
        """Call a WebMCP tool; returns {"ok": value} or {"err": message}."""
        return self.js(
            f"{BRIDGE}.callTool({J(tool)}, {J(args or {})})"
            ".then(r => ({ok: r}), e => ({err: String(e)}))"
        )

    def state(self) -> dict:
        if self.mcp:
            return self.call("akshar_fill_list_fields")["ok"]
        return self.js(f"""(() => {{
          const err = document.querySelector({J(tid("pdf-fill-error"))});
          return {{
            page_count: document.querySelector({J(tid("pdf-fill-page"))}) ? 1 : 0, busy: false,
            last_error: err ? err.innerText : null, warnings: [],
            fields: [...document.querySelectorAll({J(tid("pdf-fill-field-choice"))})].map((e, i) =>
              ({{id: 'dom-' + i, label: e.innerText.split('\\n')[0].trim(), page_number: null}})),
          }};
        }})()""")

    def settle(self) -> dict:
        time.sleep(0.4)
        return self._until(lambda: (s := self.state()) and not s["busy"] and s, "editor idle", 120)

    def load_pdf(self, pdf: Path) -> dict:
        data = base64.b64encode(pdf.read_bytes()).decode("ascii")
        self.js(f"""(() => {{
          const bytes = Uint8Array.from(atob({J(data)}), c => c.charCodeAt(0));
          const dt = new DataTransfer();
          dt.items.add(new File([bytes], {J(pdf.name)}, {{type: 'application/pdf'}}));
          const input = document.querySelector({J(tid("pdf-fill-file"))});
          input.files = dt.files;
          input.dispatchEvent(new Event('change', {{bubbles: true}}));
        }})()""")
        self._until(lambda: (s := self.state()) and (s["page_count"] or s["last_error"]) and s, "PDF load", 120)
        time.sleep(1.5 if not self.mcp else 0)  # DOM mode: let suggestions render
        return self.settle()

    def click(self, css: str, index: int = 0):
        self.js(f"document.querySelectorAll({J(css)})[{index}].click()")

    def type_into(self, css: str, value: str):
        self.js(f"""(() => {{
          const el = document.querySelector({J(css)});
          el.value = {J(value)};
          el.dispatchEvent(new Event('input', {{bubbles: true}}));
        }})()""")

    def set_text(self, field_id: str, text: str, **extra) -> dict:
        if self.mcp:
            return self.call("akshar_fill_set_fields", {"fields": [{"id": field_id, "text": text, **extra}]})
        self.click(tid("pdf-fill-field-choice"), int(field_id.removeprefix("dom-")))
        time.sleep(0.2)
        self.type_into(tid("pdf-fill-inspector-answer"), text)
        return {"ok": {"updated": [field_id]}}

    def preview(self) -> str | None:
        """Run the fit check; returns the error text, or None when the export succeeded."""
        if self.mcp:
            self.call("akshar_fill_preview")
            s = self.settle()
            if s.get("previewing"):
                self.click(tid("pdf-fill-preview"))  # back to the editor
                self.settle()
        else:
            self.click(tid("pdf-fill-preview"))
            time.sleep(1.5)
            s = self.state()
            if not s["last_error"]:
                self.click(tid("pdf-fill-preview"))
                time.sleep(0.5)
        return s["last_error"]

    def download(self, dest: Path) -> bool:
        before = set(self.downloads.iterdir())
        self.call("akshar_fill_download") if self.mcp else self.click(tid("pdf-fill-download"))
        try:
            done = self._until(
                lambda: next((f for f in set(self.downloads.iterdir()) - before if f.suffix == ".pdf"), None),
                "download", 30)
        except TimeoutError:
            return False
        shutil.copy(done, dest)
        return True

    def screenshot(self, dest: Path):
        size = self.js("({w: document.documentElement.scrollWidth, h: document.documentElement.scrollHeight})")
        shot = self.cdp.send("Page.captureScreenshot", {
            "format": "png", "captureBeyondViewport": True,
            "clip": {"x": 0, "y": 0, "width": size["w"], "height": size["h"], "scale": 1},
        })
        dest.write_bytes(base64.b64decode(shot["data"]))

    def report_console(self):
        for line in [*self.cdp.console_errors, *self.cdp.exceptions]:
            print("console:", line[:300])


def print_fields(s: dict):
    print(f"fields={len(s['fields'])} warnings={J(s.get('warnings', []), ensure_ascii=False)} "
          f"error={s['last_error']!r}")
    for f in s["fields"]:
        r = f.get("rect")
        box = f"[{r['x']:.0f},{r['y']:.0f} {r['width']:.0f}x{r['height']:.0f}]" if r else ""
        print(f"  {f['id']}\tp{f.get('page_number')}\t{f.get('field_type', '')}\t{box}\t"
              f"{J(f['label'], ensure_ascii=False)}")


def cmd_inspect(a):
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    with App(a.app_url, "/fill" + a.query, a.chrome) as app:
        print(f"mode={'webmcp' if app.mcp else 'dom'} tools={sorted(app.tools)}")
        s = app.load_pdf(Path(a.pdf))
        print_fields(s)
        pages = len(s.get("pages", [])) or 1
        for n in range(1, pages + 1):
            app.screenshot(out / f"{Path(a.pdf).stem}-p{n}.png")
            if n < pages:
                app.click('button[aria-label="Next page"]')
                app.settle()
        app.report_console()


def cmd_fill(a):
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    plan = json.loads(Path(a.plan).read_text(encoding="utf-8"))
    stem = Path(a.pdf).stem
    with App(a.app_url, "/fill" + a.query, a.chrome) as app:
        app.load_pdf(Path(a.pdf))
        for item in plan.get("set", []):
            extra = {k: v for k, v in item.items() if k not in ("id", "text")}
            r = app.set_text(item["id"], item.get("text", ""), **extra)
            if "err" in r or r["ok"].get("missing"):
                print("set failed:", item["id"], r)
        for item in plan.get("add", []):
            if not app.mcp:
                sys.exit("plan.add needs the akshar_fill_add_field tool; this build has no fill WebMCP tools")
            r = app.call("akshar_fill_add_field", item)
            if "err" in r:
                print("add failed:", item.get("label"), r["err"])
        err = app.preview()
        print("preview:", err or "ok")
        app.screenshot(out / f"{stem}-editor.png")
        dest = out / f"{stem}-filled.pdf"
        print("download:", dest if app.download(dest) else f"none ({app.state()['last_error']})")
        app.report_console()


BAD_CALLS = [
    ("wrong value types", "akshar_fill_set_fields", lambda i: {"fields": [{"id": i, "text": 1, "font_size_pt": "x", "color": "red"}]}),
    ("unknown id", "akshar_fill_set_fields", lambda i: {"fields": [{"id": "nope", "text": "x"}]}),
    ("missing fields", "akshar_fill_set_fields", lambda i: {}),
    ("malformed JSON string", "akshar_fill_set_fields", lambda i: "{bad"),
    ("page out of range", "akshar_fill_add_field", lambda i: {"page_number": 99, "x": 1, "y": 1}),
    ("rect off page", "akshar_fill_add_field", lambda i: {"page_number": 1, "x": -500, "y": 99999, "width": 5000, "height": -3}),
    ("typed field via add", "akshar_fill_add_field", lambda i: {"page_number": 1, "x": 50, "y": 50, "field_type": "checkbox", "align": "center"}),
]


def cmd_probe(a):
    with App(a.app_url, "/fill" + a.query, a.chrome) as app:
        print(f"mode={'webmcp' if app.mcp else 'dom'}")
        s = app.load_pdf(Path(a.pdf))
        if not s["fields"]:
            if not app.mcp:
                sys.exit("no detected field to probe and no akshar_fill_add_field tool")
            app.call("akshar_fill_add_field", {"page_number": 1, "x": 60, "y": 60, "width": 400, "height": 20})
            s = app.state()
        fid = s["fields"][0]["id"]
        if app.mcp:
            app.call("akshar_fill_set_fields", {"fields": [{"id": fid, "font_size_pt": 6, "rect": {"width": 400}}]})
            print("-- tool input validation")
            for label, tool, args in BAD_CALLS:
                print(f"  {label}: {J(app.call(tool, args(fid)), ensure_ascii=False)[:220]}")
            print("-- overflow")
            app.set_text(fid, "x " * 400, font_size_pt=12)
            print("  ", app.preview())
            app.set_text(fid, "", font_size_pt=6)
        print("-- character support (one answer per sample)")
        for sample in a.sample:
            app.set_text(fid, sample)
            print(f"  {J(sample, ensure_ascii=False)}: {app.preview() or 'ok'}")
        app.report_console()
    print("-- native WebMCP (Chrome --enable-features=WebMCP)")
    with App(a.app_url, "/fill" + a.query, a.chrome, ("--enable-features=WebMCP",)) as app:
        print("  ", J(app.js(f"""({{
          navigator_modelContext: 'modelContext' in navigator,
          document_modelContext: 'modelContext' in document,
          chrome: navigator.userAgent.match(/Chrome\\/[\\d.]+/)[0],
          bridge: (d => ({{total: d.totalTools, native_registered: d.nativeRegisteredCount,
                           native_failed: d.nativeFailedCount}}))({BRIDGE}.getDiagnostics
                             ? {BRIDGE}.getDiagnostics() : {{}}),
        }})""")))


def cmd_scratchpad(a):
    cases = json.loads(Path(a.cases).read_text(encoding="utf-8"))
    query = f"?script={a.script}" if a.script else ""
    with App(a.app_url, "/scratchpad" + query, a.chrome) as app:
        app.cdp.wait_for("!!document.querySelector('textarea:not([readonly])')", label="scratchpad input")
        if a.font:
            app.js(f"""(() => {{
              const s = document.querySelector({J(a.font_select)});
              s.value = [...s.options].find(o => o.textContent.trim() === {J(a.font)}).value;
              s.dispatchEvent(new Event('change', {{bubbles: true}}));
            }})()""")
        print("script_mode:", app.call("akshar_get_app_state").get("ok", {}).get("script_mode"))
        passed = 0
        for legacy, want in cases.items():
            app.type_into("textarea:not([readonly])", legacy)
            time.sleep(0.3)
            got = (app.js(f"document.querySelector({J(tid('scratchpad-unicode-output'))}).value") or "").strip()
            ok = got == want
            passed += ok
            print(f"  {'PASS' if ok else 'FAIL'} {J(legacy, ensure_ascii=False)} -> {J(got, ensure_ascii=False)}"
                  + ("" if ok else f" want {J(want, ensure_ascii=False)}"))
        print(f"{passed}/{len(cases)} passed")
        app.report_console()
        return 0 if passed == len(cases) else 1


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--app-url", required=True, help="PR preview or local server root")
    p.add_argument("--chrome", help="Chrome binary (default: $CHROME_BIN, then common locations)")
    p.add_argument("--query", default="", help="query string for the page, e.g. ?script=kannada")
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("inspect", help="load a PDF, list detected fields, screenshot each page")
    s.add_argument("pdf")
    s.add_argument("--out", required=True)
    s.set_defaults(fn=cmd_inspect)
    s = sub.add_parser("fill", help="apply a plan, run the fit check, download the result")
    s.add_argument("pdf")
    s.add_argument("plan")
    s.add_argument("--out", required=True)
    s.set_defaults(fn=cmd_fill)
    s = sub.add_parser("probe", help="tool input validation, overflow, character support, native WebMCP")
    s.add_argument("pdf")
    s.add_argument("--sample", action="append", default=[], help="answer text to test for export support")
    s.set_defaults(fn=cmd_probe)
    s = sub.add_parser("scratchpad", help="legacy-encoding to Unicode conversion cases")
    s.add_argument("cases")
    s.add_argument("--script", help="script mode, e.g. nepali, bangla, kannada")
    s.add_argument("--font", help="legacy font option label, e.g. Nudi")
    s.add_argument("--font-select", default="select[data-testid$='-font']", help="CSS selector of the font <select>")
    s.set_defaults(fn=cmd_scratchpad)
    a = p.parse_args()
    return a.fn(a) or 0


if __name__ == "__main__":
    sys.exit(main())
