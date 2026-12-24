//! Experiment harness primitives, regression gate, and immutable JSONL ledger for Track A.

#![forbid(unsafe_code)]

use akshar_pdf::{AksharaErrorTaxonomy, SemanticTextSimilarity, semantic_text_similarity};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

/// Promotion verdict stored in the immutable experiment ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentVerdict {
    Promote,
    Reject,
    NeedsHumanReview,
}

impl ExperimentVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Promote => "promote",
            Self::Reject => "reject",
            Self::NeedsHumanReview => "needs_human_review",
        }
    }
}

/// Immutable JSONL experiment record schema matching Track A's auto-research flywheel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperimentRecord {
    pub experiment_id: String,
    pub parent_id: Option<String>,
    pub git_sha: String,
    pub change_kind: String,
    pub eval_suite: String,
    pub license_scope: String,
    pub cer: f32,
    pub wer: f32,
    pub p50_ms_per_page: f32,
    pub p95_ms_per_page: f32,
    pub fallback_rate: f32,
    pub akshara_errors: AksharaErrorTaxonomy,
    pub verdict: ExperimentVerdict,
    pub notes: String,
}

impl ExperimentRecord {
    /// Validate invariants before gating or appending to the immutable JSONL ledger.
    pub fn validate(&self) -> Result<()> {
        if self.experiment_id.trim().is_empty() {
            bail!("experiment_id must not be empty");
        }
        if self.experiment_id.chars().any(char::is_control) {
            bail!("experiment_id must not contain control characters");
        }
        if self.git_sha.trim().is_empty() {
            bail!("git_sha must not be empty");
        }
        if self.change_kind.trim().is_empty() {
            bail!("change_kind must not be empty");
        }
        if self.eval_suite.trim().is_empty() {
            bail!("eval_suite must not be empty");
        }
        if self.license_scope.trim().is_empty() {
            bail!("license_scope must not be empty");
        }
        for (name, value) in [
            ("cer", self.cer),
            ("wer", self.wer),
            ("p50_ms_per_page", self.p50_ms_per_page),
            ("p95_ms_per_page", self.p95_ms_per_page),
            ("fallback_rate", self.fallback_rate),
        ] {
            if !value.is_finite() || value < 0.0 {
                bail!("{name} must be finite and >= 0.0 (got {value})");
            }
        }
        if self.fallback_rate > 1.0 {
            bail!(
                "fallback_rate must be <= 1.0 (got {})",
                self.fallback_rate
            );
        }
        if self.p95_ms_per_page < self.p50_ms_per_page {
            bail!(
                "p95_ms_per_page ({}) must be >= p50_ms_per_page ({})",
                self.p95_ms_per_page,
                self.p50_ms_per_page
            );
        }
        let bucket_sum: usize = self
            .akshara_errors
            .as_ordered_pairs()
            .into_iter()
            .map(|(_, c)| c)
            .sum();
        if bucket_sum != self.akshara_errors.total_edits {
            bail!(
                "akshara_errors invariant violated: sum of 9 buckets ({bucket_sum}) != total_edits ({})",
                self.akshara_errors.total_edits
            );
        }
        Ok(())
    }
}

/// Output payload for `akshar-eval compare-text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareTextReport {
    pub cer: f32,
    pub wer: f32,
    pub similarity: SemanticTextSimilarity,
}

/// Compute Devanagari-aware CER, WER, semantic similarity, and 9-bucket Akshara error taxonomy.
pub fn compare_text(expected: &str, actual: &str) -> CompareTextReport {
    let similarity = semantic_text_similarity(expected, actual);
    let cer = (1.0 - similarity.char_similarity).clamp(0.0, 1.0);
    let wer = (1.0 - similarity.word_similarity).clamp(0.0, 1.0);
    CompareTextReport {
        cer,
        wer,
        similarity,
    }
}

/// Output payload for `akshar-eval gate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateReport {
    pub baseline_id: String,
    pub candidate_id: String,
    pub verdict: ExperimentVerdict,
    pub cer_delta: f32,
    pub wer_delta: f32,
    pub latency_ratio: f32,
    pub p95_latency_ratio: f32,
    pub fallback_rate_delta: f32,
    pub reasons: Vec<String>,
}

fn safe_latency_ratio(candidate: f32, baseline: f32) -> f32 {
    if baseline > 0.0 {
        candidate / baseline
    } else if candidate > 0.0 {
        f32::INFINITY
    } else {
        1.0
    }
}

/// Compare a candidate [`ExperimentRecord`] against an immutable baseline record.
pub fn evaluate_gate(
    baseline: &ExperimentRecord,
    candidate: &ExperimentRecord,
    max_cer_delta: f32,
    max_latency_ratio: f32,
) -> Result<GateReport> {
    baseline.validate().context("invalid baseline record")?;
    candidate.validate().context("invalid candidate record")?;
    if !max_cer_delta.is_finite() || max_cer_delta < 0.0 {
        bail!("max_cer_delta must be finite and >= 0.0 (got {max_cer_delta})");
    }
    if !max_latency_ratio.is_finite() || max_latency_ratio <= 0.0 {
        bail!("max_latency_ratio must be finite and > 0.0 (got {max_latency_ratio})");
    }

    let cer_delta = candidate.cer - baseline.cer;
    let wer_delta = candidate.wer - baseline.wer;
    let latency_ratio = safe_latency_ratio(candidate.p50_ms_per_page, baseline.p50_ms_per_page);
    let p95_latency_ratio =
        safe_latency_ratio(candidate.p95_ms_per_page, baseline.p95_ms_per_page);
    let fallback_rate_delta = candidate.fallback_rate - baseline.fallback_rate;

    let mut reject_reasons = Vec::new();
    let mut review_reasons = Vec::new();

    if cer_delta > max_cer_delta {
        reject_reasons.push(format!(
            "cer_delta ({cer_delta:.6}) exceeded max_cer_delta ({max_cer_delta:.6})"
        ));
    }
    if latency_ratio > max_latency_ratio {
        reject_reasons.push(format!(
            "p50 latency_ratio ({latency_ratio:.4}) exceeded max_latency_ratio ({max_latency_ratio:.4})"
        ));
    }

    if candidate.eval_suite != baseline.eval_suite {
        review_reasons.push(format!(
            "eval_suite mismatch: baseline='{}' vs candidate='{}'",
            baseline.eval_suite, candidate.eval_suite
        ));
    }
    if candidate.license_scope != baseline.license_scope {
        review_reasons.push(format!(
            "license_scope mismatch: baseline='{}' vs candidate='{}'",
            baseline.license_scope, candidate.license_scope
        ));
    }
    if fallback_rate_delta > 0.10 {
        review_reasons.push(format!(
            "fallback_rate jumped by {fallback_rate_delta:.4} (> 0.10)"
        ));
    }
    if wer_delta > (max_cer_delta * 2.0).max(0.02) && cer_delta <= max_cer_delta {
        review_reasons.push(format!(
            "wer_delta ({wer_delta:.6}) regressed substantially despite CER within budget"
        ));
    }
    if candidate.akshara_errors.total_edits > baseline.akshara_errors.total_edits
        && cer_delta <= 0.0
    {
        review_reasons.push(format!(
            "total akshara edits increased ({} -> {}) despite non-positive cer_delta",
            baseline.akshara_errors.total_edits, candidate.akshara_errors.total_edits
        ));
    }

    let (verdict, reasons) = if !reject_reasons.is_empty() {
        reject_reasons.extend(review_reasons);
        (ExperimentVerdict::Reject, reject_reasons)
    } else if !review_reasons.is_empty() {
        (ExperimentVerdict::NeedsHumanReview, review_reasons)
    } else {
        (
            ExperimentVerdict::Promote,
            vec!["within CER and latency budgets with no review triggers".to_string()],
        )
    };

    Ok(GateReport {
        baseline_id: baseline.experiment_id.clone(),
        candidate_id: candidate.experiment_id.clone(),
        verdict,
        cer_delta,
        wer_delta,
        latency_ratio,
        p95_latency_ratio,
        fallback_rate_delta,
        reasons,
    })
}

/// Read an [`ExperimentRecord`] from a JSON file without modifying it.
pub fn read_record_json(path: &Path) -> Result<ExperimentRecord> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read experiment record '{}'", path.display()))?;
    let record: ExperimentRecord = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse JSON record '{}'", path.display()))?;
    record
        .validate()
        .with_context(|| format!("invalid experiment record '{}'", path.display()))?;
    Ok(record)
}

/// Load all existing records from a JSONL ledger (empty vec if file does not exist yet).
pub fn read_ledger(ledger_path: &Path) -> Result<Vec<ExperimentRecord>> {
    if !ledger_path.exists() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(ledger_path)
        .with_context(|| format!("failed to open ledger '{}'", ledger_path.display()))?;
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    for (line_idx, line_res) in reader.lines().enumerate() {
        let line = line_res.with_context(|| {
            format!(
                "failed to read line {} from '{}'",
                line_idx + 1,
                ledger_path.display()
            )
        })?;
        if line.trim().is_empty() {
            continue;
        }
        let rec: ExperimentRecord = serde_json::from_str(&line).with_context(|| {
            format!(
                "failed to parse JSONL line {} in '{}'",
                line_idx + 1,
                ledger_path.display()
            )
        })?;
        rec.validate().with_context(|| {
            format!(
                "invalid record at line {} in '{}'",
                line_idx + 1,
                ledger_path.display()
            )
        })?;
        records.push(rec);
    }
    Ok(records)
}

/// Validate and append one immutable JSONL line to `ledger_path`.
///
/// Refuses duplicate `experiment_id` values so historical records are never overwritten.
pub fn append_ledger_record(ledger_path: &Path, record: &ExperimentRecord) -> Result<()> {
    record.validate().context("cannot append invalid record")?;

    let existing = read_ledger(ledger_path)?;
    if existing
        .iter()
        .any(|r| r.experiment_id == record.experiment_id)
    {
        bail!(
            "duplicate experiment_id '{}' already exists in ledger '{}'",
            record.experiment_id,
            ledger_path.display()
        );
    }

    if let Some(parent) = ledger_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| {
            format!("failed to create ledger directory '{}'", parent.display())
        })?;
    }

    let line = serde_json::to_string(record).context("failed to serialize experiment record")?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger_path)
        .with_context(|| format!("failed to open ledger '{}' for append", ledger_path.display()))?;
    writeln!(file, "{line}")
        .with_context(|| format!("failed to append line to '{}'", ledger_path.display()))?;
    file.flush()
        .with_context(|| format!("failed to flush ledger '{}'", ledger_path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_record(id: &str, cer: f32, wer: f32, p50_ms: f32) -> ExperimentRecord {
        ExperimentRecord {
            experiment_id: id.to_string(),
            parent_id: None,
            git_sha: "2619949".to_string(),
            change_kind: "routing_threshold".to_string(),
            eval_suite: "track_a_synth_v1".to_string(),
            license_scope: "synthetic".to_string(),
            cer,
            wer,
            p50_ms_per_page: p50_ms,
            p95_ms_per_page: p50_ms * 1.5,
            fallback_rate: 0.08,
            akshara_errors: AksharaErrorTaxonomy::default(),
            verdict: ExperimentVerdict::Promote,
            notes: "synthetic baseline".to_string(),
        }
    }

    #[test]
    fn compare_text_computes_cer_wer_and_taxonomy() {
        let report = compare_text("कार्य र अर्थ", "कायर् र अथर्");
        assert!(report.cer > 0.0 && report.cer < 1.0);
        assert!(report.wer > 0.0 && report.wer <= 1.0);
        assert!(report.similarity.error_taxonomy.total_edits > 0);
        assert!(report.similarity.error_taxonomy.reph_r > 0);
    }

    #[test]
    fn gate_promotes_within_budget() {
        let base = sample_record("exp-001", 0.050, 0.100, 1.0);
        let mut cand = sample_record("exp-002", 0.045, 0.092, 1.1);
        cand.parent_id = Some("exp-001".to_string());

        let report = evaluate_gate(&base, &cand, 0.01, 1.25).unwrap();
        assert_eq!(report.verdict, ExperimentVerdict::Promote);
        assert!(report.cer_delta < 0.0);
        assert!((report.latency_ratio - 1.1).abs() < 1e-5);
    }

    #[test]
    fn gate_rejects_cer_or_latency_regression() {
        let base = sample_record("exp-001", 0.050, 0.100, 1.0);
        let bad_cer = sample_record("exp-002", 0.080, 0.120, 1.0);
        let r1 = evaluate_gate(&base, &bad_cer, 0.01, 1.25).unwrap();
        assert_eq!(r1.verdict, ExperimentVerdict::Reject);

        let bad_lat = sample_record("exp-003", 0.040, 0.080, 1.8);
        let r2 = evaluate_gate(&base, &bad_lat, 0.01, 1.25).unwrap();
        assert_eq!(r2.verdict, ExperimentVerdict::Reject);
    }

    #[test]
    fn gate_requests_human_review_for_suite_mismatch_fallback_or_wer_spike() {
        let base = sample_record("exp-001", 0.050, 0.100, 1.0);

        let mut diff_suite = sample_record("exp-002", 0.040, 0.090, 1.0);
        diff_suite.eval_suite = "other_suite".to_string();
        assert_eq!(
            evaluate_gate(&base, &diff_suite, 0.01, 1.25).unwrap().verdict,
            ExperimentVerdict::NeedsHumanReview
        );

        let mut high_fallback = sample_record("exp-003", 0.040, 0.090, 1.0);
        high_fallback.fallback_rate = 0.25;
        assert_eq!(
            evaluate_gate(&base, &high_fallback, 0.01, 1.25).unwrap().verdict,
            ExperimentVerdict::NeedsHumanReview
        );

        let wer_spike = sample_record("exp-004", 0.051, 0.180, 1.0);
        assert_eq!(
            evaluate_gate(&base, &wer_spike, 0.01, 1.25).unwrap().verdict,
            ExperimentVerdict::NeedsHumanReview
        );
    }

    #[test]
    fn ledger_round_trip_and_duplicate_id_refusal() {
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("nested").join("experiments.jsonl");

        let r1 = sample_record("exp-001", 0.05, 0.10, 0.9);
        let r2 = sample_record("exp-002", 0.03, 0.06, 1.0);

        append_ledger_record(&ledger, &r1).unwrap();
        append_ledger_record(&ledger, &r2).unwrap();

        let err = append_ledger_record(&ledger, &r1).unwrap_err();
        assert!(err.to_string().contains("duplicate experiment_id"));

        let loaded = read_ledger(&ledger).unwrap();
        assert_eq!(loaded, vec![r1, r2]);
    }

    #[test]
    fn validate_rejects_broken_akshara_sum() {
        let mut rec = sample_record("exp-bad", 0.05, 0.10, 1.0);
        rec.akshara_errors.total_edits = 3;
        rec.akshara_errors.matra_order = 1;
        assert!(rec.validate().is_err());
    }
}
