# `akshar-sdk` — Zero-Dependency Typed Python SDK

Zero-dependency **Python 3.11+** client for the `akshar serve` HTTP API with **static types generated directly from Rust** (`crates/akshar-types`) via [`schemars`](https://docs.rs/schemars/) + [`datamodel-code-generator`](https://koxudaxi.github.io/datamodel-code-generator/), mirroring [`bindings/ts`](../ts).

Rust remains the **single source of truth**: no hand-maintained duplicate DTOs, and zero impact on default or Wasm builds.

## Install Prebuilt Packages (Zero Rust — Recommended for Google Colab)

Every GitHub Release attaches prebuilt `abi3-py311` wheels (Linux `x86_64`/`aarch64` + macOS `arm64`, with `--features pdf` included) and a SHA256-verified PEP 503 `pip-links.html` index:

```bash
curl -fsSL https://github.com/prasincs/akshar/releases/latest/download/pip-links.html -o /tmp/akshar-links.html
pip install --only-binary=:all: --find-links /tmp/akshar-links.html akshar-native akshar-sdk
```

Works directly in Google Colab and Python 3.11+ environments with **no Rust toolchain required**.

## Install from Source (via `uv` or `pip`)

```bash
uv add --editable ./bindings/python
```

Or import directly with `PYTHONPATH=bindings/python`:

```python
from akshar_sdk import AksharClient, AksharApiError, models

client = AksharClient(base_url="http://127.0.0.1:8794")

cfg = client.get_config()
print(cfg["version"], cfg["llm_configured"])

docs = client.list_documents()
hits = client.search_blocks("samjhauta", fuzzy=True, limit=10)

patch: models.UpdateBlockRequest = {
    "current_unicode_text": "नेपाल सरकार",
    "english_text": None,
    "font_override": None,
    "reason": "python_sdk_edit",
    "mark_verified": None,
    "verification_action": "preserve",
    "style": None,
}
client.update_block(hits[0]["block_id"], patch)
```

## Regenerating Python Types from Rust

All types in `akshar_sdk/models.py` are generated from `schema/akshar_types.schema.json`, which is emitted by the opt-in `schema-export` Cargo feature on `akshar-types`:

```bash
# 1. Export Draft-07 JSON Schema directly from Rust DTOs (single source of truth)
cargo test -p akshar-types --features schema-export

# 2. Generate stdlib typing.TypedDict + Literal models (zero runtime deps)
uv run --script scripts/gen_python_sdk.py
```

Commit `bindings/python/schema/akshar_types.schema.json` and `bindings/python/akshar_sdk/models.py` together whenever a DTO or enum in `crates/akshar-types` changes.

## Direct In-Process Library Usage (`akshar_sdk.direct`, Zero Server / Zero HTTP)

Use `akshar` **directly inside Python** at native Rust speed via [`crates/akshar-py`](../../crates/akshar-py) (PyO3 + `maturin` + `.pyi` stubs) — no running `akshar serve` process, no HTTP, and no outbound calls:

```bash
# Transcoder, IME, Confidence Linter, Grammar Check, BS->AD dates
uv tool run maturin develop --manifest-path crates/akshar-py/Cargo.toml

# Add `--features pdf` for direct in-process PDF extraction (`extract_pdf`)
uv tool run maturin develop --manifest-path crates/akshar-py/Cargo.toml --features pdf
```

```python
from akshar_sdk import direct

# Font is auto-detected by default (and can be explicitly overridden, e.g. font="Fontasy Himali TT")
print(direct.detect_font("g]kfn ;/sf/ — Writ No. 079-WO-1024"))
print(direct.transcode_mixed("g]kfn ;/sf/ — Writ No. 079-WO-1024"))
print(direct.transcode_mixed("g]kfn ;/sf/", font="Preeti"))  # explicit override
print(direct.romanized_to_devanagari("nepaal sarakaar 2081/04/15"))
print(direct.extract_bs_dates("२०८१/०४/१५"))
print(direct.lint_unicode_confidence("नेपाल सरकार"))
print(direct.check_nepali_grammar("अाज अिधकार पनेर्", mode="editorial"))

if direct.has_pdf_support():
    print(direct.classify_akshara_errors("नेपाल सरकार", "नपाल सरकार"))
    with open("sample.pdf", "rb") as f:
        extracted = direct.extract_pdf(f.read())

# Bangla (Bijoy / SutonnyMJ) -> Unicode Bengali (precomposed U+09DC/U+09DD/U+09DF preserved)
bijoy_sample = "Order No. 2026/BD: Avgvi †mvbvi evsjv \u00d1 Kg©KZ©vi ch©šÍ Kvh©µg"
print(direct.looks_like_bijoy(bijoy_sample))
converted = direct.convert_bijoy_mixed(bijoy_sample)
print(converted)
print(direct.has_bengali_unicode(converted))
print(direct.scan_bijoy_unmapped(converted))  # {} when clean
```

All JSON-returning calls reuse the exact same generated `akshar_sdk.models` `TypedDict` contracts as `AksharClient`.

## Parity with `@akshar/sdk`

Every method on `AksharClient` mirrors `bindings/ts/src/client.js` (config, settings, model discovery, local `llama.cpp`, documents, pages, blocks, revisions, LLM actions, and exact/regex/fuzzy search), using only Python's standard library (`urllib.request`, `json`, `typing`).
