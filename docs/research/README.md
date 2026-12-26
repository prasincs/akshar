# `akshar` Research Hub

Permanent, versioned home for literature reviews, architecture proposals, benchmark methodology, and **Track A** publication planning.

## Documents

| Document | Status | Purpose |
| :--- | :---: | :--- |
| [`../ROADMAP.md`](../ROADMAP.md) | Active | Phased engineering & research milestones linking GitHub issues and PRs. |
| [`literature-review.md`](literature-review.md) | Active | Verified arXiv/peer-reviewed survey on Devanagari OCR segmentation, legacy-TTF PDFs, stamp separation, hybrid fallback, and Track A/B/C paper assessment. |
| [`autoresearch-feedback-proposal.md`](autoresearch-feedback-proposal.md) | Draft v0.1 | Proposal to extract `akshar`'s human-feedback RLHF loop and evaluation harness into a standalone server + LLM auto-research flywheel. |
| [`../script-modes.md`](../script-modes.md) | Active | Nepali (`Preeti`/`Kantipur`) & Bangla (`Bijoy`/`SutonnyMJ`) feature parity matrix and SDK usage. |
| [`nepali-tokenizer-bench`](https://github.com/prasincs/nepali-tokenizer-bench) | Live | Standalone zero-Rust benchmark of 17 Nepali, Indic, and frontier LLM tokenizers powered by `akshar v0.82.0` ([write-up](https://nextdoorhacker.com/2026/12/25/why-official-nepali-pdfs-cost-5-more-to-run-through-an-llm/)). |
| [`bangla-tokenizer-bench`](https://github.com/prasincs/bangla-tokenizer-bench) | Live | Standalone zero-Rust benchmark of 15 Bangla & frontier LLM tokenizers with pure-Rust `bijoy-rs` (`24/24` official parity). |

## Conventions

- **Zero hallucinated citations:** Every paper entry must include verified title, authors/year, and venue or arXiv/DOI identifier.
- **Zero-PII / clean-license benchmarks only:** Never commit third-party copyrighted or restricted scans (e.g., `EAP272` downloads stay strictly in gitignored `corpus-cache/`). Use synthetic or explicitly `MIT OR Apache-2.0`-compatible fixtures for repo assets and reproducible Track A tables.
- **Reproducible experiment logs:** Future Track A runs should append immutable JSONL rows to a dedicated ledger documenting `git_sha`, `eval_suite`, `license_scope`, latency, CER/WER, and `AksharaErrorTaxonomy` breakdowns.
