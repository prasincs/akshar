# Standalone OAuth 2.0 + OIDC Attestation Example

This example binds a PDF's SHA-256 (`d=`) and canonical `FormSchema` SHA-256 (`s=`) directly into an **OIDC `nonce`** using Authorization Code + PKCE (`S256`) — **no zkTLS notary server** and **no client secret** required.

> **Important (honest scope):**
> - An OIDC `id_token` proves **account control** at the issuer (e.g., Google, Microsoft, Auth0, Keycloak) at `iat`. It is **not** government-issued identity verification unless the issuer itself is a government eID provider, and does **not** replace a physical Nepali wet-ink thumbprint (**औंठाको छाप**).
> - This CLI example validates `iss`, `aud`, and `nonce` claims and checks that `header.kid` exists in the issuer's `jwks_uri`. It **does not** verify the RSA/ECDSA JWS cryptographic signature itself (`signature_verified_here: false`); always verify the signature against `target/oidc-jwks.json` (e.g., via WebCrypto `crypto.subtle.verify`) before trusting a token.

## 1. Dry-Run (No Credentials Required)

```bash
cargo run -p akshar-cli --example oidc_attestation -- --dry-run
```

Writes:
- `target/oidc-qr-stamp.png`
- `target/oidc-form-schema.json`
- `target/oidc-attest-bundle.json`

## 2. Live Mode (Any OIDC Provider)

Step 1 — print the PKCE + `nonce` authorization URL:

```bash
OIDC_ISSUER=https://accounts.google.com \
OIDC_CLIENT_ID=your-client-id \
cargo run -p akshar-cli --example oidc_attestation -- --pdf path/to/form.pdf
```

Step 2 — pass back the returned `id_token` to check `iss`/`aud`/`nonce`, fetch `jwks_uri`, match `kid`, and emit the QR stamp PNG + sidecar bundle:

```bash
OIDC_ISSUER=https://accounts.google.com \
OIDC_CLIENT_ID=your-client-id \
OIDC_ID_TOKEN="eyJ..." \
cargo run -p akshar-cli --example oidc_attestation -- --pdf path/to/form.pdf
```

## Privacy Note

The QR stamp (`target/oidc-qr-stamp.png`) carries **only** `d=` (PDF SHA-256 prefix), `s=` (canonical `FormSchema` SHA-256 prefix), optional `a=` (OCR-ready answers digest excluding manual stamp rects), `n=` (nonce prefix), and the issuer hostname — **never** your raw email address, full `id_token`, or any raw/partial citizenship/SSN/national ID digits (not even last 4).

For replay protection and registry redemption, assign an opaque per-document **`UUIDv7` `doc_id`** (noting its 48-bit ms timestamp) and use a separate **128-bit CSPRNG salt** when committing low-entropy fields.
