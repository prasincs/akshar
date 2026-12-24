#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = [
#   "pillow>=11.0",
# ]
# ///
"""
Side-by-side benchmark comparing akshar's pure-Rust `image-preprocess` pipeline
against containerized Tesseract OCR (`nep+eng`), preferring Apple `container`
on macOS (with fallback to `docker`, `podman`, or native `tesseract`).

Keeps `akshar` 100% pure Rust (zero C++ deps in Cargo).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

from PIL import Image, ImageDraw, ImageFont

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_IMAGE_TAG = "akshar-tesseract:local"

RUST_HELPER_CARGO_TOML = """\
[package]
name = "akshar-ocr-bench-helper"
version = "0.1.0"
edition = "2024"

[dependencies]
akshar-types = {{ path = "{akshar_types_path}", features = ["image-preprocess"] }}
"""

RUST_HELPER_MAIN_RS = """\
use std::env;
use std::fs;
use std::path::Path;
use std::time::Instant;

use akshar_types::{
    AutoCropMode, detect_document_crop_rgba, detect_document_quad_rgba,
    detect_text_line_bboxes_rgba, estimate_deskew_angle_rgba, rotate_rgba_bilinear,
    sauvola_binarize_rgba, suppress_stamps_rgba, warp_perspective_rgba,
};

fn crop_rgba(src: &[u8], w: usize, _h: usize, x0: usize, y0: usize, cw: usize, ch: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(cw * ch * 4);
    for y in y0..(y0 + ch) {
        let row = (y * w + x0) * 4;
        out.extend_from_slice(&src[row..row + cw * 4]);
    }
    out
}

fn write_raw(path: &Path, w: usize, h: usize, rgba: &[u8]) {
    let mut buf = Vec::with_capacity(8 + rgba.len());
    buf.extend_from_slice(&(w as u32).to_le_bytes());
    buf.extend_from_slice(&(h as u32).to_le_bytes());
    buf.extend_from_slice(rgba);
    fs::write(path, buf).expect("write raw output");
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: akshar-ocr-bench-helper <input.raw> <out_dir>");
        std::process::exit(2);
    }
    let data = fs::read(&args[1]).expect("read raw input");
    let out_dir = Path::new(&args[2]);
    let w = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let h = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let rgba = &data[8..];
    assert_eq!(rgba.len(), w * h * 4, "RGBA byte length mismatch");

    let t0 = Instant::now();
    let crop = detect_document_crop_rgba(rgba, w, h, AutoCropMode::Sheet);
    let crop_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let (cx, cy, cw_u, ch_u) = crop.to_pixels(w as u32, h as u32);
    let (cx, cy, cw, ch) = (cx as usize, cy as usize, cw_u as usize, ch_u as usize);
    let cropped = crop_rgba(rgba, w, h, cx, cy, cw, ch);
    write_raw(&out_dir.join("crop_sheet.raw"), cw, ch, &cropped);

    let t1 = Instant::now();
    let muted = suppress_stamps_rgba(&cropped, cw, ch);
    let stamp_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    let deskew_deg = estimate_deskew_angle_rgba(&muted, cw, ch, 12.0);
    let deskew_est_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    let deskew_color = if deskew_deg.abs() >= 0.15 {
        rotate_rgba_bilinear(&cropped, cw, ch, deskew_deg)
    } else {
        cropped.clone()
    };
    let rotate_ms = t3.elapsed().as_secs_f64() * 1000.0;
    write_raw(&out_dir.join("deskew_color.raw"), cw, ch, &deskew_color);

    let muted_deskew = if deskew_deg.abs() >= 0.15 {
        rotate_rgba_bilinear(&muted, cw, ch, deskew_deg)
    } else {
        muted.clone()
    };
    write_raw(&out_dir.join("stamp_muted.raw"), cw, ch, &muted_deskew);

    let rad = (cw.min(ch) / 40).clamp(10, 28);
    let t4 = Instant::now();
    let ocr_bw = sauvola_binarize_rgba(&muted_deskew, cw, ch, rad, 0.22);
    let sauvola_ms = t4.elapsed().as_secs_f64() * 1000.0;
    write_raw(&out_dir.join("ocr_bw.raw"), cw, ch, &ocr_bw);

    let t5 = Instant::now();
    let lines = detect_text_line_bboxes_rgba(&ocr_bw, cw, ch);
    let lines_ms = t5.elapsed().as_secs_f64() * 1000.0;

    let t6 = Instant::now();
    let quad = detect_document_quad_rgba(rgba, w, h);
    let quad_ms = t6.elapsed().as_secs_f64() * 1000.0;

    let t7 = Instant::now();
    let warped = warp_perspective_rgba(rgba, w, h, quad, cw, ch);
    let warp_ms = t7.elapsed().as_secs_f64() * 1000.0;
    let warped_muted = suppress_stamps_rgba(&warped, cw, ch);
    let warped_bw = sauvola_binarize_rgba(&warped_muted, cw, ch, rad, 0.22);
    write_raw(&out_dir.join("perspective_ocr_bw.raw"), cw, ch, &warped_bw);

    println!(
        r#"{{"input_w":{w},"input_h":{h},"crop_w":{cw},"crop_h":{ch},"crop_box":[{:.4},{:.4},{:.4},{:.4}],"deskew_deg":{deskew_deg:.3},"detected_lines":{},"sauvola_radius":{rad},"timings_ms":{{"crop_sheet":{crop_ms:.2},"suppress_stamps":{stamp_ms:.2},"estimate_deskew":{deskew_est_ms:.2},"rotate_bilinear":{rotate_ms:.2},"sauvola_binarize":{sauvola_ms:.2},"detect_lines":{lines_ms:.2},"detect_quad":{quad_ms:.2},"warp_perspective":{warp_ms:.2}}}}}"#,
        crop.x0, crop.y0, crop.x1, crop.y1, lines.len()
    );
}
"""


@dataclass
class VariantResult:
    variant: str
    preprocess_ms: float
    ocr_median_ms: float
    ocr_min_ms: float
    ocr_max_ms: float
    chars: int
    words: int
    devanagari_chars: int
    devanagari_pct: float
    width: int
    height: int
    sample: str | None = None


def resolve_runtime(requested: str) -> tuple[str, str]:
    candidates: list[str]
    if requested == "auto":
        candidates = ["container", "docker", "podman", "native"]
    else:
        candidates = [requested]

    for name in candidates:
        binary = "tesseract" if name == "native" else name
        found = shutil.which(binary)
        if not found and name == "container" and Path("/usr/local/bin/container").exists():
            found = "/usr/local/bin/container"
        if found:
            return name, found

    raise RuntimeError(
        f"No OCR runtime found for --runtime={requested}. "
        "Install Apple `container` (macOS), `docker`, `podman`, or native `tesseract`."
    )


def ensure_container_image(runtime: str, binary: str, image_tag: str) -> None:
    if runtime == "native":
        return
    if runtime == "container":
        proc = subprocess.run(
            [binary, "image", "inspect", image_tag],
            capture_output=True,
            text=True,
            check=False,
        )
    else:
        proc = subprocess.run(
            [binary, "image", "inspect", image_tag],
            capture_output=True,
            text=True,
            check=False,
        )
    if proc.returncode != 0:
        build_hint = (
            f"{binary} build -t {image_tag} "
            f"-f containers/tesseract-ocr/Containerfile containers/tesseract-ocr"
        )
        raise RuntimeError(f"Container image '{image_tag}' not found. Build it first:\n  {build_hint}")


def build_ocr_cmd(
    runtime: str,
    binary: str,
    image_tag: str,
    work_dir: Path,
    filename: str,
    langs: str,
    psm: int,
) -> list[str]:
    if runtime == "native":
        return [binary, str(work_dir / filename), "stdout", "-l", langs, "--psm", str(psm)]
    return [
        binary,
        "run",
        "--rm",
        "-v",
        f"{work_dir}:/work:ro",
        image_tag,
        f"/work/{filename}",
        "stdout",
        "-l",
        langs,
        "--psm",
        str(psm),
    ]


def measure_runtime_overhead(runtime: str, binary: str, image_tag: str) -> tuple[float, str]:
    if runtime == "native":
        cmd = [binary, "--version"]
    else:
        cmd = [binary, "run", "--rm", image_tag, "--version"]
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, capture_output=True, text=True, check=True)
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    first_line = (proc.stdout or proc.stderr).strip().splitlines()[0]
    return elapsed_ms, first_line


def create_synthetic_fixture(out_path: Path) -> None:
    """Create a zero-PII synthetic parchment+border+red-seal fixture for smoke testing."""
    w, h = 1200, 900
    img = Image.new("RGB", (w, h), (38, 42, 46))
    draw = ImageDraw.Draw(img)
    # Warm parchment sheet inside dark scanner margin
    draw.rectangle([70, 50, 1020, 810], fill=(232, 214, 178))
    # Cool-white ruler strip on right margin
    draw.rectangle([1055, 50, 1150, 810], fill=(242, 245, 248))
    for y in range(70, 790, 24):
        draw.line([1055, y, 1085, y], fill=(40, 40, 40), width=2)

    font_path = None
    for candidate in (
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ):
        if Path(candidate).exists():
            font_path = candidate
            break
    font_lg = ImageFont.truetype(font_path, 42) if font_path else ImageFont.load_default()
    font_md = ImageFont.truetype(font_path, 28) if font_path else ImageFont.load_default()

    draw.text((130, 110), "AKSHAR ARCHIVAL OCR SMOKE TEST", fill=(188, 48, 44), font=font_lg)
    lines = [
        "1. Pure-Rust auto-crop removes dark borders and calibration rulers.",
        "2. Full-color archival imports preserve red headings and stamps.",
        "3. OCR-cleaned derivatives run stamp suppression and Sauvola B&W.",
        "4. Notice No. 2083/084 | Page 1 of 1 | Synthetic Zero-PII Fixture.",
    ]
    y = 220
    for line in lines:
        draw.text((130, y), line, fill=(28, 28, 28), font=font_md)
        y += 82
    # Red circular seal overlapping lower-right region
    draw.ellipse([740, 560, 910, 730], outline=(188, 48, 44), width=6)
    draw.text((775, 628), "SEAL", fill=(188, 48, 44), font=font_lg)

    # Apply subtle 1.5° tilt so deskew exercises bilinear rotation
    tilted = img.rotate(1.5, resample=Image.Resampling.BICUBIC, fillcolor=(38, 42, 46))
    tilted.save(out_path, format="PNG")


def write_raw_rgba(img: Image.Image, path: Path) -> None:
    rgba = img.convert("RGBA")
    w, h = rgba.size
    with path.open("wb") as f:
        f.write(w.to_bytes(4, "little"))
        f.write(h.to_bytes(4, "little"))
        f.write(rgba.tobytes())


def read_raw_to_png(raw_path: Path, png_path: Path) -> tuple[int, int]:
    data = raw_path.read_bytes()
    w = int.from_bytes(data[0:4], "little")
    h = int.from_bytes(data[4:8], "little")
    img = Image.frombytes("RGBA", (w, h), data[8:]).convert("RGB")
    img.save(png_path, format="PNG")
    return w, h


def run_rust_preprocess(src_img: Image.Image, out_dir: Path) -> tuple[dict[str, Any], list[tuple[str, Path, float]]]:
    akshar_types_path = REPO_ROOT / "crates" / "akshar-types"
    cargo_bin = shutil.which("cargo") or str(Path.home() / ".cargo" / "bin" / "cargo")
    if not Path(cargo_bin).exists():
        raise RuntimeError("`cargo` not found; pass --skip-preprocess or install Rust toolchain.")

    helper_dir = out_dir / "_rust_helper"
    (helper_dir / "src").mkdir(parents=True, exist_ok=True)
    (helper_dir / "Cargo.toml").write_text(
        RUST_HELPER_CARGO_TOML.format(akshar_types_path=str(akshar_types_path).replace("\\", "\\\\")),
        encoding="utf-8",
    )
    (helper_dir / "src" / "main.rs").write_text(RUST_HELPER_MAIN_RS, encoding="utf-8")

    # Use a dedicated temp target dir so the workspace target dir and lockfile stay untouched,
    # and build offline first (falling back only if needed).
    target_dir = Path(tempfile.gettempdir()) / "akshar-ocr-bench-target"
    build_cmd = [
        cargo_bin,
        "build",
        "--release",
        "--offline",
        "--manifest-path",
        str(helper_dir / "Cargo.toml"),
        "--target-dir",
        str(target_dir),
    ]
    subprocess.run(build_cmd, check=True, stdout=subprocess.DEVNULL)
    helper_bin = target_dir / "release" / "akshar-ocr-bench-helper"

    raw_in = out_dir / "input.raw"
    write_raw_rgba(src_img, raw_in)
    proc = subprocess.run([str(helper_bin), str(raw_in), str(out_dir)], capture_output=True, text=True, check=True)
    meta = json.loads(proc.stdout.strip())
    tm = meta["timings_ms"]

    specs = [
        ("crop_sheet", tm["crop_sheet"]),
        ("deskew_color", tm["crop_sheet"] + tm["suppress_stamps"] + tm["estimate_deskew"] + tm["rotate_bilinear"]),
        ("stamp_muted", tm["crop_sheet"] + tm["suppress_stamps"] + tm["estimate_deskew"] + tm["rotate_bilinear"]),
        (
            "ocr_bw",
            tm["crop_sheet"]
            + tm["suppress_stamps"]
            + tm["estimate_deskew"]
            + tm["rotate_bilinear"]
            + tm["sauvola_binarize"],
        ),
        (
            "perspective_ocr_bw",
            tm["detect_quad"] + tm["warp_perspective"] + tm["suppress_stamps"] + tm["sauvola_binarize"],
        ),
    ]
    variants: list[tuple[str, Path, float]] = []
    for name, ms in specs:
        png_path = out_dir / f"{name}.png"
        read_raw_to_png(out_dir / f"{name}.raw", png_path)
        variants.append((name, png_path, ms))
    return meta, variants


def analyze_text(text: str) -> tuple[int, int, int, float]:
    non_ws = [ch for ch in text if not ch.isspace()]
    devanagari = sum(1 for ch in non_ws if 0x0900 <= ord(ch) <= 0x097F)
    pct = (devanagari * 100.0 / len(non_ws)) if non_ws else 0.0
    words = len(text.split())
    return len(text.strip()), words, devanagari, pct


def benchmark_variant(
    runtime: str,
    binary: str,
    image_tag: str,
    work_dir: Path,
    variant: str,
    png_path: Path,
    preprocess_ms: float,
    langs: str,
    psm: int,
    runs: int,
    show_sample: bool,
) -> tuple[VariantResult, str]:
    with Image.open(png_path) as im:
        w, h = im.size
    cmd = build_ocr_cmd(runtime, binary, image_tag, work_dir, png_path.name, langs, psm)
    timings: list[float] = []
    text = ""
    for _ in range(runs):
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, capture_output=True, text=True, check=True)
        timings.append((time.perf_counter() - t0) * 1000.0)
        text = proc.stdout
    chars, words, dev_chars, dev_pct = analyze_text(text)
    sample = None
    if show_sample:
        collapsed = " ".join(text.split())
        sample = collapsed[:160] + ("…" if len(collapsed) > 160 else "")
    res = VariantResult(
        variant=variant,
        preprocess_ms=round(preprocess_ms, 2),
        ocr_median_ms=round(statistics.median(timings), 1),
        ocr_min_ms=round(min(timings), 1),
        ocr_max_ms=round(max(timings), 1),
        chars=chars,
        words=words,
        devanagari_chars=dev_chars,
        devanagari_pct=round(dev_pct, 1),
        width=w,
        height=h,
        sample=sample,
    )
    return res, text


def format_markdown(
    runtime: str,
    version_line: str,
    overhead_ms: float,
    langs: str,
    psm: int,
    runs: int,
    image_label: str,
    meta: dict[str, Any] | None,
    results: list[VariantResult],
) -> str:
    lines = [
        f"## OCR Benchmark: Pure-Rust Preprocessing vs Tesseract ({runtime})",
        "",
        f"- **Input:** `{image_label}`",
        f"- **Engine:** `{version_line}` (`-l {langs} --psm {psm}`, median of `{runs}` runs)",
        f"- **Container/process overhead (`--version`):** `{overhead_ms:.1f} ms`",
    ]
    if meta:
        tm = meta["timings_ms"]
        lines.append(
            f"- **Pure-Rust stages:** crop `{tm['crop_sheet']:.2f} ms` · "
            f"quad `{tm['detect_quad']:.2f} ms` · warp `{tm['warp_perspective']:.2f} ms` · "
            f"stamp-mute `{tm['suppress_stamps']:.2f} ms` · deskew-est `{tm['estimate_deskew']:.2f} ms` "
            f"(`{meta['deskew_deg']:+.2f}°`) · rotate `{tm['rotate_bilinear']:.2f} ms` · "
            f"Sauvola(r={meta['sauvola_radius']}) `{tm['sauvola_binarize']:.2f} ms` · "
            f"lines `{tm['detect_lines']:.2f} ms` (`{meta['detected_lines']}` boxes)"
        )
    lines.extend(
        [
            "",
            "| Variant | Dimensions | Pure-Rust (ms) | Tesseract med (ms) | Min–Max (ms) | Words | Chars | Devanagari |",
            "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |",
        ]
    )
    for r in results:
        lines.append(
            f"| `{r.variant}` | {r.width}×{r.height} | {r.preprocess_ms:.2f} | "
            f"{r.ocr_median_ms:.1f} | {r.ocr_min_ms:.1f}–{r.ocr_max_ms:.1f} | "
            f"{r.words} | {r.chars} | {r.devanagari_chars} ({r.devanagari_pct:.1f}%) |"
        )
    if any(r.sample for r in results):
        lines.append("")
        lines.append("### Text Snippets")
        for r in results:
            if r.sample is not None:
                lines.append(f"- **`{r.variant}`**: {r.sample}")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Benchmark akshar pure-Rust preprocessing side-by-side with containerized Tesseract OCR."
    )
    parser.add_argument("--image", type=Path, help="Local JPG/PNG scan to benchmark (omit for synthetic smoke test).")
    parser.add_argument(
        "--runtime",
        choices=("auto", "container", "docker", "podman", "native"),
        default="auto",
        help="Container runtime or native tesseract (default: auto, prefers Apple container).",
    )
    parser.add_argument("--container-image", default=DEFAULT_IMAGE_TAG, help=f"Image tag (default: {DEFAULT_IMAGE_TAG}).")
    parser.add_argument("--langs", default="nep+eng", help="Tesseract languages (default: nep+eng).")
    parser.add_argument("--psm", type=int, default=6, help="Tesseract page segmentation mode (default: 6).")
    parser.add_argument("--runs", type=int, default=3, help="OCR runs per variant for median timing (default: 3).")
    parser.add_argument("--skip-preprocess", action="store_true", help="Benchmark only the raw input image.")
    parser.add_argument("--save-outputs", type=Path, help="Optional directory to save derivative PNGs and .txt files.")
    parser.add_argument("--json", type=Path, help="Optional path to write structured JSON results.")
    parser.add_argument("--show-sample", action="store_true", help="Print a short OCR snippet per variant.")
    args = parser.parse_args()

    if args.runs < 1:
        parser.error("--runs must be >= 1")

    runtime, binary = resolve_runtime(args.runtime)
    ensure_container_image(runtime, binary, args.container_image)
    overhead_ms, version_line = measure_runtime_overhead(runtime, binary, args.container_image)

    with tempfile.TemporaryDirectory(prefix="akshar-ocr-bench-") as tmp_str:
        work_dir = args.save_outputs.resolve() if args.save_outputs else Path(tmp_str)
        work_dir.mkdir(parents=True, exist_ok=True)

        if args.image:
            src_path = args.image.resolve()
            if not src_path.is_file():
                print(f"error: image not found: {src_path}", file=sys.stderr)
                return 2
            image_label = src_path.name
            with Image.open(src_path) as im:
                src_img = im.convert("RGB")
        else:
            image_label = "synthetic-smoke-fixture.png"
            synth_path = work_dir / "raw.png"
            create_synthetic_fixture(synth_path)
            with Image.open(synth_path) as im:
                src_img = im.convert("RGB")
            print(
                "note: no --image supplied; running synthetic English/border/seal smoke fixture "
                "(pass --image /path/to/nepali-scan.jpg for real Devanagari OCR quality).",
                file=sys.stderr,
            )

        raw_png = work_dir / "raw.png"
        src_img.save(raw_png, format="PNG")

        variants: list[tuple[str, Path, float]] = [("raw", raw_png, 0.0)]
        meta: dict[str, Any] | None = None
        if not args.skip_preprocess:
            meta, pre_variants = run_rust_preprocess(src_img, work_dir)
            variants.extend(pre_variants)

        results: list[VariantResult] = []
        for variant_name, png_path, pre_ms in variants:
            res, txt = benchmark_variant(
                runtime=runtime,
                binary=binary,
                image_tag=args.container_image,
                work_dir=work_dir,
                variant=variant_name,
                png_path=png_path,
                preprocess_ms=pre_ms,
                langs=args.langs,
                psm=args.psm,
                runs=args.runs,
                show_sample=args.show_sample,
            )
            results.append(res)
            if args.save_outputs:
                (work_dir / f"{variant_name}.txt").write_text(txt, encoding="utf-8")

        report_md = format_markdown(
            runtime=runtime,
            version_line=version_line,
            overhead_ms=overhead_ms,
            langs=args.langs,
            psm=args.psm,
            runs=args.runs,
            image_label=image_label,
            meta=meta,
            results=results,
        )
        print(report_md)

        if args.json:
            payload = {
                "runtime": runtime,
                "engine": version_line,
                "overhead_ms": round(overhead_ms, 2),
                "image": image_label,
                "langs": args.langs,
                "psm": args.psm,
                "runs": args.runs,
                "preprocess_meta": meta,
                "results": [asdict(r) for r in results],
            }
            args.json.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
