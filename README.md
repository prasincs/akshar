# अक्षर `akshar`

A Rust + WebAssembly Nepali PDF-to-Unicode workbench for inspecting, transcoding (Preeti, Kantipur, Fontasy Himali TT, Sagarmatha), editing (Romanized phonetic & direct Devanagari), searching, and exporting legacy Nepali PDF documents.

## Live Browser App (100% Local Wasm)

The static Wasm build runs entirely inside your browser via WebAssembly + IndexedDB (zero server uploads, zero external tracking):

- **Live GitHub Pages**: `https://prasincs.github.io/akshar/`
- **Build static bundle locally**:
  ```bash
  cargo xtask build-static --public-url "/"
  ```

## Local CLI + Web Server

```bash
cargo xtask build-release
./target/release/akshar serve --port 8794
```

## Development & Privacy Guard Hooks

This repository ships repo-tracked Git hooks (`.githooks/pre-commit` and `.githooks/pre-push`) that block committing or pushing private PDFs, local databases (`akshar-data/`, `*.sqlite*`, `*.db`), `.env` files, API keys, local machine paths, or private identifiers.

Activate the hooks after cloning:

```bash
git config core.hooksPath .githooks
```

## License

Dual-licensed under MIT OR Apache-2.0. Bundled Noto Sans fonts are licensed under the SIL Open Font License (see `assets/fonts/OFL.txt` and `THIRD_PARTY_NOTICES.md`).
