# Script Modes: Nepali & Bangla Parity

`akshar` supports two script modes via `akshar_transcode::ScriptMode` (`Nepali` default, `Bangla` opt-in), shared across the browser UI (`localStorage` key `akshar_script_mode`), Rust core, Python SDK (`akshar_sdk.direct`), and TypeScript/Wasm SDK (`@akshar/sdk/direct`).

## Supported Legacy Encodings

| Script Mode | Legacy Fonts / Encodings | Notes |
| :--- | :--- | :--- |
| **`Nepali`** (`"nepali"`) | `Preeti`, `Kantipur`, `Fontasy Himali TT`, `Sagarmatha`, `Kanchan`, `PCS NEPALI` | Full PDF layout extraction, 3-tier font resolution, PUA `U+F0xx` normalization, Romanized Devanagari IME, Nepali grammar linter, and `BS → AD` date detection. |
| **`Bangla`** (`"bangla"`) | `Bijoy` / `SutonnyMJ` (MIT-attributed to `JehadurRE/Bijoy2Unicode`) | Pure-Rust legacy ASCII → Unicode Bengali conversion preserving precomposed `ড়`/`ঢ়`/`য়` (`U+09DC`/`U+09DD`/`U+09DF`), mixed English/Unicode pass-through, and unmapped byte scanning. |

## Feature Parity Matrix

| Surface | `Nepali` (Devanagari / Preeti) | `Bangla` (Bengali / Bijoy) |
| :--- | :---: | :---: |
| **`akshar-transcode` (Rust core)** | ✅ Full | ✅ Full (`bijoy.rs`) |
| **Python SDK (`akshar_sdk.direct`)** | ✅ Full | ✅ `convert_bijoy`, `convert_bijoy_mixed`, `looks_like_bijoy`, `has_bengali_unicode`, `scan_bijoy_unmapped` |
| **TS/Wasm SDK (`@akshar/sdk/direct`)** | ✅ Full | ✅ `convertBijoy`, `convertBijoyMixed`, `looksLikeBijoy`, `hasBengaliUnicode`, `scanBijoyUnmapped` |
| **Web UI: Global `Script Mode` dropdown** | ✅ Default (`#global-script-mode`) | ✅ Shared across routes (`localStorage`) |
| **Web UI: Wasm Scratchpad (`/scratchpad`)** | ✅ Romanized IME + Legacy TTF + Grammar + Byte Debugger | ✅ Bijoy/SutonnyMJ converter, skip-English toggle, `lang="bn"`, unmapped byte scanner |
| **Web UI: Dashboard (`/`)** | ✅ Full PDF/image intake, font audit, BS→AD, fuzzy search | ℹ️ Mode-aware hero & banner linking to Bijoy Scratchpad (PDF library pipeline remains Nepali-first) |
| **Web UI: Workbench (`/doc/:id`)** | ✅ Full split-pane edit, Romanized IME, grammar linter, PDF re-export | ℹ️ Mode-aware banner; IME, grammar linter & BS→AD remain Nepali-only |
| **Web UI: Arena (`/arena`)** | ✅ Devanagari review queue | ⏳ Planned follow-up |
| **`akshar-pdf` / `krilla` PDF export** | ✅ Full | ⏳ Planned follow-up |

## Companion Benchmarks

- **Nepali (17 tokenizers, `akshar v0.82.0`):** [`prasincs/nepali-tokenizer-bench`](https://github.com/prasincs/nepali-tokenizer-bench)
- **Bangla (15 tokenizers, `bijoy-rs`):** [`prasincs/bangla-tokenizer-bench`](https://github.com/prasincs/bangla-tokenizer-bench)

## Quick SDK Examples

### Python (`akshar_sdk.direct`)

```python
from akshar_sdk import direct

raw = "Avgvi †mvbvi evsjv — Kg©KZ©vi ch©šÍ Kvh©µg"
print(direct.looks_like_bijoy(raw))         # True
print(direct.convert_bijoy_mixed(raw))      # আমার সোনার বাংলা — কর্মকর্তার পর্যন্ত কার্যক্রম
print(direct.has_bengali_unicode("বাংলা"))   # True
print(direct.scan_bijoy_unmapped(raw))      # Counts of any suspicious leftover bytes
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

const raw = "Avgvi †mvbvi evsjv — Kg©KZ©vi ch©šÍ Kvh©µg";
console.log(looksLikeBijoy(raw));       // true
console.log(convertBijoyMixed(raw));    // আমার সোনার বাংলা — কর্মকর্তার পর্যন্ত কার্যক্রম
console.log(convertBijoy(raw));         // Strict full-string conversion
console.log(hasBengaliUnicode("বাংলা")); // true
console.log(scanBijoyUnmapped(raw));
```

## Attribution

The Bijoy / SutonnyMJ mapping rules in `crates/akshar-transcode/src/bijoy.rs` are MIT-attributed to [`JehadurRE/Bijoy2Unicode`](https://github.com/JehadurRE/Bijoy2Unicode) (`Copyright (c) 2026 Md. Jehadur Rahman Emran`). See [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md).
