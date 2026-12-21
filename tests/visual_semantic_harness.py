# /// script
# requires-python = ">=3.11"
# dependencies = [
#     "pymupdf>=1.24.0",
# ]
# ///
"""Visual-semantic verification harness comparing original PDFs against akshar's parsed output.

Runs two complementary checks so the parsed document matches what a human reads:
  1. Pure-Rust render-to-render perceptual visual diff (`akshar verify-visual`),
     comparing `hayro`-rendered original PDF crops vs `krilla`-re-rendered parsed Unicode
     (word-gap/shirorekha breaks, Devanagari 3-band matra zones, local-shift glyph shape,
     and tight-ink aspect ratio), with optional side-by-side HTML diff report.
  2. Optional Vision-LLM human-reading oracle (`--vlm-url` + `--vlm-model`, e.g. local
     `llama-server` Qwen-VL or OpenAI-compatible Vision API) that reads cropped PDF lines
     directly from pixels and checks Devanagari Character Error Rate (CER) & Word Error Rate (WER)
     against `akshar`'s extracted Unicode text.

Usage:
  uv run --script tests/visual_semantic_harness.py --pdf path/to/doc.pdf --pages 1-3 --report-html /tmp/visual.html
  uv run --script tests/visual_semantic_harness.py --pdf path/to/doc.pdf --pages 1-2 \\
      --vlm-url http://127.0.0.1:8080/v1 --vlm-model Qwen2.5-VL --vlm-max-blocks 8
"""

import argparse
import base64
import json
import os
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

import pymupdf  # Used only for optional VLM crop generation in this dev harness


def normalize_semantic_text(text: str) -> str:
    out = []
    prev_space = True
    for ch in text:
        if ch in ("\u00a0", "\t", "\r", "\n") or ("\u2000" <= ch <= "\u200a"):
            ch = " "
        elif ch in ("\u2013", "\u2014", "\u2212"):
            ch = "-"
        elif ch in ("\u2018", "\u2019"):
            ch = "'"
        elif ch in ("\u201c", "\u201d"):
            ch = '"'
        elif ch in ("\u200b", "\ufeff"):
            continue
        if ch == " ":
            if not prev_space:
                out.append(" ")
                prev_space = True
        else:
            if ch in ("।", "॥", ",", ".", ";", ":", "?", "!", ")") and out and out[-1] == " ":
                out.pop()
            out.append(ch)
            prev_space = False
    return "".join(out).strip()


def levenshtein(a, b) -> int:
    if not a:
        return len(b)
    if not b:
        return len(a)
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, start=1):
        curr = [i] + [0] * len(b)
        for j, cb in enumerate(b, start=1):
            cost = 0 if ca == cb else 1
            curr[j] = min(prev[j] + 1, curr[j - 1] + 1, prev[j - 1] + cost)
        prev = curr
    return prev[-1]


def semantic_text_metrics(expected: str, parsed: str) -> dict:
    na = normalize_semantic_text(expected)
    nb = normalize_semantic_text(parsed)
    ca, cb = list(na), list(nb)
    wa, wb = na.split(), nb.split()
    sa = [c for c in ca if not c.isspace()]
    sb = [c for c in cb if not c.isspace()]

    char_sim = 1.0 - (levenshtein(ca, cb) / max(len(ca), len(cb), 1))
    word_sim = 1.0 - (levenshtein(wa, wb) / max(len(wa), len(wb), 1))
    spaceless_sim = 1.0 - (levenshtein(sa, sb) / max(len(sa), len(sb), 1))
    return {
        "char_similarity": round(char_sim, 4),
        "word_similarity": round(word_sim, 4),
        "spaceless_char_similarity": round(spaceless_sim, 4),
        "semantic_score": round(0.6 * char_sim + 0.4 * word_sim, 4),
        "missing_space_suspected": spaceless_sim >= 0.90 and word_sim < 0.65 and abs(len(wa) - len(wb)) >= 2,
    }


def query_vlm_ocr(vlm_url: str, api_key: str, model: str, png_bytes: bytes) -> str:
    b64 = base64.b64encode(png_bytes).decode("ascii")
    payload = {
        "model": model,
        "temperature": 0.0,
        "max_tokens": 256,
        "messages": [
            {
                "role": "system",
                "content": (
                    "Read the text in this cropped PDF line exactly as a human reads it. "
                    "Preserve exact Devanagari letters, matras, word spaces, Devanagari vs Arabic numerals, "
                    "and inline English. Output ONLY the transcribed line with no commentary."
                ),
            },
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": "Transcribe this single PDF line verbatim:"},
                    {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{b64}"}},
                ],
            },
        ],
    }
    url = vlm_url.rstrip("/")
    if not url.endswith("/chat/completions"):
        url = f"{url}/chat/completions"
    headers = {"Content-Type": "application/json"}
    if api_key:
        headers["Authorization"] = f"Bearer {api_key}"
    req = urllib.request.Request(url, data=json.dumps(payload).encode("utf-8"), headers=headers)
    with urllib.request.urlopen(req, timeout=60) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return data["choices"][0]["message"]["content"].strip()


def find_akshar_bin(repo_root: Path, explicit: str | None) -> list[str]:
    if explicit:
        return [explicit]
    for candidate in [
        repo_root / "target" / "release" / "akshar",
        repo_root / "target" / "debug" / "akshar",
    ]:
        if candidate.exists():
            return [str(candidate)]
    return ["cargo", "run", "--quiet", "-p", "akshar-cli", "--"]


def main() -> int:
    parser = argparse.ArgumentParser(description="akshar visual-semantic PDF verification harness")
    parser.add_argument("--pdf", required=True, help="Path to PDF to verify")
    parser.add_argument("--pages", default=None, help="1-based page list/ranges, e.g. 1-3,10")
    parser.add_argument("--max-blocks-per-page", type=int, default=None)
    parser.add_argument("--dpi", type=float, default=180.0)
    parser.add_argument("--min-score", type=float, default=0.62)
    parser.add_argument("--report-html", default=None, help="Output HTML side-by-side visual diff report")
    parser.add_argument("--akshar-bin", default=None, help="Path to compiled akshar CLI binary")
    parser.add_argument("--vlm-url", default=os.environ.get("AKSHAR_OPENAI_BASE_URL"))
    parser.add_argument("--vlm-model", default=os.environ.get("AKSHAR_VISION_MODEL"))
    parser.add_argument("--vlm-api-key", default=os.environ.get("AKSHAR_OPENAI_API_KEY", ""))
    parser.add_argument("--vlm-max-blocks", type=int, default=6, help="Max lowest-scoring blocks to cross-check with VLM")
    parser.add_argument("--vlm-min-semantic", type=float, default=0.80)
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    pdf_path = Path(args.pdf).resolve()
    if not pdf_path.exists():
        print(f"ERROR: PDF not found: {pdf_path}", file=sys.stderr)
        return 2

    with tempfile.NamedTemporaryFile(suffix=".json", delete=False) as jf:
        json_path = Path(jf.name)

    try:
        cmd = [
            *find_akshar_bin(repo_root, args.akshar_bin),
            "verify-visual",
            str(pdf_path),
            "--dpi",
            str(args.dpi),
            "--min-score",
            str(args.min_score),
            "--json-out",
            str(json_path),
        ]
        if args.pages:
            cmd.extend(["--pages", args.pages])
        if args.max_blocks_per_page is not None:
            cmd.extend(["--max-blocks-per-page", str(args.max_blocks_per_page)])
        if args.report_html:
            cmd.extend(["--report-html", args.report_html])

        proc = subprocess.run(cmd, cwd=repo_root)
        if not json_path.exists() or json_path.stat().st_size == 0:
            return proc.returncode or 1

        report = json.loads(json_path.read_text(encoding="utf-8"))
        exit_code = proc.returncode

        # Optional Layer 2: Vision-LLM human-reading oracle on lowest-scoring blocks
        if args.vlm_url and args.vlm_model:
            all_blocks = [
                b
                for p in report.get("pages", [])
                for b in p.get("blocks", [])
                if b.get("verdict") != "skipped" and len(b.get("parsed_text", "").strip()) >= 4
            ]
            all_blocks.sort(key=lambda b: b["visual_score"])
            selected = all_blocks[: args.vlm_max_blocks]
            print(f"\n[VLM Oracle] Cross-checking {len(selected)} lowest-scoring block(s) with {args.vlm_model}...")
            doc = pymupdf.open(str(pdf_path))
            vlm_scores = []
            for blk in selected:
                page = doc[blk["page_number"] - 1]
                bb = blk["bbox"]
                rect = pymupdf.Rect(
                    max(0.0, (bb["x0"] - 0.006) * page.rect.width),
                    max(0.0, (bb["y0"] - 0.006) * page.rect.height),
                    min(page.rect.width, (bb["x1"] + 0.006) * page.rect.width),
                    min(page.rect.height, (bb["y1"] + 0.006) * page.rect.height),
                )
                pix = page.get_pixmap(clip=rect, dpi=220)
                human_read = query_vlm_ocr(args.vlm_url, args.vlm_api_key, args.vlm_model, pix.tobytes("png"))
                sem = semantic_text_metrics(human_read, blk["parsed_text"])
                vlm_scores.append(sem["semantic_score"])
                status = "PASS" if sem["semantic_score"] >= args.vlm_min_semantic else "FAIL"
                print(
                    f"  [{status}] p.{blk['page_number']}#{blk['block_order']} "
                    f"visual={blk['visual_score']:.3f} semantic={sem['semantic_score']:.3f} "
                    f"(char={sem['char_similarity']:.3f} word={sem['word_similarity']:.3f})"
                )
                if status == "FAIL":
                    print(f"    VLM read : {human_read}")
                    print(f"    akshar   : {blk['parsed_text']}")
            doc.close()
            if vlm_scores:
                mean_vlm = sum(vlm_scores) / len(vlm_scores)
                print(f"[VLM Oracle] Mean human-reading semantic similarity: {mean_vlm:.3f}")
                if mean_vlm < args.vlm_min_semantic:
                    exit_code = 1

        return exit_code
    finally:
        if json_path.exists():
            json_path.unlink()


if __name__ == "__main__":
    raise SystemExit(main())
