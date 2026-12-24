#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = [
#   "pillow>=11.0",
# ]
# ///
"""
Polite batch downloader and benchmark pipeline for archival stamped/aged
Nepali ephemera scans from the British Library Endangered Archives Programme
(EAP272/1/1, digitised by Madan Puraskar Pustakalaya) via public IIIF APIs.

STRICT PRIVACY / LICENSING NOTE:
Downloaded images, IIIF metadata, and OCR outputs are stored ONLY inside the
gitignored cache directory (`corpus-cache/eap272/` by default) for local
research benchmarking. Never commit downloaded images or redistributed copies.

Usage:
  # Download 10 Devanagari items politely and run full side-by-side benchmark:
  uv run --script scripts/bench_eap272_batch.py --count 10 --runs 1

  # Re-run benchmark offline against already-cached images (zero HTTP requests):
  uv run --script scripts/bench_eap272_batch.py --offline --runs 2
"""

from __future__ import annotations

import argparse
import hashlib
import json
import statistics
import sys
import tempfile
import time
import urllib.error
import urllib.request
from dataclasses import asdict
from pathlib import Path
from typing import Any

from PIL import Image

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent
sys.path.insert(0, str(SCRIPT_DIR))

import bench_ocr_container as bench  # noqa: E402

USER_AGENT = "akshar-bench/0.1 (pure-Rust Nepali OCR research benchmark; local cache only)"
MANIFEST_URL_TMPL = "https://eap.bl.uk/archive-file/EAP272-1-1-{item_num}/manifest"
ALL_VARIANTS = (
    "raw",
    "crop_sheet",
    "deskew_color",
    "stamp_muted",
    "ocr_bw",
    "perspective_ocr_bw",
)


def parse_item_ids(raw: str | None, start: int, count: int) -> list[int]:
    if raw:
        ids: list[int] = []
        for part in raw.split(","):
            part = part.strip()
            if not part:
                continue
            if "-" in part:
                lo_s, hi_s = part.split("-", 1)
                lo, hi = int(lo_s), int(hi_s)
                ids.extend(range(lo, hi + 1))
            else:
                ids.append(int(part))
        return ids
    return list(range(start, start + count))


def metadata_map(manifest: dict[str, Any]) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    for entry in manifest.get("metadata", []):
        label_vals = entry.get("label", {}).get("en", [])
        value_vals = entry.get("value", {}).get("en", [])
        if label_vals:
            out[label_vals[0]] = value_vals
    return out


def extract_iiif_image_url(manifest: dict[str, Any], max_dim: int) -> tuple[str | None, int | None, int | None]:
    items = manifest.get("items", [])
    if not items:
        return None, None, None
    canvas = items[0]
    pages = canvas.get("items", [])
    if not pages:
        return None, None, None
    annos = pages[0].get("items", [])
    if not annos:
        return None, None, None
    body = annos[0].get("body", {})
    w = body.get("width")
    h = body.get("height")
    services = body.get("service", [])
    if services and isinstance(services, list):
        svc_id = services[0].get("id") or services[0].get("@id")
        if svc_id:
            svc_base = str(svc_id).rstrip("/")
            # IIIF Image API 2.0/3.0 best-fit resize preserves aspect ratio and saves bandwidth.
            return f"{svc_base}/full/!{max_dim},{max_dim}/0/default.jpg", w, h
    body_id = body.get("id")
    return (str(body_id) if body_id else None), w, h


def http_get_bytes(url: str, timeout: float = 30.0) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read()


def is_devanagari_nepali(meta: dict[str, list[str]]) -> bool:
    langs = " ".join(meta.get("Language", [])).lower()
    scripts = " ".join(meta.get("Scripts", [])).lower()
    if "devanagari" in scripts:
        return True
    if "nepali" in langs and not scripts:
        return True
    return False


def download_batch(
    cache_dir: Path,
    candidate_ids: list[int] | None,
    start: int,
    count: int,
    max_probes: int,
    max_dim: int,
    delay_s: float,
    require_devanagari: bool,
) -> list[dict[str, Any]]:
    img_dir = cache_dir / "images"
    img_dir.mkdir(parents=True, exist_ok=True)
    index_path = cache_dir / "manifest_index.json"

    existing_by_id: dict[str, dict[str, Any]] = {}
    if index_path.exists():
        try:
            loaded = json.loads(index_path.read_text(encoding="utf-8"))
            for row in loaded.get("items", []):
                existing_by_id[row["id"]] = row
        except (json.JSONDecodeError, KeyError):
            pass

    selected: list[dict[str, Any]] = []
    probes = 0
    explicit_mode = candidate_ids is not None
    id_iter = iter(candidate_ids) if explicit_mode else iter(range(start, start + max_probes))

    for item_num in id_iter:
        if not explicit_mode and len(selected) >= count:
            break
        if probes >= max_probes and not explicit_mode:
            break
        item_id = f"EAP272-1-1-{item_num}"
        cached = existing_by_id.get(item_id)
        if cached and (cache_dir / cached["local_path"]).is_file():
            selected.append(cached)
            print(f"[cache] {item_id} -> {cached['local_path']}", file=sys.stderr)
            continue

        probes += 1
        if probes > 1 and delay_s > 0:
            time.sleep(delay_s)

        manifest_url = MANIFEST_URL_TMPL.format(item_num=item_num)
        try:
            raw_manifest = http_get_bytes(manifest_url)
            manifest = json.loads(raw_manifest.decode("utf-8"))
        except urllib.error.HTTPError as e:
            print(f"[skip]  {item_id}: HTTP {e.code} on manifest", file=sys.stderr)
            continue
        except (urllib.error.URLError, json.JSONDecodeError, TimeoutError) as e:
            print(f"[skip]  {item_id}: manifest error: {e}", file=sys.stderr)
            continue

        meta = metadata_map(manifest)
        if require_devanagari and not is_devanagari_nepali(meta):
            print(
                f"[skip]  {item_id}: non-Devanagari ({meta.get('Language', [])} / {meta.get('Scripts', [])})",
                file=sys.stderr,
            )
            continue

        img_url, orig_w, orig_h = extract_iiif_image_url(manifest, max_dim)
        if not img_url:
            print(f"[skip]  {item_id}: no IIIF image URL found", file=sys.stderr)
            continue

        if delay_s > 0:
            time.sleep(delay_s)

        try:
            img_bytes = http_get_bytes(img_url)
        except (urllib.error.HTTPError, urllib.error.URLError, TimeoutError) as e:
            print(f"[skip]  {item_id}: image download failed: {e}", file=sys.stderr)
            continue

        rel_path = f"images/{item_id}.jpg"
        out_path = cache_dir / rel_path
        out_path.write_bytes(img_bytes)
        sha256 = hashlib.sha256(img_bytes).hexdigest()

        record = {
            "id": item_id,
            "identifier": (meta.get("Identifier") or [f"EAP272/1/1/{item_num}"])[0],
            "title": (meta.get("Title") or [item_id])[0],
            "language": meta.get("Language", []),
            "scripts": meta.get("Scripts", []),
            "citation": (meta.get("Citation") or [""])[0],
            "source_manifest": manifest_url,
            "image_url": img_url,
            "orig_width": orig_w,
            "orig_height": orig_h,
            "local_path": rel_path,
            "bytes": len(img_bytes),
            "sha256": sha256,
        }
        existing_by_id[item_id] = record
        selected.append(record)
        print(
            f"[fetch] {item_id} ({len(img_bytes) // 1024} KiB) · {record['title'][:60]}",
            file=sys.stderr,
        )

    index_payload = {
        "schema_version": 1,
        "source": "British Library Endangered Archives Programme — EAP272/1/1 (Madan Puraskar Pustakalaya)",
        "note": "Local research cache only; never commit or redistribute downloaded images.",
        "items": sorted(existing_by_id.values(), key=lambda r: int(r["id"].rsplit("-", 1)[1])),
    }
    index_path.write_text(json.dumps(index_payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return selected


def load_cached_items(cache_dir: Path, requested_ids: list[int] | None, limit: int | None) -> list[dict[str, Any]]:
    index_path = cache_dir / "manifest_index.json"
    if not index_path.exists():
        raise RuntimeError(f"No cached manifest index at {index_path}. Run without --offline first.")
    data = json.loads(index_path.read_text(encoding="utf-8"))
    items = [r for r in data.get("items", []) if (cache_dir / r["local_path"]).is_file()]
    if requested_ids is not None:
        wanted = {f"EAP272-1-1-{n}" for n in requested_ids}
        items = [r for r in items if r["id"] in wanted]
    if limit is not None:
        items = items[:limit]
    return items


def format_batch_markdown(
    runtime: str,
    version_line: str,
    overhead_ms: float,
    langs: str,
    psm: int,
    runs: int,
    variants: list[str],
    item_reports: list[dict[str, Any]],
) -> str:
    n = len(item_reports)
    lines = [
        f"## EAP272 Batch OCR Benchmark ({n} archival scans · `{runtime}`)",
        "",
        f"- **Engine:** `{version_line}` (`-l {langs} --psm {psm}`, median of `{runs}` run(s)/variant)",
        f"- **Container/process overhead (`--version`):** `{overhead_ms:.1f} ms`",
        "- **Cache:** local gitignored `corpus-cache/` only (no images or OCR text committed)",
        "",
        "### Aggregate Summary (across all items)",
        "",
        "| Variant | Pure-Rust med (ms) | Tesseract med (ms) | Speedup vs `raw` | Total Words | Total Devanagari Chars | Mean Devanagari % |",
        "| :--- | :---: | :---: | :---: | :---: | :---: | :---: |",
    ]

    raw_meds = [
        next(v["ocr_median_ms"] for v in item["variants"] if v["variant"] == "raw")
        for item in item_reports
        if any(v["variant"] == "raw" for v in item["variants"])
    ]
    raw_med_overall = statistics.median(raw_meds) if raw_meds else 0.0

    for var in variants:
        rows = [
            next(v for v in item["variants"] if v["variant"] == var)
            for item in item_reports
            if any(v["variant"] == var for v in item["variants"])
        ]
        if not rows:
            continue
        pre_med = statistics.median(r["preprocess_ms"] for r in rows)
        ocr_med = statistics.median(r["ocr_median_ms"] for r in rows)
        speedup = f"{raw_med_overall / ocr_med:.2f}×" if ocr_med > 0 and raw_med_overall > 0 else "—"
        total_words = sum(r["words"] for r in rows)
        total_dev = sum(r["devanagari_chars"] for r in rows)
        mean_dev_pct = statistics.mean(r["devanagari_pct"] for r in rows)
        lines.append(
            f"| `{var}` | {pre_med:.2f} | {ocr_med:.1f} | {speedup} | "
            f"{total_words} | {total_dev} | {mean_dev_pct:.1f}% |"
        )

    lines.extend(
        [
            "",
            "### Per-Item Results",
            "",
            "| Item ID | Raw dims | Crop dims | Deskew | Lines | `raw` ms (Dev%) | Best variant | Best ms (Dev%) | Best Dev chars |",
            "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |",
        ]
    )
    for item in item_reports:
        meta = item.get("preprocess_meta") or {}
        by_var = {v["variant"]: v for v in item["variants"]}
        raw_v = by_var.get("raw")
        crop_v = by_var.get("crop_sheet")
        raw_dims = f"{raw_v['width']}×{raw_v['height']}" if raw_v else "—"
        crop_dims = f"{crop_v['width']}×{crop_v['height']}" if crop_v else "—"
        deskew = f"{meta['deskew_deg']:+.2f}°" if "deskew_deg" in meta else "—"
        line_cnt = str(meta.get("detected_lines", "—"))
        raw_cell = f"{raw_v['ocr_median_ms']:.0f} ({raw_v['devanagari_pct']:.1f}%)" if raw_v else "—"
        best_v = max(item["variants"], key=lambda v: (v["devanagari_chars"], -v["ocr_median_ms"]))
        best_cell = f"{best_v['ocr_median_ms']:.0f} ({best_v['devanagari_pct']:.1f}%)"
        lines.append(
            f"| `{item['id']}` | {raw_dims} | {crop_dims} | {deskew} | {line_cnt} | "
            f"{raw_cell} | `{best_v['variant']}` | {best_cell} | {best_v['devanagari_chars']} |"
        )

    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Polite EAP272 archival scan batch downloader + pure-Rust vs Tesseract benchmark."
    )
    parser.add_argument(
        "--cache-dir",
        type=Path,
        default=REPO_ROOT / "corpus-cache" / "eap272",
        help="Gitignored local cache dir (default: corpus-cache/eap272).",
    )
    parser.add_argument("--ids", help="Explicit EAP272/1/1/* numbers or ranges, e.g. '1-5,10,15'.")
    parser.add_argument("--start", type=int, default=1, help="Start item number when --ids omitted (default: 1).")
    parser.add_argument("--count", type=int, default=10, help="Target item count when --ids omitted (default: 10).")
    parser.add_argument("--max-probes", type=int, default=30, help="Max manifest probes to find Devanagari items.")
    parser.add_argument("--max-dim", type=int, default=1200, help="IIIF best-fit max dimension (default: 1200).")
    parser.add_argument("--delay", type=float, default=1.0, help="Seconds between HTTP requests (default: 1.0).")
    parser.add_argument(
        "--allow-non-devanagari",
        action="store_true",
        help="Include items whose manifest does not specify Devanagari script.",
    )
    parser.add_argument("--download-only", action="store_true", help="Download into cache without running OCR.")
    parser.add_argument("--offline", action="store_true", help="Benchmark only already-cached images (no HTTP).")
    parser.add_argument(
        "--runtime",
        choices=("auto", "container", "docker", "podman", "native"),
        default="auto",
        help="Container runtime or native tesseract (default: auto, prefers Apple container).",
    )
    parser.add_argument("--container-image", default=bench.DEFAULT_IMAGE_TAG)
    parser.add_argument("--langs", default="nep+eng")
    parser.add_argument("--psm", type=int, default=6)
    parser.add_argument("--runs", type=int, default=1, help="OCR runs per variant per image (default: 1).")
    parser.add_argument(
        "--variants",
        default=",".join(ALL_VARIANTS),
        help=f"Comma-separated variants (default: {','.join(ALL_VARIANTS)}).",
    )
    parser.add_argument("--json", type=Path, help="Output JSON report path (default: <cache-dir>/batch_report.json).")
    parser.add_argument("--markdown", type=Path, help="Optional Markdown report path.")
    args = parser.parse_args()

    variants = [v.strip() for v in args.variants.split(",") if v.strip()]
    unknown = [v for v in variants if v not in ALL_VARIANTS]
    if unknown:
        parser.error(f"Unknown variant(s): {', '.join(unknown)}")
    if args.runs < 1 or args.count < 1:
        parser.error("--runs and --count must be >= 1")

    cache_dir = args.cache_dir.resolve()
    explicit_ids = parse_item_ids(args.ids, args.start, args.count) if args.ids else None

    if args.offline:
        items = load_cached_items(cache_dir, explicit_ids, None if explicit_ids else args.count)
    else:
        items = download_batch(
            cache_dir=cache_dir,
            candidate_ids=explicit_ids,
            start=args.start,
            count=args.count,
            max_probes=args.max_probes,
            max_dim=args.max_dim,
            delay_s=args.delay,
            require_devanagari=not args.allow_non_devanagari,
        )

    if not items:
        print("error: no items available to benchmark.", file=sys.stderr)
        return 1

    print(f"Prepared {len(items)} cached EAP272 archival item(s) in {cache_dir}", file=sys.stderr)
    if args.download_only:
        return 0

    runtime, binary = bench.resolve_runtime(args.runtime)
    bench.ensure_container_image(runtime, binary, args.container_image)
    overhead_ms, version_line = bench.measure_runtime_overhead(runtime, binary, args.container_image)

    need_preprocess = any(v != "raw" for v in variants)
    item_reports: list[dict[str, Any]] = []

    for idx, item in enumerate(items, start=1):
        img_path = cache_dir / item["local_path"]
        print(f"[{idx}/{len(items)}] benchmarking {item['id']} ...", file=sys.stderr)
        with tempfile.TemporaryDirectory(prefix="akshar-eap272-") as tmp_str:
            work_dir = Path(tmp_str)
            with Image.open(img_path) as im:
                src_img = im.convert("RGB")
            raw_png = work_dir / "raw.png"
            src_img.save(raw_png, format="PNG")

            candidate_paths: dict[str, tuple[Path, float]] = {"raw": (raw_png, 0.0)}
            meta: dict[str, Any] | None = None
            if need_preprocess:
                meta, pre_variants = bench.run_rust_preprocess(src_img, work_dir)
                for name, p_path, p_ms in pre_variants:
                    candidate_paths[name] = (p_path, p_ms)

            var_results: list[dict[str, Any]] = []
            for var_name in variants:
                png_path, pre_ms = candidate_paths[var_name]
                res, _txt = bench.benchmark_variant(
                    runtime=runtime,
                    binary=binary,
                    image_tag=args.container_image,
                    work_dir=work_dir,
                    variant=var_name,
                    png_path=png_path,
                    preprocess_ms=pre_ms,
                    langs=args.langs,
                    psm=args.psm,
                    runs=args.runs,
                    show_sample=False,
                )
                var_results.append(asdict(res))

            item_reports.append(
                {
                    "id": item["id"],
                    "identifier": item["identifier"],
                    "citation": item["citation"],
                    "orig_width": item["orig_width"],
                    "orig_height": item["orig_height"],
                    "preprocess_meta": meta,
                    "variants": var_results,
                }
            )

    md = format_batch_markdown(
        runtime=runtime,
        version_line=version_line,
        overhead_ms=overhead_ms,
        langs=args.langs,
        psm=args.psm,
        runs=args.runs,
        variants=variants,
        item_reports=item_reports,
    )
    print(md)

    json_path = args.json.resolve() if args.json else (cache_dir / "batch_report.json")
    json_path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "runtime": runtime,
        "engine": version_line,
        "overhead_ms": round(overhead_ms, 2),
        "langs": args.langs,
        "psm": args.psm,
        "runs": args.runs,
        "variants": variants,
        "items": item_reports,
    }
    json_path.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    if args.markdown:
        md_path = args.markdown.resolve()
        md_path.parent.mkdir(parents=True, exist_ok=True)
        md_path.write_text(md + "\n", encoding="utf-8")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
