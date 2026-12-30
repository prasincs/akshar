#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["pymupdf==1.24.14"]
# ///
"""PDF helpers for form QA (dev tooling only; PyMuPDF never ships in production crates).

  form_pdf.py labels FORM.pdf            # text lines with top-left PDF-point boxes
  form_pdf.py render FILE.pdf OUT_DIR    # PNG per page, to read a form or check an export
  form_pdf.py gen SPEC.json FONT.ttf OUT.pdf   # synthetic form in any script (HarfBuzz shaped)
  form_pdf.py scan FORM.pdf OUT.pdf      # image-only copy, to exercise the scanned-form path

SPEC.json: {"title": "...", "rows": [{"kind": K, "label": "...", ...}]}
  K = dots | bare | line | boxes (n) | checks (options) | table (cols, n); optional label_width.
The title must say the form is synthetic. Write outputs outside the repository.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pymupdf

LEFT, RIGHT, ROW = 60, 535, 26


def labels(pdf: str):
    for page in pymupdf.open(pdf):
        print(f"--- page {page.number + 1} ({page.rect.width:.0f}x{page.rect.height:.0f} pt)")
        lines: dict[tuple[int, int], list] = {}
        for x0, y0, x1, y1, word, block, line, _ in page.get_text("words"):
            lines.setdefault((block, line), []).append((x0, y0, x1, y1, word))
        for words in sorted(lines.values(), key=lambda ws: (round(ws[0][1]), ws[0][0])):
            y0, y1 = min(w[1] for w in words), max(w[3] for w in words)
            print(f"y{y0:.0f}-{y1:.0f} | " + "  ".join(f"{w[4]}@{w[0]:.0f}-{w[2]:.0f}" for w in words))


def render(pdf: str, out_dir: str, dpi: int = 110):
    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    for page in pymupdf.open(pdf):
        dest = out / f"{Path(pdf).stem}-{page.number + 1}.png"
        page.get_pixmap(dpi=dpi).save(dest)
        print(dest)


def scan(pdf: str, out: str, dpi: int = 120):
    src, dst = pymupdf.open(pdf), pymupdf.open()
    for page in src:
        new = dst.new_page(width=page.rect.width, height=page.rect.height)
        new.insert_image(new.rect, pixmap=page.get_pixmap(dpi=dpi))
    dst.save(out)


def gen(spec_path: str, font_path: str, out: str):
    spec = json.loads(Path(spec_path).read_text(encoding="utf-8"))
    if "SYNTHETIC" not in spec["title"].upper():
        sys.exit("spec title must contain SYNTHETIC so the form cannot pass as official")
    font = Path(font_path).resolve()
    archive = pymupdf.Archive(str(font.parent))
    css = f"@font-face{{font-family:F;src:url({font.name})}} *{{font-family:F;font-size:11pt}} b{{font-size:13pt}}"
    doc = pymupdf.open()
    page = doc.new_page(width=595, height=842)

    def text(x, y, w, html, h=20):
        page.insert_htmlbox(pymupdf.Rect(x, y, x + w, y + h), html, css=css, archive=archive)

    def box(x, y, w, h):
        page.draw_rect(pymupdf.Rect(x, y, x + w, y + h), width=0.6)

    y = 50
    text(LEFT, y, RIGHT - LEFT, f"<b>{spec['title']}</b>", 24)
    y += 40
    for row in spec["rows"]:
        kind, label, lw = row["kind"], row.get("label", ""), row.get("label_width", 170)
        x = LEFT + lw
        if kind == "dots":
            text(LEFT, y, lw, label)
            text(x, y, RIGHT - x, "." * 90)
        elif kind == "bare":
            text(LEFT, y, lw, label + " :-")
        elif kind == "line":
            text(LEFT, y, lw, label + ":")
            page.draw_line((x, y + 15), (RIGHT, y + 15), width=0.6)
        elif kind == "boxes":
            text(LEFT, y, lw, label + ":")
            for i in range(row["n"]):
                box(x + i * 16, y, 16, 17)
        elif kind == "checks":
            text(LEFT, y, lw, label + ":")
            for i, option in enumerate(row["options"]):
                box(x + i * 100, y + 3, 10, 10)
                text(x + i * 100 + 14, y, 80, option)
        elif kind == "table":
            cols = row["cols"]
            cw = (RIGHT - LEFT) / len(cols)
            for r in range(row["n"] + 1):
                for c, name in enumerate(cols):
                    box(LEFT + c * cw, y, cw, 20)
                    if r == 0:
                        text(LEFT + c * cw + 3, y + 2, cw - 6, name, 18)
                y += 20
            y -= ROW
        else:
            sys.exit(f"unknown row kind: {kind}")
        y += ROW
    doc.save(out)


if __name__ == "__main__":
    commands = {"labels": labels, "render": render, "gen": gen, "scan": scan}
    if len(sys.argv) < 2 or sys.argv[1] not in commands:
        sys.exit(__doc__)
    commands[sys.argv[1]](*sys.argv[2:])
