//! Standalone SecondFactor.ai → Akshar QR Stamp issuer bridge example.
//!
//! Demonstrates the complete **server-side** flow documented at `https://docs.secondfactor.ai/`
//! without leaking `SECONDFACTOR_API_KEY` or phone numbers into browser Wasm or printed QR codes:
//!
//! 1. Sends an OTP via `POST https://api.secondfactor.ai/v2/services/{service_id}/verifications`
//!    (`X-API-Key` header; channels: `sms`, `whatsapp`, `viber`, `rcs`).
//! 2. Checks the user's code via `POST .../verificationCheck`.
//! 3. Verifies SecondFactor webhook `X-SF-Signature: sha256=<hex>` using RFC 2104 HMAC-SHA256
//!    with constant-time comparison.
//! 4. Computes a zero-PII `short_nullifier` and binds both PDF SHA-256 (`d=`) and canonical
//!    `FormSchema` + field items SHA-256 (`s=`) into a `QrStampMode::SchemaAttestation` QR stamp PNG.
//!
//! **DEMO / POC — NOT AUDITED.** This example uses zero new dependencies (`reqwest` + `sha2` +
//! `hex` + `akshar-pdf`). Run locally in `--dry-run` mode with zero credentials:
//!
//! ```bash
//! cargo run -p akshar-cli --example secondfactor_qr_bridge -- --dry-run
//! ```
//!
//! Live mode (requires credentials from https://secondfactor.ai):
//!
//! ```bash
//! SECONDFACTOR_API_KEY=... \
//! SECONDFACTOR_SERVICE_ID=... \
//! SECONDFACTOR_TO=+15551234567 \
//! SECONDFACTOR_CHANNEL=sms \
//! cargo run -p akshar-cli --example secondfactor_qr_bridge -- --pdf path/to/form.pdf
//! ```

use akshar_pdf::{
    FillRect, FillTextAlign, FormFieldType, FormSchema, FormSchemaField, QrStampMode, QrStampSpec,
    build_zkp_verification_url_with_schema, parse_zkp_verification_hash, render_zkp_qr_stamp_png,
    FORM_SCHEMA_VERSION,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::PathBuf;

const SF_API_BASE: &str = "https://api.secondfactor.ai";

#[derive(Debug, Serialize)]
struct StartVerificationReq<'a> {
    #[serde(rename = "To")]
    to: &'a str,
    #[serde(rename = "Channel")]
    channel: &'a str,
}

#[derive(Debug, Deserialize)]
struct StartVerificationResp {
    #[serde(default, alias = "sid", alias = "id", alias = "verification_sid")]
    sid: String,
    #[serde(default, alias = "Status")]
    status: String,
}

#[derive(Debug, Serialize)]
struct CheckVerificationReq<'a> {
    #[serde(rename = "VerificationSid")]
    verification_sid: &'a str,
    #[serde(rename = "To")]
    to: &'a str,
    #[serde(rename = "Code")]
    code: &'a str,
}

#[derive(Debug, Deserialize)]
struct CheckVerificationResp {
    #[serde(default, alias = "Status")]
    status: String,
    #[serde(default, alias = "Valid")]
    valid: bool,
    #[serde(default, alias = "sid", alias = "id", alias = "verification_sid")]
    sid: String,
    #[serde(default, alias = "Channel")]
    channel: String,
}

/// RFC 2104 HMAC-SHA256 using `sha2::Sha256` (zero extra dependencies).
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let digest = Sha256::digest(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// Constant-time byte-slice equality check for HMAC verification.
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

/// Verify a SecondFactor webhook `X-SF-Signature: sha256=<hex>` header against the raw body.
fn verify_webhook_signature(secret: &[u8], raw_body: &[u8], header_value: &str) -> bool {
    let Some(sig_hex) = header_value.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(sig_bytes) = hex::decode(sig_hex) else {
        return false;
    };
    let expected = hmac_sha256(secret, raw_body);
    ct_eq(&expected, &sig_bytes)
}

/// Derive a short, zero-PII QR reference token from the verified session ID and document hash.
fn derive_short_nullifier(verification_id: &str, doc_sha256: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"akshar-sf-v1:nullifier\0");
    h.update((verification_id.len() as u64).to_be_bytes());
    h.update(verification_id.as_bytes());
    h.update((doc_sha256.len() as u64).to_be_bytes());
    h.update(doc_sha256.as_bytes());
    hex::encode(h.finalize())[..16].to_owned()
}

fn synthetic_demo_schema(pdf_sha256: &str) -> FormSchema {
    FormSchema {
        schema_version: FORM_SCHEMA_VERSION,
        pdf_sha256: pdf_sha256.to_owned(),
        title: String::new(),
        page_count: 1,
        fields: vec![
            FormSchemaField {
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
            },
            FormSchemaField {
                id: "thumbprint_box".to_owned(),
                page_number: 1,
                label: "Thumbprint / QR Stamp".to_owned(),
                rect: FillRect {
                    x: 420.0,
                    y: 640.0,
                    width: 96.0,
                    height: 96.0,
                },
                field_type: FormFieldType::Thumbprint,
                max_length: None,
                required: true,
                font_size_pt: 10.0,
                color: "#0033cc".to_owned(),
                align: FillTextAlign::Center,
            },
        ],
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let dry_run = args.iter().any(|a| a == "--dry-run")
        || std::env::var("SECONDFACTOR_API_KEY").is_err();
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

    let verification_id = if dry_run {
        println!("[dry-run] Simulating SecondFactor.ai OTP + HMAC webhook verification...");
        let demo_secret = b"demo-webhook-secret";
        let demo_body = format!(
            r#"{{"event":"otp.verified","verification_sid":"VEdemo0001","doc_sha256":"{doc_sha256}"}}"#
        );
        let sig = format!(
            "sha256={}",
            hex::encode(hmac_sha256(demo_secret, demo_body.as_bytes()))
        );
        if !verify_webhook_signature(demo_secret, demo_body.as_bytes(), &sig) {
            bail!("internal error: valid HMAC signature rejected");
        }
        if verify_webhook_signature(demo_secret, b"tampered-body", &sig) {
            bail!("internal error: tampered webhook body accepted");
        }
        println!("[dry-run] Verified X-SF-Signature (HMAC-SHA256, constant-time).");
        "VEdemo0001".to_owned()
    } else {
        let api_key = std::env::var("SECONDFACTOR_API_KEY")
            .context("SECONDFACTOR_API_KEY is required in live mode")?;
        let service_id = std::env::var("SECONDFACTOR_SERVICE_ID")
            .context("SECONDFACTOR_SERVICE_ID is required in live mode")?;
        let to = std::env::var("SECONDFACTOR_TO")
            .context("SECONDFACTOR_TO (E.164 phone number) is required in live mode")?;
        let channel =
            std::env::var("SECONDFACTOR_CHANNEL").unwrap_or_else(|_| "sms".to_owned());

        let client = reqwest::Client::builder()
            .user_agent("akshar-secondfactor-bridge/0.1")
            .build()?;
        let start_sid = match std::env::var("SECONDFACTOR_VERIFICATION_SID") {
            Ok(sid) if !sid.trim().is_empty() => sid.trim().to_owned(),
            _ => {
                let start_url = format!("{SF_API_BASE}/v2/Services/{service_id}/Verifications");
                let start_http = client
                    .post(&start_url)
                    .header("X-API-Key", &api_key)
                    .json(&StartVerificationReq {
                        to: &to,
                        channel: &channel,
                    })
                    .send()
                    .await
                    .context("POST /verifications failed")?;
                if !start_http.status().is_success() {
                    let status = start_http.status();
                    let body = start_http.text().await.unwrap_or_default();
                    bail!("SecondFactor /verifications returned {status}: {body}");
                }
                let start_resp: StartVerificationResp = start_http
                    .json()
                    .await
                    .context("failed to parse /verifications JSON")?;
                println!(
                    "OTP sent via {channel} (sid={}, status={}).",
                    start_resp.sid, start_resp.status
                );
                start_resp.sid
            }
        };

        let code = match std::env::var("SECONDFACTOR_CODE") {
            Ok(c) => c,
            Err(_) => {
                print!("Enter OTP code: ");
                io::stdout().flush()?;
                let mut buf = String::new();
                io::stdin().read_line(&mut buf)?;
                buf.trim().to_owned()
            }
        };

        let check_url = format!("{SF_API_BASE}/v2/Services/{service_id}/VerificationCheck");
        let check_http = client
            .post(&check_url)
            .header("X-API-Key", &api_key)
            .json(&CheckVerificationReq {
                verification_sid: &start_sid,
                to: &to,
                code: &code,
            })
            .send()
            .await
            .context("POST /verificationCheck failed")?;
        if !check_http.status().is_success() {
            let status = check_http.status();
            let body = check_http.text().await.unwrap_or_default();
            bail!("SecondFactor /verificationCheck returned {status}: {body}");
        }
        let check_resp: CheckVerificationResp = check_http
            .json()
            .await
            .context("failed to parse /verificationCheck JSON")?;

        if !check_resp.valid
            && !check_resp.status.eq_ignore_ascii_case("approved")
            && !check_resp.status.eq_ignore_ascii_case("verified")
        {
            bail!(
                "OTP verification not approved (status={}, valid={})",
                check_resp.status,
                check_resp.valid
            );
        }
        println!(
            "OTP approved via {} (sid={}).",
            check_resp.channel, check_resp.sid
        );
        if check_resp.sid.is_empty() {
            start_sid
        } else {
            check_resp.sid
        }
    };

    let schema = synthetic_demo_schema(&doc_sha256);
    let schema_sha256 = schema.canonical_sha256_hex();
    let short_nullifier = derive_short_nullifier(&verification_id, &doc_sha256);

    let payload_url = build_zkp_verification_url_with_schema(
        &verifier_base,
        QrStampMode::SchemaAttestation,
        "secondfactor.ai",
        &doc_sha256,
        Some(&short_nullifier),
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
        issuer: "secondfactor.ai".to_owned(),
        doc_sha256: doc_sha256.clone(),
        short_nullifier: Some(short_nullifier.clone()),
        payload_url: payload_url.clone(),
        center_logo: None,
    })
    .map_err(|e| anyhow::anyhow!(e))?;

    std::fs::create_dir_all("target")?;
    let qr_out = PathBuf::from("target/secondfactor-qr-stamp.png");
    let schema_out = PathBuf::from("target/secondfactor-form-schema.json");
    std::fs::write(&qr_out, &qr_png)?;
    std::fs::write(&schema_out, serde_json::to_string_pretty(&schema)?)?;

    println!("Verification URL : {payload_url}");
    println!("PDF SHA-256      : {doc_sha256}");
    println!("Schema SHA-256   : {schema_sha256}");
    println!("Nullifier (PII-0): {short_nullifier}");
    println!("Wrote QR PNG     : {}", qr_out.display());
    println!("Wrote Schema JSON: {}", schema_out.display());
    Ok(())
}
