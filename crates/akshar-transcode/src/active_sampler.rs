#![forbid(unsafe_code)]
//! Pure-Rust, zero-I/O, `wasm32`-compatible disagreement- and rarity-aware active sampler
//! for prioritizing human review candidates across transcoded PDF blocks.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

const W_DISAGREEMENT: f32 = 0.35;
const W_UNCERTAINTY: f32 = 0.20;
const W_VISUAL_FLAG: f32 = 0.20;
const W_FONT_RARITY: f32 = 0.15;
const W_BUCKET_RARITY: f32 = 0.10;

/// Maximum text length (in Unicode scalar values) scored via exact Levenshtein before
/// switching to linear-time character-bigram Jaccard distance.
const MAX_EXACT_LEV_CHARS: usize = 512;

/// Candidate block evaluated for human verification priority.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewCandidate {
    pub block_id: String,
    pub transcoded_text: String,
    #[serde(default)]
    pub alt_ocr_text: Option<String>,
    pub confidence: f32,
    pub visual_warn_or_fail: bool,
    pub font_fingerprint: String,
    #[serde(default)]
    pub dominant_error_tag: Option<String>,
}

/// Scored review candidate with component breakdown for explainability and deterministic ranking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedCandidate {
    pub block_id: String,
    pub score: f32,
    pub disagreement: f32,
    pub uncertainty: f32,
    pub visual_flag_bonus: f32,
    pub rarity_bonus: f32,
    pub bucket_bonus: f32,
}

/// Rank review candidates by active-learning value and return up to `limit` items.
///
/// Signals (each normalized to `[0.0, 1.0]`):
/// - **Disagreement (`0.35`)**: normalized Levenshtein distance (or char-bigram Jaccard distance
///   for texts longer than 512 chars) between `transcoded_text` and `alt_ocr_text`.
/// - **Uncertainty (`0.20`)**: `1.0 - confidence` (clamped; `NaN` treated as `0.0` confidence).
/// - **Visual verification flag (`0.20`)**: `1.0` when `visual_warn_or_fail` is set.
/// - **Font rarity (`0.15`)**: `1.0 / (1.0 + fp_counts[font_fingerprint])`.
/// - **Error-bucket rarity (`0.10`)**: `1.0 / (1.0 + tag_counts[dominant_error_tag])` when tagged.
///
/// Ties are broken deterministically by `block_id` ascending.
pub fn rank_review_candidates(
    candidates: &[ReviewCandidate],
    fp_counts: &HashMap<String, usize>,
    tag_counts: &HashMap<String, usize>,
    limit: usize,
) -> Vec<RankedCandidate> {
    if limit == 0 || candidates.is_empty() {
        return Vec::new();
    }

    let mut ranked: Vec<RankedCandidate> = candidates
        .iter()
        .map(|cand| {
            let disagreement = cand
                .alt_ocr_text
                .as_deref()
                .map_or(0.0, |alt| normalized_disagreement(&cand.transcoded_text, alt));

            let uncertainty = if cand.confidence.is_finite() {
                1.0 - cand.confidence.clamp(0.0, 1.0)
            } else {
                1.0
            };

            let visual_flag_bonus = if cand.visual_warn_or_fail { 1.0 } else { 0.0 };

            let fp_count = fp_counts.get(&cand.font_fingerprint).copied().unwrap_or(0);
            let rarity_bonus = 1.0 / (1.0 + fp_count as f32);

            let bucket_bonus = cand
                .dominant_error_tag
                .as_deref()
                .filter(|t| !t.is_empty())
                .map_or(0.0, |tag| {
                    let count = tag_counts.get(tag).copied().unwrap_or(0);
                    1.0 / (1.0 + count as f32)
                });

            let score = W_DISAGREEMENT * disagreement
                + W_UNCERTAINTY * uncertainty
                + W_VISUAL_FLAG * visual_flag_bonus
                + W_FONT_RARITY * rarity_bonus
                + W_BUCKET_RARITY * bucket_bonus;

            RankedCandidate {
                block_id: cand.block_id.clone(),
                score,
                disagreement,
                uncertainty,
                visual_flag_bonus,
                rarity_bonus,
                bucket_bonus,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.block_id.cmp(&b.block_id))
    });
    ranked.truncate(limit);
    ranked
}

/// Compute normalized disagreement in `[0.0, 1.0]` over Unicode `char`s.
fn normalized_disagreement(a: &str, b: &str) -> f32 {
    let a_trim = a.trim();
    let b_trim = b.trim();
    if a_trim == b_trim {
        return 0.0;
    }
    let a_chars: Vec<char> = a_trim.chars().collect();
    let b_chars: Vec<char> = b_trim.chars().collect();
    if a_chars.is_empty() || b_chars.is_empty() {
        return 1.0;
    }
    let max_len = a_chars.len().max(b_chars.len());
    if max_len > MAX_EXACT_LEV_CHARS {
        return char_bigram_distance(&a_chars, &b_chars);
    }
    let dist = levenshtein_chars(&a_chars, &b_chars);
    (dist as f32 / max_len as f32).clamp(0.0, 1.0)
}

fn levenshtein_chars(a: &[char], b: &[char]) -> usize {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut prev: Vec<usize> = (0..=short.len()).collect();
    let mut curr = vec![0usize; short.len() + 1];

    for &lc in long {
        curr[0] = prev[0] + 1;
        for (j, &sc) in short.iter().enumerate() {
            let cost = usize::from(lc != sc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[short.len()]
}

fn char_bigram_distance(a: &[char], b: &[char]) -> f32 {
    if a.len() < 2 || b.len() < 2 {
        return 1.0;
    }
    let set_a: BTreeSet<(char, char)> = a.windows(2).map(|w| (w[0], w[1])).collect();
    let set_b: BTreeSet<(char, char)> = b.windows(2).map(|w| (w[0], w[1])).collect();
    let intersection = set_a.intersection(&set_b).count();
    let union = set_a.len() + set_b.len() - intersection;
    if union == 0 {
        0.0
    } else {
        (1.0 - intersection as f32 / union as f32).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_candidate(id: &str) -> ReviewCandidate {
        ReviewCandidate {
            block_id: id.to_string(),
            transcoded_text: "नेपाल सरकार".to_string(),
            alt_ocr_text: Some("नेपाल सरकार".to_string()),
            confidence: 0.95,
            visual_warn_or_fail: false,
            font_fingerprint: "fp-common".to_string(),
            dominant_error_tag: None,
        }
    }

    #[test]
    fn prioritizes_high_disagreement_over_agreement() {
        let mut agree = base_candidate("agree");
        agree.alt_ocr_text = Some("नेपाल सरकार".to_string());

        let mut disagree = base_candidate("disagree");
        disagree.alt_ocr_text = Some("भारत अदालत".to_string());

        let mut fp = HashMap::new();
        fp.insert("fp-common".to_string(), 10);

        let ranked = rank_review_candidates(&[agree, disagree], &fp, &HashMap::new(), 2);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].block_id, "disagree");
        assert!(ranked[0].disagreement > 0.7);
        assert_eq!(ranked[1].disagreement, 0.0);
        assert!(ranked[0].score > ranked[1].score);
    }

    #[test]
    fn prioritizes_rare_font_fingerprint_and_undersampled_error_bucket() {
        let common_fp = base_candidate("common-fp");
        let mut rare_fp = base_candidate("rare-fp");
        rare_fp.font_fingerprint = "fp-new".to_string();

        let mut fp_counts = HashMap::new();
        fp_counts.insert("fp-common".to_string(), 50);

        let ranked_fp = rank_review_candidates(&[common_fp, rare_fp], &fp_counts, &HashMap::new(), 2);
        assert_eq!(ranked_fp[0].block_id, "rare-fp");
        assert!(ranked_fp[0].rarity_bonus > ranked_fp[1].rarity_bonus);

        let mut common_tag = base_candidate("common-tag");
        common_tag.dominant_error_tag = Some("whitespace_split".to_string());
        let mut rare_tag = base_candidate("rare-tag");
        rare_tag.dominant_error_tag = Some("nukta_bindu".to_string());

        let mut tag_counts = HashMap::new();
        tag_counts.insert("whitespace_split".to_string(), 100);
        tag_counts.insert("nukta_bindu".to_string(), 0);

        let ranked_tag = rank_review_candidates(&[common_tag, rare_tag], &fp_counts, &tag_counts, 2);
        assert_eq!(ranked_tag[0].block_id, "rare-tag");
        assert!(ranked_tag[0].bucket_bonus > ranked_tag[1].bucket_bonus);
    }

    #[test]
    fn boosts_low_confidence_and_visual_warn_or_fail() {
        let clean = base_candidate("clean");

        let mut visual_flag = base_candidate("visual");
        visual_flag.visual_warn_or_fail = true;

        let mut low_conf = base_candidate("low-conf");
        low_conf.confidence = 0.1;

        let ranked =
            rank_review_candidates(&[clean, visual_flag, low_conf], &HashMap::new(), &HashMap::new(), 3);
        assert_eq!(ranked[2].block_id, "clean");
        assert!(ranked[0].score > ranked[2].score);
        assert!(ranked[1].score > ranked[2].score);
    }

    #[test]
    fn deterministic_tie_breaking_limit_and_edge_cases() {
        let a = base_candidate("b-block");
        let b = base_candidate("a-block");
        let mut c = base_candidate("c-block");
        c.confidence = f32::NAN;
        c.alt_ocr_text = None;

        assert!(rank_review_candidates(&[], &HashMap::new(), &HashMap::new(), 5).is_empty());
        assert!(rank_review_candidates(std::slice::from_ref(&a), &HashMap::new(), &HashMap::new(), 0).is_empty());

        let ties = rank_review_candidates(&[a, b], &HashMap::new(), &HashMap::new(), 2);
        assert_eq!(ties[0].block_id, "a-block");
        assert_eq!(ties[1].block_id, "b-block");
        assert_eq!(ties[0].score, ties[1].score);

        // NaN confidence maps cleanly to uncertainty = 1.0 (never poisons sort order).
        let with_nan = rank_review_candidates(&[c], &HashMap::new(), &HashMap::new(), 1);
        assert_eq!(with_nan[0].uncertainty, 1.0);
        assert!(with_nan[0].score.is_finite());

        // Very long multi-byte strings use bigram Jaccard path without panic or slow DP.
        let mut long_cand = base_candidate("long");
        long_cand.transcoded_text = "नेपाल ".repeat(150);
        long_cand.alt_ocr_text = Some("सरकार ".repeat(150));
        let long_ranked =
            rank_review_candidates(&[long_cand], &HashMap::new(), &HashMap::new(), 1);
        assert!(long_ranked[0].disagreement > 0.5);
        assert!(long_ranked[0].score.is_finite());

        // Empty vs non-empty disagreement is 1.0; both empty is 0.0.
        assert_eq!(normalized_disagreement("", "क"), 1.0);
        assert_eq!(normalized_disagreement("   ", ""), 0.0);
    }
}
