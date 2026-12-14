use crate::db::Database;
use akshar_pdf::render_block_crop;
use akshar_types::{HfPreferenceRecord, LegacyFont, RegressionRecord};
use anyhow::{Context, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackTarget {
    RustTests,
    HfPreference,
}

#[derive(Debug, Clone)]
pub struct ExportFeedbackSummary {
    pub record_count: usize,
    pub fingerprint_count: usize,
    pub crop_count: usize,
}

/// Export verified-gold human feedback either as deterministic Rust regression fixtures +
/// font fingerprints (`--target rust-tests`) or as Hugging Face multimodal SFT/DPO/GRPO
/// datasets (`--target hf-preference`).
pub fn export_feedback(
    db: &Database,
    target: FeedbackTarget,
    out_dir: &Path,
) -> Result<ExportFeedbackSummary> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create export dir {}", out_dir.display()))?;

    let rows = db.collect_verified_gold_feedback()?;

    match target {
        FeedbackTarget::RustTests => {
            let mut fingerprints: BTreeMap<String, LegacyFont> = BTreeMap::new();
            let reg_path = out_dir.join("community_regressions.jsonl");
            let mut reg_file = File::create(&reg_path)?;

            for row in &rows {
                if let Some(ref override_label) = row.font_override
                    && !row.font_fingerprint.is_empty()
                    && let Some(font) = LegacyFont::from_label(override_label)
                {
                    fingerprints.insert(row.font_fingerprint.clone(), font);
                }

                let rec = RegressionRecord {
                    raw_text: row.raw_text.clone(),
                    font_name: row
                        .font_override
                        .clone()
                        .unwrap_or_else(|| row.font_name.clone()),
                    font_fingerprint: if row.font_fingerprint.is_empty() {
                        None
                    } else {
                        Some(row.font_fingerprint.clone())
                    },
                    expected_unicode: row.current_unicode_text.clone(),
                    failure_tags: row.failure_tags.clone(),
                };
                serde_json::to_writer(&mut reg_file, &rec)?;
                reg_file.write_all(b"\n")?;
            }

            let fp_path = out_dir.join("fingerprints.json");
            let fp_payload = json!({
                "schema_version": 1,
                "description": "Exported community-verified PDF font fingerprint mappings from akshar.",
                "fingerprints": fingerprints,
            });
            fs::write(&fp_path, serde_json::to_string_pretty(&fp_payload)?)?;

            Ok(ExportFeedbackSummary {
                record_count: rows.len(),
                fingerprint_count: fingerprints.len(),
                crop_count: 0,
            })
        }
        FeedbackTarget::HfPreference => {
            let crops_dir = out_dir.join("crops");
            fs::create_dir_all(&crops_dir)?;
            let meta_path = out_dir.join("metadata.jsonl");
            let mut meta_file = File::create(&meta_path)?;
            let mut crop_count = 0usize;

            for row in &rows {
                let pdf_bytes = fs::read(&row.pdf_path).with_context(|| {
                    format!("failed to read source PDF {} for crop export", row.pdf_path)
                })?;
                let png = render_block_crop(&pdf_bytes, row.page_number, row.bbox, 0.015, 300.0)?;
                let crop_sha = hex::encode(Sha256::digest(&png));
                let rel_image_path = format!("crops/{crop_sha}.png");
                fs::write(out_dir.join(&rel_image_path), &png)?;
                crop_count += 1;

                // Choose rejected candidate: whichever of transcoded_text or vision_ocr_text differs from chosen
                let rejected = if row.transcoded_text.trim() != row.current_unicode_text.trim() {
                    row.transcoded_text.clone()
                } else if let Some(ref v) = row.vision_ocr_text
                    && v.trim() != row.current_unicode_text.trim()
                {
                    v.clone()
                } else {
                    row.transcoded_text.clone()
                };

                let dist = normalized_levenshtein(&row.current_unicode_text, &rejected);
                let rec = HfPreferenceRecord {
                    image_path: rel_image_path,
                    doc_domain: row.domain_tag,
                    raw_pdf_span: row.raw_text.clone(),
                    prompt: "Transcribe this cropped Nepali/English document line verbatim into UTF-8 Devanagari and inline English without altering numerals or archaic legal spellings.".to_string(),
                    chosen_text: row.current_unicode_text.clone(),
                    rejected_text: rejected,
                    normalized_edit_distance: dist,
                    failure_tags: row.failure_tags.clone(),
                    annotator_agreement: row.agreement_count,
                };
                serde_json::to_writer(&mut meta_file, &rec)?;
                meta_file.write_all(b"\n")?;
            }

            Ok(ExportFeedbackSummary {
                record_count: rows.len(),
                fingerprint_count: 0,
                crop_count,
            })
        }
    }
}

/// Normalized Levenshtein edit distance in `0.0..=1.0` over Unicode scalar values.
pub fn normalized_levenshtein(a: &str, b: &str) -> f32 {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    let max_len = av.len().max(bv.len());
    if max_len == 0 {
        return 0.0;
    }
    let mut prev: Vec<usize> = (0..=bv.len()).collect();
    let mut curr = vec![0usize; bv.len() + 1];

    for (i, &ac) in av.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in bv.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[bv.len()] as f32 / max_len as f32
}
