# Containerized Tesseract OCR (Side-by-Side Benchmark)

`akshar` remains **100% pure Rust** (`AGENTS.md` §3.1) with zero OpenCV or
Tesseract C++ dependencies in Cargo. This optional container image packages
upstream `tesseract-ocr` with Nepali (`nep`) and English (`eng`) traineddata so
you can benchmark OCR latency and output quality side-by-side against
`akshar-types`'s pure-Rust `image-preprocess` pipeline.

> **Important:** Tesseract outputs logical UTF-8 Devanagari text. It must **not**
> be routed through `akshar-transcode` (which decodes legacy ASCII fonts like
> Preeti/Kantipur).

## Build (Apple `container` on macOS)

```bash
container build \
  -t akshar-tesseract:local \
  -f containers/tesseract-ocr/Containerfile \
  containers/tesseract-ocr
```

(`docker build` and `podman build` accept the same `Containerfile`.)

## One-Off Run

```bash
container run --rm \
  -v /abs/path/to/scans:/work:ro \
  akshar-tesseract:local \
  /work/page.png stdout -l nep+eng --psm 6
```

## Side-by-Side Benchmark (`uv`)

Run the PEP 723 benchmark script (auto-detects Apple `container`, `docker`,
`podman`, or host `tesseract`):

```bash
# Synthetic smoke benchmark (zero PII required):
uv run --script scripts/bench_ocr_container.py

# Real local archival scan (never committed to git):
uv run --script scripts/bench_ocr_container.py \
  --image /abs/path/to/scan.jpg \
  --runs 3 \
  --langs nep+eng \
  --psm 6
```

Useful flags:

- `--runtime auto|container|docker|podman|native` — pick container runtime (prefers Apple `container`)
- `--container-image akshar-tesseract:local` — override image tag
- `--skip-preprocess` — only benchmark raw image in Tesseract
- `--save-outputs /tmp/akshar-ocr-bench` — keep derivative PNGs and `.txt` outputs for inspection
- `--json /tmp/akshar-ocr-bench.json` — emit structured JSON metrics
- `--show-sample` — print a short text snippet per variant (omitted by default to avoid echoing private scan text)

## Batch Archival Benchmark (`EAP272/1/1` via IIIF)

Download a polite, rate-limited batch of public historical Nepali ephemera scans
from the British Library Endangered Archives Programme (`EAP272/1/1`, digitised
by Madan Puraskar Pustakalaya) into gitignored `corpus-cache/eap272/` and
benchmark every preprocessing variant side-by-side:

```bash
# Download 10 Devanagari items (IIIF !1200x1200, 1s delay) and benchmark:
uv run --script scripts/bench_eap272_batch.py --count 10 --runs 1

# Re-run offline against the local cache (zero HTTP requests):
uv run --script scripts/bench_eap272_batch.py --offline --runs 2
```

Downloaded images and OCR text stay strictly inside `corpus-cache/eap272/`
and are never committed to Git.
