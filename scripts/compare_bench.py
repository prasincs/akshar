#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""
Compare base vs PR head akshar benchmark JSON reports and emit a Markdown summary
with GitHub Actions regression warnings.
"""

from __future__ import annotations

import argparse
import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

STICKY_MARKER = "<!-- akshar-bench-regression -->"


@dataclass(frozen=True)
class MetricSpec:
    key: str
    label: str
    unit: str
    higher_is_better: bool = False
    is_wasm: bool = False


METRIC_SPECS: tuple[MetricSpec, ...] = (
    MetricSpec("transcode_preeti_line_us", "Transcode Preeti (1 line)", "µs"),
    MetricSpec("transcode_preeti_page_us", "Transcode Preeti (3 KB page)", "µs"),
    MetricSpec("transcode_preeti_mb_s", "Transcode Preeti throughput", "MB/s", higher_is_better=True),
    MetricSpec("unicode_to_preeti_page_us", "Unicode → Preeti (page)", "µs"),
    MetricSpec("unicode_to_preeti_mb_s", "Unicode → Preeti throughput", "MB/s", higher_is_better=True),
    MetricSpec("romanized_sentence_us", "Romanized IME (sentence)", "µs"),
    MetricSpec("lint_confidence_line_us", "Confidence linter (1 line)", "µs"),
    MetricSpec("fuzzy_search_1k_ms", "Fuzzy search (1k blocks)", "ms"),
    MetricSpec("fuzzy_search_8k_ms", "Fuzzy search (8k blocks)", "ms"),
    MetricSpec("pdf_extract_7p_ms", "PDF extract (7 pages)", "ms"),
    MetricSpec("pdf_render_150dpi_1p_ms", "PDF render 150 DPI (1 page)", "ms"),
    MetricSpec("pdf_render_150dpi_7p_par_ms", "PDF render 150 DPI (7p par)", "ms"),
    MetricSpec("pdf_crop_300dpi_ms", "PDF block crop (300 DPI)", "ms"),
    MetricSpec("pdf_export_unicode_7p_ms", "PDF export Unicode (7 pages)", "ms"),
    MetricSpec("pdf_export_orig_ttf_7p_ms", "PDF export Original TTF (7p)", "ms"),
    MetricSpec("static_wasm_raw_bytes", "Static Wasm size (raw)", "bytes", is_wasm=True),
    MetricSpec("static_wasm_gzip_bytes", "Static Wasm size (gzip)", "bytes", is_wasm=True),
)

SPEC_BY_KEY: dict[str, MetricSpec] = {s.key: s for s in METRIC_SPECS}


def format_value(value: float | int, spec: MetricSpec) -> str:
    if spec.unit == "bytes":
        num = int(round(float(value)))
        if num >= 1024 * 1024:
            return f"{num / (1024 * 1024):.2f} MiB (`{num:,}` B)"
        if num >= 1024:
            return f"{num / 1024:.1f} KiB (`{num:,}` B)"
        return f"`{num:,}` B"
    return f"{float(value):.2f} {spec.unit}"


def infer_spec(key: str) -> MetricSpec:
    if key in SPEC_BY_KEY:
        return SPEC_BY_KEY[key]
    if key.endswith("_bytes"):
        return MetricSpec(key, key, "bytes", is_wasm="wasm" in key)
    if key.endswith("_mb_s"):
        return MetricSpec(key, key, "MB/s", higher_is_better=True)
    if key.endswith("_us"):
        return MetricSpec(key, key, "µs")
    if key.endswith("_ms"):
        return MetricSpec(key, key, "ms")
    return MetricSpec(key, key, "")


def load_report(path: Path) -> dict[str, Any]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or not isinstance(data.get("metrics"), dict):
        raise ValueError(f"Invalid benchmark JSON format in {path}: expected top-level 'metrics' object")
    return data


def compare_reports(
    base_report: dict[str, Any],
    head_report: dict[str, Any],
    threshold_pct: float,
    wasm_threshold_pct: float,
) -> tuple[str, list[str]]:
    base_metrics: dict[str, Any] = base_report["metrics"]
    head_metrics: dict[str, Any] = head_report["metrics"]

    ordered_keys: list[str] = [s.key for s in METRIC_SPECS if s.key in base_metrics or s.key in head_metrics]
    for extra in sorted(set(base_metrics) | set(head_metrics)):
        if extra not in ordered_keys:
            ordered_keys.append(extra)

    rows: list[str] = []
    warnings: list[str] = []
    regressions = 0
    improvements = 0

    for key in ordered_keys:
        spec = infer_spec(key)
        base_val = base_metrics.get(key)
        head_val = head_metrics.get(key)
        limit = wasm_threshold_pct if spec.is_wasm else threshold_pct
        improve_limit = 1.0 if spec.is_wasm else min(5.0, threshold_pct)

        if base_val is None and head_val is not None:
            rows.append(f"| `{key}` | — | {format_value(head_val, spec)} | — | 🆕 New |")
            continue
        if head_val is None and base_val is not None:
            rows.append(f"| `{key}` | {format_value(base_val, spec)} | — | — | ➖ Removed |")
            continue
        if base_val is None or head_val is None:
            continue

        b = float(base_val)
        h = float(head_val)
        if b == 0.0:
            delta_pct = 0.0 if h == 0.0 else 100.0
        else:
            delta_pct = ((h - b) / b) * 100.0

        delta_str = f"{delta_pct:+.2f}%"

        if spec.higher_is_better:
            is_regression = delta_pct < -limit
            is_improvement = delta_pct > improve_limit
        else:
            is_regression = delta_pct > limit
            is_improvement = delta_pct < -improve_limit

        if is_regression:
            status = "🔴 Regression"
            regressions += 1
            warnings.append(
                f"::warning title=Benchmark regression ({key})::"
                f"{spec.label} regressed by {delta_str} "
                f"({format_value(b, spec)} -> {format_value(h, spec)}, threshold {limit:.1f}%)"
            )
        elif is_improvement:
            status = "🟢 Improved"
            improvements += 1
        else:
            status = "⚪ Within noise"

        rows.append(
            f"| `{key}` | {format_value(b, spec)} | {format_value(h, spec)} | **{delta_str}** | {status} |"
        )

    base_sha = base_report.get("git_sha", "unknown")
    head_sha = head_report.get("git_sha", "unknown")
    rustc_ver = head_report.get("rustc_version", "unknown")
    os_arch = f"{head_report.get('os', 'unknown')}/{head_report.get('arch', 'unknown')}"

    if regressions > 0:
        headline = (
            f"🔴 **{regressions} benchmark regression(s) detected** "
            f"(speed threshold: `±{threshold_pct:.1f}%`, Wasm size threshold: `+{wasm_threshold_pct:.1f}%`)."
        )
    elif improvements > 0:
        headline = (
            f"🟢 **No regressions detected** ({improvements} metric(s) improved; "
            f"thresholds: speed `+{threshold_pct:.1f}%`, Wasm `+{wasm_threshold_pct:.1f}%`)."
        )
    else:
        headline = (
            f"⚪ **No regressions detected** (all metrics within noise; "
            f"thresholds: speed `+{threshold_pct:.1f}%`, Wasm `+{wasm_threshold_pct:.1f}%`)."
        )

    lines = [
        STICKY_MARKER,
        "## ⚡ Benchmark & Wasm Bundle Size Regression Check",
        "",
        headline,
        "",
        f"- **Base:** `{base_sha}` → **Head:** `{head_sha}`",
        f"- **Environment:** `{os_arch}` · `{rustc_ver}`",
        "",
        "| Metric | Base | PR Head | Delta | Status |",
        "| :--- | ---: | ---: | ---: | :--- |",
        *rows,
        "",
        "<sub>Legend: 🟢 Improved · ⚪ Within noise · 🔴 Regression (exceeds threshold). "
        "Throughput (`*_mb_s`) is higher-is-better; latency (`*_us`, `*_ms`) and size (`*_bytes`) are lower-is-better.</sub>",
        "",
    ]
    return "\n".join(lines), warnings


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Compare base and head akshar benchmark JSON reports."
    )
    parser.add_argument("--base", type=Path, required=True, help="Path to base benchmark JSON")
    parser.add_argument("--head", type=Path, required=True, help="Path to head benchmark JSON")
    parser.add_argument("--out-md", type=Path, required=True, help="Path to write Markdown summary")
    parser.add_argument(
        "--threshold-pct",
        type=float,
        default=15.0,
        help="Speed regression percentage threshold (default: 15.0)",
    )
    parser.add_argument(
        "--wasm-threshold-pct",
        type=float,
        default=5.0,
        help="Wasm bundle size regression percentage threshold (default: 5.0)",
    )
    parser.add_argument(
        "--fail-on-regression",
        action="store_true",
        help="Exit non-zero if any metric regresses beyond threshold",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    base_report = load_report(args.base)
    head_report = load_report(args.head)

    markdown, warnings = compare_reports(
        base_report=base_report,
        head_report=head_report,
        threshold_pct=args.threshold_pct,
        wasm_threshold_pct=args.wasm_threshold_pct,
    )

    args.out_md.parent.mkdir(parents=True, exist_ok=True)
    args.out_md.write_text(markdown, encoding="utf-8")

    for warning in warnings:
        print(warning)

    print(markdown)

    if args.fail_on_regression and warnings:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
