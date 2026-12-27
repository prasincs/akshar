#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""Exercise local PDF filling in Chrome using only the generated fictional form.

Generate the fixture first with:
  cargo run -p akshar-pdf --example form_fill_demo -- target/form-fill-demo

This harness reuses the repository's dependency-free CDP client. It records outgoing
request methods/URLs but never records authorization headers or exports browser state.
"""

import argparse
import base64
import json
from pathlib import Path
import subprocess
import tempfile
import time
import urllib.parse

from e2e_chrome_webmcp import (
    CdpClient,
    create_cdp_target,
    fetch_json,
    find_local_chrome,
    pick_free_port,
)


class FillCdpClient(CdpClient):
    def __init__(self, ws_url: str):
        super().__init__(ws_url, timeout=60.0)
        self.requests: list[dict] = []

    def _record_event(self, event: dict):
        super()._record_event(event)
        if event.get("method") == "Network.requestWillBeSent":
            request = event.get("params", {}).get("request", {})
            self.requests.append({
                "method": request.get("method", ""),
                "url": request.get("url", ""),
                "body": request.get("postData", ""),
            })


def selector(test_id: str) -> str:
    return f'[data-testid="{test_id}"]'


def click(cdp: CdpClient, css: str):
    element = json.dumps(css)
    point = cdp.eval_js(f"""(() => {{
      const el = document.querySelector({element});
      if (!el) throw new Error('Missing test control');
      el.scrollIntoView({{block: 'center', inline: 'center'}});
      const r = el.getBoundingClientRect();
      return {{x:r.x+r.width/2, y:r.y+r.height/2}};
    }})()""")
    assert point, f"Missing visible control: {css}"
    cdp.send("Input.dispatchMouseEvent", {"type": "mousePressed", "button": "left", "clickCount": 1, **point})
    cdp.send("Input.dispatchMouseEvent", {"type": "mouseReleased", "button": "left", "clickCount": 1, **point})


def set_value(cdp: CdpClient, css: str, value: str, event="input"):
    cdp.eval_js(f"""(() => {{
      const el = document.querySelector({json.dumps(css)});
      if (!el) throw new Error('Missing test input');
      el.value = {json.dumps(value)};
      el.dispatchEvent(new Event({json.dumps(event)}, {{bubbles:true}}));
    }})()""")


def load_pdf(cdp: CdpClient, data: bytes, filename: str):
    encoded = base64.b64encode(data).decode("ascii")
    cdp.eval_js(f"""(() => {{
      const bytes=Uint8Array.from(atob({json.dumps(encoded)}),c=>c.charCodeAt(0));
      const transfer=new DataTransfer();
      transfer.items.add(new File([bytes],{json.dumps(filename)},{{type:'application/pdf',lastModified:0}}));
      const input=document.querySelector('[data-testid=pdf-fill-file]');
      input.files=transfer.files;
      input.dispatchEvent(new Event('change',{{bubbles:true}}));
    }})()""")


def replacement_fixture() -> bytes:
    """A tiny two-page fictional PDF with IDs reused but different field metadata.

    Keep the generator in source instead of checking in a PDF binary or relying
    on a downloaded form. Its ordinary line blanks exercise the real detector.
    """
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>",
    ]
    for page, label in enumerate(["Department", "Project"]):
        contents_id = 5 + page * 2
        objects.append(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
            b"/Resources << /Font << /F1 3 0 R >> >> /Contents "
            + f"{contents_id} 0 R >>".encode("ascii")
        )
        content = (
            "BT /F1 16 Tf 50 738 Td (SYNTHETIC REPLACEMENT FORM) Tj ET\n"
            "BT /F1 10 Tf 50 717 Td (Fictional example - not for submission) Tj ET\n"
            f"BT /F1 12 Tf 50 660 Td ({label}:) Tj ET\n"
            "0.8 w 150 657 m 500 657 l S\n"
        ).encode("ascii")
        objects.append(f"<< /Length {len(content)} >>\nstream\n".encode("ascii") + content + b"endstream")
    output = bytearray(b"%PDF-1.4\n")
    offsets = [0]
    for number, body in enumerate(objects, 1):
        offsets.append(len(output))
        output += f"{number} 0 obj\n".encode("ascii") + body + b"\nendobj\n"
    xref = len(output)
    output += f"xref\n0 {len(offsets)}\n0000000000 65535 f \n".encode("ascii")
    output += b"".join(f"{offset:010d} 00000 n \n".encode("ascii") for offset in offsets[1:])
    output += f"trailer\n<< /Size {len(offsets)} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode("ascii")
    return bytes(output)


def pdf_targets(cdp_base: str) -> set[str]:
    return {t["id"] for t in fetch_json(f"{cdp_base}/json/list")
            if t.get("type") == "page" and t.get("url", "").startswith("blob:")}


def wait_until(predicate, label: str, timeout=15.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := predicate():
            return result
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {label}")


def run(args):
    fixture = Path(args.fixture).resolve()
    source_bytes = fixture.read_bytes()
    # Deliberately refuse arbitrary user documents. Test evidence is always fictional.
    assert b"SYNTHETIC COMMUNITY FORM" in source_bytes, "Use the generated synthetic fixture only"
    assert b"Fictional example - not for submission" in source_bytes
    binary = Path(args.akshar_bin).resolve()
    assert binary.is_file(), "Build akshar-cli first, or supply --akshar-bin"
    chrome = None
    client = None
    target_id = None
    opened_targets: set[str] = set()
    with tempfile.TemporaryDirectory(prefix="akshar-fill-e2e-") as temp:
        try:
            if args.cdp_url:
                cdp_base = args.cdp_url.rstrip("/")
            else:
                port = pick_free_port()
                chrome = subprocess.Popen([
                    find_local_chrome(), "--headless=new", "--disable-gpu",
                    "--no-first-run", "--no-default-browser-check",
                    f"--user-data-dir={temp}/profile", f"--remote-debugging-port={port}",
                    "--window-size=1440,1100", "about:blank",
                ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                cdp_base = f"http://127.0.0.1:{port}"
                def ready():
                    try:
                        return fetch_json(f"{cdp_base}/json/version")
                    except Exception:
                        return None
                wait_until(ready, "Chrome CDP startup")
            socket_url = create_cdp_target(cdp_base, "about:blank")
            target_id = socket_url.rsplit("/", 1)[-1]
            client = FillCdpClient(socket_url)
            client.send("Runtime.enable")
            client.send("Page.enable")
            client.send("Network.enable")
            client.send("Browser.setDownloadBehavior", {"behavior": "allow", "downloadPath": str(Path(temp) / "downloads")})
            client.send("Page.navigate", {"url": args.app_url.rstrip("/") + "/fill"})
            client.wait_for("!!document.querySelector('[data-testid=pdf-fill-file]')", timeout=60, label="fill editor")

            load_pdf(client, source_bytes, "synthetic-form.pdf")
            client.wait_for("document.querySelectorAll('[data-testid=pdf-fill-answer]').length >= 3", timeout=60, label="suggested form fields")
            assert not client.eval_js("!!document.querySelector('[data-testid=pdf-fill-error]')")
            count = client.eval_js("document.querySelectorAll('[data-testid=pdf-fill-answer]').length")
            click(client, 'textarea[aria-label="Name"]')
            set_value(client, 'textarea[aria-label="Name"]', "Demo Applicant")
            client.wait_for("document.querySelector('[data-testid=pdf-fill-inspector-answer]').value==='Demo Applicant'", label="name answer")
            print("[PASS] Fictional PDF loaded locally, fields suggested, answer entered")

            # Add text using the accessible keyboard path, then adjust geometry and ink.
            click(client, selector("pdf-fill-add"))
            client.send("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
            client.send("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
            client.wait_for(f"document.querySelectorAll('[data-testid=pdf-fill-answer]').length==={count + 1}", label="manual field")
            client.wait_for("document.activeElement?.getAttribute('aria-label')==='Text 1'", label="new field keyboard focus")
            for name, value in [("x", "60"), ("y", "630"), ("width", "220"), ("height", "40")]:
                set_value(client, selector(f"pdf-fill-{name}"), value)
            client.send("Input.insertText", {"text": "नमुना पाठ"})
            client.wait_for("document.querySelector('[data-testid=pdf-fill-inspector-answer]').value==='नमुना पाठ'", label="Nepali keyboard input")
            set_value(client, selector("pdf-fill-color"), "#000000", "change")
            client.wait_for("getComputedStyle(document.querySelector('textarea[aria-label=\"Text 1\"]')).color==='rgb(0, 0, 0)'", label="black ink selection")
            print("[PASS] Manual placement, geometry, Nepali input and ink selection")

            click(client, selector("pdf-fill-preview"))
            client.wait_for("document.querySelector('[data-testid=pdf-fill-preview]').textContent.includes('Back to editing')", timeout=30, label="exact PDF preview")
            assert client.eval_js("document.querySelectorAll('[data-testid=pdf-fill-answer]').length===0")
            if args.screenshot:
                output = Path(args.screenshot)
                output.parent.mkdir(parents=True, exist_ok=True)
                shot = client.send("Page.captureScreenshot", {"format": "png", "captureBeyondViewport": True})
                output.write_bytes(base64.b64decode(shot["data"]))
            click(client, selector("pdf-fill-preview"))
            client.wait_for("!!document.querySelector('textarea[aria-label=\"Text 1\"]')", label="return to editing")
            assert client.eval_js("document.querySelector('textarea[aria-label=\"Text 1\"]').value==='नमुना पाठ'")
            print("[PASS] Exact rendered PDF preview and answer retention")

            # Capture the browser-generated download, not a separately assembled PDF.
            client.eval_js("""document.addEventListener('click',event=>{
              const anchor=event.target.closest?.('a[download]');
              if(anchor)window.__fillTestDownload={url:anchor.href,name:anchor.download};
            },true)""")
            click(client, selector("pdf-fill-download"))
            client.wait_for("!!window.__fillTestDownload", label="PDF download")
            download = client.eval_js("""(async()=>{
              const info=window.__fillTestDownload;
              const response=await fetch(info.url);
              const bytes=new Uint8Array(await response.arrayBuffer());
              let binary='';for(let i=0;i<bytes.length;i+=8192)binary+=String.fromCharCode(...bytes.subarray(i,i+8192));
              return {name:info.name,base64:btoa(binary)};
            })()""")
            downloaded_bytes = base64.b64decode(download["base64"])
            assert downloaded_bytes.startswith(b"%PDF-") and b"%%EOF" in downloaded_bytes[-1024:]
            assert download["name"] == "synthetic-form-filled.pdf"
            downloaded = Path(temp) / "synthetic-ui-filled.pdf"
            downloaded.write_bytes(downloaded_bytes)
            converted = subprocess.run([str(binary), "convert", str(downloaded), "--format", "json"], capture_output=True, text=True, check=True)
            extracted = json.loads(converted.stdout)
            text = json.dumps(extracted, ensure_ascii=False)
            assert "Demo Applicant" in text, "Downloaded PDF lost the Latin answer"
            assert "नमुना पाठ" in text, "Downloaded PDF lost the Nepali answer"
            print("[PASS] Downloaded PDF parses and contains both fictional answers")

            before = pdf_targets(cdp_base)
            click(client, selector("pdf-fill-print"))
            opened_targets = wait_until(lambda: pdf_targets(cdp_base) - before, "filled PDF print tab")
            assert client.eval_js("!document.querySelector('[data-testid=pdf-fill-error]')")
            print("[PASS] Print action opens the exported PDF in its own tab")
            client.send("Page.bringToFront")

            # An overflow must be visible, with the field selected for repair.
            set_value(client, selector("pdf-fill-inspector-answer"), "X" * 400)
            click(client, selector("pdf-fill-preview"))
            client.wait_for("!!document.querySelector('[data-testid=pdf-fill-error]')", label="overflow error")
            assert "width" in client.eval_js("document.querySelector('[data-testid=pdf-fill-error]').textContent").lower()
            set_value(client, selector("pdf-fill-inspector-answer"), "नमुना पाठ")

            # Replace a completed document with reused detector IDs and different
            # labels/page count/field count. Keyed rows must not retain old data.
            load_pdf(client, replacement_fixture(), "synthetic-replacement.pdf")
            client.wait_for("document.querySelector('.pdf-fill-pagination').textContent.includes('Page 1 of 2')", timeout=60, label="replacement PDF")
            client.wait_for("Array.from(document.querySelectorAll('[data-testid=pdf-fill-field-choice] span')).map(el=>el.textContent).join('|')==='Department|Project'", label="replacement sidebar labels")
            assert client.eval_js("document.querySelectorAll('[data-testid=pdf-fill-field-choice]').length===2")
            assert client.eval_js("document.querySelectorAll('[data-testid=pdf-fill-answer]').length===1 && document.querySelector('[data-testid=pdf-fill-answer]').getAttribute('aria-label')==='Department' && document.querySelector('[data-testid=pdf-fill-answer]').value===''")
            assert not client.eval_js("!!document.querySelector('[data-testid=pdf-fill-inspector-answer]')"), "Selection leaked from previous document"
            click(client, "[data-testid=pdf-fill-field-choice]:nth-child(2)")
            client.wait_for("document.querySelector('.pdf-fill-pagination').textContent.includes('Page 2 of 2') && document.querySelector('[data-testid=pdf-fill-answer]')?.getAttribute('aria-label')==='Project'", label="replacement page metadata")
            set_value(client, selector("pdf-fill-inspector-answer"), "Demo Project")
            load_pdf(client, source_bytes, "synthetic-form.pdf")
            client.wait_for("document.querySelector('.pdf-fill-pagination').textContent.includes('Page 1 of 1') && document.querySelector('textarea[aria-label=\"Name\"]')?.value===''", timeout=60, label="replace back to original fixture")
            assert client.eval_js(f"document.querySelectorAll('[data-testid=pdf-fill-answer]').length==={count}")
            assert client.eval_js("Array.from(document.querySelectorAll('[data-testid=pdf-fill-field-choice] span')).some(el=>el.textContent==='Name')")
            assert not client.eval_js("document.querySelector('.pdf-fill-field-list').textContent.includes('Project')")
            print("[PASS] Replacement resets answers/selection and refreshes labels, page links and field counts")

            # The manual fallback shares the redaction tool's drag selection.
            # A canceled pointer must not create a box; a completed drag uses
            # the preview image's independent X/Y scale in PDF page points.
            click(client, selector("pdf-fill-add"))
            client.eval_js("""(() => {
              const page=document.querySelector('[data-testid=pdf-fill-page]');
              const r=page.querySelector('img').getBoundingClientRect();
              const pointer={bubbles:true,pointerId:47,button:0,clientX:r.x+r.width*.2,clientY:r.y+r.height*.3};
              page.dispatchEvent(new PointerEvent('pointerdown',pointer));
              page.dispatchEvent(new PointerEvent('pointercancel',pointer));
            })()""")
            assert client.eval_js(f"document.querySelectorAll('[data-testid=pdf-fill-answer]').length==={count} && !document.querySelector('[data-testid=pdf-fill-placement]')"), "Canceled placement created a field"
            drag_points = client.eval_js("""(() => {
              const page=document.querySelector('[data-testid=pdf-fill-page]');
              page.scrollIntoView({block:'start'});
              const r=page.querySelector('img').getBoundingClientRect();
              return {start:{x:r.x+r.width*.2,y:r.y+r.height*.3},end:{x:r.x+r.width*.55,y:r.y+r.height*.35}};
            })()""")
            client.send("Input.dispatchMouseEvent", {"type":"mousePressed","button":"left","buttons":1,"clickCount":1,**drag_points["start"]})
            client.send("Input.dispatchMouseEvent", {"type":"mouseMoved","button":"left","buttons":1,**drag_points["end"]})
            client.send("Input.dispatchMouseEvent", {"type":"mouseReleased","button":"left","buttons":0,"clickCount":1,**drag_points["end"]})
            client.wait_for(f"document.querySelectorAll('[data-testid=pdf-fill-answer]').length==={count + 1}", label="drag-created field")
            for name, expected in [("x",122.4),("y",237.6),("width",214.2),("height",39.6)]:
                actual=float(client.eval_js(f"document.querySelector({json.dumps(selector('pdf-fill-' + name))}).value"))
                assert abs(actual-expected)<1, f"Drag geometry {name}: {actual} != {expected}"
            print("[PASS] Shared redaction-style drag creates an answer box; canceled drag creates none")

            http_requests = [r for r in client.requests if urllib.parse.urlparse(r["url"]).scheme in {"http", "https"}]
            assert all(r["method"] in {"GET", "HEAD", "OPTIONS"} for r in http_requests), "Form editor made an outgoing write request"
            for request in http_requests:
                payload = urllib.parse.unquote(request["url"] + request["body"])
                assert not any(value in payload for value in ["Demo Applicant", "Demo Project", "नमुना पाठ", "%PDF-", "synthetic-form.pdf", "synthetic-replacement.pdf"]), "Form data entered an outgoing request"
            assert not client.exceptions, f"Uncaught browser exceptions: {client.exceptions}"
            print("[PASS] Fit errors are actionable; no source or answers sent over HTTP")
            print(json.dumps({"status": "passed", "suggested_fields": count, "manual_fields": 1,
                              "replacement_regression": True, "drag_placement_regression": True,
                              "download_bytes": len(downloaded_bytes), "http_write_requests": 0,
                              "browser_exceptions": len(client.exceptions)}))
        finally:
            if client is not None:
                for page_id in opened_targets:
                    try:
                        client.send("Target.closeTarget", {"targetId": page_id})
                    except Exception:
                        pass
                if target_id:
                    try:
                        client.send("Target.closeTarget", {"targetId": target_id})
                    except Exception:
                        pass
                client.close()
            if chrome is not None:
                chrome.terminate()
                try:
                    chrome.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    chrome.kill()
                    chrome.wait(timeout=3)


def main():
    parser = argparse.ArgumentParser(description="Synthetic local PDF form editor E2E")
    parser.add_argument("--app-url", default="http://127.0.0.1:8794")
    parser.add_argument("--cdp-url")
    parser.add_argument("--fixture", default="target/form-fill-demo/synthetic-form.pdf")
    parser.add_argument("--akshar-bin", default="target/debug/akshar")
    parser.add_argument("--screenshot")
    run(parser.parse_args())


if __name__ == "__main__":
    main()
