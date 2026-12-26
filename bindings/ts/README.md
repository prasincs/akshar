# `@akshar/sdk` — JavaScript & TypeScript SDK + WebMCP Bridge

Zero-dependency **ESM JavaScript** package with full **TypeScript types generated directly from Rust** (`crates/akshar-types`) via [`ts-rs`](https://docs.rs/ts-rs/latest/ts_rs/).

`akshar`'s own UI remains **100% Pure Rust** (`Leptos 0.8` CSR Wasm) with zero Node.js or npm required in production builds (`AGENTS.md` §3.1). This package lives outside the Rust runtime so external JS and TS projects can consume `akshar serve` APIs and the browser WebMCP bridge cleanly with **no build step required**.

## Quick Install / Import

Install the prebuilt tarball (including `src/`, `generated/`, and `wasm/`) directly from the latest GitHub Release — **zero Rust toolchain required**:

```bash
npm install https://github.com/prasincs/akshar/releases/latest/download/akshar-sdk-ts.tgz
```

Or point directly to `bindings/ts` in any local JS/TS project (Node 18+, Deno, Bun, Vite, Next.js, or browser `<script type="module">`):

```json
{
  "dependencies": {
    "@akshar/sdk": "file:../akshar/bindings/ts"
  }
}
```

Or import by relative path directly in plain JavaScript:

```js
import {
  AksharClient,
  AksharApiError,
  getAksharWebMcp,
  listAksharWebMcpTools,
  callAksharWebMcpTool,
} from "./bindings/ts/src/index.js";
```

Subpath exports are also available:

- `@akshar/sdk` — client, WebMCP helpers, and all generated types
- `@akshar/sdk/client` — `AksharClient` and `AksharApiError` (HTTP → `akshar serve`)
- `@akshar/sdk/direct` — **direct in-process WebAssembly library** (zero server, zero HTTP, zero outbound calls!)
- `@akshar/sdk/webmcp` — `getAksharWebMcp`, `listAksharWebMcpTools`, `callAksharWebMcpTool`
- `@akshar/sdk/types` — type-only barrel export of all 55 `ts-rs` generated DTOs/enums

## Usage: Direct In-Process Library (Zero Server / Zero HTTP)

Call `akshar` directly inside Node.js, Deno, Bun, Vite, or any browser via `crates/akshar-wasm` (`wasm-bindgen` + `.d.ts`):

```ts
import {
  initAkshar,
  detectFont,
  transcodeMixed,
  romanizedToDevanagari,
  checkNepaliGrammar,
  extractBsDates,
  convertBijoy,
  convertBijoyMixed,
  looksLikeBijoy,
  hasBengaliUnicode,
  scanBijoyUnmapped,
} from "@akshar/sdk/direct";

await initAkshar(); // or pass Wasm bytes/URL in Node.js

// Auto-detects legacy font (or preserves Unicode/English) by default; pass font to override
console.log(detectFont("g]kfn ;/sf/ — Writ No. 079-WO-1024"));
console.log(transcodeMixed("g]kfn ;/sf/ — Writ No. 079-WO-1024"));
console.log(transcodeMixed("g]kfn ;/sf/", "Preeti")); // explicit override
console.log(romanizedToDevanagari("nepaal sarakaar 2081/04/15"));
console.log(extractBsDates("२०८१/०४/१५"));
console.log(checkNepaliGrammar("अाज अिधकार पनेर्", "editorial"));

// Bangla (Bijoy / SutonnyMJ) -> Unicode Bengali (precomposed U+09DC/U+09DD/U+09DF preserved)
const bijoySample = "Order No. 2026/BD: Avgvi †mvbvi evsjv \u00d1 Kg©KZ©vi ch©šÍ Kvh©µg";
console.log(looksLikeBijoy(bijoySample));
const converted = convertBijoyMixed(bijoySample);
console.log(converted);
console.log(convertBijoy("Avgvi evsjv"));      // pure-ASCII Bijoy (explicit)
console.log(hasBengaliUnicode(converted));
console.log(scanBijoyUnmapped(converted));     // {} when clean
```

Rebuild the Wasm artifact from Rust:

```bash
cargo build --manifest-path crates/akshar-wasm/Cargo.toml --target wasm32-unknown-unknown --release
wasm-bindgen --target web --out-dir bindings/ts/wasm crates/akshar-wasm/target/wasm32-unknown-unknown/release/akshar_wasm.wasm
```

## Usage: JavaScript (ESM)

```js
import { AksharClient } from "@akshar/sdk";

const client = new AksharClient({ baseUrl: "http://127.0.0.1:8794" });

// List documents and inspect exact font provenance
const docs = await client.listDocuments();
console.log(docs[0]?.filename, docs[0]?.font_provenance);

// Search (exact numeric match by default; opt-in fuzzy/regex)
const hits = await client.searchBlocks("591", { limit: 10 });
const fuzzyHits = await client.searchBlocks("samjhauta", { fuzzy: true });

// Update block text & preserve VerifiedGold unless explicitly changed
const updated = await client.updateBlock(hits[0].block_id, {
  current_unicode_text: "नेपाल सरकार",
  english_text: null,
  font_override: null,
  reason: "js_sdk_edit",
  mark_verified: null,
  verification_action: "preserve",
  style: null,
});

// Trigger Vision OCR / typo cleanup / translation
const translation = await client.runLlmAction(updated.id, "translate");
console.log(translation.text);
```

## Usage: TypeScript

```ts
import {
  AksharClient,
  type DocumentDetail,
  type UpdateBlockRequest,
  type VerificationAction,
} from "@akshar/sdk";

const client = new AksharClient({
  baseUrl: "http://127.0.0.1:8794",
  adminToken: process.env.AKSHAR_ADMIN_TOKEN,
});

const detail: DocumentDetail = await client.getDocument("doc-id");
const action: VerificationAction = "mark_verified";

const patch: UpdateBlockRequest = {
  current_unicode_text: "नेपाल सरकार",
  english_text: "Government of Nepal",
  font_override: null,
  reason: "ts_review",
  mark_verified: null,
  verification_action: action,
  style: null,
};

await client.updateBlock(detail.pages[0].blocks[0].id, patch);
```

## Usage: Browser WebMCP Bridge

When `akshar` is open in the browser (either local server or static Wasm), you can discover and call its registered WebMCP tools from JavaScript/TypeScript or agent scripts:

```js
import { listAksharWebMcpTools, callAksharWebMcpTool } from "@akshar/sdk/webmcp";

const tools = listAksharWebMcpTools();
console.log(tools.map((t) => t.name));

const result = await callAksharWebMcpTool("akshar_get_app_state", {});
console.log(result);
```

## Usage: Browser `<script type="module">` (No Bundler)

```html
<script type="module">
  import { AksharClient } from "/path/to/bindings/ts/src/index.js";

  const client = new AksharClient({ baseUrl: "http://127.0.0.1:8794" });
  const cfg = await client.getConfig();
  console.log("LLM configured:", cfg.llm_configured);
</script>
```

## Regenerating TypeScript Types from Rust

All files in `bindings/ts/generated/` are produced directly by `ts-rs` behind the opt-in `ts-export` Cargo feature (zero impact on Wasm bundle size or default builds):

```bash
cargo test -p akshar-types --features ts-export
```

If you add or rename a DTO/enum in `crates/akshar-types`, update `bindings/ts/generated/index.ts` and commit the regenerated `.ts` files alongside your Rust change.

## Reusing Rust / Leptos UI Components

`crates/akshar-web` also exposes a library crate (`akshar_web`) with reusable Pure-Rust component modules:

- `akshar_web::pages` (`DashboardPage`, `WorkbenchPage`, `ScratchpadPage`)
- `akshar_web::ImageCropModal` (`akshar_web::image_crop`)
- `akshar_web::IssueReportModal` (`akshar_web::issue_report`)
- `akshar_web::share_state` (CyberChef `#pdf=<url>` deep-links)
- `akshar_web::api` (dual HTTP / IndexedDB client)
- `akshar_web::webmcp` (`navigator.modelContext` + `window.__aksharWebMcp`)
- `akshar_web::a11y`, `akshar_web::vim`
