# ADR 0001: Zero-Wasm QR Stamp Verifier (`verify.html`)

- **Status:** Accepted
- **Date:** 2026-12-27
- **Context:** PR #108 (`feat/zkp-qr-stamp`) — branded QR stamp verification on mobile browsers, specifically iOS Lockdown Mode

## Context

Printed `akshar` forms can embed a branded QR stamp (`akshar-pdf::zkp_qr`) linking to a `#zkp=v1&...` URL fragment. Previously, that QR targeted `/fill#zkp=v1&...`, which loads the Leptos WebAssembly SPA (`index.html` / `index.static.html`).

On **iOS Safari in Lockdown Mode** (and hardened corporate browsers without `'wasm-unsafe-eval'`), **WebAssembly is disabled**. Because the SPA entrypoints have an empty `<body>`, scanning the QR code on an iPhone in Lockdown Mode rendered a **blank white screen**.

QR verification itself needs only two primitives:
1. Parsing a small URL hash fragment (`#zkp=v1&m=...&i=...&d=...&n=...`).
2. Computing `SHA-256` of a user-selected local PDF file in the browser with zero uploads.

## Decision

1. Ship a standalone, dependency-free static HTML page at **`crates/akshar-web/verify.html`**, copied verbatim into **both** build targets via `<link data-trunk rel="copy-file" href="verify.html" />` in both `index.html` (`Trunk.toml` → `target/trunk-dist`) and `index.static.html` (`Trunk.static.toml` → `target/static-dist`).
2. Point newly generated QR stamps at **`/verify.html#zkp=v1&...`** (preserving deployment subpaths such as `/akshar/verify.html`).
3. Keep a hidden `<div id="akshar-nowasm-fallback" hidden>` in both SPA entrypoints (so it never interferes with `mount_to_body` or WCAG landmark audits) that reveals a link to `verify.html` (preserving `location.hash`) only when `typeof WebAssembly !== "object"` or a `WebAssembly.CompileError` / `InstantiateError` fires via `error` or `unhandledrejection` before `#main-content` mounts.
4. Preserve `window.location.hash` in `xtask`'s GitHub Pages `404.html` redirect so `#zkp=v1&...` survives even when `sessionStorage` is blocked (with a `<noscript>` fallback link).
5. Serve all `.html` files (including the SPA fallback `index.html`) with `Cache-Control: no-store, no-cache, must-revalidate` and security headers in `crates/akshar-cli/src/server.rs`, and return `404` for missing `.html` paths (case-insensitive) instead of SPA-rewriting them to `index.html`.
6. Upgrade emitted `d` (and optional `s` schema attestation) hash prefixes from **16 hex chars (64-bit)** to **32 hex chars (128-bit)** while remaining backward-compatible with `16..=64` hex chars in parsers (displaying a legacy short-hash warning when `< 32` chars).
7. Add **`QrStampMode::SchemaAttestation` (`schema_attest`)** binding `s=` to `FormSchema::canonical_sha256_hex()` (fields sorted by `(page_number, id)`, normalized geometry/colors/types/rules) so any edit to the form schema or its field items fails verification in both `/fill` and zero-Wasm `verify.html`.

## Bounded Exception to `AGENTS.md` §3.1

`AGENTS.md` §3.1 keeps all production crates 100% pure Rust (zero Node.js, npm, Vite, TypeScript, or external JS toolchains).

**Scope invariant:** Inline HTML/CSS/ES2020 JavaScript in `crates/akshar-web` is permitted **strictly** for execution environments or lifecycle phases where WebAssembly cannot run:
- `404.html` SPA redirect (`xtask`),
- pre-Wasm redirect restoration and no-Wasm fallback (`index.html`, `index.static.html`), and
- `verify.html` (Lockdown Mode QR stamp verifier).

This ADR **does not** authorize moving application UI, PDF parsing, transcoding, or form filling out of Rust/Wasm. A Rust unit test (`verify_html_respects_policy_guardrails`) mechanically enforces that `crates/akshar-web/verify.html` stays `<= 320` lines and contains zero forbidden tokens (case-insensitive: `innerhtml`, `outerhtml`, `insertadjacenthtml`, `document.write`, `eval(`, `function(`, `fetch(`, `xmlhttprequest`, `websocket`, `sendbeacon`, `eventsource`, `worker(`, `import(`, `@font-face`, `.wasm`, `http://`, `https://`).

## Security, Privacy & Cryptographic Honesty

- **No PII or partial national IDs in QR stamps:** Never embed raw or partial Citizenship No., SSN, national ID digits (not even last 4), phone numbers, or emails in QR payloads or sidecar summaries.
- **Per-document IDs & salted commitments:** Use a time-ordered **`UUIDv7` `doc_id`** as an opaque per-document reference for registry lookup / one-time redemption (noting its 48-bit millisecond timestamp can correlate creation time). For low-entropy sensitive fields, pair with a separate **128-bit CSPRNG `salt`** inside the commitment/sidecar rather than relying on `UUIDv7` alone.
- **OCR-ready `a=` answers digest (zero circularity):** `FormSchema::canonical_answers_sha256_hex()` hashes every non-manual field's `(id, page_number, label, rect, field_type, normalized_value)` sorted by `(page_number, id)` while excluding `Signature`/`Thumbprint`/`Photo` fields so embedding the QR stamp never invalidates `a=`. Mutable filename `title` is excluded from `canonical_json()` so exported `form-map.json` matches `/fill` stamps.
- **Honest unsigned UI:** Unsigned hash matches in `verify.html` render **amber** (never green) alongside a bold Nepali disclaimer (*"यो पेजले डिजिटल फाइलको ह्यास मात्र जाँच्छ — छापिएको कागज वा व्यक्तिको पहिचान प्रमाणित गर्दैन।"*).
- **Strict CSP & frame-busting:** `verify.html` sets `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';">`, `referrer="no-referrer"`, and refuses to run when `window.top !== window.self` (preventing cross-origin clickjacking on hosts like GitHub Pages that omit `X-Frame-Options`).
- **No XSS, BiDi spoofing, or parser differentials:** Fragment length is capped at `<= 512` chars before parsing. Both Rust and JS enforce identical strict raw-ASCII validation (no `decodeURIComponent`, no duplicate keys, no empty keys/trailing `&`, exact `zkp=v1`, `m` strictly `secondary_factor | in_lieu | schema_attest`, `d` and optional `s` strictly `/^[0-9a-fA-F]{16,64}$/`), and render values inside `<code dir="ltr">` via `textContent` only. Async WebCrypto checks use sequence tokens + captured hash snapshots so `hashchange` mid-hash can never yield a false-positive match.
- **Collision resistance:** A 64-bit (`16`-hex) digest allows a practical birthday collision (`~2^32` hashes, seconds on commodity hardware) if a malicious submitter prepares both a benign and a tampered PDF before stamping. Emitting **128 bits (`32` hex chars)** raises birthday cost to `~2^64` while keeping the QR matrix compact.
- **Unauthenticated v1 issuer label:** `zkp=v1` carries no cryptographic issuer signature yet. `verify.html` labels `i=` as **"Self-asserted label (UNVERIFIED)"** and states explicitly that a green match proves **only file hash equality, not issuer or signer identity**.
- **Circular whole-file hash limitation (pre-PAdES `/ByteRange`):** Embedding a QR stamp inside `*-filled.pdf` changes the file's SHA-256 after `d` is computed from the input PDF. Until ISO 32000-2 / PAdES `/ByteRange` incremental updates are implemented:
  - **Detached workflow:** Export `*-filled.pdf` first, reload it to hash the final bytes, and use **Download QR PNG** as a detached stamp.
  - **Embedded stamp workflow:** `d` binds to the *pre-stamp input PDF* loaded into `/fill`, not the post-export `*-filled.pdf` bytes.
- **MobileSafari & LAN HTTP guards:** `crypto.subtle.digest` works in iOS Lockdown Mode over HTTPS and `localhost`, but is `undefined` on plain LAN HTTP (`isSecureContext === false`). `verify.html` guards this explicitly and refuses files `> 50 MB` before buffering.
- **WCAG 2.1 AA contrast:** Solid `#0033CC` (8.95:1) and `#B45309` (5.02:1) badges keep `#FFFFFF` text in both themes; dark-mode text/border accents switch to `#93C5FD` and `#FCD34D`.

## Alternatives Considered

1. **Keep `/fill` Wasm-only:** Rejected — completely unusable on iOS Lockdown Mode and locked-down corporate browsers.
2. **Server-side HTML verification endpoint:** Rejected — breaks `static-wasm` deployments (GitHub Pages / Netlify) and would require uploading sensitive government PDFs to compute SHA-256.
3. **Pure-Rust SSR HTML only:** Still cannot hash a local PDF client-side without Wasm or uploading the PDF.

## Consequences

- **Positive:** QR verification loads in `<100 ms` with zero Wasm, zero uploads, zero external network requests, and full iOS Lockdown Mode compatibility across native server, Netlify previews, and GitHub Pages.
- **Negative:** Small (~200-line) standalone HTML file maintained alongside `crates/akshar-pdf/src/zkp_qr.rs`; mitigated by shared validation rules and automated Rust guardrail tests.
