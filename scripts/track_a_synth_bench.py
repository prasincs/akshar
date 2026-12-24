#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""
Reproducible Track A synthetic Nepali multi-condition benchmark.

Generates 100% synthetic, zero-PII Nepali text fixtures (and optional rendered PDFs
using bundled `assets/fonts/NotoSansDevanagari*.ttf` when PyMuPDF is available via
`uv run --with pymupdf --script scripts/track_a_synth_bench.py`), evaluates each
condition through `akshar-eval compare-text --json`, and emits Markdown + JSON metrics.

Conditions:
  1. clean_unicode         - exact Unicode baseline
  2. fused_spaces          - dropped inter-word spaces
  3. reph_migration        - Devanagari reph (र्) reordering
  4. digit_script_mismatch - Devanagari (०-९) replaced with ASCII (0-9) digits
  5. typst_split_sim       - spurious mid-word splits resembling Typst text layers
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent
FONT_REGULAR = REPO_ROOT / "assets" / "fonts" / "NotoSansDevanagari-Regular.ttf"
FONT_BOLD = REPO_ROOT / "assets" / "fonts" / "NotoSansDevanagari-Bold.ttf"


@dataclass(frozen=True)
class SynthCondition:
    name: str
    description: str
    expected: str
    actual: str


SYNTH_CONDITIONS: tuple[SynthCondition, ...] = (
    SynthCondition(
        name="clean_unicode",
        description="Clean born-digital Nepali Unicode reference",
        expected="नेपाल राजपत्र भाग १ खण्ड ७४ संख्या १२ को सूचना अनुसार २०८१ सालमा कार्य सम्पन्न भयो ।",
        actual="नेपाल राजपत्र भाग १ खण्ड ७४ संख्या १२ को सूचना अनुसार २०८१ सालमा कार्य सम्पन्न भयो ।",
    ),
    SynthCondition(
        name="fused_spaces",
        description="Dropped / fused inter-word spaces across clause boundaries",
        expected="नेपाल सरकारको निर्णय अनुसार मन्त्रालयले सूचना प्रकाशित गर्यो ।",
        actual="नेपालसरकारकोनिर्णयअनुसारमन्त्रालयलेसूचनाप्रकाशितगर्यो।",
    ),
    SynthCondition(
        name="reph_migration",
        description="Devanagari reph (र्) misplaced across consonant boundaries",
        expected="अर्थ मन्त्रालयको कार्य योजना र धर्म संस्कृति सम्बन्धी निर्देशन ।",
        actual="अथर् मन्त्रालयको कायर् योजना र धमर् संस्कृति सम्बन्धी निदेर्शन ।",
    ),
    SynthCondition(
        name="digit_script_mismatch",
        description="Devanagari numerals (०-९) emitted as ASCII digits (0-9)",
        expected="मिति २०८१ साल वैशाख १५ गते दफा १२ उपदफा ३ अनुसार रु. ५०,०००।",
        actual="मिति 2081 साल वैशाख 15 गते दफा 12 उपदफा 3 अनुसार रु. 50,000।",
    ),
    SynthCondition(
        name="typst_split_sim",
        description="Spurious mid-word whitespace splits simulating Typst PDF layers",
        expected="सर्वोच्च अदालतको संवैधानिक इजलासबाट प्रशासनिक निर्णय बदर गरिएको छ ।",
        actual="सर्वो च्च अदा लतको संवै धानिक इज लासबाट प्रशा सनिक नि र्णय बदर गरि एको छ ।",
    ),
)


def sha256_file(path: Path) -> str | None:
    if not path.is_file():
        return None
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def resolve_eval_bin(explicit: Path | None) -> list[str]:
    if explicit is not None:
        return [str(explicit)]
    for candidate in (
        REPO_ROOT / "target" / "release" / "akshar-eval",
        REPO_ROOT / "target" / "debug" / "akshar-eval",
    ):
        if candidate.is_file():
            return [str(candidate)]
    return ["cargo", "run", "-q", "-p", "akshar-eval", "--"]


def maybe_write_synth_pdf(out_pdf: Path, title: str, body: str) -> bool:
    """Optionally render a synthetic PDF using bundled NotoSansDevanagari TTFs if PyMuPDF is installed."""
    try:
        import fitz  # type: ignore[import-not-found]
    except ImportError:
        return False

    if not FONT_REGULAR.is_file() or not FONT_BOLD.is_file():
        return False

    doc = fitz.open()
    page = doc.new_page(width=595, height=842)
    page.insert_font(fontname="noto_reg", fontfile=str(FONT_REGULAR))
    page.insert_font(fontname="noto_bold", fontfile=str(FONT_BOLD))
    page.insert_text((48, 84), title, fontname="noto_bold", fontsize=14)
    page.insert_textbox(
        fitz.Rect(48, 110, 547, 760),
        body,
        fontname="noto_reg",
        fontsize=12,
    )
    doc.save(str(out_pdf))
    doc.close()
    return True


def run_eval_compare(
    eval_cmd: list[str],
    expected_path: Path,
    actual_path: Path,
) -> dict[str, Any]:
    proc = subprocess.run(
        [*eval_cmd, "compare-text", "--expected", str(expected_path), "--actual", str(actual_path), "--json"],
        cwd=REPO_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(proc.stdout)


def format_markdown(summary: dict[str, Any]) -> str:
    lines = [
        "# Track A Synthetic Benchmark Summary",
        "",
        f"- **Eval Suite:** `{summary['eval_suite']}`",
        f"- **License Scope:** `{summary['license_scope']}`",
        f"- **Bundled Font (Regular):** `{summary['fonts']['regular']['path']}`",
        f"- **PDFs Rendered (PyMuPDF):** `{summary['pdfs_rendered']}`",
        "",
        "| Condition | CER (%) | WER (%) | Semantic | Dominant Error | Total Edits | Flags |",
        "| :--- | ---: | ---: | ---: | :--- | ---: | :--- |",
    ]
    for row in summary["conditions"]:
        tax = row["similarity"]["error_taxonomy"]
        dominant = tax.get("dominant_kind") or "none"
        flags = []
        if row["similarity"]["missing_space_suspected"]:
            flags.append("missing_space")
        if row["similarity"]["digit_script_mismatch"]:
            flags.append("digit_script")
        flag_str = ", ".join(flags) if flags else "—"
        lines.append(
            f"| `{row['name']}` | {row['cer'] * 100.0:.2f} | {row['wer'] * 100.0:.2f} | "
            f"{row['similarity']['semantic_score']:.4f} | `{dominant}` | {tax['total_edits']} | {flag_str} |"
        )
    return "\n".join(lines) + "\n"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Generate and evaluate Track A synthetic Nepali multi-condition fixtures."
    )
    parser.add_argument(
        "--eval-bin",
        type=Path,
        default=None,
        help="Path to prebuilt akshar-eval binary (defaults to target/{release,debug}/akshar-eval or cargo run).",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=None,
        help="Optional directory to persist generated synthetic fixture files and optional PDFs.",
    )
    parser.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Optional path to write full JSON metrics.",
    )
    parser.add_argument(
        "--md-out",
        type=Path,
        default=None,
        help="Optional path to write Markdown summary table.",
    )
    parser.add_argument(
        "--render-pdfs",
        action="store_true",
        help="Render synthetic PDFs with bundled NotoSansDevanagari*.ttf (requires PyMuPDF / `uv run --with pymupdf`).",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    eval_cmd = resolve_eval_bin(args.eval_bin)

    def execute_in(work_dir: Path) -> dict[str, Any]:
        results: list[dict[str, Any]] = []
        pdfs_rendered = 0

        for cond in SYNTH_CONDITIONS:
            cond_dir = work_dir / cond.name
            cond_dir.mkdir(parents=True, exist_ok=True)
            exp_path = cond_dir / "expected.txt"
            act_path = cond_dir / "actual.txt"
            exp_path.write_text(cond.expected + "\n", encoding="utf-8")
            act_path.write_text(cond.actual + "\n", encoding="utf-8")

            pdf_generated = False
            if args.render_pdfs:
                pdf_path = cond_dir / f"{cond.name}.pdf"
                pdf_generated = maybe_write_synth_pdf(
                    pdf_path,
                    f"Track A Synthetic Fixture: {cond.name}",
                    cond.expected,
                )
                if pdf_generated:
                    pdfs_rendered += 1

            metrics = run_eval_compare(eval_cmd, exp_path, act_path)
            results.append(
                {
                    "name": cond.name,
                    "description": cond.description,
                    "pdf_generated": pdf_generated,
                    **metrics,
                }
            )

        return {
            "eval_suite": "track_a_synth_v1",
            "license_scope": "synthetic",
            "pdfs_rendered": pdfs_rendered,
            "fonts": {
                "regular": {
                    "path": str(FONT_REGULAR.relative_to(REPO_ROOT)),
                    "sha256": sha256_file(FONT_REGULAR),
                },
                "bold": {
                    "path": str(FONT_BOLD.relative_to(REPO_ROOT)),
                    "sha256": sha256_file(FONT_BOLD),
                },
            },
            "conditions": results,
        }

    if args.out_dir is not None:
        args.out_dir.mkdir(parents=True, exist_ok=True)
        summary = execute_in(args.out_dir)
    else:
        with tempfile.TemporaryDirectory(prefix="akshar-track-a-") as tmp:
            summary = execute_in(Path(tmp))

    markdown = format_markdown(summary)
    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if args.md_out is not None:
        args.md_out.parent.mkdir(parents=True, exist_ok=True)
        args.md_out.write_text(markdown, encoding="utf-8")

    sys.stdout.write(markdown)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
