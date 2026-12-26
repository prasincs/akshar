# Script Modes: Nepali & Bangla Parity

`akshar` supports two script modes via `akshar_transcode::ScriptMode` (`Nepali` default, `Bangla` opt-in). In the browser UI, selection is resolved in order from:
1. URL query parameter (`?script=bangla` / `?mode=bn` / `?lang=bn` or `nepali` / `ne`)
2. `localStorage` (`akshar_script_mode`)
3. Browser locale (`navigator.languages` / `navigator.language`: `bn*` → Bangla, `ne*` → Nepali)
4. Default (`Nepali`)

Changing the dropdown updates `localStorage` and updates `?script=bangla` via `history.replaceState` so Bangla links can be shared directly.

## Supported Legacy Encodings

| Script Mode | Legacy Fonts / Encodings | Notes |
| :--- | :--- | :--- |
| **`Nepali`** (`"nepali"`) | `Preeti`, `Kantipur`, `Fontasy Himali TT`, `Sagarmatha`, `Kanchan`, `PCS NEPALI` | Full PDF layout extraction, 3-tier font resolution, PUA `U+F0xx` normalization, Romanized Devanagari IME, Nepali grammar linter, and `BS → AD` date detection. |
| **`Bangla`** (`"bangla"`) | `Bijoy` / `SutonnyMJ` (MIT-attributed to `JehadurRE/Bijoy2Unicode`) | Pure-Rust legacy ASCII → Unicode Bengali conversion preserving precomposed `U+09DC`/`U+09DD`/`U+09DF` (`ড়`/`ঢ়`/`য়`), PUA `U+F020..=U+F0FF` normalization, token-level mixed English/Unicode pass-through, and unmapped byte scanning. |

> **Font Rendering Note:** `assets/fonts/` currently bundles `NotoSans` and `NotoSansDevanagari` only. `NotoSansBengali` is **not** yet bundled, so Bangla text uses OS fallback fonts (`Noto Sans Bengali`, `Kohinoor Bangla`, `Bangla Sangam MN`, `Nirmala UI`).
>
> **Unicode NFC Note:** Precomposed `U+09DC`/`U+09DD`/`U+09DF` are in the Unicode NFC Composition Exclusions list. If comparing output against NFC-normalized corpora or modern OS Bangla IMEs, normalize both sides first.

## Feature Parity Matrix

| Surface | `Nepali` (Devanagari / Preeti) | `Bangla` (Bengali / Bijoy) |
| :--- | :---: | :---: |
| **`akshar-transcode` (Rust core)** | ✅ Full | ✅ `bijoy.rs` (24/24 upstream vectors + PUA + token-level mixed mode) |
| **Python SDK (`akshar_sdk.direct`)** | ✅ Full | ✅ `convert_bijoy`, `convert_bijoy_mixed`, `looks_like_bijoy`, `has_bengali_unicode`, `scan_bijoy_unmapped` |
| **TS/Wasm SDK (`@akshar/sdk/direct`)** | ✅ Full | ✅ `convertBijoy`, `convertBijoyMixed`, `looksLikeBijoy`, `hasBengaliUnicode`, `scanBijoyUnmapped` |
| **Web UI: Global `Script Mode` dropdown** | ✅ Default (`#global-script-mode`) | ✅ Shared across routes (`localStorage` + `?script=bangla` URL) |
| **Web UI: Wasm Scratchpad (`/scratchpad`)** | ✅ Romanized IME + Legacy TTF + Grammar + Byte Debugger | ✅ Bijoy/SutonnyMJ converter, skip-English toggle, `lang="bn"`, unmapped byte scanner |
| **Web UI: Dashboard (`/`)** | ✅ Full PDF/image intake, font audit, BS→AD, fuzzy search | ℹ️ Mode-aware hero & banner linking to Bijoy Scratchpad (PDF library pipeline remains Nepali-only; `SutonnyMJ`/Bengali fonts are guarded against Preeti fallback) |
| **Web UI: Workbench (`/doc/:id`)** | ✅ Full split-pane edit, Romanized IME, grammar linter, PDF re-export | ℹ️ Mode-aware banner; IME, grammar linter & BS→AD remain Nepali-only |
| **Web UI: Arena (`arena.rs`)** | ℹ️ Source file exists but not routed in UI | ⏳ Planned follow-up |
| **`akshar-cli`** | ✅ Full | ⏳ Planned follow-up |
| **`akshar-pdf` / `krilla` PDF export** | ✅ Full | ⏳ Planned follow-up |

## Companion Benchmarks

- **Nepali (17 tokenizers, `akshar v0.82.0`):** [`prasincs/nepali-tokenizer-bench`](https://github.com/prasincs/nepali-tokenizer-bench)
- **Bangla (15 tokenizers, `bijoy-rs`):** [`prasincs/bangla-tokenizer-bench`](https://github.com/prasincs/bangla-tokenizer-bench)

## Quick SDK Examples

### Python (`akshar_sdk.direct`)

```python
from akshar_sdk import direct

raw = "Order No. 2026/BD: Avgvi †mvbvi evsjv \u00d1 Kg©KZ©vi ch©šÍ Kvh©µg"
print(direct.looks_like_bijoy(raw))         # True
converted = direct.convert_bijoy_mixed(raw)
print(converted)
print(direct.has_bengali_unicode(converted))  # True
print(direct.scan_bijoy_unmapped(converted))  # {} when clean
```

### TypeScript / JavaScript (`@akshar/sdk/direct`)

```ts
import {
  initAkshar,
  convertBijoy,
  convertBijoyMixed,
  looksLikeBijoy,
  hasBengaliUnicode,
  scanBijoyUnmapped,
} from "@akshar/sdk/direct";

await initAkshar();

const raw = "Order No. 2026/BD: Avgvi †mvbvi evsjv \u00d1 Kg©KZ©vi ch©šÍ Kvh©µg";
console.log(looksLikeBijoy(raw));              // true
const converted = convertBijoyMixed(raw);
console.log(converted);
console.log(hasBengaliUnicode(converted));     // true
console.log(scanBijoyUnmapped(converted));     // {} when clean
console.log(convertBijoy("Avgvi evsjv"));      // pure-ASCII Bijoy (explicit)
```

## Attribution

The Bijoy / SutonnyMJ mapping rules in `crates/akshar-transcode/src/bijoy.rs` are MIT-attributed to [`JehadurRE/Bijoy2Unicode`](https://github.com/JehadurRE/Bijoy2Unicode) (`Copyright (c) 2026 Md. Jehadur Rahman Emran`). See [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md).
