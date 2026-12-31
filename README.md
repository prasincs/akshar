<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo/akshar-logo-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="assets/logo/akshar-logo.svg" />
  <img alt="akshar (अक्षर) — Pure-Rust Nepali PDF &amp; Image Converter" src="assets/logo/akshar-logo.svg" width="560" />
</picture>

<p>
  <strong>100% Pure-Rust &amp; WebAssembly PDF and image converter for inspecting, transcoding, editing, searching, and re-exporting legacy Nepali TTF PDFs (<code>Preeti</code>, <code>Kantipur</code>, <code>Fontasy Himali TT</code>, <code>Sagarmatha</code>, <code>Kanchan</code>, <code>PCS NEPALI</code>) and archival JPG/PNG scans with layout fidelity — plus pure-Rust Bangla (<code>Bijoy</code> / <code>SutonnyMJ</code>) transcoding parity in Scratchpad, Python, and TypeScript/Wasm SDKs.</strong>
</p>

<p>
  <a href="https://nextdoorhacker.com/akshar/"><img src="https://img.shields.io/badge/Live_App-GitHub_Pages_(100%25_Local_Wasm)-b91c1c?style=for-the-badge" alt="Live GitHub Pages App" /></a>
  <img src="https://img.shields.io/badge/Rust-2024_Edition-0f172a?style=for-the-badge&logo=rust" alt="Pure Rust" />
  <img src="https://img.shields.io/badge/WebAssembly-Zero_Backend-047857?style=for-the-badge&logo=webassembly" alt="WebAssembly" />
  <img src="https://img.shields.io/badge/Verified-5%2C000%2B_Oracle_%26_Proptest-1d4ed8?style=for-the-badge" alt="Differential Oracle & Proptest Verified" />
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/License-MIT_OR_Apache--2.0-475569?style=for-the-badge" alt="MIT OR Apache-2.0" /></a>
</p>

<p>
  <a href="https://nextdoorhacker.com/akshar/"><strong>🚀 Launch Live Browser Workbench (Zero Uploads)</strong></a>
  ·
  <a href="#live-demo--screenshots">Live Demo</a>
  ·
  <a href="#the-problem-why-legacy-nepali-pdfs-break">The Problem</a>
  ·
  <a href="#performance--simd-benchmarks">Performance</a>
  ·
  <a href="#architecture">Architecture</a>
  ·
  <a href="#differential-testing--formal--property-based-verification">Verification</a>
  ·
  <a href="#quick-start">Quick Start</a>
  ·
  <a href="#contributing-ai-ownership--signed-commits">Contributing</a>
</p>

</div>

---

## Key Highlights

- **100% Private In-Browser Wasm Mode:** Runs entirely inside your browser at [`https://nextdoorhacker.com/akshar/`](https://nextdoorhacker.com/akshar/) (`https://prasincs.github.io/akshar/` redirects here) via WebAssembly + IndexedDB — PDFs and archival JPG/PNG scans are parsed, auto-cropped, rasterized (`hayro`), edited, searched, and re-exported locally with **zero server uploads** and zero external tracking.
- **Pure-Rust, Zero Native/C Dependencies:** Single-binary CLI/server or static Wasm bundle with no Poppler, no MuPDF/Ghostscript, no OpenSSL, and no Python runtime in production.
- **3-Tier Legacy Font Resolution:** Handles subset-prefixed (`ABCDEF+Preeti`), obfuscated (`F1`/`TT0`), and PUA-shifted (`U+F0xx`) PDFs while preserving inline English spans (`Writ No. 079-WO-1024`, `Core Capital / Tier-1 CAR: 8.50%`) byte-for-byte.
- **Highlight-and-Edit + Romanized IME + Vim Rapid Review:** Highlight any phrase to fix it inline with live phonetic preview (`kaaryaalaya` → `कार्यालय`), track edited blocks live on the PDF with emerald margin pins, and navigate at keyboard speed (`j`/`k`, `h`/`l`, `/`, `i`, `v`, `?`).
- **Layout-Preserving PDF Re-Export:** Re-exports edited documents via `krilla` + `rustybuzz` HarfBuzz shaping as **Original-TTF Exact Layout PDF** (re-embedding recovered Preeti TTF glyphs word-by-word with seamless Noto fallback) or **Unicode TTF Layout PDF**.
- **Pure-Rust SIMD Performance & Compact Wasm:** **57+ MB/s** Preeti→Unicode transcoding (**11.7×** faster via `memchr` SIMD), **~49 MB/s** Bijoy→Unicode transcoding (**3.36×** faster mixed mode), **~5 ms** fuzzy search over 8,000 blocks (**10–12×** faster), **0.57 ms/page** parallel 150-DPI PDF rendering, **7.5×** faster Original-TTF PDF export, and a **12.87 MiB raw / 4.72 MiB gzip** static Wasm bundle (Linux CI, `+simd128` + `wasm-opt -Oz`).
- **Differential & Property-Based Verification:** Validated against **5,000+ Python `npttf2utf` oracle cases**, **`PyMuPDF` span/crop oracles**, **`proptest` structural invariant fuzzing**, **CI benchmark regression checks**, and **headless Chrome CDP + WebMCP E2E tests**.
- **Nepali + Bangla (`Bijoy` / `SutonnyMJ`) Script Mode:** Global `Script Mode` selector switches between Nepali (`Devanagari / Preeti`) and Bangla (`Bengali / Bijoy / SutonnyMJ`, MIT-attributed to `JehadurRE/Bijoy2Unicode`), with precomposed `ড়`/`ঢ়`/`য়` preservation and unmapped byte scanning in the Wasm Scratchpad, Python SDK, and TypeScript/Wasm SDK. See [`docs/script-modes.md`](docs/script-modes.md) for the full parity matrix and companion [`bangla-tokenizer-bench`](https://github.com/prasincs/bangla-tokenizer-bench).

---

## Live Demo & Screenshots

### End-to-End Browser Workflow (100% Local Wasm)

![akshar split-pane workbench animated walkthrough](docs/media/workbench-demo.gif)

*Walkthrough captured on a synthetic public-domain Nepal Rajpatra (*नेपाल राजपत्र*) PDF running in zero-backend `Local Browser Wasm` mode:*
1. **Library Dashboard (`Local Browser Wasm`)** — drop/upload a Nepali PDF or archival JPG/PNG scan for instant in-browser parsing, auto-cropping, font auditing, Bikram Sambat (`BS → AD`) date detection, and fuzzy Romanized search (`rajpatra` → `राजपत्र`).
2. **Split-Pane Workbench** — crisp pure-Rust `hayro` PDF rendering on the left synchronized block-for-block with bold-formatted Unicode Devanagari on the right.
3. **Highlight-and-Edit with Romanized IME** — highlight a typo (`कायालय`), type `kaaryaalaya` with live HarfBuzz preview (`Preview → कार्यालय`), and save inline.
4. **Live Emerald Modified-Block Tracking** — edited blocks immediately light up on the PDF with an emerald outline, left-margin `✎` pin, and `✎ 1 Modified` page navigator strip.
5. **In-Document Fuzzy Romanized Search (`/`)** — type `samjhauta` to match `सम्झौता` across pages and jump straight to Page 2 with synchronized highlights.
6. **Multi-Format Export Menu** — export **Original-TTF Exact Layout PDF**, **Unicode TTF Layout PDF**, **Bilingual PDF**, **Markdown**, **Plain Text**, **Preeti Legacy Text**, or **Structured JSON**.

> **Automated Capture & Testing via WebMCP:** Every screenshot and frame in the recording above was captured programmatically using headless Chrome DevTools Protocol (CDP) driving `akshar`'s built-in **WebMCP tool bridge** (`window.__aksharWebMcp` / `navigator.modelContext`) against a 100% synthetic public-domain *Nepal Rajpatra* document — zero personal documents or private data.

### Split-Pane Workbench & Highlight-and-Edit

![Split-pane workbench with rendered Nepali PDF, emerald modified-block pin, and Romanized highlight bar](docs/media/workbench.png)

*Synchronized PDF canvas (`hayro`), `✎ 1 Modified` emerald highlight + left-margin `✎` pin, bold-formatted Devanagari sheet, and floating Highlight-and-Edit popover (`kaaryaalaya` → `कार्यालय`).*

### Library Dashboard & Fuzzy Romanized Search

![Document Library dashboard with Nepali PDF & Image Converter header, Local Browser Wasm badge, upload dropzone, and footer build badge](docs/media/dashboard.png)

*Updated **PDF & Image Converter** landing screen with `Choose PDF / Image` intake, public URL `#pdf=` sharing, exact/regex/fuzzy search controls, and embedded `build.rs` version badge.*

### Archival Image Scan Parsing & Pure-Rust CV

| Auto-Sheet Crop (Excludes Ruler & Color Card) | OCR Preview (Deskew + Stamp Mute + Sauvola B&W) |
| :---: | :---: |
| ![Synthetic archival Nepali notice auto-cropped in browser Wasm excluding the synthetic ruler and color calibration target](docs/media/archival-crop.png) | ![Pure-Rust CV OCR preview showing deskew, muted red stamp/date, Sauvola B&W binarization, and original-preserved notice](docs/media/archival-crop-sauvola.png) |

*100% synthetic archival fixture (`MIT OR Apache-2.0`) processed locally in WebAssembly (`--features static-wasm,image-preprocess`): automatically isolates the document sheet (`945 × 945 px`, `79% × 79%`) from scanner rulers and color targets, with opt-in **OCR-copy-only** deskew, stamp muting, and Sauvola adaptive binarization (**55× less peak RAM** via `(2r+2)`-row `u64` ring buffer) — keeping the imported archival original intact.*

#### Side-by-Side OCR Decode Output (Pure-Rust CV + Containerized Tesseract)

![Side-by-side comparison of raw synthetic archival scan OCR vs pure-Rust preprocessed stamp-muted OCR using akshar-tesseract:local](docs/media/archival-ocr-decode.png)

*Real verbatim output from `scripts/bench_ocr_container.py` (`akshar-tesseract:local`, `tesseract 5.3.0 -l nep+eng --psm 6`): pure-Rust `crop_sheet` + `stamp_muted` (`15.85 ms`) removes synthetic ruler and color-bar noise, raises Devanagari share from **83.0% → 90.3%** (peak **91.0%** on `deskew_color`), and cuts Tesseract latency by **17.1%** on `ocr_bw` (`1,393 ms → 1,155 ms`). Offline browser Wasm runs crop/CV locally without bundled OCR weights; OCR decoding runs via the optional [`containers/tesseract-ocr`](containers/tesseract-ocr) sidecar or BYOK Vision OCR.*

### Offline Wasm Scratchpad & UTF-8 Byte Debugger

![Live Wasm Scratchpad with Romanized IME, Confidence Linter, and UTF-8 scalar inspector](docs/media/scratchpad.png)

*Instant client-side Romanized phonetic IME (`gyaan nyaayaalaya ullanghan prashaasan sammaan` → `ज्ञान न्यायालय उल्लङ्घन प्रशासन सम्मान`) and Legacy TTF converter with real-time Devanagari Confidence Linter and UTF-8 scalar/byte inspector.*

---

## The Problem: Why Legacy Nepali PDFs Break

Decades of Nepali government gazettes (*नेपाल राजपत्र*), Supreme Court rulings (*नेपाल कानून पत्रिका*), Nepal Rastra Bank directives, and land-registry (*मालपोत*) deeds were authored in **ASCII-remapped TrueType fonts** — `Preeti`, `Kantipur`, `Fontasy Himali TT`, `Sagarmatha`, `Kanchan`, and `PCS NEPALI`. Instead of storing Unicode Devanagari (`U+0900–U+097F`), these PDFs store Latin punctuation and ASCII bytes that only *look* like Nepali when rendered with the proprietary font:

| Failure Mode in Real-World Nepali PDFs | What Breaks in Standard Tools | How `akshar` Solves It |
| :--- | :--- | :--- |
| **ASCII-remapped glyph storage** | `"नेपाल सरकार"` is stored as `g]kfn ;/sf/` — copy-paste, Ctrl+F, indexing, and screen readers emit gibberish. | Full rule-driven transcoding tables (`Preeti`, `Kantipur`, `Fontasy Himali TT`, `Sagarmatha`, `Kanchan`, `PCS NEPALI`) plus `reverse::unicode_to_preeti`. |
| **Obfuscated & subsetted font names** | PDFs strip or mangle font names into `ABCDEF+Preeti`, `F1`, or `TT0` with missing/broken `ToUnicode` CMaps. | **3-tier font resolution pipeline:** (1) Subset-stripped font name match → (2) Embedded font SHA-256 fingerprint match → (3) Statistical & script-heuristic fallback. |
| **Private Use Area (`U+F0xx`) shifts & macOS/Word glyphs** | Symbol-encoded fonts shift codepoints into `U+F020–U+F0FF` and emit extended glyphs (`Ð`, `Ç`, `»`, `è`, `ö`). | Dedicated PUA normalization (`normalize_pua`) and extended macOS/Word Preeti rules (`;Demf}tfÐkq` → `सम्झौता–पत्र`, `/lhi6Ç]zg` → `रजिष्ट्रेशन`, `pNn»\3g` → `उल्लङ्घन`). |
| **Visual reordering of `ि` & Reph (`र्`)** | Short-*i* matra (`l`) precedes the consonant visually; Reph (`{`) follows the full cluster — naive 1-to-1 substitution scrambles conjuncts. | Cluster-aware pre/post reordering passes handling complex legal conjuncts (`pTk\|]if0fo'St k/dfb]z` → `उत्प्रेषणयुक्त परमादेश`, `ls+st{Joljd"9` → `किंकर्तव्यविमूढ`). |
| **Faux-bold (`2 Tr`) styling** | Legacy Nepali fonts often lack bold weights and synthesize bold headings via PDF fill+stroke text rendering mode (`2 Tr`). | `akshar-pdf` tracks PDF `Tr` operators and font sizes per span, preserving headings, alignment, and visual hierarchy in both UI and exported PDFs. |
| **Mixed Nepali + English corruption** | Naive converters destroy English docket citations (`Writ No. 079-WO-1024`) and banking ratios (`Core Capital / Tier-1 CAR: 8.50%`). | Span-level and token-level mixed-script detection (`transcode_mixed`) locks inline Latin/English spans byte-for-byte. |
| **Layout destruction on re-export** | Fixing a single typo in a legacy PDF usually requires re-typing the entire document or losing original page geometry and fonts. | `krilla` + `rustybuzz` coordinate-accurate exporter retains 1-to-1 pages, alignment, faux-bold headings, and can even re-embed the PDF's own recovered Preeti TTF glyphs. |

---

## Core Features

### Fill and Print Existing PDF Forms

Open **Fill PDF** to drop a form, review suggested blank fields, enter answers, and add or adjust fields manually. Export keeps the original pages and adds a text layer with selectable font size and color. The form editor runs locally in browser memory in both deployment modes. A native `akshar fill` command exposes the same engine for automation. See the [form editor guide and synthetic demo](docs/pdf-forms.md).

### Runtime Modes: Static Browser Wasm vs. Standalone CLI & Server

| Capability | Static Browser Wasm (`https://nextdoorhacker.com/akshar/`) | Standalone CLI & Server (`akshar serve` / `akshar convert`) |
| :--- | :--- | :--- |
| **Privacy & Hosting** | 100% client-side Wasm; zero backend, static files only | Localhost single binary (`127.0.0.1`), zero cloud dependency |
| **Persistence** | Browser `IndexedDB` (documents, edits, rendered pages) | Embedded `SQLite` + `FTS5` full-text index (`./akshar-data`) |
| **PDF Parsing & Rasterization** | `lopdf` + `pdf-extract` + `hayro` compiled to `wasm32` | Native multi-threaded `rayon` + `lopdf` + `hayro` |
| **PDF / Text Export** | In-browser `krilla` + `rustybuzz` Blob download | Streaming HTTP download & headless `akshar convert` CLI |
| **Optional BYOK AI** | Direct browser calls to CORS-enabled endpoints (key stays in `localStorage`) | Server-side proxy (OpenAI, Together, Anthropic, Ollama, vLLM) + managed local `llama-server` |
| **Crowd Verification / RLHF Export** | N/A (strictly personal browser workspace) | Optional `--public-corpus` mode + `akshar export-feedback` (`rust-tests` & `hf-preference`) |

### Editing, Search & Navigation

- **Highlight-and-Edit & Romanized Phonetic IME:** Select any substring in the right-hand Unicode sheet to open the floating replace bar. Toggle between **Romanized (`a → अ`)** (e.g. `kaaryaalaya` → `कार्यालय`, `swiikRti` → `स्वीकृति`, `` `English` `` in backticks) and direct **Unicode (`ने`)** input.
- **Fuzzy Romanized + Devanagari Search:** Powered by `nepali_orthographic_fold` and `phonetic_skeleton` in `akshar-transcode` — handles Nepali spelling variations (short/long *i*/*u*, *ब*/*व*, *श*/*ष*/*स*) so typing `samjhauta` matches `सम्झौता`, `bikri` matches `बिक्री`/`विक्रि`, and `rajpatra` matches `राजपत्र` across both the Library and in-document `/` search.
- **Bikram Sambat (`BS → AD`) Date Detection:** Automatically detects Devanagari and ASCII Bikram Sambat dates via `nepdate` and annotates them with ISO Gregorian equivalents (e.g., `२०८१/०४/१५ → 2024-07-30`).
- **Vim Normal-Mode Rapid Review:** Press `?` anywhere to open the full cheat-sheet:

| Context | Keys | Action |
| :--- | :--- | :--- |
| **Workbench Navigation** | `j` / `k` · `gg` / `G` | Next / previous block (PDF synced) · first / last block on page |
| | `h` / `l` · `H` / `L` · `:` | Prev / next page · first / last page · jump to page number |
| | `/` · `n` / `N` | Fuzzy Romanized/Devanagari search · next / prev hit |
| | `+` / `-` / `z` | Zoom PDF in / out / reset 100% |
| **Review & Editing** | `i` / `e` / `↵` · `a` | Edit active block · edit & focus Romanized bar |
| | `v` / `Space` · `V` | Verify block ✓ & advance · toggle approve current page |
| | `r` / `o` / `t` | AI Fix Typos / Vision OCR / Legal Translate (when AI configured) |
| | `m` / `f` / `E` | Toggle Romanized↔Unicode / Font Preview / English column |
| | `y` / `Y` · `⌘↵` / `Esc` | Copy block / full page · save edit / return to Normal mode |
| **Dashboard & Global** | `/` · `j` / `k` / `↵` · `gl` / `gs` · `?` | Focus search · select & open doc · go to Library / Scratchpad · shortcuts modal |

### Optional BYOK AI & Local `llama.cpp`

`akshar` works **100% offline with zero AI required**. When you optionally configure an endpoint in **AI & Local Models**, `akshar-llm` supports:
- **OpenAI-Compatible API (`ApiFormat::OpenAiCompatible`):** OpenAI, Together AI, OpenRouter, Groq, Ollama, vLLM, SGLang, and local `llama.cpp` (`llama-server`).
- **Anthropic Messages API (`ApiFormat::AnthropicMessages`):** Native `/v1/messages` + `/v1/models` integration.
- **Live Model Discovery:** Pulls available models dynamically with Vision/Text capability badges and searchable picker modal (no hardcoded vendor lock-in).
- **Legal-Safe Prompts:** Vision OCR, Typo Cleanup, and Nepali→English Legal Translation prompts lock digits (`०-९` / `0-9`), Bikram Sambat dates, currency amounts, land area units (`रोपनी`, `आना`, `पैसा`, `दाम`, `Sq. M.`), and docket numbers verbatim without modernizing archaic legal spellings.

### Built-In Interactive Feature Tour (`DemoTourModal`)

Click **`Demo Tour`** in the top bar or Dashboard hero card on either the live GitHub Pages site or a local server to step through 7 interactive, 100% client-side Wasm walkthrough screens — including live Preeti → Unicode transcoding, live Romanized IME + `BS → AD` date extraction, and live legal-safe grammar & confidence linting (keyboard `←` / `→` / `Esc`, Tab focus trapping, zero backend calls).

### Built-In WebMCP Browser Automation Bridge

`akshar-web` exposes a pure-Rust `wasm-bindgen` **WebMCP** bridge (`crates/akshar-web/src/webmcp.rs`) registering tools on both `window.__aksharWebMcp` (`listTools()`, `callTool(name, args)`) and native Chrome `navigator.modelContext` when present:

| Tool Name | Scope | Purpose |
| :--- | :--- | :--- |
| `akshar_get_app_state` | Global | Inspect current route, build/server version metadata, mode, AI config, settings modal state, and active toast |
| `akshar_set_settings_modal` | Global | Open or close the AI Settings & Local `llama.cpp` modal |
| `akshar_set_demo_modal` | Global | Open or close the interactive `DemoTourModal`, optionally jumping to a 0-based step |
| `akshar_dismiss_toast` | Global | Clear any active toast notification |
| `akshar_workbench_get_state` | Workbench | Snapshot document ID, page `N/M`, input mode, active block, highlight, and page blocks |
| `akshar_workbench_go_to_page` | Workbench | Navigate the PDF + Unicode split-pane viewer to a 1-based page number |
| `akshar_workbench_set_input_mode` | Workbench | Switch editing mode between `romanized` and `unicode` |
| `akshar_workbench_select_highlight` | Workbench | Programmatically highlight a substring in a block to trigger the Highlight-and-Edit bar |

---

## Architecture

```mermaid
flowchart LR
    SRC["Nepali PDF or Archival JPG/PNG Scan"] --> EXT["akshar-pdf::extract & image_intake\n(lopdf + pdf-extract + auto-crop/CV)"]
    SRC --> REND["akshar-pdf::render\n(hayro pure-Rust PNG rasterizer)"]
    EXT --> TRANS["akshar-transcode\n(3-tier font resolution, PUA U+F0xx,\nPreeti/Kantipur/Himali/Sagarmatha,\nRomanized IME & fuzzy search)"]
    TRANS --> CORE["akshar-types\n(BBox, BlockStyle, BS→AD nepdate,\nConfidenceReport, DTOs)"]
    CORE --> WEB["akshar-web (Leptos 0.8 CSR Wasm)\nSplit-Pane Workbench · Vim Mode · WebMCP"]
    REND --> WEB
    WEB --> STATIC["Static Wasm Mode\n(IndexedDB · GitHub Pages · Zero Backend)"]
    WEB --> SERVER["akshar-cli (axum + SQLite FTS5)\nServe · Batch Convert · Local llama-server"]
    CORE --> LLM["akshar-llm (Optional BYOK)\nOpenAI-Compat / Anthropic / llama.cpp"]
    LLM --> WEB
    CORE --> EXPORT["akshar-pdf::export\n(krilla + rustybuzz HarfBuzz shaping)\nOriginal-TTF · Unicode PDF · MD · JSON"]
    SRC -. "Recovered TTF" .-> EXPORT
```

### Workspace Crate Structure

| Crate | Path | Responsibility |
| :--- | :--- | :--- |
| **`akshar-types`** | [`crates/akshar-types`](crates/akshar-types) | Shared domain types (`LegacyFont`, `FontResolutionTier`, `BBox`, `BlockStyle`, `ConfidenceReport`, `PortableDocumentState`, API DTOs), `build.rs` version metadata, archival image crop/preprocess CV (`image-preprocess`), `nepdate` Bikram Sambat (`BS → AD`) extraction, and optional `ts-rs` export (`ts-export`). |
| **`akshar-transcode`** | [`crates/akshar-transcode`](crates/akshar-transcode) | Legacy Nepali TTF → Unicode transcoder (`Preeti`, `Kantipur`, `Fontasy Himali TT`, `Sagarmatha`, `Kanchan`, `PCS NEPALI`), SHA-256 font fingerprinting, PUA `U+F0xx` normalization, reverse `unicode_to_preeti`, phonetic Romanized IME, Devanagari Confidence Linter, legal-safe orthotactic `check_nepali_grammar` (`Editorial` / `Strict`), fuzzy orthographic search, `CharBM25` retrieval, and active review sampler. |
| **`akshar-pdf`** | [`crates/akshar-pdf`](crates/akshar-pdf) | Pure-Rust PDF span/style extraction (`lopdf`, `pdf-extract`), poisoned Kalimati `ToUnicode` CMap repair, ZWNJ & UTF-8/UTF-16BE/UTF-16LE BOM decoding, `2 Tr` / `6 Tr` faux-bold & hybrid `3 Tr` OCR handling, Devanagari halant `TJ` thresholds & column-major reading order, `hayro` PNG rendering & block cropping, embedded TTF recovery, `krilla` + `rustybuzz` layout-preserving PDF export, `image_intake`, zero-GT hybrid routing gate, and Patience-LIS + Hirschberg `visual_verify` with 9-bucket Akshara error taxonomy. |
| **`akshar-llm`** | [`crates/akshar-llm`](crates/akshar-llm) | Protocol-driven BYOK AI client supporting OpenAI-compatible endpoints and native Anthropic Messages API, live model discovery, Vision OCR, typo cleanup, legal translation, and few-shot repair prompts. |
| **`akshar-web`** | [`crates/akshar-web`](crates/akshar-web) | Leptos 0.8 CSR WebAssembly SPA & reusable Rust library (`akshar_web`: Dashboard with feature overview, Split-Pane Workbench, Wasm Scratchpad, Public Arena, `DemoTourModal`, `ImageCropModal`, `IssueReportModal`, CyberChef `#pdf=` links, count-prefixed Vim keymaps, WCAG 2.1 AA helpers, WebMCP bridge) supporting both server API and zero-backend `static-wasm` IndexedDB mode. |
| **`@akshar/sdk`** | [`bindings/ts`](bindings/ts) | Zero-dependency ESM JavaScript & TypeScript SDK: **HTTP client** (`@akshar/sdk/client`), **direct in-process Wasm library** (`@akshar/sdk/direct` via [`crates/akshar-wasm`](crates/akshar-wasm)), WebMCP helpers, and 55 `ts-rs`-generated DTOs. See [`bindings/ts/README.md`](bindings/ts/README.md). |
| **`akshar-sdk` (Python)** | [`bindings/python`](bindings/python) | Zero-dependency stdlib Python 3.11+ SDK: **HTTP client** (`AksharClient`), **direct in-process PyO3 library** (`akshar_sdk.direct` via [`crates/akshar-py`](crates/akshar-py), optional `--features pdf`), and 55 `TypedDict` / `Literal` DTOs generated from Rust via `schemars` + `datamodel-code-generator` (`py.typed` + `mypy --strict`). See [`bindings/python/README.md`](bindings/python/README.md). |
| **`akshar-cli`** | [`crates/akshar-cli`](crates/akshar-cli) | Standalone binary embedding the compiled Wasm frontend (`rust-embed`) and Noto fonts, `axum` API server, bundled `rusqlite` FTS5 store, SQLite-WAL leased OCR job queue (`/api/jobs*`), local `llama-server` manager, batch `convert`, `check-grammar`, `verify-visual`, `fetch-corpus`, and `export-feedback`. |
| **`akshar-feedback`** | [`crates/akshar-feedback`](crates/akshar-feedback) | Transactional human feedback consensus core & regression export models (Issue #42 hardening). |
| **`akshar-eval`** | [`crates/akshar-eval`](crates/akshar-eval) | Zero-GT hybrid routing evaluation harness & Track A synthetic benchmark runner. |
| **`akshar-bench` / `akshar-release-notes`** | [`crates/akshar-bench`](crates/akshar-bench) | Reproducible native/Wasm benchmark suite and distance-based release notes generator. |
| **`xtask`** | [`xtask`](xtask) | Build automation (`build-static`, `build-web`, `build-web-release`, `build-release`, `bench`) including SPA `404.html` and `.nojekyll` generation for GitHub Pages. |

### CLI Subcommands (`akshar-cli`)

| Subcommand | Purpose |
| :--- | :--- |
| **`akshar serve`** | Launch Private Workbench or `--public-corpus` Arena (Axum + SQLite FTS5 + leased OCR job queue + optional local `llama.cpp`). |
| **`akshar convert`** | Batch PDF or JPG/PNG image → `md`, `txt`, `json`, or shaped Unicode `pdf`. |
| **`akshar fill`** | Add positioned answers to the original PDF from JSON, with optional fill report and first-page PNG preview. See [PDF forms](docs/pdf-forms.md). |
| **`akshar check-grammar`** | Filter/flag Nepali orthotactic & grammar defects on PDF, text, or stdin (`-`); `--mode editorial\|strict`, `--engine orthotactics\|varnavinyas\|both`, `--filter all\|flagged\|clean\|errors`, `--format text\|json`, `--fail-on-error`. |
| **`akshar verify-visual`** | Visually compare extracted text against rendered PDF pages (`--pages`, `--dpi`, `--min-score`, `--json-out`, `--report-html`); rejects out-of-range pages and marks blank/image-only pages as not evaluated. |
| **`akshar fetch-corpus`** | Download and SHA-256-verify public-domain Nepali legal/regulatory PDFs. |
| **`akshar export-feedback`** | Export verified human edits as Rust regression tests (`rust-tests`) or HF multimodal preference datasets (`hf-preference`). |

### Optional Cargo Features

| Feature | Crate(s) | What It Enables |
| :--- | :--- | :--- |
| **`default`** | All | Pure-Rust core, built-in orthotactics grammar check, zero-bloat native CLI/server or Wasm UI. |
| **`static-wasm`** | `akshar-web` | Zero-backend browser Wasm SPA with IndexedDB persistence (GitHub Pages deploy). |
| **`image-preprocess`** | `akshar-types`, `akshar-pdf`, `akshar-web`, `akshar-cli` | Archival scan auto-crop, deskew, Sauvola binarization, and OCR-copy-only stamp muting. |
| **`varnavinyas`** | `akshar-cli` | Optional second-tier Nepal Academy spelling/grammar engine pinned to our optimized fork (`3362263`, **118×** faster, `56k lines/s`, Rust 1.85 compatible). |
| **`ts-export`** | `akshar-types` | TypeScript DTO export via `ts-rs`. |
| **`schema-export`** | `akshar-types` | Draft-07 JSON Schema export via `schemars` (single source of truth for `bindings/python`). |

---

## Performance & SIMD Benchmarks

`akshar` is engineered for instant interactive editing both natively (Apple Silicon NEON / x86_64 AVX2 + `rayon`) and inside the browser (**WebAssembly `+simd128`** activating `fearless_simd::WasmSimd128` in `hayro`/`vello_cpu`, `memchr` SIMD fast-paths, `wasm-opt -Oz`, and cached IndexedDB/`hayro::Pdf` handles). Every Pull Request runs **`.github/workflows/bench-regression.yml`** (`cargo xtask bench --include-wasm` + `scripts/compare_bench.py`) against `main` to catch speed or bundle-size regressions automatically.

### Measured Before → After Optimization Impact (`--release`)

| Benchmark | Baseline | Optimized | Speedup / Delta | Key Optimization |
| :--- | ---: | ---: | ---: | :--- |
| **Preeti → Unicode (`1-line` / `3 KB` page, M5 Max)** | 21.1 µs (`4.83 MB/s`) | **1.80 µs (`57.1 MB/s`)** | **11.7× faster** *(+744% on Linux CI)* | `memchr` SIMD PUA/script checks, shared compiled rules, `[Option; 128]` ASCII table, zero-alloc `Cow` pass |
| **Romanized IME (`romanized_to_devanagari`)** | 4.46 µs (`24.7 MB/s`) | **0.42 µs (`225 MB/s`)** | **10.6× faster** *(−82.9% on Linux CI)* | 4-byte stack buffer for uppercase matching + O(1) first-byte table dispatch |
| **Fuzzy Search (`8,000` legal blocks, `CompiledFuzzyQuery`)** | 53.8–61.6 ms | **4.58–5.82 ms** | **10.1–12.2× faster** *(−85.2% on Linux CI)* | Hoisted query compilation, `memchr`/`memchr2` exact fast-path, stack `&[u8]` Levenshtein + bitmask pruning |
| **PDF Span Extraction (`7-page` Preeti+EN, Linux CI)** | 10.17 ms | **1.93 ms** | **5.3× faster** *(−81.0% on Linux CI)* | Downstream gain from 11.7× faster transcoding + zero-alloc BS date scanner (`1 GB/s`) |
| **PDF Render (`25-page` 150 DPI par / 300 DPI single, M5 Max)** | 35.6 / 37.8 ms | **14.1 (`0.57 ms/p`) / 11.5 ms** | **2.5× – 3.3× faster** | Shared `Arc<Pdf>` + per-thread `RenderCache`, opaque RGB8 fast PNG (`CompressionType::Fast` + `FilterType::Sub`), crop-before-copy (**34.8 → 1.4 MB**) |
| **Original-TTF Layout PDF Export (`25-page`, M5 Max)** | 196.0 ms (`74 KB`) | **26.0 ms (`50 KB`)** | **7.54× faster** *(−63.0% CI, −32% PDF size)* | Single-pass pre-shaped `DrawCommand` segments, reusable `rustybuzz::UnicodeBuffer`, Preeti run coalescing |
| **Unicode Bilingual PDF Export (`25-page`, M5 Max)** | 513.8 ms | **121.8 ms** | **4.22× faster** *(−48.9% 7p Unicode CI)* | Eliminated 2–3× redundant text shaping + `OnceLock` embedded Noto font cache |
| **Static Browser Wasm (`target/static-dist/*_bg.wasm`)** | 24.21 MiB (`5.06` gz) | **7.13 MiB (`2.95` gz)** | **−70.5% raw / −41.7% gz** | `[profile.wasm-release]` (`opt-level="z"`, thin LTO), **`+simd128` (276 `v128` funcs)**, `wasm-opt -Oz`, trimmed `hayro`/`krilla` defaults |
| **Server Wasm / Standalone `akshar` Binary** | 14.19 / 43.68 MiB | **2.03 / 22.89 MiB** | **−85.7% / −47.6% raw** | Stripped native release + `wasm-opt -Oz` embedded UI |

Run the full reproducible benchmark suite locally anytime:

```bash
cargo xtask bench --include-wasm --json target/bench.json
```

---

## Differential Testing & Formal / Property-Based Verification

Correctness in legal, judicial, and financial Devanagari documents is non-negotiable — a single dropped matra, swapped halant, or corrupted docket digit changes legal meaning. `akshar` verifies its pure-Rust pipeline through five complementary layers:

1. **5,000+ Case Python `npttf2utf` Differential Oracle ([`crates/akshar-transcode/tests/python_oracle.rs`](crates/akshar-transcode/tests/python_oracle.rs)):**
   Automatically bootstraps an isolated `#[cfg(test)]`-only Python virtual environment under `target/test-python-venv` via [`uv`](https://docs.astral.sh/uv/) (`uv venv` + `uv pip install`, falling back to `python3 -m venv` if `uv` is absent; zero Python in production builds) and cross-checks pure-Rust `akshar-transcode` against `npttf2utf.FontMapper` across **5,000+ generated test cases** spanning `Preeti`, `Kantipur`, `Fontasy_Himali_TT`, `Sagarmatha`, and Private Use Area (`U+F0xx`) recovery.
2. **`PyMuPDF` (`fitz`) Span, Crop & Round-Trip Differential Oracle ([`crates/akshar-pdf/tests/pymupdf_oracle.rs`](crates/akshar-pdf/tests/pymupdf_oracle.rs)):**
   Programmatically constructs synthetic multi-font PDFs (combining subset-prefixed `ABCDEF+Preeti` and `Helvetica` spans on the same baseline) inside a `uv`-managed `#[cfg(test)]` environment and verifies that `akshar-pdf`'s Rust span boundaries, font resolution, and `hayro` block-crop PNG dimensions agree with `PyMuPDF`, alongside full `krilla` Unicode PDF export → re-parse round-trip verification.
3. **Property-Based Invariant Verification (`proptest` in [`crates/akshar-transcode/tests/legal_corpus.rs`](crates/akshar-transcode/tests/legal_corpus.rs)):**
   Runs randomized property-based fuzzing (`512` cases across all 6 legacy font tables) to verify structural algebraic invariants over arbitrary inputs:
   - **Panic-freedom** across arbitrary Unicode/ASCII byte streams,
   - **Zero adjacent duplicate halants** (`\u{094D}\u{094D}`),
   - **Zero orphaned word-initial short-*i* matra** (`U+093F` `ि`),
   - **Byte-for-byte preservation of inline Latin/English citations** (`Writ No. 079-WO-...`, `CAR: ...%`),
   paired with a legal conjunct & Reph torture suite (`उत्प्रेषणयुक्त परमादेश`, `रजिष्ट्रेशन`, `किंकर्तव्यविमूढ`, `द्वन्द्वग्रस्त`, `सम्झौता–पत्र`), community regression corpus ([`community_regressions.jsonl`](crates/akshar-transcode/tests/community_regressions.jsonl)), and reverse `unicode_to_preeti` → `transcode` round-trip proofs in [`crates/akshar-transcode/src/reverse.rs`](crates/akshar-transcode/src/reverse.rs).
4. **End-to-End Browser Verification (Chrome CDP + WebMCP in [`tests/e2e_chrome_webmcp.py`](tests/e2e_chrome_webmcp.py)):**
   Zero-dependency PEP 723 `uv` script (`uv run --script tests/e2e_chrome_webmcp.py`) driving `window.__aksharWebMcp` tools over Chrome DevTools Protocol across Dashboard fuzzy search, AI Settings & model picker, multi-page Workbench pagination, Highlight-and-Edit Romanized live preview, Vim Normal-Mode shortcuts (`?`, `l`/`h`, `j`/`k`, `gg`/`G`, `i`, `:`, `/`), emerald modified-block overlays, and the offline Wasm Scratchpad — asserting zero uncaught JS/Wasm exceptions and zero console errors in both server-backed and zero-backend `static-wasm` deployments.
5. **Memory & Build Safety:**
   Pure-Rust `#![forbid(unsafe_code)]` PDF rasterization via `hayro`, zero C/OpenSSL/Python runtime dependencies, and strict `cargo clippy --workspace --all-targets -- -D warnings` across both native host targets and `wasm32-unknown-unknown`.

---

## Quick Start

### 1. Try Immediately in Your Browser (Zero Install)

Open **[`https://nextdoorhacker.com/akshar/`](https://nextdoorhacker.com/akshar/)** (`https://prasincs.github.io/akshar/` redirects there automatically) — everything runs privately inside your browser via WebAssembly and IndexedDB.

### 2. Prerequisites (Building from Source)

- Rust toolchain (`rust-version = "1.92"`, 2024 edition) with the `wasm32-unknown-unknown` target:
  ```bash
  rustup target add wasm32-unknown-unknown
  ```
- [`trunk`](https://trunkrs.dev/) for building the Leptos WebAssembly frontend:
  ```bash
  cargo install trunk
  ```
- [`uv`](https://docs.astral.sh/uv/) (recommended for `#[cfg(test)]` Python differential oracles, Chrome CDP E2E tests, and Git privacy hooks — zero Python is used in production crates).

### 3. Build & Run

```bash
# Build 100% static zero-backend Wasm bundle into target/static-dist/
cargo xtask build-static --public-url "/"

# Build standalone release binary (embeds compiled Wasm UI + Noto fonts)
cargo xtask build-release

# Launch local private Workbench server (SQLite FTS5 in ./akshar-data)
./target/release/akshar serve --port 8794

# Headless batch CLI conversion (md | txt | json | pdf)
./target/release/akshar convert input.pdf --format md -o output.md
./target/release/akshar convert input.pdf --format pdf -o output_unicode.pdf
./target/release/akshar convert input.pdf --format json -o output.json
```

### 4. Run Tests & Verification Suites

```bash
# Full workspace unit tests, proptest invariants, & uv-managed differential oracles
cargo test --workspace

# Strict lint gate (zero warnings across native + both Wasm targets)
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p akshar-web --target wasm32-unknown-unknown -- -D warnings
cargo clippy -p akshar-web --features static-wasm --target wasm32-unknown-unknown -- -D warnings

# Headless Chrome CDP + WebMCP E2E test against a running akshar server (via uv)
uv run --script tests/e2e_chrome_webmcp.py --app-url http://127.0.0.1:8794
```

### 5. Activate Privacy Guard Git Hooks (Required for Contributors)

This repository includes repo-tracked pre-commit and pre-push hooks (`.githooks/pre-commit`, `.githooks/pre-push`, `.githooks/privacy_check.py`, run via `uv` with automatic `python3` fallback) and a matching GitHub Actions workflow that hard-block committing or pushing `.pdf` files, local SQLite databases (`akshar-data/`, `*.sqlite*`, `*.db`), `.env` files, API keys, private keys, or local machine paths:

```bash
git config core.hooksPath .githooks
```

---

## Contributing, AI Ownership & Signed Commits

Before opening a Pull Request, read **[`AGENTS.md`](AGENTS.md)** — the authoritative engineering and contributor guide for both human contributors and AI coding agents:

- **100% Human Ownership:** AI coding assistants are welcome as productivity tools, never as an excuse, shield, or co-owner. You own every line you submit, must be able to explain it in review, and must personally run all required verification checks (`cargo clippy`, `cargo test --workspace`, and `uv run --script tests/e2e_chrome_webmcp.py` for UI changes).
- **Mandatory Signed Git Commits (`git commit -S`):** Every commit in a Pull Request must be cryptographically signed (SSH or GPG) and verified on GitHub (`Verified`), enforced automatically in CI. See [`AGENTS.md`](AGENTS.md#2-mandatory-signed-git-commits-git-commit--s) for quick SSH and GPG setup steps.
- **Privacy & Pure-Rust Standards:** Activate `git config core.hooksPath .githooks`, use synthetic/public-domain fixtures only, and keep production crates 100% pure Rust (Python tooling via `uv` only for tests, E2E, and hooks).
- **Roadmap & Research:** Track upcoming milestones (Track A hybrid PDF/OCR paper, Akshara error taxonomy, and the standalone feedback & auto-research proposal) in [`docs/ROADMAP.md`](docs/ROADMAP.md) and [`docs/research/`](docs/research/README.md).
- **Nepali Tokenizer Benchmark & Write-Up:** See [`prasincs/nepali-tokenizer-bench`](https://github.com/prasincs/nepali-tokenizer-bench) (17 revision-pinned tokenizers powered by `akshar v0.82.0`), the companion post [*Why official Nepali PDFs cost 5× more to run through an LLM*](https://nextdoorhacker.com/2026/12/25/why-official-nepali-pdfs-cost-5-more-to-run-through-an-llm/), or [![Open In Colab](https://colab.research.google.com/assets/colab-badge.svg)](https://colab.research.google.com/github/prasincs/nepali-tokenizer-bench/blob/main/colab/try_akshar_and_finetune.ipynb) (**try `akshar` & fine-tune on your own PDF/text** with zero Rust).

---

## Licensing & Third-Party Attributions

- **Code:** Dual-licensed under **MIT OR Apache-2.0** (see [`LICENSE.md`](LICENSE.md), [`LICENSE-MIT`](LICENSE-MIT), and [`LICENSE-APACHE`](LICENSE-APACHE)).
- **Bundled Fonts (`assets/fonts/`):** `NotoSansDevanagari-{Regular,Bold}.ttf` and `NotoSans-{Regular,Bold}.ttf` are licensed under the **SIL Open Font License 1.1** (see [`assets/fonts/OFL.txt`](assets/fonts/OFL.txt)). `NotoSansKannada-{Regular,Bold}.ttf` are licensed under the same license (see [`assets/fonts/OFL-NotoSansKannada.txt`](assets/fonts/OFL-NotoSansKannada.txt)).
- **Legacy Font Mapping Tables (`crates/akshar-transcode/src/map.json`):** Derived from `casualsnek/npttf2utf` / `globalpolicy/UnicodeToPreeti` under the **MIT License** (see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)).
