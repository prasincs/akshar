//! Standalone OAuth 2.0 + OIDC (`id_token` + `nonce`) → Akshar QR Stamp example.
//!
//! Demonstrates binding a PDF document's SHA-256 (`d=`) and canonical `FormSchema` SHA-256 (`s=`)
//! directly into an OIDC `nonce` using **Authorization Code + PKCE (`S256`)** — zero notary server,
//! zero zkTLS MPC overhead, and zero client secrets in browser Wasm.
//!
//! **Honest scope:** OIDC proves control of an account at the issuer (Google, Microsoft, Auth0,
//! Keycloak, etc.) at `iat`. It does **not** constitute government-issued legal identity unless
//! the issuer itself is a government eID provider, and does **not** replace a Nepali wet-ink
//! thumbprint (**औंठाको छाप**).
//!
//! This example validates `iss`, `aud`, and `nonce` claims and fetches the issuer's `jwks_uri`
//! matching `kid`. Cryptographic JWS signature verification (`RS256`/`ES256`/`EdDSA`) is intended
//! to be run by the verifier against the pinned/fetched JWKS (e.g., native WebCrypto
//! `crypto.subtle.verify` in `verify.html`).
//!
//! ```bash
//! # Dry-run (no network or credentials required)
//! cargo run -p akshar-cli --example oidc_attestation -- --dry-run
//!
//! # Step 1: Print PKCE + nonce authorization URL for any OIDC provider
//! OIDC_ISSUER=https://accounts.google.com \
//! OIDC_CLIENT_ID=your-client-id \
//! cargo run -p akshar-cli --example oidc_attestation -- --pdf path/to/form.pdf
//!
//! # Step 2: Check returned id_token claims + match JWK kid + emit QR PNG
//! OIDC_ISSUER=https://accounts.google.com \
//! OIDC_CLIENT_ID=your-client-id \
//! OIDC_ID_TOKEN="eyJ..." \
//! cargo run -p akshar-cli --example oidc_attestation -- --pdf path/to/form.pdf
//! ```

use akshar_pdf::{
    FORM_SCHEMA_VERSION, FillRect, FillTextAlign, FormFieldType, FormSchema, FormSchemaField,
    QrStampMode, QrStampSpec, build_zkp_verification_url_with_schema, parse_zkp_verification_hash,
    render_zkp_qr_stamp_png, sanitize_issuer_label,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
struct OidcDiscovery {
    issuer: String,
    authorization_endpoint: String,
    jwks_uri: String,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct JwsHeader {
    #[serde(default)]
    alg: String,
    #[serde(default)]
    kid: String,
}

#[derive(Debug, Serialize)]
struct AttestBundle {
    format: &'static str,
    signature_verified_here: bool,
    issuer: String,
    kid: String,
    alg: String,
    doc_sha256: String,
    schema_sha256: String,
    nonce: String,
    sub_present: bool,
    email_verified: Option<bool>,
    iat: Option<i64>,
    note: &'static str,
}

/// Minimal RFC 4648 base64url decoder (no padding required, zero extra dependencies).
fn b64url_decode(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val: u32 = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'-' => 62,
            b'_' => 63,
            b'=' => break,
            _ => bail!("invalid base64url byte: {b}"),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

/// Minimal RFC 4648 base64url encoder without padding (for PKCE `S256` code challenge).
fn b64url_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        }
        i += 3;
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Domain-separated OIDC `nonce` binding both the PDF SHA-256 and canonical `FormSchema` SHA-256.
fn compute_binding_nonce(doc_sha256: &str, schema_sha256: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"akshar-oidc-v1:nonce\0");
    h.update((doc_sha256.len() as u64).to_be_bytes());
    h.update(doc_sha256.as_bytes());
    h.update((schema_sha256.len() as u64).to_be_bytes());
    h.update(schema_sha256.as_bytes());
    hex::encode(h.finalize())
}

fn aud_matches(aud: &serde_json::Value, client_id: &str) -> bool {
    match aud {
        serde_json::Value::String(s) => s == client_id,
        serde_json::Value::Array(arr) => arr.iter().any(|v| v.as_str() == Some(client_id)),
        _ => false,
    }
}

fn synthetic_demo_schema(pdf_sha256: &str) -> FormSchema {
    FormSchema {
        schema_version: FORM_SCHEMA_VERSION,
        pdf_sha256: pdf_sha256.to_owned(),
        title: String::new(),
        page_count: 1,
        fields: vec![FormSchemaField {
            id: "applicant_name".to_owned(),
            page_number: 1,
            label: "Applicant Full Name (synthetic demo)".to_owned(),
            rect: FillRect {
                x: 120.0,
                y: 220.0,
                width: 240.0,
                height: 18.0,
            },
            field_type: FormFieldType::Text,
            max_length: Some(80),
            required: true,
            font_size_pt: 10.0,
            color: "#0033cc".to_owned(),
            align: FillTextAlign::Left,
        }],
    }
}

fn issuer_host_label(issuer: &str) -> String {
    let no_scheme = issuer
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(issuer);
    let host = no_scheme.split('/').next().unwrap_or(no_scheme);
    sanitize_issuer_label(host)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let dry_run =
        args.iter().any(|a| a == "--dry-run") || std::env::var("OIDC_ISSUER").is_err();
    let pdf_path = args
        .windows(2)
        .find(|w| w[0] == "--pdf")
        .map(|w| PathBuf::from(&w[1]));
    let verifier_base = std::env::var("AKSHAR_VERIFIER_BASE_URL")
        .unwrap_or_else(|_| "https://nextdoorhacker.com/akshar/".to_owned());

    let doc_sha256 = if let Some(path) = pdf_path {
        let bytes = std::fs::read(&path)
            .with_context(|| format!("failed to read PDF at {}", path.display()))?;
        hex::encode(Sha256::digest(&bytes))
    } else {
        hex::encode(Sha256::digest(b"akshar-synthetic-demo-pdf-v1"))
    };

    let schema = synthetic_demo_schema(&doc_sha256);
    let schema_sha256 = schema.canonical_sha256_hex();
    let nonce = compute_binding_nonce(&doc_sha256, &schema_sha256);
    let short_ref = &nonce[..16];

    let bundle = if dry_run {
        println!("[dry-run] Computed OIDC binding nonce for synthetic PDF + FormSchema.");
        AttestBundle {
            format: "akshar-oidc-attest-v1",
            signature_verified_here: false,
            issuer: "https://accounts.google.com".to_owned(),
            kid: "demo-kid".to_owned(),
            alg: "RS256".to_owned(),
            doc_sha256: doc_sha256.clone(),
            schema_sha256: schema_sha256.clone(),
            nonce: nonce.clone(),
            sub_present: true,
            email_verified: Some(true),
            iat: None,
            note: "Dry-run placeholder. In live mode, verify the detached id_token JWS signature against the issuer JWKS via WebCrypto before trusting.",
        }
    } else {
        let issuer = std::env::var("OIDC_ISSUER")
            .context("OIDC_ISSUER is required in live mode")?
            .trim_end_matches('/')
            .to_owned();
        let client_id = std::env::var("OIDC_CLIENT_ID")
            .context("OIDC_CLIENT_ID is required in live mode")?;
        let redirect_uri = std::env::var("OIDC_REDIRECT_URI")
            .unwrap_or_else(|_| "http://127.0.0.1:8794/verify.html".to_owned());

        let client = reqwest::Client::builder()
            .user_agent("akshar-oidc-attestation/0.1")
            .build()?;
        let disco_url = format!("{issuer}/.well-known/openid-configuration");
        let disco: OidcDiscovery = client
            .get(&disco_url)
            .send()
            .await
            .with_context(|| format!("GET {disco_url} failed"))?
            .error_for_status()
            .context("OIDC discovery returned error status")?
            .json()
            .await
            .context("failed to parse OIDC discovery JSON")?;

        let Some(id_token) = std::env::var("OIDC_ID_TOKEN").ok().filter(|t| !t.trim().is_empty())
        else {
            // Print Authorization Code + PKCE URL bound to our nonce (no client secret needed).
            // Use OS CSPRNG (two UUIDv4s = 256 bits of entropy) — NEVER derive code_verifier from public nonce.
            let mut pkce_raw = [0u8; 32];
            pkce_raw[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
            pkce_raw[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
            let code_verifier = b64url_encode(&pkce_raw);
            let code_challenge = b64url_encode(&Sha256::digest(code_verifier.as_bytes()));
            let auth_url = format!(
                "{}?response_type=code&client_id={}&redirect_uri={}&scope=openid%20email&nonce={}&code_challenge={}&code_challenge_method=S256",
                disco.authorization_endpoint,
                client_id,
                redirect_uri,
                nonce,
                code_challenge
            );
            println!("Open this URL to authenticate with OIDC + PKCE bound to your PDF & schema:");
            println!("{auth_url}");
            println!("\nKeep this PKCE code_verifier secret for token exchange:\n{code_verifier}");
            println!("\nThen re-run with OIDC_ID_TOKEN=<returned_id_token>.");
            return Ok(());
        };

        let mut parts = id_token.trim().split('.');
        let (Some(hdr_b64), Some(pay_b64), Some(_sig_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("OIDC_ID_TOKEN is not a valid 3-part compact JWS");
        };
        let header: JwsHeader =
            serde_json::from_slice(&b64url_decode(hdr_b64)?).context("invalid JWS header")?;
        let claims: serde_json::Value =
            serde_json::from_slice(&b64url_decode(pay_b64)?).context("invalid JWS payload")?;

        let claim_iss = claims.get("iss").and_then(|v| v.as_str()).unwrap_or_default();
        if claim_iss.trim_end_matches('/') != disco.issuer.trim_end_matches('/') {
            bail!("OIDC issuer mismatch: token={claim_iss} expected={}", disco.issuer);
        }
        let claim_aud = claims.get("aud").context("id_token missing aud claim")?;
        if !aud_matches(claim_aud, &client_id) {
            bail!("OIDC audience mismatch: aud does not contain {client_id}");
        }
        let claim_nonce = claims.get("nonce").and_then(|v| v.as_str()).unwrap_or_default();
        if !ct_eq(claim_nonce.as_bytes(), nonce.as_bytes()) {
            bail!("OIDC nonce mismatch: token does not bind this PDF + FormSchema");
        }

        let jwks_raw = client
            .get(&disco.jwks_uri)
            .send()
            .await
            .context("GET jwks_uri failed")?
            .error_for_status()
            .context("jwks_uri returned error status")?
            .text()
            .await?;
        let jwks: Jwks = serde_json::from_str(&jwks_raw).context("failed to parse JWKS JSON")?;
        let matched_jwk = jwks
            .keys
            .iter()
            .any(|k| k.get("kid").and_then(|v| v.as_str()) == Some(header.kid.as_str()));
        if !matched_jwk {
            bail!("JWKS at {} does not contain kid={}", disco.jwks_uri, header.kid);
        }

        let allow_unverified_demo = args.iter().any(|a| a == "--allow-unverified-demo");
        if !allow_unverified_demo {
            bail!(
                "Claims matched (iss={}, kid={}, alg={}), but this example does NOT verify the cryptographic JWS signature. \
                Refusing to mint a QR stamp from an unverified id_token. Pass --allow-unverified-demo only for local testing.",
                disco.issuer,
                header.kid,
                header.alg
            );
        }
        std::fs::create_dir_all("target")?;
        std::fs::write("target/oidc-id-token.jwt", id_token.trim())?;
        std::fs::write("target/oidc-jwks.json", &jwks_raw)?;
        println!(
            "[WARNING --allow-unverified-demo] Claims matched (iss={}, kid={}, alg={}). JWS signature is NOT verified.",
            disco.issuer, header.kid, header.alg
        );

        AttestBundle {
            format: "akshar-oidc-attest-v1",
            signature_verified_here: false,
            issuer: disco.issuer,
            kid: header.kid,
            alg: header.alg,
            doc_sha256: doc_sha256.clone(),
            schema_sha256: schema_sha256.clone(),
            nonce: nonce.clone(),
            sub_present: claims.get("sub").and_then(|v| v.as_str()).is_some(),
            email_verified: claims.get("email_verified").and_then(|v| v.as_bool()),
            iat: claims.get("iat").and_then(|v| v.as_i64()),
            note: "Claims matched (iss, aud, nonce) and kid located in JWKS. Verify cryptographic signature with target/oidc-jwks.json before trusting.",
        }
    };

    let issuer_label = issuer_host_label(&bundle.issuer);
    let payload_url = build_zkp_verification_url_with_schema(
        &verifier_base,
        QrStampMode::SchemaAttestation,
        &issuer_label,
        &doc_sha256,
        Some(short_ref),
        Some(&schema_sha256),
    );
    let hash = payload_url
        .split_once('#')
        .map(|(_, h)| h)
        .context("generated URL missing fragment")?;
    let parsed = parse_zkp_verification_hash(hash)
        .context("generated URL failed strict parse_zkp_verification_hash check")?;
    assert_eq!(parsed.mode, QrStampMode::SchemaAttestation);

    let qr_png = render_zkp_qr_stamp_png(&QrStampSpec {
        mode: QrStampMode::SchemaAttestation,
        issuer: issuer_label,
        doc_sha256: doc_sha256.clone(),
        short_nullifier: Some(short_ref.to_owned()),
        payload_url: payload_url.clone(),
        center_logo: None,
    })
    .map_err(|e| anyhow::anyhow!(e))?;

    std::fs::create_dir_all("target")?;
    std::fs::write("target/oidc-qr-stamp.png", &qr_png)?;
    std::fs::write("target/oidc-form-schema.json", serde_json::to_string_pretty(&schema)?)?;
    std::fs::write("target/oidc-attest-bundle.json", serde_json::to_string_pretty(&bundle)?)?;

    println!("Verification URL : {payload_url}");
    println!("Binding nonce    : {nonce}");
    println!("Wrote QR PNG     : target/oidc-qr-stamp.png");
    println!("Wrote Schema JSON: target/oidc-form-schema.json");
    println!("Wrote Bundle JSON: target/oidc-attest-bundle.json");
    Ok(())
}
