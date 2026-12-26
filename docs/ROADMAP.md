# `akshar` Roadmap

Living roadmap tracking engineering milestones, open architectural issues, and **Track A** research deliverables. Iterate via Pull Requests and linked GitHub issues.

---

## Active Research Direction: Track A

Target venues: **ICDAR / DAS / DocEng / LREC-COLING / ACL Findings**  
Working thesis: *Fast Deterministic Legacy-TTF Decoding with Zero-Ground-Truth Visual-Semantic OCR Fallback for Nepali PDFs & Archival Scans.*

See [`docs/research/README.md`](research/README.md) for the full literature review, venue analysis, and standalone auto-research / human-feedback proposal.

---

## Milestone Status

| Phase | Milestone | Status | Key References |
| :--- | :--- | :---: | :--- |
| **Shipped** | Dual-target Pure-Rust + Wasm SIMD128 PDF & Image Converter, `ts-rs` / `@akshar/sdk`, `build.rs` version metadata, synthetic archival CV fixtures & OCR decode showcase | Done (`v0.61.x`) | PRs [#53](https://github.com/prasincs/akshar/pull/53)–[#64](https://github.com/prasincs/akshar/pull/64) |
| **In PR** | **Bangla (`Bijoy` / `SutonnyMJ`) Parity** — `akshar-transcode::bijoy`, global `Script Mode` selector, Scratchpad Bangla mode, Python & TS/Wasm bindings, [`docs/script-modes.md`](script-modes.md) (Workbench PDF/IME/grammar parity tracked as follow-up) | In PR (#87) | [`script-modes.md`](script-modes.md), [`bangla-tokenizer-bench`](https://github.com/prasincs/bangla-tokenizer-bench) |
| **Phase 0** | **Akshara-level error taxonomy** (`AksharaErrorKind`, `AksharaErrorTaxonomy`, `classify_akshara_errors`) in `akshar-pdf::visual_verify` | In PR | `crates/akshar-pdf/src/visual_verify.rs` |
| **Phase 1** | **Feedback Core Hardening** — extract `akshar-feedback` domain rules & state machine; transactional consensus, `UNIQUE(block_id, session_hash)`, immutable `VerifiedGold`, `license_tag`, and `document_sha256` split hygiene in `HfPreferenceRecord` v2 | Planned | Issue [#42](https://github.com/prasincs/akshar/issues/42), [`autoresearch-feedback-proposal.md`](research/autoresearch-feedback-proposal.md) |
| **Phase 2** | **Active Sampler + Pure-Rust `CharBM25`** — disagreement & rare-bucket task sampler + GPU-free character n-gram BM25 retrieval (`arXiv:2609.21595`) over `VerifiedGold` edits for `akshar-llm` OCR repair | Planned | [`literature-review.md`](research/literature-review.md) |
| **Phase 3** | **Track A Hybrid Routing Gate & Synthetic Benchmark** — zero-GT quality gate (`ConfidenceReport` + `ToUnicode` CMap + ink-density mismatch + `verify-visual` → OCR fallback), reproducible LibreOffice/Typst/degraded-scan benchmark (`RoundTripOCR`-style), and immutable `experiments.jsonl` ledger | Planned | [`literature-review.md`](research/literature-review.md), [`autoresearch-feedback-proposal.md`](research/autoresearch-feedback-proposal.md) |
| **Phase 4** | **Standalone Hosted Feedback & Auto-Research Server** — pluggable `Store` trait (SQLite WAL → Postgres), S3/R2 content-addressed crops, leased Tier-2 worker queue (`/api/jobs/lease`), and optional `uv` offline LoRA/DPO runs | Planned | [`autoresearch-feedback-proposal.md`](research/autoresearch-feedback-proposal.md) |

---

## Companion Engineering Backlog

- **Performance & Rust Best-Practices Follow-Ups:** Issue [#59](https://github.com/prasincs/akshar/issues/59) (Batches 1–4 merged in PRs #60–#63; optional follow-ups tracked in comments).
- **Archival CV Enhancements (`image-preprocess`):** Perceptual CIE `L*a*b*` chroma-distance stamp separation + optional attestation bounding-box export (preserving seals/dates as structured metadata rather than only muting ink).
- **Crop Modal UX:** Ensure bottom action buttons stay visible without scrolling on shorter (`≤ 920px`) laptop viewports when the OCR-preview notice banner is expanded; verify `Line Boxes` overlay visibility on dense scans.

---

## Open Design Decisions

See Section 6 of [`docs/research/autoresearch-feedback-proposal.md`](research/autoresearch-feedback-proposal.md) for the active questions under review (deployment target, public vs. mixed privacy boundary, `CharBM25` vs. LoRA ordering, monorepo vs. standalone repo, and promotion autonomy).
