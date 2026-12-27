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
