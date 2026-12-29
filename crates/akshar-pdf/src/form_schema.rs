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

    /// Strict domain validation preventing SQLite `i64` wrap-around, `wasm32` `u32`
    /// deserialization failures, duplicate/empty field IDs, and PII smuggling via `color`.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != FORM_SCHEMA_VERSION {
            return Err(format!(
                "Unsupported schema_version {} (expected {FORM_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        let sha = self.pdf_sha256.trim();
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("pdf_sha256 must be 64 hexadecimal characters".to_owned());
        }
        if self.title.trim().is_empty()
            || self.title.len() > 256
            || self.title.chars().any(char::is_control)
        {
            return Err("title must be 1..=256 bytes without control characters".to_owned());
        }
        if !(1..=2_000).contains(&self.page_count) {
            return Err("page_count must be between 1 and 2000".to_owned());
        }
        if self.fields.len() > 2_000 {
            return Err("fields count exceeds maximum of 2000".to_owned());
        }
        let mut seen_ids = std::collections::HashSet::with_capacity(self.fields.len());
        for f in &self.fields {
            if f.id.trim().is_empty() || f.id.len() > 128 || f.id.chars().any(char::is_control) {
                return Err("field id must be 1..=128 bytes without control characters".to_owned());
            }
            if !seen_ids.insert(f.id.as_str()) {
                return Err(format!("duplicate field id: {}", f.id));
            }
            if f.label.len() > 512 {
                return Err(format!("field label exceeds 512 bytes for {}", f.id));
            }
            if !(1..=self.page_count).contains(&f.page_number) {
                return Err(format!(
                    "field {} page_number {} out of range 1..={}",
                    f.id, f.page_number, self.page_count
                ));
            }
            let r = f.rect;
            if !r.x.is_finite()
                || !r.y.is_finite()
                || !r.width.is_finite()
                || !r.height.is_finite()
                || r.x < 0.0
                || r.y < 0.0
                || r.width <= 0.0
                || r.height <= 0.0
                || r.x + r.width > 14_400.0
                || r.y + r.height > 14_400.0
            {
                return Err(format!("invalid rect bounds for field {}", f.id));
            }
            if !f.font_size_pt.is_finite() || !(4.0..=144.0).contains(&f.font_size_pt) {
                return Err(format!("font_size_pt out of range 4..=144 for field {}", f.id));
            }
            if f.color.len() != 7
                || !f.color.starts_with('#')
                || !f.color.as_bytes()[1..].iter().all(|b| b.is_ascii_hexdigit())
            {
                return Err(format!("color must be #RRGGBB for field {}", f.id));
            }
            if f.max_length.is_some_and(|n| !(1..=10_000).contains(&n)) {
                return Err(format!("max_length must be 1..=10000 for field {}", f.id));
            }
        }
        Ok(())
    }

    /// Deterministic JSON representation of this schema and every field item inside it
    /// (fields sorted by `(page_number, id, rect)`, normalized lowercase hex/color, integer
    /// centipoints so Rust `serde_json` and JavaScript `JSON.stringify` emit **byte-for-byte
    /// identical** output without `.0` float drift).
    pub fn canonical_json(&self) -> String {
        #[derive(Serialize)]
        struct CanonRect {
            x: i64,
            y: i64,
            width: i64,
            height: i64,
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
            font_size_cp: i64,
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

        fn to_cp(v: f32) -> i64 {
            if !v.is_finite() {
                return 0;
            }
            (f64::from(v) * 100.0).round() as i64
        }

        let mut sorted: Vec<&FormSchemaField> = self.fields.iter().collect();
        sorted.sort_by(|a, b| {
            a.page_number
                .cmp(&b.page_number)
                .then_with(|| a.id.cmp(&b.id))
                .then_with(|| to_cp(a.rect.x).cmp(&to_cp(b.rect.x)))
                .then_with(|| to_cp(a.rect.y).cmp(&to_cp(b.rect.y)))
                .then_with(|| to_cp(a.rect.width).cmp(&to_cp(b.rect.width)))
                .then_with(|| to_cp(a.rect.height).cmp(&to_cp(b.rect.height)))
        });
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
                        x: to_cp(f.rect.x),
                        y: to_cp(f.rect.y),
                        width: to_cp(f.rect.width),
                        height: to_cp(f.rect.height),
                    },
                    field_type: f.field_type.as_str(),
                    max_length: f.max_length,
                    required: f.required,
                    font_size_cp: to_cp(f.font_size_pt),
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

    /// Deterministic JSON of every non-manual field's `(id, ocr_normalized_value)` bound to
    /// `schema_sha256` (which already commits to every field's `rect`, `label`, `field_type`,
    /// and manual-field bounding boxes).
    ///
    /// Manual-only fields (`Signature`, `Thumbprint`, `Photo`) are excluded from `items` so
    /// embedding the QR stamp itself never creates a circular hash dependency.
    pub fn canonical_answers_json(
        &self,
        values: &std::collections::BTreeMap<String, String>,
    ) -> String {
        #[derive(Serialize)]
        struct CanonAnswer<'a> {
            id: &'a str,
            value: String,
        }
        #[derive(Serialize)]
        struct CanonAnswersPayload<'a> {
            schema_sha256: String,
            items: Vec<CanonAnswer<'a>>,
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
                    value: values
                        .get(&f.id)
                        .map(|v| normalize_ocr_value(v))
                        .unwrap_or_default(),
                })
                .collect(),
        };
        serde_json::to_string(&payload).unwrap_or_default()
    }

    /// Salted SHA-256 commitment over [`Self::canonical_answers_json`].
    ///
    /// Always use a **128-bit CSPRNG `salt`** kept in an authenticated sidecar/registry (NOT
    /// in the public QR URL) to prevent offline GPU brute-force of low-entropy fields such as
    /// Nepali Citizenship No., DOB, or gender.
    pub fn canonical_answers_sha256_salted(
        &self,
        salt: [u8; 16],
        values: &std::collections::BTreeMap<String, String>,
    ) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(b"akshar-answers-v1\0");
        hasher.update(salt);
        hasher.update(self.canonical_answers_json(values).as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Unsalted lowercase hex SHA-256 digest of [`Self::canonical_answers_json`].
    ///
    /// **Warning:** Vulnerable to offline dictionary/GPU brute-force when fields are
    /// low-entropy (e.g., Citizenship No., DOB, age). Prefer
    /// [`Self::canonical_answers_sha256_salted`] for any real submission.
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

/// Normalize text for OCR comparison against attested field values:
/// - Strips invisible format/BiDi/zero-width chars (`ZWSP`, `ZWJ`, `ZWNJ`, `BOM`, soft hyphen).
/// - Folds Nepali digits (`०`–`९`) to ASCII (`0`–`9`), danda/double-danda to `.`, and dashes to `-`.
/// - Canonicalizes checkbox marks (`✓`/`✔`/`☑` → `"1"`, `×`/`✕`/`✖`/`✗`/`✘`/`☒` → `"0"`).
/// - Collapses runs of whitespace.
pub fn normalize_ocr_value(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed {
        "✓" | "✔" | "☑" => return "1".to_owned(),
        "×" | "✕" | "✖" | "✗" | "✘" | "☒" => return "0".to_owned(),
        _ => {}
    }
    let mapped: String = trimmed
        .chars()
        .filter(|c| {
            !matches!(
                *c,
                '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}' | '\u{FEFF}'
            )
        })
        .map(|c| match c {
            '०'..='९' => char::from_u32(('0' as u32) + (c as u32 - '०' as u32)).unwrap_or(c),
            '।' | '॥' => '.',
            '‐' | '‑' | '–' | '—' => '-',
            '‘' | '’' => '\'',
            '“' | '”' => '"',
            other => other,
        })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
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
        // Must emit integer centipoints (no `.0` float drift vs JS JSON.stringify)
        let json = a.canonical_json();
        assert!(json.contains("\"x\":1000"), "expected centipoints in {json}");
        assert!(
            json.contains("\"font_size_cp\":1000"),
            "expected integer font_size_cp in {json}"
        );
        assert!(!json.contains(".0"), "unexpected .0 float in {json}");
    }

    #[test]
    fn answers_hash_normalizes_ocr_whitespace_and_skips_manual_stamp_values() {
        let schema = sample_schema("", Some(80));
        let mut v1 = std::collections::BTreeMap::new();
        v1.insert("applicant_name".to_owned(), "Demo  Applicant २०८१".to_owned());
        let mut v2 = std::collections::BTreeMap::new();
        v2.insert(
            "applicant_name".to_owned(),
            " Demo\u{200B} Applicant 2081 ".to_owned(),
        );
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
        assert_ne!(
            schema.canonical_answers_sha256_salted([1u8; 16], &v1),
            schema.canonical_answers_sha256_salted([2u8; 16], &v1)
        );
        assert_eq!(normalize_ocr_value("✓"), "1");
        assert_eq!(normalize_ocr_value("×"), "0");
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
