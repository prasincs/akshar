//! Pure-Rust, zero-I/O, `wasm32`-compatible Nepali orthotactic and grammar-defect validator
//! tailored for legal and archival documents.
//!
//! Unlike prescriptive copy-editors that flag valid pre-2075 BS legal spellings (`संघीय`, `संसद`,
//! `हुनेछन्`, `गरिनेछ`, `शर्तहरू`, `बैंक`, `रू.`), [`check_nepali_grammar`] separates:
//! - **Tier-1 impossible / corrupted Devanagari sequences** (`Error`): decomposed vowels (`अा`,
//!   `अो`, `अौ`, `एे`), misplaced pre-base `ि` after an independent vowel or bindu (`अिधकार`,
//!   `संिवधान`), broken visual *reph* before matra/bindu (`पनर्े`, `निदर्ेशन`), duplicate halants
//!   (`््`), halant + matra, stacked matras, orphaned leading matras, `\u{FFFD}`/PUA leaks, and
//!   long fused-space tokens (`> 60` chars, Issue-#5 signature).
//! - **Suspicious visual-order patterns** (`Ambiguous` in `Editorial`, `Error` in `Strict`):
//!   word-final `<top_matra> + र्` (`पनेर्`, `गनेर्`) while preserving valid 2-consonant Nepali
//!   verbs/imperatives (`बेहोर्`, `निचोर्`, `चिथोर्`, `नहेर्`, `नफेर्`).
//! - **Non-blocking editorial hints** (`Variant`): mixed Devanagari + ASCII digit scripts inside
//!   a single line (`दफा १ उपदफा 2082`).

use serde::{Deserialize, Serialize};

/// Grammar-checking strictness mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrammarMode {
    /// Disable grammar checks.
    Off,
    /// Legal-document-safe default: flags impossible/corrupted sequences as `Error`,
    /// suspicious visual *reph* endings as `Ambiguous`, and mixed-digit scripts as `Variant`.
    #[default]
    Editorial,
    /// Strict mode: upgrades suspicious visual-order *reph* patterns and mixed-digit scripts
    /// to `Error` for high-recall review queues.
    Strict,
}

impl GrammarMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Editorial => "editorial",
            Self::Strict => "strict",
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "editorial" | "common-editorial" | "default" => Some(Self::Editorial),
            "strict" | "academy-strict" => Some(Self::Strict),
            _ => None,
        }
    }
}

/// Severity of a single grammar/orthotactic finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrammarSeverity {
    /// Structurally impossible or corrupted Devanagari sequence (high-confidence OCR/CMap defect).
    Error,
    /// Needs human inspection (e.g., ambiguous word-final *reph* vs valid verb stem).
    Ambiguous,
    /// Non-blocking stylistic/editorial variance (e.g., mixed Devanagari/ASCII digit scripts).
    Variant,
}

impl GrammarSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Ambiguous => "ambiguous",
            Self::Variant => "variant",
        }
    }
}

/// A single flagged span from [`check_nepali_grammar`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrammarIssue {
    /// UTF-8 byte offsets `(start, end)` inside the checked text.
    pub span: (usize, usize),
    /// Exact offending token or slice.
    pub token: String,
    /// Optional suggested repair, when unambiguous.
    pub suggestion: Option<String>,
    /// Stable diagnostic category code.
    pub category: String,
    /// Severity level.
    pub severity: GrammarSeverity,
    /// Rule provenance identifier (e.g., `"akshar_orthotactics"`).
    pub source: String,
    /// Human-readable diagnostic explanation.
    pub message: String,
}

/// Aggregate result returned by [`check_nepali_grammar`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrammarReport {
    pub mode: GrammarMode,
    pub issue_count: usize,
    pub error_count: usize,
    pub ambiguous_count: usize,
    pub variant_count: usize,
    pub clean: bool,
    pub issues: Vec<GrammarIssue>,
}

impl GrammarReport {
    pub fn empty(mode: GrammarMode) -> Self {
        Self {
            mode,
            issue_count: 0,
            error_count: 0,
            ambiguous_count: 0,
            variant_count: 0,
            clean: true,
            issues: Vec::new(),
        }
    }
}

/// Valid 2-consonant Nepali verbs/negative imperatives ending in `<top_matra> + र्`
/// that must never be flagged as visual-order *reph* corruptions.
const VALID_FINAL_MATRA_REPH_VERBS: &[&str] = &[
    "बेहोर्",
    "निचोर्",
    "चिथोर्",
    "नहेर्",
    "नफेर्",
    "घेर्",
    "हेर्",
    "फेर्",
    "टेर्",
    "चेर्",
    "बेर्",
    "मेर्",
    "डेर्",
    "केर्",
    "पेर्",
];

#[inline]
fn is_dev_char(c: char) -> bool {
    ('\u{0900}'..='\u{097F}').contains(&c)
}

#[inline]
fn is_dev_consonant(c: char) -> bool {
    matches!(c, '\u{0915}'..='\u{0939}' | '\u{0958}'..='\u{095F}')
}

#[inline]
fn is_dev_independent_vowel(c: char) -> bool {
    matches!(c, '\u{0904}'..='\u{0914}' | '\u{0960}' | '\u{0961}')
}

#[inline]
fn is_dev_matra(c: char) -> bool {
    matches!(c, '\u{093E}'..='\u{094C}' | '\u{0962}' | '\u{0963}')
}

#[inline]
fn is_dev_top_matra(c: char) -> bool {
    matches!(
        c,
        '\u{0947}' | '\u{0948}' | '\u{094B}' | '\u{094C}' | '\u{0940}' | '\u{093F}'
    )
}

#[inline]
fn is_dev_dependent_sign(c: char) -> bool {
    is_dev_matra(c) || matches!(c, '\u{0900}'..='\u{0903}' | '\u{093C}' | '\u{094D}')
}

#[inline]
fn is_bindu(c: char) -> bool {
    matches!(c, '\u{0901}' | '\u{0902}')
}

fn trim_token_punct(token: &str) -> (usize, &str) {
    let mut start = 0usize;
    let mut end = token.len();
    for (idx, ch) in token.char_indices() {
        if matches!(
            ch,
            '(' | '[' | '{' | '"' | '\'' | '“' | '‘' | '«' | '—' | '–' | '-'
        ) {
            start = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    for (idx, ch) in token[start..].char_indices().rev() {
        if matches!(
            ch,
            ')' | ']' | '}' | '"' | '\'' | '”' | '’' | '»' | ',' | '.' | ';' | ':' | '?' | '!' | '।' | '॥' | '—' | '–'
        ) {
            end = start + idx;
        } else {
            break;
        }
    }
    (start, &token[start..end])
}

/// Inspect a Nepali (or mixed Nepali/English) text string for impossible Devanagari
/// sequences, visual-order extraction artifacts, fused-space tokens, and digit-script mixing.
///
/// Runs in `O(n)` time and `O(issues)` memory; safe for arbitrary untrusted / fuzzed UTF-8.
pub fn check_nepali_grammar(text: &str, mode: GrammarMode) -> GrammarReport {
    if mode == GrammarMode::Off || text.trim().is_empty() {
        return GrammarReport::empty(mode);
    }

    let mut issues: Vec<GrammarIssue> = Vec::new();
    let mut push = |span: (usize, usize),
                    token: &str,
                    suggestion: Option<String>,
                    category: &str,
                    severity: GrammarSeverity,
                    message: String| {
        issues.push(GrammarIssue {
            span,
            token: token.to_string(),
            suggestion,
            category: category.to_string(),
            severity,
            source: "akshar_orthotactics".to_string(),
            message,
        });
    };

    // Per-token orthotactic checks.
    let mut byte_pos = 0usize;
    for chunk in text.split_inclusive(char::is_whitespace) {
        let raw_tok = chunk.trim_end_matches(char::is_whitespace);
        let tok_base = byte_pos;
        byte_pos += chunk.len();
        if raw_tok.is_empty() {
            continue;
        }
        let (lead, tok) = trim_token_punct(raw_tok);
        if tok.is_empty() {
            continue;
        }
        let span = (tok_base + lead, tok_base + lead + tok.len());
        let chars: Vec<char> = tok.chars().collect();

        // 1. Unresolved replacement / CID / PUA code points.
        if chars.iter().any(|&c| {
            c == '\u{FFFD}'
                || c == '\u{0000}'
                || ('\u{E000}'..='\u{F8FF}').contains(&c)
                || ('\u{F0000}'..='\u{FFFFD}').contains(&c)
        }) {
            push(
                span,
                tok,
                None,
                "UnresolvedGlyph",
                GrammarSeverity::Error,
                "Contains unresolved CID, replacement (U+FFFD), or Private Use Area codepoint.".to_string(),
            );
            continue;
        }

        let dev_count = chars.iter().filter(|&&c| is_dev_char(c)).count();
        if dev_count == 0 {
            continue;
        }

        // 2. Very long single Devanagari token (> 60 chars) strongly indicates fused word spaces.
        if chars.len() > 60 && dev_count * 2 >= chars.len() {
            push(
                span,
                tok,
                None,
                "FusedToken",
                GrammarSeverity::Error,
                format!(
                    "Token has {} characters with no spaces (likely fused words).",
                    chars.len()
                ),
            );
        }

        // 3. Orphaned leading matra, halant, bindu, or nukta.
        if is_dev_dependent_sign(chars[0]) {
            push(
                span,
                tok,
                None,
                "OrphanedMatra",
                GrammarSeverity::Error,
                "Token starts with a dependent Devanagari matra, halant, or sign.".to_string(),
            );
        }

        // 4. Pair/triple orthotactic defects within token.
        let mut i = 0usize;
        let mut flagged_struct = false;
        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied();
            let next2 = chars.get(i + 2).copied();

            // 4a. Decomposed independent vowels (`अाे` -> `ओ`, `अाै` -> `औ`, `अा` -> `आ`, `अो` -> `ओ`, `अौ` -> `औ`, `एे` -> `ऐ`)
            if c == 'अ' && next == Some('ा') && next2 == Some('े') {
                push(
                    span,
                    tok,
                    Some(tok.replace("अाे", "ओ")),
                    "DecomposedVowel",
                    GrammarSeverity::Error,
                    "Decomposed vowel sequence `अ + ा + े` (should be `ओ`).".to_string(),
                );
                flagged_struct = true;
                i += 3;
                continue;
            }
            if c == 'अ' && next == Some('ा') && next2 == Some('ै') {
                push(
                    span,
                    tok,
                    Some(tok.replace("अाै", "औ")),
                    "DecomposedVowel",
                    GrammarSeverity::Error,
                    "Decomposed vowel sequence `अ + ा + ै` (should be `औ`).".to_string(),
                );
                flagged_struct = true;
                i += 3;
                continue;
            }
            if c == 'अ' && next == Some('ा') {
                push(
                    span,
                    tok,
                    Some(tok.replace("अा", "आ")),
                    "DecomposedVowel",
                    GrammarSeverity::Error,
                    "Decomposed vowel sequence `अ + ा` (should be `आ`).".to_string(),
                );
                flagged_struct = true;
                i += 2;
                continue;
            }
            if c == 'अ' && matches!(next, Some('ो' | 'ौ')) {
                let repl = if next == Some('ो') { "ओ" } else { "औ" };
                push(
                    span,
                    tok,
                    Some(tok.replace(&format!("अ{}", next.unwrap()), repl)),
                    "DecomposedVowel",
                    GrammarSeverity::Error,
                    format!("Decomposed vowel sequence `अ + {}` (should be `{repl}`).", next.unwrap()),
                );
                flagged_struct = true;
                i += 2;
                continue;
            }
            if c == 'ए' && next == Some('े') {
                push(
                    span,
                    tok,
                    Some(tok.replace("एे", "ऐ")),
                    "DecomposedVowel",
                    GrammarSeverity::Error,
                    "Decomposed vowel sequence `ए + े` (should be `ऐ`).".to_string(),
                );
                flagged_struct = true;
                i += 2;
                continue;
            }

            // 4b. Visual pre-base `ि` illegally placed after independent vowel or bindu (`अिधकार`, `संिवधान`)
            if next == Some('\u{093F}') && (is_dev_independent_vowel(c) || is_bindu(c)) {
                push(
                    span,
                    tok,
                    None,
                    "VisualOrderShortI",
                    GrammarSeverity::Error,
                    "Visual-order short-i matra (`ि`) placed after an independent vowel or bindu."
                        .to_string(),
                );
                flagged_struct = true;
                i += 2;
                continue;
            }

            // 4c. Duplicate halant (`््`)
            if c == '\u{094D}' && next == Some('\u{094D}') {
                push(
                    span,
                    tok,
                    None,
                    "DuplicateHalant",
                    GrammarSeverity::Error,
                    "Adjacent duplicate halant (`््`).".to_string(),
                );
                flagged_struct = true;
                i += 2;
                continue;
            }

            // 4d. Broken visual `र्` before matra/bindu (`पनर्े`, `निदर्ेशन`, `कायर्ालय`)
            if c == 'र'
                && next == Some('\u{094D}')
                && next2.is_some_and(|m| is_dev_matra(m) || is_bindu(m))
            {
                push(
                    span,
                    tok,
                    None,
                    "VisualOrderReph",
                    GrammarSeverity::Error,
                    "Broken visual-order `र्` immediately before a vowel matra or bindu."
                        .to_string(),
                );
                flagged_struct = true;
                i += 3;
                continue;
            }

            // 4e. Halant immediately before matra (`्ा`) or stacked matras (`ाी`)
            if c == '\u{094D}' && next.is_some_and(is_dev_matra) {
                push(
                    span,
                    tok,
                    None,
                    "InvalidHalantMatra",
                    GrammarSeverity::Error,
                    "Invalid halant immediately followed by a dependent vowel matra.".to_string(),
                );
                flagged_struct = true;
                i += 2;
                continue;
            }
            if is_dev_matra(c) && next.is_some_and(is_dev_matra) {
                push(
                    span,
                    tok,
                    None,
                    "StackedMatra",
                    GrammarSeverity::Error,
                    "Adjacent stacked Devanagari vowel matras.".to_string(),
                );
                flagged_struct = true;
                i += 2;
                continue;
            }

            i += 1;
        }

        // 5. Suspicious word-final `<top_matra> + र्` (`पनेर्`, `गनेर्`) when token has >= 2
        //    consonants and is not a valid Nepali verb/negative imperative (`बेहोर्`, `निचोर्`, ...).
        if !flagged_struct && chars.len() >= 4 {
            let n = chars.len();
            let ends_reph = chars[n - 2] == 'र' && chars[n - 1] == '\u{094D}';
            let prev_top_matra = is_dev_top_matra(chars[n - 3]);
            let cons_count = chars[..n - 2]
                .iter()
                .filter(|&&c| is_dev_consonant(c))
                .count();
            if ends_reph
                && prev_top_matra
                && cons_count >= 2
                && !VALID_FINAL_MATRA_REPH_VERBS.contains(&tok)
            {
                let sev = if mode == GrammarMode::Strict {
                    GrammarSeverity::Error
                } else {
                    GrammarSeverity::Ambiguous
                };
                push(
                    span,
                    tok,
                    None,
                    "FinalMatraReph",
                    sev,
                    "Word-final `<matra> + र्` may indicate visual-order reph corruption (verify against original PDF)."
                        .to_string(),
                );
            }
        }
    }

    // 6. Line-level mixed Devanagari + ASCII digit scripts (`दफा १ उपदफा 2082`).
    let mut line_offset = 0usize;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let has_dev_digit = trimmed.chars().any(|c| ('०'..='९').contains(&c));
        let has_asc_digit = trimmed.chars().any(|c| c.is_ascii_digit());
        let has_dev_letter = trimmed.chars().any(is_dev_consonant);
        // Only flag when Devanagari prose mixes both digit scripts on the same line
        // (ignore pure English citations like `Writ No. 079-WO-1024`).
        let has_ascii_word = trimmed
            .split_whitespace()
            .any(|w| w.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2);
        if has_dev_letter && has_dev_digit && has_asc_digit && !has_ascii_word {
            let sev = if mode == GrammarMode::Strict {
                GrammarSeverity::Error
            } else {
                GrammarSeverity::Variant
            };
            push(
                (line_offset, line_offset + trimmed.len()),
                trimmed,
                None,
                "MixedDigitScript",
                sev,
                "Line mixes Devanagari (`०-९`) and ASCII (`0-9`) numerals.".to_string(),
            );
        }
        line_offset += line.len();
    }

    let error_count = issues
        .iter()
        .filter(|i| i.severity == GrammarSeverity::Error)
        .count();
    let ambiguous_count = issues
        .iter()
        .filter(|i| i.severity == GrammarSeverity::Ambiguous)
        .count();
    let variant_count = issues
        .iter()
        .filter(|i| i.severity == GrammarSeverity::Variant)
        .count();
    let issue_count = issues.len();

    GrammarReport {
        mode,
        issue_count,
        error_count,
        ambiguous_count,
        variant_count,
        clean: issue_count == 0,
        issues,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_legal_nepali_has_zero_false_positives() {
        let clean = [
            "उत्प्रेषणयुक्त परमादेश",
            "किंकर्तव्यविमूढ",
            "शर्तहरू र शर्तहरु",
            "नेपाल राष्ट्र बैंक Core Capital / Tier-1 CAR: 8.50% निर्देशन",
            "नेपाल बनेको हुनेछन् असुल गरिनेछ",
            "दफा नं. ५ उपदफा (१) अनुसार २०८२ सालमा निर्णय भएको छ।",
            "संघीय संसद र नेपाली कांग्रेसको बैठक ठीक समयमा बस्यो।",
            "रू. १,२५,०००/–",
            "बेहोर् निचोर् चिथोर् नहेर् नफेर्",
            "गर्‍यो लगाई दुई दुःख संसार",
            "नेपाल सर्वोच्च अदालत Writ No. 079-WO-1024 उत्प्रेषणयुक्त परमादेश",
        ];
        for sample in clean {
            let rep = check_nepali_grammar(sample, GrammarMode::Editorial);
            assert!(
                rep.clean,
                "unexpected grammar flag on clean legal sample {sample:?}: {rep:?}"
            );
        }
    }

    #[test]
    fn catches_impossible_and_visual_order_corruptions() {
        let errors = [
            ("अाज", "DecomposedVowel"),
            ("अाेखती", "DecomposedVowel"),
            ("एेतिहासिक", "DecomposedVowel"),
            ("अिधकार", "VisualOrderShortI"),
            ("संिवधान", "VisualOrderShortI"),
            ("पनर्े", "VisualOrderReph"),
            ("निदर्ेशन", "VisualOrderReph"),
            ("कायर्ालय", "VisualOrderReph"),
            ("भक्त््तपुर", "DuplicateHalant"),
            ("न्ापाल", "InvalidHalantMatra"),
            ("नेपाी", "StackedMatra"),
            ("ानेपाल", "OrphanedMatra"),
            ("नेपा\u{FFFD} सरकार", "UnresolvedGlyph"),
            ("नेपा\u{E03F} सरकार", "UnresolvedGlyph"),
        ];
        for (sample, expected_cat) in errors {
            let rep = check_nepali_grammar(sample, GrammarMode::Editorial);
            assert_eq!(rep.error_count, 1, "expected Error on {sample:?}, got {rep:?}");
            assert_eq!(rep.issues[0].category, expected_cat, "sample={sample:?}");
            let (s, e) = rep.issues[0].span;
            assert!(sample.is_char_boundary(s) && sample.is_char_boundary(e));
        }

        // Fused long token (> 60 chars)
        let fused = "उत्प्रेषणयुक्तपरमादेश".repeat(4);
        let fused_rep = check_nepali_grammar(&fused, GrammarMode::Editorial);
        assert!(fused_rep.issues.iter().any(|i| i.category == "FusedToken"));

        // Suspicious word-final `<top_matra> + र्` is Ambiguous in Editorial, Error in Strict
        let ed = check_nepali_grammar("पनेर्", GrammarMode::Editorial);
        assert_eq!(ed.ambiguous_count, 1);
        let st = check_nepali_grammar("पनेर्", GrammarMode::Strict);
        assert_eq!(st.error_count, 1);

        // Mixed digits on Devanagari prose line is Variant in Editorial, Error in Strict
        let dig_ed = check_nepali_grammar("दफा १ उपदफा 2082", GrammarMode::Editorial);
        assert_eq!(dig_ed.variant_count, 1);
        let dig_st = check_nepali_grammar("दफा १ उपदफा 2082", GrammarMode::Strict);
        assert_eq!(dig_st.error_count, 1);

        // Off mode returns empty report
        assert!(check_nepali_grammar("अाज अिधकार", GrammarMode::Off).clean);
    }
}
