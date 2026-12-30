//! Synthetic corpus of common Nepali & English PDF forms, deterministic form
//! classification, and opt-in auto-fill using fictional/profile values.
//!
//! Zero real personal documents or committed `.pdf` binaries: every template is
//! synthesized deterministically on demand with `lopdf` for testing, demos, and
//! classifier verification.

use crate::fill::{FillField, FillRect};
use crate::form_fields::SuggestedField;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Compute lowercase hex SHA-256 digest of PDF bytes for shareable form-schema binding.
pub fn pdf_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Common flat-PDF form archetypes supported by the classifier and synthetic corpus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormTemplateKind {
    LeaveApplication,
    BankKyc,
    TaxRegistration,
    Invoice,
    GeneralTable,
}

impl FormTemplateKind {
    pub const ALL: &'static [Self] = &[
        Self::LeaveApplication,
        Self::BankKyc,
        Self::TaxRegistration,
        Self::Invoice,
        Self::GeneralTable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LeaveApplication => "leave_application",
            Self::BankKyc => "bank_kyc",
            Self::TaxRegistration => "tax_registration",
            Self::Invoice => "invoice",
            Self::GeneralTable => "general_table",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LeaveApplication => "Leave Application Form",
            Self::BankKyc => "Bank Account / KYC Form",
            Self::TaxRegistration => "Tax / PAN Registration Form",
            Self::Invoice => "Invoice / Receipt Form",
            Self::GeneralTable => "General Table / Worksheet",
        }
    }

    /// Representative lowercase English & Nepali keywords used for easy classification.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::LeaveApplication => &[
                "leave",
                "casual",
                "sick",
                "designation",
                "department",
                "supervisor",
                "बिदा",
                "पद",
                "कार्यालय",
                "निवेदक",
                "शाखा",
            ],
            Self::BankKyc => &[
                "kyc",
                "account",
                "bank",
                "branch",
                "citizenship",
                "nominee",
                "occupation",
                "खाता",
                "बैंक",
                "नागरिकता",
                "पेशा",
            ],
            Self::TaxRegistration => &[
                "pan",
                "tax",
                "vat",
                "fiscal",
                "revenue",
                "taxpayer",
                "कर",
                "पान",
                "स्थायी लेखा",
                "आर्थिक वर्ष",
            ],
            Self::Invoice => &[
                "invoice",
                "receipt",
                "bill",
                "subtotal",
                "total",
                "qty",
                "amount",
                "बिल",
                "रसिद",
                "रकम",
                "जम्मा",
            ],
            Self::GeneralTable => &["item", "description", "notes", "value", "table", "विवरण"],
        }
    }

    /// Synthesize a clean, blank, single-page flat PDF matching this template archetype.
    /// Contains only fictional/generic headers and ruled writable lines (no AcroForm widgets).
    pub fn build_synthetic_pdf(self) -> Vec<u8> {
        use lopdf::content::{Content, Operation};
        use lopdf::{Document, Object, Stream, dictionary};

        let (title, rows): (&str, &[&str]) = match self {
            Self::LeaveApplication => (
                "SYNTHETIC LEAVE APPLICATION FORM",
                &[
                    "Applicant Name",
                    "Designation",
                    "Department",
                    "Leave Type",
                    "Date From",
                    "Date To",
                    "Reason for Leave",
                    "Phone",
                ],
            ),
            Self::BankKyc => (
                "SYNTHETIC BANK ACCOUNT & KYC FORM",
                &[
                    "Full Name",
                    "Account Number",
                    "Branch",
                    "Citizenship No",
                    "Address",
                    "Occupation",
                    "Phone",
                    "Email",
                ],
            ),
            Self::TaxRegistration => (
                "SYNTHETIC TAX / PAN REGISTRATION FORM",
                &[
                    "Taxpayer Name",
                    "PAN Number",
                    "Fiscal Year",
                    "Address",
                    "Phone",
                    "Email",
                ],
            ),
            Self::Invoice => (
                "SYNTHETIC INVOICE / RECEIPT",
                &[
                    "Customer Name",
                    "Invoice No",
                    "Date",
                    "Item Description",
                    "Qty",
                    "Amount",
                    "Total",
                ],
            ),
            Self::GeneralTable => (
                "SYNTHETIC GENERAL WORKSHEET",
                &["Name", "Date", "Item", "Description", "Notes", "Value"],
            ),
        };

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });

        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 15.into()]),
            Operation::new("Td", vec![54.into(), 740.into()]),
            Operation::new("Tj", vec![Object::string_literal(title)]),
            Operation::new("ET", vec![]),
        ];

        // Label + horizontal rule pairs
        let mut y = 690_i64;
        for label in rows {
            let text = format!("{label}:");
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new("Tf", vec!["F1".into(), 11.into()]));
            ops.push(Operation::new("Td", vec![54.into(), y.into()]));
            ops.push(Operation::new("Tj", vec![Object::string_literal(text)]));
            ops.push(Operation::new("ET", vec![]));

            // Draw writable horizontal line from x=210 to x=540
            ops.push(Operation::new("q", vec![]));
            ops.push(Operation::new("w", vec![0.75.into()]));
            ops.push(Operation::new("m", vec![210.into(), (y - 3).into()]));
            ops.push(Operation::new("l", vec![540.into(), (y - 3).into()]));
            ops.push(Operation::new("S", vec![]));
            ops.push(Operation::new("Q", vec![]));
            y -= 48;
        }

        let content_bytes = Content { operations: ops }.encode().unwrap_or_default();
        let content_id = doc.add_object(Stream::new(dictionary! {}, content_bytes));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut buf = Vec::new();
        let _ = doc.save_to(&mut buf);
        buf
    }
}

/// Safe fictional/user-supplied profile values for auto-filling easily classified forms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillProfile {
    pub full_name: String,
    pub designation: String,
    pub department: String,
    pub address: String,
    pub phone: String,
    pub email: String,
    pub date: String,
    pub date_to: String,
    pub leave_type: String,
    pub reason: String,
    pub account_no: String,
    pub branch: String,
    pub citizenship_no: String,
    pub occupation: String,
    pub pan_no: String,
    pub fiscal_year: String,
    pub invoice_no: String,
    pub item_description: String,
    pub qty: String,
    pub amount: String,
    pub total: String,
    pub notes: String,
}

impl Default for FillProfile {
    fn default() -> Self {
        Self::fictional_demo()
    }
}

impl FillProfile {
    /// 100% synthetic/fictional demo profile (zero real PII).
    pub fn fictional_demo() -> Self {
        Self {
            full_name: "Demo Applicant".to_owned(),
            designation: "Section Officer".to_owned(),
            department: "Administration".to_owned(),
            address: "Ward 1, Example Municipality".to_owned(),
            phone: "9800000000".to_owned(),
            email: "demo@example.invalid".to_owned(),
            date: "2083-09-11".to_owned(),
            date_to: "2083-09-13".to_owned(),
            leave_type: "Casual".to_owned(),
            reason: "Synthetic demo request".to_owned(),
            account_no: "000-000-000000".to_owned(),
            branch: "Central Demo Branch".to_owned(),
            citizenship_no: "00-00-00-00000".to_owned(),
            occupation: "Engineer".to_owned(),
            pan_no: "000000000".to_owned(),
            fiscal_year: "2083/84".to_owned(),
            invoice_no: "INV-DEMO-001".to_owned(),
            item_description: "Sample Service".to_owned(),
            qty: "2".to_owned(),
            amount: "500.00".to_owned(),
            total: "1000.00".to_owned(),
            notes: "Fictional test entry".to_owned(),
        }
    }

    /// Match a single field label (English or Nepali) to a profile value.
    pub fn value_for_label(&self, label: &str) -> Option<&str> {
        let lower = label.trim().to_ascii_lowercase();
        let trimmed = label.trim();
        if lower.contains("date to") || lower.contains("end date") || trimmed.contains("सम्म") {
            Some(&self.date_to)
        } else if lower.contains("date") || trimmed.contains("मिति") {
            Some(&self.date)
        } else if lower.contains("leave type") || trimmed.contains("बिदाको किसिम") {
            Some(&self.leave_type)
        } else if lower.contains("reason") || trimmed.contains("कारण") {
            Some(&self.reason)
        } else if lower.contains("designation") || lower.contains("title") || trimmed.contains("पद") {
            Some(&self.designation)
        } else if lower.contains("department") || trimmed.contains("शाखा") || trimmed.contains("विभाग") {
            Some(&self.department)
        } else if lower.contains("account") || trimmed.contains("खाता") {
            Some(&self.account_no)
        } else if lower.contains("branch") {
            Some(&self.branch)
        } else if lower.contains("citizenship") || trimmed.contains("नागरिकता") {
            Some(&self.citizenship_no)
        } else if lower.contains("occupation") || trimmed.contains("पेशा") {
            Some(&self.occupation)
        } else if lower.contains("pan") || trimmed.contains("पान") {
            Some(&self.pan_no)
        } else if lower.contains("fiscal") || trimmed.contains("आर्थिक वर्ष") {
            Some(&self.fiscal_year)
        } else if lower.contains("invoice") || lower.contains("bill") || trimmed.contains("बिल") {
            Some(&self.invoice_no)
        } else if lower.contains("qty") || lower.contains("quantity") || trimmed.contains("परिमाण") {
            Some(&self.qty)
        } else if lower.contains("total") || trimmed.contains("जम्मा") {
            Some(&self.total)
        } else if lower.contains("amount") || trimmed.contains("रकम") {
            Some(&self.amount)
        } else if lower.contains("item") || lower.contains("description") || trimmed.contains("विवरण") {
            Some(&self.item_description)
        } else if lower.contains("email") || trimmed.contains("इमेल") {
            Some(&self.email)
        } else if lower.contains("phone") || lower.contains("mobile") || trimmed.contains("फोन") {
            Some(&self.phone)
        } else if lower.contains("address") || trimmed.contains("ठेगाना") {
            Some(&self.address)
        } else if lower.contains("note") || lower.contains("value") || trimmed.contains("कैफियत") {
            Some(&self.notes)
        } else if lower.contains("name") || trimmed.contains("नाम") || trimmed.contains("निवेदक") {
            Some(&self.full_name)
        } else {
            None
        }
    }
}

/// Classification result for an inspected PDF form.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FormClassification {
    pub kind: FormTemplateKind,
    /// Confidence in `(0.0, 1.0]` based on matched template keywords.
    pub confidence: f32,
    pub matched_keywords: usize,
}

/// Deterministically classify a form from extracted text/field labels.
///
/// Returns `Some(FormClassification)` only when at least 2 distinct keywords match
/// (or 1 strong non-generic template keyword with unambiguous lead), keeping
/// ambiguous forms un-auto-filled by default.
pub fn classify_form_template(labels: &[impl AsRef<str>]) -> Option<FormClassification> {
    if labels.is_empty() {
        return None;
    }
    let haystack = labels
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();

    let mut best: Option<(FormTemplateKind, usize, usize)> = None;
    for &kind in FormTemplateKind::ALL {
        let keywords = kind.keywords();
        let hits = keywords.iter().filter(|kw| haystack.contains(**kw)).count();
        if hits == 0 {
            continue;
        }
        match best {
            None => best = Some((kind, hits, keywords.len())),
            Some((_, best_hits, _)) if hits > best_hits => {
                best = Some((kind, hits, keywords.len()));
            }
            _ => {}
        }
    }

    let (kind, hits, total) = best?;
    let min_hits = 2usize;
    if hits < min_hits {
        return None;
    }
    let confidence = ((hits as f32) / (total.max(1) as f32 * 0.5)).clamp(0.0, 1.0);
    Some(FormClassification {
        kind,
        confidence,
        matched_keywords: hits,
    })
}

/// Auto-fill detected fields whose labels match `profile`, returning ready-to-export
/// [`FillField`] entries. Fields without a confident label match are left out (blank).
pub fn autofill_fields(fields: &[SuggestedField], profile: &FillProfile) -> Vec<FillField> {
    fields
        .iter()
        .filter_map(|f| {
            let value = profile.value_for_label(&f.label)?;
            Some(FillField {
                id: f.id.clone(),
                page_number: f.page_number,
                rect: FillRect {
                    x: f.rect.x,
                    y: f.rect.y,
                    width: f.rect.width,
                    height: f.rect.height,
                },
                text: value.to_owned(),
                font_size_pt: 11.0,
                color: "#0033CC".to_owned(),
                align: Default::default(),
                comb_cells: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form_fields::inspect_form_fields;

    #[test]
    fn synthetic_corpus_builds_inspects_classifies_and_autofills() {
        let profile = FillProfile::fictional_demo();
        for &kind in FormTemplateKind::ALL {
            let pdf = kind.build_synthetic_pdf();
            assert!(!pdf.is_empty(), "empty PDF for {kind:?}");
            let inspected = inspect_form_fields(&pdf).expect("inspect synthetic form");
            assert_eq!(inspected.pages.len(), 1);
            assert!(
                !inspected.fields.is_empty(),
                "expected detected fields in {kind:?}"
            );
            let labels: Vec<String> = inspected.fields.iter().map(|f| f.label.clone()).collect();
            let classified = classify_form_template(&labels);
            assert_eq!(
                classified.map(|c| c.kind),
                Some(kind),
                "misclassified {kind:?} with labels {labels:?}"
            );
            let filled = autofill_fields(&inspected.fields, &profile);
            assert!(
                !filled.is_empty(),
                "expected at least one auto-filled field for {kind:?}"
            );
        }
    }

    #[test]
    fn ambiguous_form_returns_none() {
        assert!(classify_form_template(&["foo", "bar"]).is_none());
        assert!(classify_form_template(&[] as &[&str]).is_none());
    }
}
