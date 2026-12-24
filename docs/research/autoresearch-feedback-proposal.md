# Proposal: Standalone Human-Feedback & Auto-Research Flywheel

> **Status:** Draft v0.1 for review & iteration  
> **Goal:** Decouple `akshar`'s already-implemented human-feedback primitives (`crowd_votes`, `revisions`, `annotator_sessions`, `export_feedback`) and autonomous research/evaluation loop (`verify-visual`, `bench_ocr_container.py`, Akshara error taxonomy, Track A hybrid router) into a **standalone, self-hostable server + LLM improvement loop** that scales cleanly over large Nepali PDF & archival scan datasets.

---

## 1. What `akshar` Already Has vs. What Is Coupled Today

| Capability | Already Exists in `akshar` | Current Coupling / Gap |
| :--- | :--- | :--- |
| **Document / Block Store** | `documents`, `pages`, `blocks` (`raw_text`, `transcoded_text`, `vision_ocr_text`, `current_unicode_text`, `font_fingerprint`, `is_honeypot`, `honeypot_gold_text`) + `blocks_fts_v2` in `crates/akshar-cli/src/db.rs` | Single-node bundled SQLite tied to `akshar-cli`; no job queue or worker leasing for large corpora. |
| **Human Feedback & Crowd RLHF** | `revisions`, `annotator_sessions` (`trust_score`, honeypot accuracy), `crowd_votes` (`candidate_chosen`, `proposed_text`, `font_override`, `failure_tags_json`), `/api/arena/{next,vote,stats}` | **Issue [#42](https://github.com/prasincs/akshar/issues/42) (deferred):** lacks transactional consensus, `UNIQUE(block_id, session_hash)` vote guard, and immutable `VerifiedGold` lock. No active-learning uncertainty sampling. |
| **Online Learning** | `load_verified_fingerprints()` feeds verified font-fingerprint overrides back into ingestion (`crates/akshar-cli/src/server.rs`) | Only learns font fingerprints; does not yet feed corrections back into **LLM retrieval (`CharBM25`)**, **transcoder regression checks**, or **OCR routing thresholds**. |
| **Dataset Export** | `akshar export-feedback` (`crates/akshar-cli/src/export_feedback.rs`) emits `community_regressions.jsonl` + `fingerprints.json` (`--target rust-tests`) and multimodal DPO/SFT `HfPreferenceRecord` + 300-DPI PNG crops (`--target hf-preference`) | Batch CLI only; no versioned dataset snapshots, train/val/test split hygiene by `document_id`/`sha256`, or PII/license gate tags. |
| **Automated Evaluation** | `verify-visual` (`visual_verify.rs`), `python_oracle.rs`, `pymupdf_oracle.rs`, `bench_ocr_container.py`, `bench_eap272_batch.py`, `compare_bench.py` | Scattered across CLI, tests, and `uv` scripts; no unified experiment runner, metric ledger, or auto-promote/reject gate. |
| **LLM Execution** | `akshar-llm` (OpenAI-compatible + Anthropic Messages + local `llama-server` GGUF manager) | Single synchronous request per block; no batched worker pool, prompt versioning, structured error-budget logging, or model-registry A/B routing. |

---

## 2. Proposed Architecture (Two Reusable Modules + Thin Hosts)

Keep `akshar`'s core rule (**100% Pure Rust runtime, `edition = "2024"`, dual-target native + Wasm**), extracting two cleanly bounded subsystems while keeping Python strictly in offline ML training / evaluation scripts (`uv` PEP 723):

```mermaid
flowchart TB
    subgraph Ingest["1. Corpus Intake & Routing"]
        S3["Corpus Store (Local FS / S3 / HF)"]
        EXT["akshar-pdf (fast text layer ~1 ms/p)"]
        GATE["Quality Gate (Confidence + CMap + Ink Density + verify-visual)"]
        OCR["Fallback Workers (Tesseract Container / VLM / BYOK LLM)"]
    end

    subgraph Feedback["2. Standalone Feedback Server (akshar-feedback-server)"]
        API["REST + WebMCP API\n(/tasks/next, /votes, /revisions, /datasets/export)"]
        DB[("Store Trait\nSQLite WAL (small) / Postgres (large)")]
        CONS["Consensus & Trust Engine\n(transactional, UNIQUE vote, honeypots, immutable Gold)"]
        ACTIVE["Active Sampler\n(disagreement + dominant Akshara error bucket)"]
    end

    subgraph AutoResearch["3. Auto-Research Loop (akshar-eval + uv ML runner)"]
        EXP["Experiment Harness\n(candidate config / prompt / rule / LoRA / router threshold)"]
        BENCH["Frozen Eval Suites\n(synthetic LibreOffice + Typst + scan + gold holdout)"]
        TAX["Akshara Error Taxonomy\n(9 mutually exclusive Devanagari buckets)"]
        REG["Artifact Registry & Gate\n(promote only if CER/latency/no-regression pass)"]
    end

    S3 --> EXT --> GATE
    GATE -- "clean" --> DB
    GATE -- "suspect zone/page" --> OCR --> DB
    DB --> ACTIVE --> API
    API -- "human edits / votes / labels" --> CONS --> DB
    DB -- "versioned SFT/DPO/regression splits\n(grouped by doc sha256)" --> EXP
    EXP --> BENCH --> TAX --> REG
    REG -- "fingerprints, CharBM25 index,\nrouter thresholds, prompts, LoRA weights" --> EXT
    REG -- "updated models / few-shot index" --> OCR
    REG -- "updated routing thresholds" --> GATE
```

---

## 3. Core Extracted Patterns

### Pattern A: Storage-Agnostic Feedback & Consensus Core (`akshar-feedback` crate)
Extract the domain rules from `crates/akshar-cli/src/db.rs` behind a clean trait so both the embedded local workbench and a standalone multi-worker server share identical invariants:

- **Hardened State Machine (resolves Issue #42):**
  - `Unverified → NeedsReview → ConsensusPending → VerifiedGold` (terminal/immutable except via explicit admin override creating an audit revision).
  - `UNIQUE(block_id, session_hash)` inside a single SQL transaction prevents double-voting and race conditions.
  - Weighted annotator trust updated strictly from **hidden honeypot blocks** (`trust_score ∈ [0.1, 1.0]`).
  - Every item stores **source provenance + license tag** (`synthetic | public_domain | restricted_local | private`) so dataset exporters physically cannot leak restricted scans (e.g., `EAP272`) into public bundles.
- **Disagreement-Aware Active Learning Sampler:**
  - Prioritizes blocks with maximum **information gain per human second**:
    1. Transcoder vs. OCR/VLM high edit distance (`normalized_levenshtein >= 0.15`),
    2. `verify-visual` `Warn`/`Fail` or `ConfidenceReport` flags,
    3. Under-sampled **Akshara error buckets** (`conjunct_halant`, `reph_r`, `nukta_bindu`, `matra_order`),
    4. Rare `font_fingerprint` clusters (1 verified override can unlock an entire PDF archive!).
- **Dual Output Streams:**
  1. **Deterministic stream (`community_regressions.jsonl` + `fingerprints.json`)** — feeds `akshar-transcode` / `akshar-pdf` regression tests directly.
  2. **Preference / SFT stream (`HfPreferenceRecord` v2)** — adds `document_sha256` (for leak-free train/val/test splitting!), `license_tag`, `model_id`, `prompt_version`, `akshara_error_tags`, and **content-addressed crop hashes** (`crops/<sha256>.png`).

### Pattern B: Zero-Ground-Truth Routing & Candidate Generation
1. **Tier 0 (Deterministic, ~1 ms/page):** `akshar-pdf` native extraction + `akshar-transcode` + learned `font_fingerprint` map.
2. **Tier 1 (Quality Gate, zero GT):** `ToUnicode` CMap validity check, `ConfidenceReport`, and `verify-visual` ink-density & glyph/word-gap check.
3. **Tier 2 (Targeted Fallback Workers — leased queue):** Runs **only** on Tier-1-flagged pages/zones using containerized Tesseract (`nep+eng`), local `llama.cpp`/vLLM VLM, or external BYOK OpenAI-compatible/Anthropic endpoint. Emits candidate pairs straight into the Feedback Arena when they disagree.

### Pattern C: Standalone Auto-Research Loop (Hypothesize → Mutate → Measure → Gate)

| Loop | What Mutates | Grounding / Eval Gate | Promotion Target |
| :--- | :--- | :--- | :--- |
| **1. Rule & Fingerprint Loop** *(no GPU)* | `font_fingerprint → LegacyFont` overrides, `map.json` edge cases, space heuristics | `npttf2utf` oracle + `PyMuPDF` oracle + `proptest` + `community_regressions.jsonl` (0 regressions) | `akshar-transcode` PR |
| **2. Retrieval (`CharBM25`) Loop** *(no GPU)* | Verified-edit index, `n`-gram range `(2..=4)`, top-`k`, prompt template | Holdout **Akshara error taxonomy** CER/WER delta on LLM post-correction | Versioned index + prompt JSON |
| **3. CV & OCR Routing Loop** *(CPU)* | `verify-visual` fallback threshold, deskew cap, Sauvola `(r, k)`, `L*a*b*` stamp threshold | Synthetic LibreOffice/Typst/scan suite + latency budget (Pareto frontier: CER vs. ms/page) | `RoutingPolicy` config |
| **4. Model Fine-Tuning Loop** *(optional GPU via `uv`)* | LoRA / DPO / SFT on **clean-license `VerifiedGold` pairs** + `RoundTripOCR`-style synthetic data | Holdout human-verified eval set (**never** seen during training, split by `document_sha256`) | Serving weights in vLLM / GGUF |

### Pattern D: Deployment Topology (Single Binary → Scaled Cluster)
1. **Small / Single Host (Today → First 100k Pages):** `akshar-feedback-server` (`axum` + SQLite WAL + local disk/S3), local workers polling `/api/jobs/lease`, and `vLLM` or `llama-server` speaking `/v1/chat/completions`.
2. **Large Corpus (1M+ Pages / Multi-Annotator):** Swap `Store` to PostgreSQL + `pg_trgm`/FTS, keep S3/R2 object storage for PDFs + content-addressed crops, horizontally scale pure-Rust Tier-0 ingest workers, and dedicate a separate GPU pool for Tier-2 fallback + offline `uv` DPO/SFT runs.

---

## 4. Safety, Privacy & Licensing Guardrails

- **Hard License Gate on Export:** Every document & crop carries `license_tag`. Public / Hugging Face / Track-A-paper exports reject `private` and `restricted_local` (e.g., `EAP272`).
- **Zero-Leak Splits:** Train / validation / holdout splits are grouped strictly by `document_sha256`.
- **Immutable Evaluation Set:** The auto-research loop can never edit the holdout eval set or relax regression thresholds.
- **Human-in-the-Loop Promotion:** Candidates emit draft PRs / config bundles with full `experiments.jsonl` diff + Akshara error breakdown.
- **No PII in Logs or Telemetry:** Strip raw scan text from default CLI/CI stdout.

---

## 5. Phased Implementation Plan

| Phase | Scope | Deliverable | Depends On |
| :--- | :--- | :--- | :--- |
| **Phase 0** | `AksharaErrorTaxonomy` in `akshar-pdf::visual_verify` | Exact 9-bucket error counts on every `semantic_text_similarity` & benchmark report | PR #64 (merged) |
| **Phase 1** | Extract `akshar-feedback` + harden Issue #42 + `license_tag` / `document_sha256` | Leak-free, race-free standalone feedback API on SQLite | Phase 0 |
| **Phase 2** | Active Sampler + pure-Rust `CharBM25` index over `VerifiedGold` edits | Immediate LLM OCR-repair lift with zero GPU / vector DB | Phase 1 |
| **Phase 3** | `akshar-eval` CLI + synthetic LibreOffice/Typst/scan bench + `experiments.jsonl` + Tier-1 router | Reproducible Pareto tables for **Track A paper** | Phase 0 + Phase 2 |
| **Phase 4** | Postgres `Store` + S3 crops + `/api/jobs/lease` + `uv` LoRA/DPO recipe | Standalone hosted server + LLM flywheel for 1M+ pages | Phase 1–3 |

---

## 6. Open Design Questions for Review & Iteration

1. **Deployment target first?** Single self-hosted Mac/Linux box (SQLite WAL + `llama-server` / Apple Container), or Postgres + S3 + GPU cloud workers from day one?
2. **Corpus & privacy boundary?** Public/synthetic-only (open crowd voting + HF dataset publishing), or mixed private + public (strict tenant isolation and separate DBs)?
3. **LLM strategy?** Start with GPU-free `CharBM25` few-shot + OpenAI-compatible VLM before investing in offline LoRA/DPO fine-tuning?
4. **Repo layout?** Keep `akshar-feedback` + `akshar-eval` inside this monorepo, or split into a separate repository once the API stabilizes?
5. **Promotion autonomy?** Draft PR / report-only human sign-off for all changes, or bounded auto-promotion for config thresholds against the frozen holdout?
