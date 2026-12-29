# Feature Request: Signed OTP Verification Attestations (JWS + JWKS)

**To:** SecondFactor.ai Engineering  
**From:** `akshar` (open-source pure-Rust PDF form & verification tool)  
**Goal:** Enable **zero-trust, offline-verifiable OTP receipts** without requiring callers to run a zkTLS (`tlsn`) notary server or share symmetric webhook secrets.

---

## Background

Today, `POST /v2/Services/{ServiceSid}/VerificationCheck` returns plain JSON over TLS, and webhooks are signed with symmetric HMAC-SHA256 (`X-SF-Signature`). Both work well for server-to-server trust, but **neither provides public non-repudiation**:

- TLS uses symmetric session keys after the handshake, so a client can fabricate an identical-looking response body and attach the real TLS certificate chain.
- HMAC-SHA256 requires sharing the webhook signing secret, so anyone who can verify a signature can also forge one.

Because of this, any third-party verifier (such as a printed QR stamp on a form verified on a recipient's phone) must currently either:
1. Run an independent **zkTLS notary server** (e.g., `tlsn` inside an AWS Nitro Enclave), or
2. Mark the verification label as **unverified / self-asserted**.

Adding an **asymmetrically signed receipt (compact JWS, RFC 7515)** solves this completely with a tiny addition to the existing v2 API.

---

## Proposed Minimal Addition

### 1. Optional opaque `Binding` parameter (zero PII)

Accept an optional `Binding` string (e.g., 32-byte lowercase hex SHA-256 commitment) on `Verifications` or `VerificationCheck`:

```json
POST /v2/Services/{ServiceSid}/VerificationCheck
X-API-Key: ...
Content-Type: application/json

{
  "VerificationSid": "VE...",
  "To": "+1...",
  "Code": "123456",
  "Binding": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
}
```

- `Binding` is strictly opaque to SecondFactor (e.g., a hash of a document and/or form schema). No document contents or PII are sent to SecondFactor.

### 2. Optional `attestation` compact JWS in the `VerificationCheck` response

When a verification succeeds (`status: "VERIFIED"` / `valid: true`), return an **EdDSA (`Ed25519`)** or **ES256 (`P-256`)** compact JWS:

```json
{
  "status": "VERIFIED",
  "valid": true,
  "sid": "VE...",
  "channel": "sms",
  "attestation": "eyJhbGciOiJFZERTQSIsImtpZCI6InNmLTIwMjYtMDEiLCJ0eXAiOiJKV1QifQ.<payload>.<sig>"
}
```

#### Suggested JWS Header
```json
{
  "alg": "EdDSA",
  "kid": "sf-2026-01",
  "typ": "sf-otp-attest+jwt"
}
```
*(Or `"alg": "ES256"` for widest WebCrypto compatibility across older mobile browsers.)*

#### Suggested JWS Claims (Zero Raw Phone Number)
```json
{
  "iss": "https://api.secondfactor.ai",
  "sid": "VE...",
  "status": "VERIFIED",
  "channel": "sms",
  "binding": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "sub_hash": "<optional keyed/salted SHA-256 of normalized E.164 phone>",
  "verified_at": "2026-12-28T10:21:55Z",
  "iat": 1798453315
}
```

- **Privacy:** Do **not** include the raw phone number (`To`), OTP code (`Code`), or any raw/partial national ID, citizenship number, or SSN digits (not even last 4) in the signed payload. Use an opaque per-document `doc_id` (`UUIDv7` for registry lookup/one-time redemption, noting its 48-bit ms timestamp) and, if committing low-entropy fields, a separate **128-bit CSPRNG salt**.
- **Channel honesty:** Including `channel` (`sms`, `whatsapp`, `viber`, `rcs`) lets relying parties distinguish SIM/SMS from OTT messaging channels.

### 3. Public Key Discovery (JWKS)

Publish active and recently rotated public keys at:

```
GET https://api.secondfactor.ai/.well-known/jwks.json
```

Standard RFC 7517 JWKS format with `kid`, `kty`, `crv`, `use: "sig"`, and `alg` so verifiers can pin keys, verify offline, and rotate keys smoothly without breaking old receipts.

---

## Security & Compatibility Notes

- **Backward compatible:** Fully additive — existing integrations ignore the new `attestation` field and omit `Binding`.
- **Works in iOS Lockdown Mode:** A recipient's phone can verify an `ES256` / `Ed25519` JWS using native WebCrypto (`crypto.subtle.verify`) in a zero-Wasm static page (`verify.html`), with no notary server, no third-party trust, and no network uploads.
- **Anti-replay:** Binding `VerificationSid` + `Binding` + `verified_at` ensures a receipt issued for one document/schema cannot be transplanted onto another.
- **Optional zkTLS bridge:** If SecondFactor prefers not to add key management right now, callers can still prove `/VerificationCheck` responses using `tlsn` + an independent notary (e.g., AWS Nitro Enclave) — signed JWS receipts simply remove that entire infrastructure layer.

---

## Reference Integration

`akshar` already includes a live-verified example integrating SecondFactor v2 endpoints:
- `crates/akshar-cli/examples/secondfactor_qr_bridge.rs`
- `docs/examples/secondfactor-qr-bridge.md`
- `docs/adr/0001-zero-wasm-qr-verifier.md`
