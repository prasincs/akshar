//! Shareable, answer-free PDF form schema bound to a document's SHA-256 digest.
//!
//! Schemas store *only* field geometry, labels, types, length limits, and styling —
//! never user-entered answers — so they are safe to share via URL hash fragments
//! (`#schema=...`), `form-map.json` files, or a server-side registry.

use crate::fill::{FillRect, FillTextAlign};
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
    Checkbox,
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
        Self::Checkbox,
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
            Self::Checkbox => "checkbox",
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
            Self::Checkbox => "Checkbox",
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
            "checkbox" => Some(Self::Checkbox),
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
    #[serde(default)]
    pub align: FillTextAlign,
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

    /// Deterministic JSON representation of this schema and every field item inside it
    /// (fields sorted by `(page_number, id)`, normalized lowercase hex/color, fixed key order).
    ///
    /// Designed so both Rust and zero-Wasm `verify.html` produce byte-for-byte identical
    /// input to SHA-256 when verifying a schema attestation QR stamp.
    pub fn canonical_json(&self) -> String {
        #[derive(Serialize)]
        struct CanonRect {
            x: f32,
            y: f32,
            width: f32,
            height: f32,
        }
        #[derive(Serialize)]
        struct CanonField<'a> {
            id: &'a str,
            page_number: usize,
            label: &'a str,
            rect: CanonRect,
            field_type: &'static str,
            max_length: Option<usize>,
            required: bool,
            font_size_pt: f32,
            color: String,
            align: &'static str,
        }
        #[derive(Serialize)]
        struct CanonSchema<'a> {
            schema_version: u32,
            pdf_sha256: String,
            page_count: usize,
            fields: Vec<CanonField<'a>>,
        }

        fn norm_f32(v: f32) -> f32 {
            let r = (v * 100.0).round() / 100.0;
            if r == 0.0 { 0.0 } else { r }
        }

        let mut sorted: Vec<&FormSchemaField> = self.fields.iter().collect();
        sorted.sort_by(|a, b| a.page_number.cmp(&b.page_number).then_with(|| a.id.cmp(&b.id)));
        let canon = CanonSchema {
            schema_version: self.schema_version,
            pdf_sha256: self.pdf_sha256.trim().to_ascii_lowercase(),
            page_count: self.page_count,
            fields: sorted
                .into_iter()
                .map(|f| CanonField {
                    id: &f.id,
                    page_number: f.page_number,
                    label: &f.label,
                    rect: CanonRect {
                        x: norm_f32(f.rect.x),
                        y: norm_f32(f.rect.y),
                        width: norm_f32(f.rect.width),
                        height: norm_f32(f.rect.height),
                    },
                    field_type: f.field_type.as_str(),
                    max_length: f.max_length,
                    required: f.required,
                    font_size_pt: norm_f32(f.font_size_pt),
                    color: f.color.trim().to_ascii_lowercase(),
                    align: f.align.as_str(),
                })
                .collect(),
        };
        serde_json::to_string(&canon).unwrap_or_default()
    }

    /// Lowercase hex SHA-256 digest of [`Self::canonical_json`].
    /// Excludes mutable filename `title` so exported `form-map.json` matches `/fill` stamps;
    /// any change to PDF binding or any field item changes this digest.
    pub fn canonical_sha256_hex(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(self.canonical_json().as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Deterministic JSON of every non-manual field's geometry + OCR-normalized answer value
    /// (sorted by `(page_number, id)`).
    ///
    /// Manual-only fields (`Signature`, `Thumbprint`, `Photo`) are excluded so embedding the
    /// QR stamp itself never creates a circular hash dependency. This enables later OCR of
    /// each `rect` on a printed/scanned page to verify against the attested `a=` digest.
    pub fn canonical_answers_json(&self, values: &std::collections::BTreeMap<String, String>) -> String {
        #[derive(Serialize)]
        struct CanonRect {
            x: f32,
            y: f32,
            width: f32,
            height: f32,
        }
        #[derive(Serialize)]
        struct CanonAnswer<'a> {
            id: &'a str,
            page_number: usize,
            label: &'a str,
            rect: CanonRect,
            field_type: &'static str,
            value: String,
        }
        #[derive(Serialize)]
        struct CanonAnswersPayload<'a> {
            schema_sha256: String,
            items: Vec<CanonAnswer<'a>>,
        }
        fn norm_f32(v: f32) -> f32 {
            let r = (v * 100.0).round() / 100.0;
            if r == 0.0 { 0.0 } else { r }
        }
        let mut sorted: Vec<&FormSchemaField> = self
            .fields
            .iter()
            .filter(|f| !f.field_type.is_manual_only())
            .collect();
        sorted.sort_by(|a, b| a.page_number.cmp(&b.page_number).then_with(|| a.id.cmp(&b.id)));
        let payload = CanonAnswersPayload {
            schema_sha256: self.canonical_sha256_hex(),
            items: sorted
                .into_iter()
                .map(|f| CanonAnswer {
                    id: &f.id,
                    page_number: f.page_number,
                    label: &f.label,
                    rect: CanonRect {
                        x: norm_f32(f.rect.x),
                        y: norm_f32(f.rect.y),
                        width: norm_f32(f.rect.width),
                        height: norm_f32(f.rect.height),
                    },
                    field_type: f.field_type.as_str(),
                    value: values
                        .get(&f.id)
                        .map(|v| normalize_ocr_value(v))
                        .unwrap_or_default(),
                })
                .collect(),
        };
        serde_json::to_string(&payload).unwrap_or_default()
    }

    /// Lowercase hex SHA-256 digest of [`Self::canonical_answers_json`].
    /// Any edit to a non-manual field's value, label, type, or `rect` changes this digest,
    /// while replacing/embedding a `Thumbprint`/`Signature`/`Photo` QR stamp leaves it intact.
    pub fn canonical_answers_sha256_hex(
        &self,
        values: &std::collections::BTreeMap<String, String>,
    ) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(self.canonical_answers_json(values).as_bytes());
        hex::encode(hasher.finalize())
    }
}

/// Collapse runs of ASCII/Unicode whitespace so OCR scans compare cleanly against attested values.
pub fn normalize_ocr_value(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_schema(title: &str, max_length: Option<usize>) -> FormSchema {
        FormSchema {
            schema_version: FORM_SCHEMA_VERSION,
            pdf_sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .to_owned(),
            title: title.to_owned(),
            page_count: 1,
            fields: vec![
                FormSchemaField {
                    id: "applicant_name".to_owned(),
                    page_number: 1,
                    label: "Name".to_owned(),
                    rect: FillRect {
                        x: 10.0,
                        y: 20.0,
                        width: 100.0,
                        height: 16.0,
                    },
                    field_type: FormFieldType::Text,
                    max_length,
                    required: true,
                    font_size_pt: 10.0,
                    color: "#0033cc".to_owned(),
                    align: FillTextAlign::Left,
                },
                FormSchemaField {
                    id: "thumb_qr".to_owned(),
                    page_number: 1,
                    label: "Thumbprint / QR".to_owned(),
                    rect: FillRect {
                        x: 400.0,
                        y: 600.0,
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

    #[test]
    fn canonical_hash_ignores_title_and_detects_field_edits() {
        let a = sample_schema("", Some(80));
        let b = sample_schema("renamed-form.pdf", Some(80));
        let tampered = sample_schema("", Some(81));
        assert_eq!(a.canonical_sha256_hex(), b.canonical_sha256_hex());
        assert_ne!(a.canonical_sha256_hex(), tampered.canonical_sha256_hex());
    }

    #[test]
    fn answers_hash_normalizes_ocr_whitespace_and_skips_manual_stamp_values() {
        let schema = sample_schema("", Some(80));
        let mut v1 = std::collections::BTreeMap::new();
        v1.insert("applicant_name".to_owned(), "Demo  Applicant".to_owned());
        let mut v2 = std::collections::BTreeMap::new();
        v2.insert("applicant_name".to_owned(), " Demo Applicant ".to_owned());
        v2.insert("thumb_qr".to_owned(), "qr-stamp-bytes-ignored".to_owned());
        let mut v3 = v1.clone();
        v3.insert("applicant_name".to_owned(), "Tampered Name".to_owned());

        assert_eq!(
            schema.canonical_answers_sha256_hex(&v1),
            schema.canonical_answers_sha256_hex(&v2)
        );
        assert_ne!(
            schema.canonical_answers_sha256_hex(&v1),
            schema.canonical_answers_sha256_hex(&v3)
        );
    }
}

/// Lightweight metadata entry returned by form schema registry list endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormSchemaSummary {
    pub pdf_sha256: String,
    pub title: String,
    pub page_count: usize,
    pub field_count: usize,
    pub updated_at: String,
}
