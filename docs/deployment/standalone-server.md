# Standalone Hosted Feedback Server & Scale Blueprint

Deployment guide for running `akshar serve` as a self-hosted feedback server and Tier-2 OCR worker coordinator — starting on a single host with SQLite WAL (first ~100k pages) and scaling cleanly to PostgreSQL + S3/R2 (1M+ pages).

---

## 1. Single-Host Deployment (SQLite WAL + Containers)

The single-host topology keeps zero external runtime dependencies beyond the pure-Rust `akshar` binary, SQLite in WAL mode (`busy_timeout = 5000`), and optional sidecar workers.

### Apple Container (macOS)

```bash
# 1. Build the server image
container build \
  -t akshar-feedback-server:local \
  -f containers/feedback-server/Containerfile .

# 2. Optional: build the Tesseract fallback OCR worker image
container build \
  -t akshar-tesseract:local \
  -f containers/tesseract-ocr/Containerfile containers/tesseract-ocr

# 3. Run the feedback server in public-corpus mode with admin auth
container run --rm -p 3000:3000 \
  -v /abs/path/to/akshar-data:/data \
  -e AKSHAR_ADMIN_TOKEN="replace-with-strong-random-token" \
  akshar-feedback-server:local \
  serve --host 0.0.0.0 --port 3000 --data-dir /data --public-corpus
```

### Docker Compose

```bash
export AKSHAR_ADMIN_TOKEN="$(openssl rand -hex 32)"
export AKSHAR_DATA_DIR="./akshar-data"

docker compose -f containers/feedback-server/compose.yaml up --build -d
```

Optional profiles in `containers/feedback-server/compose.yaml`:

- `--profile llama`: runs a local OpenAI-compatible `llama-server` speaking `/v1/chat/completions` on `http://llama-server:8080/v1`.
- `--profile vllm`: runs a GPU-backed `vllm` OpenAI-compatible server for higher-throughput Tier-2 VLM fallback.
- `--profile tesseract`: keeps the `akshar-tesseract:local` worker image available for CPU fallback OCR.

---

## 2. Leased Worker Queue API (`/api/jobs*`)

All job queue routes are gated by `require_private_or_admin`:

- In **private mode** (default), localhost/private access is allowed.
- In **`--public-corpus` mode**, callers **must** pass `Authorization: Bearer <AKSHAR_ADMIN_TOKEN>` (missing or invalid tokens return `403 Forbidden`).

The queue is stored in the `ocr_jobs` table inside `akshar.sqlite` (WAL + `busy_timeout = 5000`, indexed on `(status, lease_expires_at, created_at)`). Every lease, completion, and failure transition executes inside a `BEGIN IMMEDIATE` transaction.

| Endpoint | Method | Purpose |
| :--- | :---: | :--- |
| `/api/jobs` | `POST` | Enqueue a Tier-2 OCR/VLM job (`status = pending`). Validates `license_tag` in `synthetic \| public_domain \| restricted_local \| private`. |
| `/api/jobs/lease` | `POST` | Atomically reclaim expired leases & elapsed retry backoffs, then lease the oldest `pending` job (`200` with `null` if idle). |
| `/api/jobs/{id}/complete` | `POST` | Mark a leased job `done`. Rejects wrong `worker_id`, expired lease, or non-leased state with `409 Conflict`. |
| `/api/jobs/{id}/fail` | `POST` | Record failure with exponential backoff (`backoff_secs * 2^(attempts-1)`) or transition to `dead` when `attempts >= max_attempts`. |
| `/api/jobs/stats` | `GET` | Return aggregate counts (`pending`, `leased`, `done`, `failed`, `dead`, `total`). |

### Example Worker Loop

```bash
AUTH="Authorization: Bearer ${AKSHAR_ADMIN_TOKEN}"

# Enqueue a synthetic page job
curl -sS -X POST http://127.0.0.1:3000/api/jobs \
  -H "$AUTH" -H "Content-Type: application/json" \
  -d '{
    "document_id": "doc-synth-001",
    "page_number": 1,
    "bbox_json": "{\"x0\":0.05,\"y0\":0.10,\"x1\":0.95,\"y1\":0.22}",
    "backend": "tesseract",
    "license_tag": "synthetic",
    "max_attempts": 3
  }'

# Lease the oldest eligible job for 60 seconds
curl -sS -X POST http://127.0.0.1:3000/api/jobs/lease \
  -H "$AUTH" -H "Content-Type: application/json" \
  -d '{"worker_id": "worker-mac-01", "lease_secs": 60}'

# Complete the job
curl -sS -X POST http://127.0.0.1:3000/api/jobs/<JOB_ID>/complete \
  -H "$AUTH" -H "Content-Type: application/json" \
  -d '{"worker_id": "worker-mac-01", "result_text": "नेपाल सरकारको नमुना सूचना"}'

# Check queue depth
curl -sS -H "$AUTH" http://127.0.0.1:3000/api/jobs/stats
```

---

## 3. Offline `uv` LoRA / DPO Pipeline

Fine-tuning is intentionally decoupled from the pure-Rust runtime and executed offline via [`scripts/train_dpo_lora.py`](../../scripts/train_dpo_lora.py):

```bash
# Always run the validation gate first (no torch/GPU required):
uv run --no-project --script scripts/train_dpo_lora.py \
  --dry-run --input ./exports/metadata.jsonl

# Run built-in positive + negative safety checks:
uv run --no-project --script scripts/train_dpo_lora.py --self-test
```

Safety gates enforced before any dry-run success or GPU training run:

1. **Hard license allowlist:** only `synthetic` and `public_domain` records are permitted. Any `private`, `restricted_local`, missing, or unknown `license_tag` (or forbidden `doc_domain`) exits non-zero.
2. **Zero-leak `document_sha256` split check:** every record requires `document_sha256` and `split` (`train | val | test`); any document hash appearing in multiple splits exits non-zero.
3. **No raw scan text in logs:** validation errors report only line numbers, field names, license tags, split names, and truncated hash prefixes.

---

## 4. Migration Blueprint: 1M+ Pages (PostgreSQL + S3/R2)

When single-host SQLite write contention, local disk usage, or multi-region worker count outgrows one box:

| Component | Single Host (≤ 100k pages) | Scaled Cluster (1M+ pages) |
| :--- | :--- | :--- |
| **Metadata & Feedback Store** | SQLite WAL (`akshar.sqlite`) with `BEGIN IMMEDIATE` | PostgreSQL 16+ behind a shared `Store` trait; `UNIQUE(block_id, session_hash)` + `SELECT ... FOR UPDATE` for consensus |
| **Full-Text Search** | SQLite FTS5 (`blocks_fts_v2`) | Postgres `pg_trgm` / GIN + normalized Devanagari column |
| **Leased Worker Queue** | `ocr_jobs` table (`BEGIN IMMEDIATE`) | Same `ocr_jobs` schema in Postgres using `UPDATE ... WHERE id = (SELECT id FROM ocr_jobs WHERE status = 'pending' ORDER BY created_at, id FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING *` |
| **PDFs & Crop PNGs** | Local filesystem (`data_dir/pdfs`, `data_dir/cache`) | S3 / Cloudflare R2 with content-addressed keys (`pdfs/<sha256>.pdf`, `crops/<crop_sha256>.png`) |
| **Tier-0 Ingest** | Local CLI / `akshar serve` | Stateless horizontal Rust workers extracting ~1 ms/page and enqueuing only Tier-1-flagged zones |
| **Tier-2 Fallback Inference** | Local `llama-server` / CPU Tesseract container | Separate autoscaled GPU pool (`vLLM` speaking `/v1/chat/completions`) + CPU Tesseract pool polling `/api/jobs/lease` |
| **Backup & Retention** | Periodic SQLite `.backup` + volume snapshot | Postgres PITR + S3/R2 versioning; lifecycle-expire `private` artifacts separately from `public_domain` exports |

### Zero-Downtime Cutover Steps

1. Mirror uploaded PDFs and rendered crops to S3/R2 under content-addressed SHA-256 keys while keeping SQLite read/write active.
2. Provision PostgreSQL with identical `documents`, `pages`, `blocks`, `revisions`, `crowd_votes`, and `ocr_jobs` schemas (plus `FOR UPDATE SKIP LOCKED` in `lease_next_job`).
3. Backfill historical rows in read-only batches verified by per-table row counts and `document_sha256` checksums.
4. Drain `ocr_jobs` (`pending = 0, leased = 0`), switch the server flag to the Postgres backend, and point stateless workers at the load-balanced `/api/jobs/lease` endpoint.
