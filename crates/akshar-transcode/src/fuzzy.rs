//! Pure-Rust, zero-I/O, `wasm32`-compatible Nepali fuzzy search engine supporting:
//! - Direct Devanagari queries (tolerant of `ब↔व`, `श/ष↔स`, `ि↔ी`, `ु↔ू`, `ङ/ञ/ण↔न`, `ँ↔ं`, `०-९↔0-9`)
//! - Strict OR casual Romanized Nepali queries (`samjhauta`, `karyalaya`, `nepal`, `sarkar`, `bikri`, `prashasan`, `samman`)
//! - Inline English/Latin queries (`Apartment`, `Rajpatra`, `Writ No.`)
//! - Bounded Levenshtein typo tolerance (`samjuta` -> `सम्झौता`, `aprtment` -> `अपार्टमेन्ट`)

use crate::romanized_to_devanagari;

/// Match quality tier returned by `fuzzy_match_block`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuzzyMatchKind {
    Exact,
    Orthographic,
    RomanizedPhonetic,
    FuzzyEdit,
}

impl FuzzyMatchKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Exact => "Exact",
            Self::Orthographic => "Nepali",
            Self::RomanizedPhonetic => "Romanized",
            Self::FuzzyEdit => "Fuzzy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FuzzyMatch {
    pub score: f32,
    pub kind: FuzzyMatchKind,
}

/// Fold Devanagari orthographic variants & numerals so `बिक्री`/`विक्रि`, `शर्त`/`सर्त`,
/// `२०८१`/`2081`, and case variants compare identically.
pub fn nepali_orthographic_fold(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '०'..='९' => out.push(char::from(b'0' + (c as u32 - '०' as u32) as u8)),
            'A'..='Z' => out.push(c.to_ascii_lowercase()),
            'व' => out.push('ब'),
            'श' | 'ष' => out.push('स'),
            'ी' => out.push('ि'),
            'ू' => out.push('ु'),
            'ई' => out.push('इ'),
            'ऊ' => out.push('उ'),
            'ऐ' => out.push('ए'),
            'औ' => out.push('ओ'),
            'ै' => out.push('े'),
            'ौ' => out.push('ो'),
            'ङ' | 'ञ' | 'ण' => out.push('न'),
            'ँ' => out.push('ं'),
            other => out.push(other),
        }
    }
    out
}

/// Project BOTH Devanagari and Romanized Nepali / English text into a shared phonetic ASCII
/// consonant+digit skeleton (vowel-stripped, aspirate-folded, geminate-collapsed) so casual
/// Romanized spellings (`samjhauta`, `karyalaya`, `nepal`, `bikri`, `samman`) match
/// Devanagari (`सम्झौता`, `कार्यालय`, `नेपाल`, `विक्रि`, `सम्मान`) cleanly.
pub fn phonetic_skeleton(input: &str) -> String {
    let mut words_out = Vec::new();
    for raw_tok in input.split(|c: char| !c.is_alphanumeric() && !('\u{0900}'..='\u{097F}').contains(&c)) {
        if raw_tok.is_empty() {
            continue;
        }
        let sk = token_phonetic_skeleton(raw_tok);
        if !sk.is_empty() {
            words_out.push(sk);
        }
    }
    words_out.join(" ")
}

fn token_phonetic_skeleton(tok: &str) -> String {
    let chars: Vec<char> = tok.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut raw = String::with_capacity(len);

    while i < len {
        let ch = chars[i];

        // Devanagari numerals -> ASCII digits
        if ('०'..='९').contains(&ch) {
            raw.push(char::from(b'0' + (ch as u32 - '०' as u32) as u8));
            i += 1;
            continue;
        }
        if ch.is_ascii_digit() {
            raw.push(ch);
            i += 1;
            continue;
        }

        // Devanagari consonants & signs -> canonical phonetic ASCII
        if ('\u{0900}'..='\u{097F}').contains(&ch) {
            // Check special conjuncts first
            if ch == 'क' && i + 2 < len && chars[i + 1] == '\u{094D}' && chars[i + 2] == 'ष' {
                raw.push_str("ks");
                i += 3;
                continue;
            }
            if ch == 'ज' && i + 2 < len && chars[i + 1] == '\u{094D}' && chars[i + 2] == 'ञ' {
                raw.push_str("gn");
                i += 3;
                continue;
            }
            match ch {
                'क' | 'ख' => raw.push('k'),
                'ग' | 'घ' => raw.push('g'),
                'ङ' | 'ञ' | 'ण' | 'न' | 'ं' | 'ँ' => raw.push('n'),
                'च' | 'छ' => raw.push('c'),
                'ज' | 'झ' => raw.push('j'),
                'ट' | 'ठ' | 'त' | 'थ' => raw.push('t'),
                'ड' | 'ढ' | 'द' | 'ध' => raw.push('d'),
                'प' | 'फ' => raw.push('p'),
                'ब' | 'भ' | 'व' => raw.push('b'),
                'म' => raw.push('m'),
                'य' => raw.push('y'),
                'र' | 'ऋ' | 'ृ' => raw.push('r'),
                'ल' => raw.push('l'),
                'श' | 'ष' | 'स' => raw.push('s'),
                'ह' | 'ः' => raw.push('h'),
                // Skip Devanagari vowels & halant
                _ => {}
            }
            i += 1;
            continue;
        }

        // Latin / Romanized Nepali digraphs & consonants
        if ch.is_ascii_alphabetic() {
            let l0 = ch.to_ascii_lowercase();
            let l1 = chars.get(i + 1).map(|c| c.to_ascii_lowercase());
            let l2 = chars.get(i + 2).map(|c| c.to_ascii_lowercase());

            if l0 == 'k' && l1 == Some('s') && l2 == Some('h') {
                raw.push_str("ks");
                i += 3;
                continue;
            }
            if l0 == 'c' && l1 == Some('h') && l2 == Some('h') {
                raw.push('c');
                i += 3;
                continue;
            }
            if let Some(c1) = l1 {
                let consumed = match (l0, c1) {
                    ('g', 'y') => {
                        raw.push_str("gn");
                        2
                    }
                    ('c', 'h') => {
                        raw.push('c');
                        2
                    }
                    ('k', 'h') => {
                        raw.push('k');
                        2
                    }
                    ('g', 'h') => {
                        raw.push('g');
                        2
                    }
                    ('j', 'h') | ('z', 'h') => {
                        raw.push('j');
                        2
                    }
                    ('t', 'h') => {
                        raw.push('t');
                        2
                    }
                    ('d', 'h') => {
                        raw.push('d');
                        2
                    }
                    ('p', 'h') => {
                        raw.push('p');
                        2
                    }
                    ('b', 'h') => {
                        raw.push('b');
                        2
                    }
                    ('s', 'h') => {
                        raw.push('s');
                        2
                    }
                    ('n', 'g') => {
                        raw.push('n');
                        2
                    }
                    _ => 0,
                };
                if consumed > 0 {
                    i += consumed;
                    continue;
                }
            }

            match l0 {
                'a' | 'e' | 'i' | 'o' | 'u' => {} // skip vowels
                'v' | 'w' => raw.push('b'),
                'f' => raw.push('p'),
                'z' => raw.push('j'),
                'q' => raw.push('k'),
                'x' => raw.push_str("ks"),
                other => raw.push(other),
            }
            i += 1;
            continue;
        }

        i += 1;
    }

    // Collapse adjacent duplicate consonants (`samman` & `saman` -> `smn`), keeping digits intact
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev: Option<char> = None;
    for ch in raw.chars() {
        if !ch.is_ascii_digit() && prev == Some(ch) {
            continue;
        }
        collapsed.push(ch);
        prev = Some(ch);
    }
    collapsed
}

fn bounded_levenshtein(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    if av.len().abs_diff(bv.len()) > max_dist {
        return None;
    }
    let mut prev: Vec<usize> = (0..=bv.len()).collect();
    let mut curr = vec![0usize; bv.len() + 1];
    for (i, &ac) in av.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &bc) in bv.iter().enumerate() {
            let cost = usize::from(ac != bc);
            let v = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            curr[j + 1] = v;
            row_min = row_min.min(v);
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let d = prev[bv.len()];
    (d <= max_dist).then_some(d)
}

/// Score a multi-word Devanagari, Romanized Nepali, or English query against a block's text.
/// Returns `None` if any query token fails to match, or `Some(FuzzyMatch)` with relevance `0.0..=1.0`.
pub fn fuzzy_match_block(query: &str, text: &str) -> Option<FuzzyMatch> {
    let q_trim = query.trim();
    if q_trim.is_empty() || text.trim().is_empty() {
        return None;
    }

    let text_lower = text.to_lowercase();
    let text_folded = nepali_orthographic_fold(text);
    let text_skel = phonetic_skeleton(text);
    let text_folded_words: Vec<&str> = text_folded.split_whitespace().collect();
    let text_skel_words: Vec<&str> = text_skel.split_whitespace().collect();

    // Fast path: full-query exact substring match
    if text_lower.contains(&q_trim.to_lowercase()) {
        return Some(FuzzyMatch {
            score: 1.0,
            kind: FuzzyMatchKind::Exact,
        });
    }

    let query_tokens: Vec<&str> = q_trim.split_whitespace().collect();
    let mut total_score = 0.0f32;
    let mut worst_kind = FuzzyMatchKind::Exact;

    for qtok in &query_tokens {
        let q_low = qtok.to_lowercase();
        let q_fold = nepali_orthographic_fold(qtok);
        let q_has_ascii_alpha = qtok.chars().any(|c| c.is_ascii_alphabetic());

        // 1. Exact token substring
        if text_lower.contains(&q_low) {
            total_score += 1.0;
            continue;
        }

        // 2. Nepali orthographic fold substring (`बिक्री` <-> `विक्रि`, `२०८१` <-> `2081`)
        if !q_fold.is_empty() && text_folded.contains(&q_fold) {
            total_score += 0.94;
            worst_kind = worse_kind(worst_kind, FuzzyMatchKind::Orthographic);
            continue;
        }

        // 3. Romanized -> Devanagari orthographic fold substring (`nepaal` -> `नेपाल`)
        if q_has_ascii_alpha {
            let rom_dev_fold = nepali_orthographic_fold(&romanized_to_devanagari(qtok));
            if rom_dev_fold.chars().count() >= 2 && text_folded.contains(&rom_dev_fold) {
                total_score += 0.92;
                worst_kind = worse_kind(worst_kind, FuzzyMatchKind::RomanizedPhonetic);
                continue;
            }
        }

        // 4. Shared phonetic skeleton substring (`samjhauta` <-> `सम्झौता`, `karyalaya` <-> `कार्यालय`)
        let q_skel = token_phonetic_skeleton(qtok);
        let q_skel_len = q_skel.chars().count();
        if q_skel_len >= 2 {
            // Require word-prefix or exact skeleton word match for 2-char skeletons to prevent noise;
            // allow any substring match for 3+ char skeletons.
            let matched_skel = if q_skel_len == 2 {
                text_skel_words
                    .iter()
                    .any(|w| w.starts_with(&q_skel) || *w == q_skel)
            } else {
                text_skel.contains(&q_skel)
            };
            if matched_skel {
                total_score += 0.85;
                worst_kind = worse_kind(worst_kind, FuzzyMatchKind::RomanizedPhonetic);
                continue;
            }
        }

        // 5. Bounded Levenshtein fuzzy edit distance against folded words & phonetic skeletons
        let q_fold_len = q_fold.chars().count();
        let mut best_fuzzy: Option<f32> = None;

        if q_fold_len >= 4 {
            let max_d = if q_fold_len >= 7 { 2 } else { 1 };
            for w in &text_folded_words {
                if let Some(d) = bounded_levenshtein(&q_fold, w, max_d) {
                    let s = 0.78 - (d as f32 * 0.08);
                    best_fuzzy = Some(best_fuzzy.map_or(s, |prev| prev.max(s)));
                }
            }
        }
        if best_fuzzy.is_none() && q_skel_len >= 3 {
            let max_d = if q_skel_len >= 6 { 2 } else { 1 };
            for w in &text_skel_words {
                // Also allow prefix comparison for compound Nepali words (e.g. `समझौतापत्रमा`)
                let w_chars: Vec<char> = w.chars().collect();
                let candidate: String = if w_chars.len() > q_skel_len + max_d {
                    w_chars[..q_skel_len].iter().collect()
                } else {
                    (*w).to_string()
                };
                if let Some(d) = bounded_levenshtein(&q_skel, &candidate, max_d) {
                    let s = 0.74 - (d as f32 * 0.08);
                    best_fuzzy = Some(best_fuzzy.map_or(s, |prev| prev.max(s)));
                }
            }
        }

        if let Some(fs) = best_fuzzy {
            total_score += fs;
            worst_kind = worse_kind(worst_kind, FuzzyMatchKind::FuzzyEdit);
            continue;
        }

        // Token did not match -> block does not match multi-word query
        return None;
    }

    let avg = total_score / query_tokens.len().max(1) as f32;
    Some(FuzzyMatch {
        score: avg,
        kind: worst_kind,
    })
}

fn worse_kind(a: FuzzyMatchKind, b: FuzzyMatchKind) -> FuzzyMatchKind {
    let rank = |k| match k {
        FuzzyMatchKind::Exact => 0,
        FuzzyMatchKind::Orthographic => 1,
        FuzzyMatchKind::RomanizedPhonetic => 2,
        FuzzyMatchKind::FuzzyEdit => 3,
    };
    if rank(b) > rank(a) { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_casual_romanized_against_devanagari() {
        let clause = "संयुक्त आवास भवन आवास इकाई (अपार्टमेन्ट) खरिद विक्रि गर्ने सम्झौता-पत्र";
        assert!(fuzzy_match_block("samjhauta", clause).is_some());
        assert!(fuzzy_match_block("bikri", clause).is_some());
        assert!(fuzzy_match_block("vikri", clause).is_some());
        assert!(fuzzy_match_block("apartment", clause).is_some());
        assert!(fuzzy_match_block("aprtment", clause).is_some());
        assert!(fuzzy_match_block("samjuta", clause).is_some());
        assert!(fuzzy_match_block("खरिद बिक्री", clause).is_some());
        assert!(fuzzy_match_block("unrelated_xyz", clause).is_none());
    }

    #[test]
    fn matches_names_offices_and_bs_dates() {
        let line = "श्री राम बहादुर थापा (Ram Bahadur Thapa) प्रशासन सम्मान कार्यालय मिति २०८१/०४/१५ सीता देवी शर्मा";
        assert!(fuzzy_match_block("samman", line).is_some());
        assert!(fuzzy_match_block("saman prashasan", line).is_some());
        assert!(fuzzy_match_block("ram bahadur thapa", line).is_some());
        assert!(fuzzy_match_block("karyalaya", line).is_some());
        assert!(fuzzy_match_block("kaaryaalaya", line).is_some());
        assert!(fuzzy_match_block("sita debi sharma", line).is_some());
        assert!(fuzzy_match_block("2081", line).is_some());
        assert!(fuzzy_match_block("२०८१", line).is_some());
    }
}
