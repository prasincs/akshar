# Standalone SecondFactor.ai → Akshar QR Stamp Example

This example demonstrates how to connect [SecondFactor.ai](https://docs.secondfactor.ai/) (OTP delivery & verification API) to `akshar`'s zero-Wasm QR verifier (`verify.html`) **without** ever exposing `SECONDFACTOR_API_KEY` or phone numbers to browser Wasm or printed QR codes.

> **Important:** This is an **unaudited demo bridge**. SecondFactor.ai is a multi-channel OTP delivery API (`sms`, `whatsapp`, `viber`, `rcs`), not a ZKP credential issuer. Physical Nepali legal submissions that require a wet-ink thumbprint (**औंठाको छाप**) should continue using wet ink alongside any QR stamp.

## 1. Dry-Run (No Credentials Required)

```bash
cargo run -p akshar-cli --example secondfactor_qr_bridge -- --dry-run
```

This runs locally with synthetic data:
1. Verifies a simulated `X-SF-Signature: sha256=<hex>` webhook header using RFC 2104 HMAC-SHA256 with constant-time comparison (and confirms a tampered body is rejected).
2. Computes a zero-PII `short_nullifier` (`SHA-256("akshar-sf-v1:nullifier\0" || sid || doc_sha256)`).
3. Builds a canonical `FormSchema` and binds both the PDF SHA-256 (`d=`) and the schema + field items SHA-256 (`s=`) into a `QrStampMode::SchemaAttestation` QR stamp.
4. Writes:
   - `target/secondfactor-qr-stamp.png`
   - `target/secondfactor-form-schema.json`

## 2. Live Mode (With SecondFactor.ai API Key)

```bash
SECONDFACTOR_API_KEY=your_api_key \
SECONDFACTOR_SERVICE_ID=your_service_id \
SECONDFACTOR_TO=+15551234567 \
SECONDFACTOR_CHANNEL=sms \
AKSHAR_VERIFIER_BASE_URL=https://nextdoorhacker.com/akshar/ \
cargo run -p akshar-cli --example secondfactor_qr_bridge -- --pdf path/to/form.pdf
```

Endpoints used (live-verified against `https://api.secondfactor.ai`):
- `POST https://api.secondfactor.ai/v2/Services/{ServiceSid}/Verifications` (`X-API-Key` header, `{ "To", "Channel" }`)
- `POST https://api.secondfactor.ai/v2/Services/{ServiceSid}/VerificationCheck` (`X-API-Key` header, `{ "VerificationSid", "To", "Code" }`)
- Webhook signature header: `X-SF-Signature: sha256=<lowercase-hex-hmac-sha256>` (must return `2xx` within 5 s; retries ~30 s, ~1 m, ~2 m, ~4 m)

## 3. Verify Independently (Including iPhone Lockdown Mode)

Open the printed verification URL (`.../verify.html#zkp=v1&m=schema_attest&i=secondfactor.ai&d=...&n=...&s=...`) and drop:
1. The PDF (`d=` match/mismatch via native WebCrypto SHA-256).
2. `target/secondfactor-form-schema.json` (`s=` match/mismatch — editing any field label, rect, type, max length, or required flag immediately fails verification).
