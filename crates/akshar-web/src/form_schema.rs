//! Shareable, answer-free PDF form schema bound to a document's SHA-256 digest.
//!
//! Schemas store *only* field geometry, labels, types, length limits, and styling —
//! never user-entered answers — so they are safe to share via URL hash fragments
//! (`#schema=...`) or `form-map.json` files.

pub use akshar_pdf::form_schema::{
    FORM_SCHEMA_VERSION, FormFieldType, FormSchema, FormSchemaField, FormSchemaSummary,
};

/// Encode a [`FormSchema`] as a URL hash fragment value (`schema=<base64url>`).
/// Uses standard RFC 4648 URL-safe base64 without padding (zero extra crate).
pub fn encode_schema_hash_fragment(schema: &FormSchema) -> Result<String, String> {
    let json = serde_json::to_vec(schema).map_err(|e| format!("Failed encoding schema: {e}"))?;
    Ok(format!("schema={}", base64url_encode(&json)))
}

/// Parse a `#schema=<base64url>` hash fragment if present.
pub fn decode_schema_hash_fragment(hash: &str) -> Option<Result<FormSchema, String>> {
    let trimmed = hash.strip_prefix('#').unwrap_or(hash);
    let encoded = trimmed
        .split('&')
        .find_map(|pair| pair.strip_prefix("schema="))?;
    Some(
        base64url_decode(encoded)
            .ok_or_else(|| "Invalid base64url payload in #schema= fragment.".to_string())
            .and_then(|bytes| {
                serde_json::from_slice::<FormSchema>(&bytes)
                    .map_err(|e| format!("Invalid form schema JSON: {e}"))
            })
            .and_then(|schema| {
                if schema.schema_version != FORM_SCHEMA_VERSION {
                    return Err(format!(
                        "Unsupported schema_version {} (expected {FORM_SCHEMA_VERSION}).",
                        schema.schema_version
                    ));
                }
                schema.validate()?;
                Ok(schema)
            }),
    )
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(n & 0x3f) as usize] as char);
        }
    }
    out
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'a'..=b'z' => u32::from(b - b'a' + 26),
            b'0'..=b'9' => u32::from(b - b'0' + 52),
            b'-' => 62,
            b'_' => 63,
            b'=' => continue,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use akshar_pdf::FillRect;

    fn sample_schema() -> FormSchema {
        FormSchema {
            schema_version: FORM_SCHEMA_VERSION,
            pdf_sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            title: "Synthetic Form".into(),
            page_count: 1,
            fields: vec![
                FormSchemaField {
                    id: "f1".into(),
                    page_number: 1,
                    label: "Citizenship No".into(),
                    rect: FillRect {
                        x: 100.0,
                        y: 120.0,
                        width: 140.0,
                        height: 18.0,
                    },
                    field_type: FormFieldType::Number,
                    max_length: Some(20),
                    required: true,
                    font_size_pt: 10.0,
                    color: "#0033CC".into(),
                    align: Default::default(),
                },
                FormSchemaField {
                    id: "thumb_1".into(),
                    page_number: 1,
                    label: "Right Thumbprint".into(),
                    rect: FillRect {
                        x: 80.0,
                        y: 600.0,
                        width: 50.0,
                        height: 60.0,
                    },
                    field_type: FormFieldType::Thumbprint,
                    max_length: None,
                    required: false,
                    font_size_pt: 10.0,
                    color: "#0033CC".into(),
                    align: Default::default(),
                },
            ],
        }
    }

    #[test]
    fn schema_hash_fragment_roundtrips_without_answers() {
        let schema = sample_schema();
        let frag = encode_schema_hash_fragment(&schema).unwrap();
        assert!(frag.starts_with("schema="));
        let json = serde_json::to_string(&schema).unwrap();
        assert!(!json.contains("\"text\""));
        let decoded = decode_schema_hash_fragment(&format!("#{frag}"))
            .unwrap()
            .unwrap();
        assert_eq!(decoded, schema);
    }

    #[test]
    fn sha256_matching_is_case_insensitive_and_rejects_mismatch() {
        let schema = sample_schema();
        assert!(schema.matches_pdf_sha256(&schema.pdf_sha256.to_ascii_uppercase()));
        assert!(!schema.matches_pdf_sha256("deadbeef"));
    }

    #[test]
    fn manual_only_distinguishes_non_text_areas() {
        assert!(FormFieldType::Signature.is_manual_only());
        assert!(FormFieldType::Thumbprint.is_manual_only());
        assert!(FormFieldType::Photo.is_manual_only());
        assert!(!FormFieldType::Text.is_manual_only());
        assert!(!FormFieldType::Multiline.is_manual_only());
        assert!(!FormFieldType::Date.is_manual_only());
        assert!(!FormFieldType::Number.is_manual_only());
        assert!(!FormFieldType::Checkbox.is_manual_only());
    }
}
