# Third-Party Notices & Attributions

## 1. `npttf2utf` Rule Table (`crates/akshar-transcode/src/map.json`)
- Source: `casualsnek/npttf2utf` (derived in part from `globalpolicy/UnicodeToPreeti` MIT-licensed tables).
- Used for legacy Nepali TTF (`Preeti`, `Kantipur`, `FONTASY_HIMALI_TT`, `Sagarmatha`, `PCS NEPALI`) character mapping and post-rules.
- Attribution: Copyright (c) 2017 Global Policy / npttf2utf contributors (MIT License for mapping tables).

## 2. Noto Fonts (`assets/fonts/`)
- `NotoSansDevanagari-Regular.ttf`, `NotoSansDevanagari-Bold.ttf`
- `NotoSans-Regular.ttf`, `NotoSans-Bold.ttf`
- License: SIL Open Font License 1.1 (see `assets/fonts/OFL.txt`).
- `NotoSansKannada-Regular.ttf`, `NotoSansKannada-Bold.ttf` (v2.006, static instances from Google Fonts)
  - Copyright 2022 The Noto Project Authors (https://github.com/notofonts/kannada).
  - License: SIL Open Font License 1.1 (see `assets/fonts/OFL-NotoSansKannada.txt`).

## 3. Distance-Based Release Tooling & Release Notes Generator (`scripts/auto-version.sh`, `.github/workflows/release.yml`, `crates/akshar-release-notes/`)
- Source: Adapted from `anchorageoss/visualsign-parser` (`scripts/auto-version.sh`, `.github/workflows/release.yml`, and `src/tools/release-notes/`).
- License: Apache License 2.0 (see `LICENSE-APACHE`).

## 4. `JehadurRE/Bijoy2Unicode` (`crates/akshar-transcode/src/bijoy.rs`)
- Source: `https://github.com/JehadurRE/Bijoy2Unicode` (Bijoy / SutonnyMJ → Bengali Unicode mapping tables, reph/kar reorder algorithm, detection helpers, and test vectors).
- Attribution: Copyright (c) 2026 Md. Jehadur Rahman Emran (MIT License; see `LICENSE-MIT`).

## 5. Kannada Legacy Encodings (`crates/akshar-transcode/src/kannada_nudi.tsv`, `crates/akshar-transcode/tests/kannada_oracle/`)
- Source: `https://github.com/openkannada/legacy-encodings` at `d455604e7ffd730df0a09c3bf48922bdcc18f160`.
  - `tables/nudi.tsv`: the Nudi / Baraha glyph table, vendored unmodified as `kannada_nudi.tsv`.
  - `reference/kle.py` and the `nudi` rows of `conformance/edge-cases.tsv`: test-only oracle and test vectors.
  - `crates/akshar-transcode/src/kannada.rs` implements the reading rules of the specification (`spec/kle.md`, section 5) and follows the structure of the reference reader.
- Attribution: Copyright 2026 The Open Kannada Authors (`MIT OR Apache-2.0`; see `LICENSE-MIT` and `LICENSE-APACHE`). The specification text is CC BY 4.0 and is not copied here.
