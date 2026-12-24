# Literature Review & Paper Potential for `akshar`

> **Scope:** Peer-reviewed & arXiv literature covering Devanagari/Indic OCR character/akshara isolation, legacy non-Unicode TTF PDF extraction, stamp/seal separation, hybrid text-layer vs. OCR fallback, and Devanagari post-OCR correction — mapped directly onto `akshar`'s current architecture and potential research contributions.

---

## 1. Literature Synthesis

### A. Devanagari Character / Akshara Isolation & Segmentation
Traditional Devanagari OCR struggles with three script-specific structural hurdles:
1. **The *Shirorekha* (header line)** merges constituent glyphs and vertical bars (*danda*/spines), making naive horizontal clipping destroy loops in `ढ`, `ठ`, `घ`, `छ`.
2. **Touching characters & cross-zone overlaps** across upper (*matra* / *reph* / *anusvara*), middle (core consonant), and lower (*u*/*uu*/*ri*/*halant*) zones.
3. **Conjuncts (*yuktakshara*)** fuse half-consonants horizontally or vertically into hundreds of ligatures (e.g., `क् + त → क्त`, `र् + क्ष् + म → र्क्ष्म`).

| Work | Venue / ID | Key Contribution | Relevance to `akshar` |
| :--- | :--- | :--- | :--- |
| **Bansal & Sinha (2002)**, *"Segmentation of touching and fused Devanagari characters"* | *Pattern Recognition* | Foundational two-pass structural baseline: vertical projection + bounding-box statistics / valley-point cutting for touching & fused characters. | Explains why heuristic glyph splitting is fragile on degraded historical prints and why line/zone boxes beat brittle per-glyph cuts. |
| **Jayadevan et al. (2011)**, *"Offline Recognition of Devanagari Script: A Survey"* | IEEE survey | Comprehensive taxonomy of print/handwritten Devanagari segmentation bottlenecks. | Standard historical baseline citation. |
| **Mathew, Mondal & Jawahar (2022)**, *"Towards Deployable OCR models for Indic languages"* (**Mozhi**) | [arXiv:2205.06740](https://arxiv.org/abs/2205.06740) | 1.2M+ annotated word images across 13 Indic languages; studies CTC-based recognition, akshara-level tokenization, and Unicode reordering. | Validates moving away from isolated character cutting toward line/word CTC recognition with canonical Unicode reordering. |
| **Kaur & Lehal (2025)**, *"A Comprehensive Survey of OCR for Devanagari Script based languages"* | *IJRES* | Up-to-date mapping from classical heuristics to CNN/RNN/Transformer pipelines across Hindi, Marathi, Nepali, and Sanskrit. | Recent survey anchor for related-work framing. |
| **Dey, Alaei & Roy (2025)**, *"Handwritten Text Recognition for Low Resource Languages"* (**BharatOCR**) | [arXiv:2512.01348](https://arxiv.org/abs/2512.01348) | Segmentation-free paragraph-level ViT + Transformer Decoder + LM framework; removes explicit *Shirorekha* stripping. | Confirms the field's strong shift from explicit glyph isolation to **segmentation-free line/paragraph decoding**. |

> **Key takeaway on "character isolation":** Explicit *character-level* cutting (stripping *Shirorekha* and splitting conjuncts) is largely considered a **solved-by-bypassing** bottleneck in modern OCR — except as a **diagnostic/line-localization** stage (e.g., `akshar-types`'s line-box detector) or for **degraded historical print** where pixel-level ink separation improves downstream line recognizers.

### B. OCR-VLM Stress Tests & Post-OCR Correction for Devanagari (Including Nepali)

| Work | Venue / ID | Key Contribution | Relevance to `akshar` |
| :--- | :--- | :--- | :--- |
| **Singh (2026)**, *"Can OCR-VLMs Read Devanagari? A Stress-Test Benchmark and Post-Correction Study"* | [arXiv:2606.29213](https://arxiv.org/abs/2606.29213) | Evaluates 10 OCR/VLM engines (EasyOCR, Qwen2.5/3-VL, DeepSeek-OCR, Gemini, Claude, GPT) under degradation; defines **matra / conjunct / nukta structural error taxonomy**. | Shows even frontier VLMs fail on dense conjuncts/matras in real scans; gives `akshar` an accepted **error taxonomy** implemented in `akshar-pdf::visual_verify`. |
| **Kashid & Bhattacharyya (2024)**, *"RoundTripOCR"* | [arXiv:2412.15248](https://arxiv.org/abs/2412.15248) | Synthetic degradation + round-trip data generation for post-OCR error correction in low-resource Devanagari languages (**explicitly including Nepali**). | Direct blueprint for training/evaluating Nepali post-OCR correction using 100% synthetic corpora (zero PII). |
| **Bhandari & Harit (2026)**, *"Evaluating In-Context Learning and Retrieval Strategies for Devanagari Post-OCR Correction"* (**CharBM25**) | [arXiv:2609.21595](https://arxiv.org/abs/2609.21595) | Proposes **CharBM25** (character n-gram BM25 retrieval over OCR inputs) — **GPU-free**, training-free retrieval for LLM post-OCR repair targeting Devanagari visual confusions. | **Highest-ROI addition for `akshar-llm`!** Pairs directly with `akshar-transcode`'s orthographic fold/skeleton to retrieve similar verified human edits from SQLite/IndexedDB as few-shot examples. |
| **Faraz, Kolla, Kulkarni & Agarwal (2026)**, *"Designing Production-Scale OCR for India: Multilingual and Domain-Specific Systems"* (*Chitrapathak* & *Parichay*) | [arXiv:2602.16430](https://arxiv.org/abs/2602.16430) | Production-latency multilingual/domain-specific OCR systems and layout constraints. | Relevant speed/throughput comparison baseline alongside `akshar`'s `< 1 ms/p` text-layer path. |

### C. Legacy Non-Unicode PDF Fonts, Stamp/Seal Separation & Hybrid Fallback
- **Legacy ASCII-mapped PDFs (`Preeti`, `Kantipur`, `Kruti Dev`, `Chanakya`):** Most academic OCR papers ignore digital-born legacy-TTF PDFs completely, treating documents as either clean Unicode PDFs or flat raster scans. Practical tools (`indicpdf`, `lipi`, `npttf2utf`) remain largely undocumented in peer-reviewed benchmarks.
- **Stamp / seal separation (ICDAR historical tracks):** Modern pipelines treat stamps/seals as **attestations** (structured metadata containing dates/office names) rather than pure noise to erase, and favor **chrominance decomposition** (CIE `L*a*b*`, HSV, or ICA) over hard RGB thresholding when separating blue/purple/red aniline dye stamps from faded brown/black iron-gall/carbon ink.
- **Hybrid born-digital text-layer vs. OCR fallback:** Scholarly pipelines (e.g., `GROBID`, `OCRmyPDF`) detect corrupt text layers using `ToUnicode` CMap validity, dictionary/entropy ratios, and **bounding-box ink-density mismatches** (heavy raster ink uncovered by PDF text boxes), routing **only corrupted zones** to OCR rather than re-OCRing whole documents.

---

## 2. Paper Potential Assessment

**Selected direction: Track A** — *"Fast Deterministic Legacy-TTF Decoding with Zero-Ground-Truth Visual-Semantic OCR Fallback for Nepali PDFs"*.

| Track | Target Venues | Novelty | Effort | What Makes It Publishable |
| :--- | :--- | :---: | :---: | :--- |
| **Track A (Selected)** | **ICDAR / DAS / DocEng / LREC-COLING / ACL Findings** | **High** | Medium–High | Quantifies clean text-layer vs. corrupted Typst/poisoned-CMap vs. raster-scan error modes (inspired by `@wheregmis`'s finding: `0.12%` CER @ `~0.9 ms/p` on clean LibreOffice vs. `6.48%` on Typst vs. `0.24%` @ `42 ms/p` image OCR). Key contributions: (1) formal 3-tier font fingerprinting + PUA/CMap recovery + zero-regex `O(n)` transcoding, (2) **ground-truth-free `verify-visual` routing gate** that routes only bad pages/zones to OCR/VLM, (3) reproducible 100% synthetic Nepali multi-font benchmark (LibreOffice + Typst + degraded scans + `arXiv:2606.29213` akshara error taxonomy). |
| **Track B** | **JOSS** (*Journal of Open Source Software*) or **SoftwareX** | **Medium (Strong Software Artifact)** | Low | Dual-target Pure-Rust + `wasm32` SIMD128 workbench (`MIT OR Apache-2.0`), differential verification against 5,000+ Python oracles (`npttf2utf`, `PyMuPDF`) + `proptest`, `55×` RAM reduction via Sauvola `(2r+2)`-row `u64` ring buffer, and automated WebMCP + WCAG 2.1 AA CI. |
| **Track C** | **ICDAR Historical / HIP Workshop** | **Medium–High** | Medium | Evaluates **color-space stamp/attestation separation** + **GPU-free `CharBM25` post-OCR repair** on public historical Nepali ephemera (`EAP272` evaluated strictly locally without redistribution, plus synthetic `RoundTripOCR`-style fixtures). |

> **Honest caveat for Track A:** To clear ICDAR/ACL review bars, a paper needs **quantitative ablations across a reproducible public benchmark** comparing: (a) baseline PDF extractors (`PyMuPDF`, `pdfminer`, `pdftotext`), (b) pure-OCR / OCR-VLM baselines (`Tesseract 5.3 nep+eng`, `EasyOCR` / open VLM), and (c) `akshar` standalone vs. `akshar` + `verify-visual` zone-level OCR fallback — reporting **CER, WER, akshara-level matra/conjunct/nukta error rates, latency (ms/page), and peak RAM**.

---

## 3. Top 5 High-Leverage Insights Worth Incorporating Into `akshar`

1. **Ground-Truth-Free Hybrid Routing Gate (`verify-visual` → OCR Fallback):** *(Planned — Phase 3)*
   - Use fast deterministic text-layer decoding (`~0.9–1.3 ms/p`) by default.
   - Flag a page/zone for fallback OCR when **any** of: (a) `ConfidenceReport` detects untranscoded ASCII / broken matra sequences, (b) PDF `ToUnicode` CMap looks poisoned, (c) **ink-density mismatch** (raster ink clusters outside extracted text `BBox`es), or (d) `verify-visual` glyph/semantic score drops below threshold (e.g., Typst word-splitting).

2. **GPU-Free `CharBM25` Retrieval for Post-OCR / LLM Repair (`arXiv:2609.21595`):** *(Planned — Phase 2)*
   - Implement a pure-Rust character n-gram (`n = 2..4`) BM25 index over verified human edits in SQLite (`akshar-cli`) / IndexedDB (`akshar-web`), reusing `akshar-transcode`'s orthographic fold/skeleton with zero vector DB and zero GPU.

3. **Akshara-Level Error Taxonomy in `verify-visual` (`arXiv:2606.29213`):** *(Implementing in `crates/akshar-pdf/src/visual_verify.rs`)*
   - Breaks normalized Optimal String Alignment (OSA) edits into **9 mutually exclusive, exhaustive buckets** (`sum(buckets) == total_edits`): `whitespace_split`, `matra_order`, `conjunct_halant`, `reph_r`, `nukta_bindu`, `digit_script`, `latin_mistranscode`, `consonant_vowel`, and `punctuation_other`.

4. **CIE `L*a*b*` / Chroma-Distance Stamp Separation + Attestation Preservation (`image-preprocess`):** *(Backlog)*
   - Upgrade `suppress_stamps_rgba` to measure chromatic distance in perceptual `L*a*b*` space and optionally output stamp/seal bounding boxes as attestation metadata.

5. **Synthetic Multi-Generator Degradation Benchmark (`RoundTripOCR`-style, `arXiv:2412.15248`):** *(Planned — Phase 3)*
   - Render 100% synthetic Nepali legal/editorial lines across LibreOffice, Typst, multiple legacy/Unicode fonts, and controlled scan degradations (skew, ink bleed, synthetic seals, uneven lighting) for Track A and CI regression testing.
