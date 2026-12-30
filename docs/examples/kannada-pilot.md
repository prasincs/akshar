# Kannada Pilot Examples (Synthetic / Zero PII)

These examples exercise the South Indian Indic-2 pilot in `akshar-transcode` and `akshar-pdf` using **synthetic data only** (no personal documents or identifiers).

## 1. Legacy Kannada (`Nudi` / `Baraha` / `Kuvempu`) → Unicode Transcoding

Runs completely offline with zero I/O using `KannadaCodec`, `convert_kannada_to_unicode`, `convert_kannada_mixed`, `has_kannada_unicode`, and `scan_unmapped`:

```bash
cargo run -p akshar-transcode --example kannada_transcode_demo
```

Demonstrates:
- Core Nudi vowels, consonants, digits, and *arkavattu* (`Phð` → `ಕರ್ಮ`) reordering.
- Native Unicode pass-through (`ಕರ್ನಾಟಕ ಸರ್ಕಾರ`).
- Token-level mixed English + Unicode + legacy Nudi conversion.
- Unmapped extended-byte QA scanning via `scan_unmapped`.

## 2. Kannada PDF Form Overlay (`fill_pdf_with_scripts`)

Generates a blank single-page A4 PDF in memory, shapes Kannada Unicode text via `krilla` + `rustybuzz` using `ExtraScriptFonts`, and prints the structured `FillReport`:

```bash
cargo run -p akshar-pdf --example kannada_form_fill_demo
```

Optionally pass a custom Kannada TTF/TTC font and output path:

```bash
cargo run -p akshar-pdf --example kannada_form_fill_demo -- \
  --font /path/to/NotoSansKannada-Regular.ttf \
  --out /tmp/kannada_demo_filled.pdf
```

> **Note:** On macOS, the example auto-detects `/System/Library/Fonts/NotoSansKannada.ttc`. If no Kannada font is present on your machine, pass `--font`. When calling `fill_pdf` without Kannada font bytes, `akshar-pdf` explicitly returns `MISSING_GLYPH` mentioning Kannada.

## Current Scope & Follow-Up

- This pilot ships a verified **Phase 1a core mapping table** (`NUDI_CORE_MAP`) ready to accept full dual-licensed (`MIT OR Apache-2.0`) mapping tables from `openkannada/legacy-encodings`.
- Checked-in `bindings/ts/wasm/akshar_wasm_bg.wasm` should be rebuilt via `wasm-pack` in CI to include the latest `akshar-pdf` alignment/image/vector-mark changes merged onto `main`.
