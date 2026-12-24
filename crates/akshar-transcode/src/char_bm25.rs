#![forbid(unsafe_code)]
//! Pure-Rust, zero-I/O, `wasm32`-compatible character n-gram BM25 retrieval (`CharBM25`,
//! arXiv:2609.21595) over verified Nepali correction pairs for few-shot LLM post-OCR repair.
//!
//! Queries and indexed `corrupt_text` strings are orthographically folded via
//! [`crate::fuzzy::nepali_orthographic_fold`] so common Devanagari confusions (`ब↔व`, `श/ष↔स`,
//! `ि↔ी`, `ु↔ू`, `ङ/ञ/ण↔न`, `ँ↔ं`, `०-९↔0-9`) share n-gram features without a GPU or vector DB.

use crate::fuzzy::nepali_orthographic_fold;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// A single verified `(corrupt_text -> verified_text)` human or gold correction example.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrectionExample {
    pub id: String,
    pub corrupt_text: String,
    pub verified_text: String,
    #[serde(default)]
    pub font_name: Option<String>,
    #[serde(default)]
    pub error_tags: Vec<String>,
}

/// Configuration for character n-gram extraction and Okapi BM25 scoring.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CharBm25Config {
    pub min_ngram: usize,
    pub max_ngram: usize,
    pub k1: f32,
    pub b: f32,
}

impl Default for CharBm25Config {
    fn default() -> Self {
        Self {
            min_ngram: 2,
            max_ngram: 4,
            k1: 1.5,
            b: 0.75,
        }
    }
}

impl CharBm25Config {
    fn normalized(self) -> (usize, usize, f64, f64) {
        let min_n = self.min_ngram.max(1);
        let max_n = self.max_ngram.max(min_n);
        let k1 = if self.k1.is_finite() {
            f64::from(self.k1.max(0.0))
        } else {
            1.5
        };
        let b = if self.b.is_finite() {
            f64::from(self.b.clamp(0.0, 1.0))
        } else {
            0.75
        };
        (min_n, max_n, k1, b)
    }
}

/// A retrieved correction example ranked by `CharBM25` score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharBm25Hit {
    pub example: CorrectionExample,
    pub score: f32,
}

/// Inverted-index Okapi BM25 retriever over character n-grams of orthographically folded text.
#[derive(Debug, Clone)]
pub struct CharBm25Index {
    config: CharBm25Config,
    examples: Vec<CorrectionExample>,
    doc_lens: Vec<usize>,
    avg_doc_len: f64,
    postings: HashMap<String, Vec<(usize, u32)>>,
}

impl CharBm25Index {
    /// Build a `CharBM25` index with default parameters (`n = 2..=4`, `k1 = 1.5`, `b = 0.75`).
    pub fn new(examples: Vec<CorrectionExample>) -> Self {
        Self::with_config(examples, CharBm25Config::default())
    }

    /// Build a `CharBM25` index with explicit n-gram and BM25 parameters.
    pub fn with_config(examples: Vec<CorrectionExample>, config: CharBm25Config) -> Self {
        let (min_n, max_n, _, _) = config.normalized();
        let mut postings: HashMap<String, Vec<(usize, u32)>> = HashMap::new();
        let mut doc_lens = Vec::with_capacity(examples.len());
        let mut total_len = 0usize;

        for (doc_idx, ex) in examples.iter().enumerate() {
            let counts = extract_folded_ngram_counts(&ex.corrupt_text, min_n, max_n);
            let doc_len: usize = counts.values().map(|&c| c as usize).sum();
            doc_lens.push(doc_len);
            total_len += doc_len;

            for (gram, tf) in counts {
                postings.entry(gram).or_default().push((doc_idx, tf));
            }
        }

        let avg_doc_len = if examples.is_empty() {
            0.0
        } else {
            total_len as f64 / examples.len() as f64
        };

        Self {
            config,
            examples,
            doc_lens,
            avg_doc_len,
            postings,
        }
    }

    /// Returns the configuration passed when constructing this index.
    pub fn config(&self) -> &CharBm25Config {
        &self.config
    }

    /// Returns the number of indexed correction examples.
    pub fn len(&self) -> usize {
        self.examples.len()
    }

    /// Returns `true` when no correction examples are indexed.
    pub fn is_empty(&self) -> bool {
        self.examples.is_empty()
    }

    /// Retrieve up to `top_k` correction examples ranked by Okapi BM25 score over folded
    /// character n-grams. Ties are broken deterministically by `example.id` ascending.
    pub fn search(&self, query: &str, top_k: usize) -> Vec<CharBm25Hit> {
        if top_k == 0 || self.examples.is_empty() || self.avg_doc_len <= 0.0 {
            return Vec::new();
        }

        let (min_n, max_n, k1, b) = self.config.normalized();
        let q_counts = extract_folded_ngram_counts(query, min_n, max_n);
        if q_counts.is_empty() {
            return Vec::new();
        }

        let n_docs = self.examples.len() as f64;
        let mut scores = vec![0.0_f64; self.examples.len()];

        // Iterate `BTreeMap` in deterministic lexicographic order so floating-point sums
        // never depend on `HashMap` seed randomization.
        for (gram, qtf) in q_counts {
            let Some(posting_list) = self.postings.get(&gram) else {
                continue;
            };
            let df = posting_list.len() as f64;
            // Non-negative Lucene/BM25+ IDF keeps shared n-grams informative on small banks.
            let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
            let q_weight = f64::from(qtf) * idf;

            for &(doc_idx, tf) in posting_list {
                let tf_f = f64::from(tf);
                let doc_len = self.doc_lens[doc_idx] as f64;
                let denom = tf_f + k1 * (1.0 - b + b * (doc_len / self.avg_doc_len));
                if denom > 0.0 {
                    scores[doc_idx] += q_weight * (tf_f * (k1 + 1.0)) / denom;
                }
            }
        }

        let mut hits: Vec<CharBm25Hit> = scores
            .into_iter()
            .enumerate()
            .filter(|(_, s)| *s > 0.0 && s.is_finite())
            .map(|(doc_idx, s)| CharBm25Hit {
                example: self.examples[doc_idx].clone(),
                score: s as f32,
            })
            .collect();

        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.example.id.cmp(&b.example.id))
        });
        hits.truncate(top_k);
        hits
    }
}

/// Format retrieved `CharBM25` hits concisely for LLM post-OCR repair few-shot prompts.
/// Returns an empty string when `hits` is empty.
pub fn format_few_shot_block(hits: &[CharBm25Hit]) -> String {
    if hits.is_empty() {
        return String::new();
    }
    let mut out = String::from("Verified correction examples:\n");
    for (idx, hit) in hits.iter().enumerate() {
        out.push_str(&format!(
            "{}. Noisy: {}\n   Corrected: {}\n",
            idx + 1,
            hit.example.corrupt_text,
            hit.example.verified_text
        ));
    }
    out
}

/// Fold `input` orthographically, collapse whitespace runs to a single ASCII space, trim edges,
/// and count contiguous Unicode `char` n-grams for `n` in `min_n..=max_n`.
fn extract_folded_ngram_counts(input: &str, min_n: usize, max_n: usize) -> BTreeMap<String, u32> {
    let folded = nepali_orthographic_fold(input);
    let mut chars: Vec<char> = Vec::with_capacity(folded.len());
    let mut prev_ws = true; // trims leading whitespace

    for ch in folded.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                chars.push(' ');
                prev_ws = true;
            }
        } else {
            chars.push(ch);
            prev_ws = false;
        }
    }
    if chars.last() == Some(&' ') {
        chars.pop();
    }

    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    if chars.len() < min_n {
        return counts;
    }

    let upper = max_n.min(chars.len());
    let mut buf = String::new();
    for n in min_n..=upper {
        for window in chars.windows(n) {
            buf.clear();
            for &ch in window {
                buf.push(ch);
            }
            if let Some(c) = counts.get_mut(buf.as_str()) {
                *c = c.saturating_add(1);
            } else {
                counts.insert(buf.clone(), 1);
            }
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(id: &str, corrupt: &str, verified: &str) -> CorrectionExample {
        CorrectionExample {
            id: id.to_string(),
            corrupt_text: corrupt.to_string(),
            verified_text: verified.to_string(),
            font_name: None,
            error_tags: Vec::new(),
        }
    }

    #[test]
    fn retrieves_nepali_visual_confusions_via_orthographic_fold() {
        let index = CharBm25Index::new(vec![
            ex("b1", "विक्रि कर कार्यालय", "बिक्री कर कार्यालय"),
            ex("b2", "सर्तहरु तथा बन्देज", "शर्तहरू तथा बन्देज"),
            ex("b3", "मिति २०८१/०४/१५", "मिति २०८१/०४/१५"),
            ex("b4", "सर्वोच्च अदालत नेपाल", "सर्वोच्च अदालत नेपाल"),
        ]);

        // Query uses `बिक्री` / `शर्त` / ASCII digits — orthographic folding must match
        // `विक्रि` / `सर्त` / Devanagari digits directly.
        let hits = index.search("बिक्री कर कायालय", 2);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].example.id, "b1");
        assert!(hits[0].score > hits[1].score);

        let hits_sh = index.search("शर्तहरू बन्देज", 1);
        assert_eq!(hits_sh.len(), 1);
        assert_eq!(hits_sh[0].example.id, "b2");

        let hits_num = index.search("2081/04/15", 1);
        assert_eq!(hits_num.len(), 1);
        assert_eq!(hits_num[0].example.id, "b3");
    }

    #[test]
    fn breaks_ties_deterministically_by_id_ascending() {
        let index = CharBm25Index::new(vec![
            ex("z-id", "सम्झौता पत्र", "सम्झौता पत्र"),
            ex("a-id", "सम्झौता पत्र", "सम्झौता पत्र"),
            ex("m-id", "सम्झौता पत्र", "सम्झौता पत्र"),
        ]);

        let hits = index.search("सम्झौता पत्र", 3);
        let ids: Vec<&str> = hits.iter().map(|h| h.example.id.as_str()).collect();
        assert_eq!(ids, vec!["a-id", "m-id", "z-id"]);
        assert_eq!(hits[0].score, hits[1].score);
        assert_eq!(hits[1].score, hits[2].score);

        let top2 = index.search("सम्झौता पत्र", 2);
        assert_eq!(
            top2.iter().map(|h| h.example.id.as_str()).collect::<Vec<_>>(),
            vec!["a-id", "m-id"]
        );
    }

    #[test]
    fn handles_empty_tiny_and_multibyte_inputs_safely() {
        let empty = CharBm25Index::new(Vec::new());
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(empty.search("नेपाल", 5).is_empty());

        let tiny = CharBm25Index::new(vec![
            ex("t1", "क", "क"),
            ex("t2", "   ", "   "),
            ex("t3", "👨‍👩‍👧‍👦 क्", "👨‍👩‍👧‍👦 क्ष"),
        ]);
        assert_eq!(tiny.len(), 3);
        assert!(tiny.search("", 5).is_empty());
        assert!(tiny.search("   ", 5).is_empty());
        assert!(tiny.search("क", 5).is_empty());
        assert!(tiny.search("नेपाल", 0).is_empty());

        // Multi-byte emoji + ZWJ + Devanagari halant sequence never panics on char slicing.
        let emoji_hits = tiny.search("👨‍👩‍👧‍👦 क्", 2);
        assert_eq!(emoji_hits.len(), 1);
        assert_eq!(emoji_hits[0].example.id, "t3");

        // Degenerate config (min=0, max<min, negative k1/b, NaN) is normalized safely.
        let weird_cfg = CharBm25Config {
            min_ngram: 0,
            max_ngram: 0,
            k1: f32::NAN,
            b: 5.0,
        };
        let cfg_idx = CharBm25Index::with_config(vec![ex("x", "क", "ख")], weird_cfg);
        assert_eq!(cfg_idx.config().min_ngram, 0);
        assert_eq!(cfg_idx.search("क", 1).len(), 1);
    }

    #[test]
    fn normalizes_repeated_whitespace_consistently() {
        let index = CharBm25Index::new(vec![ex("w1", "  नेपाल   सरकार\tराजपत्र ", "नेपाल सरकार राजपत्र")]);
        let a = index.search("नेपाल सरकार राजपत्र", 1);
        let b = index.search("नेपाल\n\nसरकार   राजपत्र", 1);
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert_eq!(a[0].score, b[0].score);
    }

    #[test]
    fn formats_few_shot_block_concisely() {
        assert_eq!(format_few_shot_block(&[]), "");

        let hits = vec![
            CharBm25Hit {
                example: ex("1", "विक्रि", "बिक्री"),
                score: 2.5,
            },
            CharBm25Hit {
                example: ex("2", "कायालय", "कार्यालय"),
                score: 1.8,
            },
        ];
        let block = format_few_shot_block(&hits);
        assert_eq!(
            block,
            "Verified correction examples:\n1. Noisy: विक्रि\n   Corrected: बिक्री\n2. Noisy: कायालय\n   Corrected: कार्यालय\n"
        );
    }
}
