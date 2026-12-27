//! Shareable, answer-free PDF form schema bound to a document's SHA-256 digest.
//!
//! Schemas store *only* field geometry, labels, types, length limits, and styling —
//! never user-entered answers — so they are safe to share via URL hash fragments
//! (`#schema=...`) or `form-map.json` files.

use akshar_pdf::FillRect;
use serde::{Deserialize, Serialize};

pub const FORM_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormFieldType {
    #[default]
    Text,
    Multiline,
    Date,
    Number,
    Signature,
    Thumbprint,
    Photo,
}

impl FormFieldType {
    pub const ALL: &'static [Self] = &[
        Self::Text,
        Self::Multiline,
        Self::Date,
        Self::Number,
        Self::Signature,
        Self::Thumbprint,
        Self::Photo,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Multiline => "multiline",
            Self::Date => "date",
            Self::Number => "number",
            Self::Signature => "signature",
            Self::Thumbprint => "thumbprint",
            Self::Photo => "photo",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Multiline => "Multiline",
            Self::Date => "Date",
            Self::Number => "Number",
            Self::Signature => "Signature (manual)",
            Self::Thumbprint => "Thumbprint (manual)",
            Self::Photo => "Photo (manual)",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "multiline" => Some(Self::Multiline),
            "date" => Some(Self::Date),
            "number" => Some(Self::Number),
            "signature" => Some(Self::Signature),
            "thumbprint" => Some(Self::Thumbprint),
            "photo" => Some(Self::Photo),
            _ => None,
        }
    }

    /// Manual-only areas (signatures, thumbprints, photos) are excluded from text
    /// filling and from the `% filled` denominator.
    pub fn is_manual_only(self) -> bool {
        matches!(self, Self::Signature | Self::Thumbprint | Self::Photo)
    }
}

/// One field definition inside a shareable [`FormSchema`] (deliberately no answer text).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormSchemaField {
    pub id: String,
    pub page_number: usize,
    pub label: String,
    pub rect: FillRect,
    #[serde(default)]
    pub field_type: FormFieldType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "default_font_size")]
    pub font_size_pt: f32,
    #[serde(default = "default_color")]
    pub color: String,
}

fn default_font_size() -> f32 {
    10.0
}

fn default_color() -> String {
    "#0033CC".to_string()
}

/// Portable, PII-free form definition bound to a PDF's SHA-256 hex digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormSchema {
    pub schema_version: u32,
    pub pdf_sha256: String,
    pub title: String,
    pub page_count: usize,
    pub fields: Vec<FormSchemaField>,
}

impl FormSchema {
    pub fn matches_pdf_sha256(&self, sha256_hex: &str) -> bool {
        !self.pdf_sha256.is_empty() && self.pdf_sha256.eq_ignore_ascii_case(sha256_hex.trim())
    }
}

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
    }
}
