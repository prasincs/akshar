//! Pure-Rust, zero-I/O, `wasm32`-compatible Nepali fuzzy search engine supporting:
//! - Direct Devanagari queries (tolerant of `ब↔व`, `श/ष↔स`, `ि↔ी`, `ु↔ू`, `ङ/ञ/ण↔न`, `ँ↔ं`, `०-९↔0-9`)
//! - Strict OR casual Romanized Nepali queries (`samjhauta`, `karyalaya`, `nepal`, `sarkar`, `bikri`, `prashasan`, `samman`)
//! - Inline English/Latin queries (`Apartment`, `Rajpatra`, `Writ No.`)
//! - Bounded Levenshtein typo tolerance (`samjuta` -> `सम्झौता`, `aprtment` -> `अपार्टमेन्ट`)

use crate::romanized_to_devanagari;

/// Match quality tier returned by `fuzzy_match_block` and `CompiledFuzzyQuery::match_block`.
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

/// Precompiled fuzzy query hoisting lowercasing, orthographic folding, Romanized-to-Devanagari
/// transliteration, and phonetic skeletonization once per search across all candidate blocks.
#[derive(Debug, Clone)]
pub struct CompiledFuzzyQuery {
    full_lower: String,
    full_lower_kind: LowerNeedleKind,
    tokens: Vec<CompiledQueryToken>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LowerNeedleKind {
    /// Pure ASCII (matched case-insensitively with SIMD `memchr`/`memchr2` and zero allocs).
    Ascii,
    /// Non-ASCII with no cased letters (e.g. pure Devanagari — direct `str::contains`, zero allocs).
    UncasedUnicode,
    /// Contains non-ASCII cased letters (falls back to `text.to_lowercase()`).
    CasedUnicode,
}

#[derive(Debug, Clone)]
struct CompiledQueryToken {
    lower: String,
    lower_kind: LowerNeedleKind,
    folded: String,
    folded_chars: Vec<char>,
    folded_is_ascii: bool,
    folded_has_ascii: bool,
    folded_dev_mask: u128,
    folded_ascii_mask: u128,
    rom_dev_fold: Option<String>,
    skel: String, // guaranteed pure ASCII
    skel_mask: u64,
}

#[inline]
fn dev_char_bit(c: char) -> u128 {
    let cp = c as u32;
    if (0x0900..=0x097F).contains(&cp) {
        1u128 << (cp - 0x0900)
    } else {
        0
    }
}

#[inline]
fn ascii_char_bit(c: char) -> u128 {
    let cp = c as u32;
    if cp < 128 { 1u128 << cp } else { 0 }
}

#[inline]
fn skel_byte_mask(bytes: &[u8]) -> u64 {
    let mut m = 0u64;
    for &b in bytes {
        if b.is_ascii_lowercase() {
            m |= 1u64 << (b - b'a');
        } else if b.is_ascii_digit() {
            m |= 1u64 << (26 + (b - b'0'));
        }
    }
    m
}

fn classify_lower_needle(lower: &str) -> LowerNeedleKind {
    if lower.is_ascii() {
        LowerNeedleKind::Ascii
    } else if !lower.chars().any(|c| c.is_alphabetic() && !('\u{0900}'..='\u{097F}').contains(&c)) {
        LowerNeedleKind::UncasedUnicode
    } else {
        LowerNeedleKind::CasedUnicode
    }
}

/// Zero-allocation ASCII case-insensitive substring check using SIMD `memchr`/`memchr2`.
#[inline]
fn contains_ascii_ci(haystack: &str, lower_needle: &str) -> bool {
    let n = lower_needle.as_bytes();
    let h = haystack.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    let first_lo = n[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let limit = h.len() - n.len() + 1;
    let mut start = 0usize;

    if first_lo != first_hi {
        while start < limit {
            let Some(off) = memchr::memchr2(first_lo, first_hi, &h[start..limit]) else {
                return false;
            };
            let pos = start + off;
            if h[pos..pos + n.len()].eq_ignore_ascii_case(n) {
                return true;
            }
            start = pos + 1;
        }
    } else {
        while start < limit {
            let Some(off) = memchr::memchr(first_lo, &h[start..limit]) else {
                return false;
            };
            let pos = start + off;
            if h[pos..pos + n.len()].eq_ignore_ascii_case(n) {
                return true;
            }
            start = pos + 1;
        }
    }
    false
}

#[inline]
fn contains_lower_needle(haystack: &str, lower_needle: &str, kind: LowerNeedleKind) -> bool {
    match kind {
        LowerNeedleKind::Ascii => contains_ascii_ci(haystack, lower_needle),
        LowerNeedleKind::UncasedUnicode => haystack.contains(lower_needle),
        LowerNeedleKind::CasedUnicode => haystack.to_lowercase().contains(lower_needle),
    }
}

impl CompiledFuzzyQuery {
    /// Compile a user search query once for repeated matching across many blocks.
    /// Returns `None` if `query` is empty or whitespace-only.
    pub fn new(query: &str) -> Option<Self> {
        let q_trim = query.trim();
        if q_trim.is_empty() {
            return None;
        }
        let full_lower = q_trim.to_lowercase();
        let full_lower_kind = classify_lower_needle(&full_lower);

        let tokens = q_trim
            .split_whitespace()
            .map(|qtok| {
                let lower = qtok.to_lowercase();
                let lower_kind = classify_lower_needle(&lower);
                let folded = nepali_orthographic_fold(qtok);
                let folded_chars: Vec<char> = folded.chars().collect();
                let folded_is_ascii = folded.is_ascii();
                let folded_has_ascii = folded.bytes().any(|b| b < 128);
                let mut folded_dev_mask = 0u128;
                let mut folded_ascii_mask = 0u128;
                for &c in &folded_chars {
                    folded_dev_mask |= dev_char_bit(c);
                    folded_ascii_mask |= ascii_char_bit(c);
                }
                let q_has_ascii_alpha = qtok.bytes().any(|b| b.is_ascii_alphabetic());
                let rom_dev_fold = if q_has_ascii_alpha {
                    let f = nepali_orthographic_fold(&romanized_to_devanagari(qtok));
                    if f.chars().count() >= 2 {
                        Some(f)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let skel = token_phonetic_skeleton(qtok);
                let skel_mask = skel_byte_mask(skel.as_bytes());

                CompiledQueryToken {
                    lower,
                    lower_kind,
                    folded,
                    folded_chars,
                    folded_is_ascii,
                    folded_has_ascii,
                    folded_dev_mask,
                    folded_ascii_mask,
                    rom_dev_fold,
                    skel,
                    skel_mask,
                }
            })
            .collect();

        Some(Self {
            full_lower,
            full_lower_kind,
            tokens,
        })
    }

    /// Score this precompiled query against a block's Nepali text and optional English text.
    /// Returns `None` if any query token fails to match, or `Some(FuzzyMatch)` with relevance `0.0..=1.0`.
    pub fn match_block(&self, nepali: &str, english: Option<&str>) -> Option<FuzzyMatch> {
        let en = english.filter(|e| !e.trim().is_empty());
        if nepali.trim().is_empty() && en.is_none() {
            return None;
        }

        // Fast path: full-query exact case-insensitive substring match (zero heap allocations).
        if contains_lower_needle(nepali, &self.full_lower, self.full_lower_kind)
            || en.is_some_and(|e| contains_lower_needle(e, &self.full_lower, self.full_lower_kind))
        {
            return Some(FuzzyMatch {
                score: 1.0,
                kind: FuzzyMatchKind::Exact,
            });
        }

        // Deferred per-block transforms: computed lazily only when exact checks fail.
        let mut nep_folded: Option<String> = None;
        let mut en_folded: Option<String> = None;
        let mut nep_skel: Option<String> = None;
        let mut en_skel: Option<String> = None;

        let mut total_score = 0.0f32;
        let mut worst_kind = FuzzyMatchKind::Exact;

        let single_token = self.tokens.len() == 1;
        for qtok in &self.tokens {
            // 1. Exact token substring (skip when single-token since Step 0 already checked `full_lower`)
            if !single_token
                && (contains_lower_needle(nepali, &qtok.lower, qtok.lower_kind)
                    || en.is_some_and(|e| contains_lower_needle(e, &qtok.lower, qtok.lower_kind)))
            {
                total_score += 1.0;
                continue;
            }

            // Lazily materialize orthographic fold for steps 2 & 3
            let nf = nep_folded.get_or_insert_with(|| nepali_orthographic_fold(nepali));
            let ef = en.map(|e| {
                en_folded
                    .get_or_insert_with(|| nepali_orthographic_fold(e))
                    .as_str()
            });

            // 2. Nepali orthographic fold substring (`बिक्री` <-> `विक्रि`, `२०८१` <-> `2081`)
            if !qtok.folded.is_empty()
                && (nf.contains(&qtok.folded) || ef.is_some_and(|f| f.contains(&qtok.folded)))
            {
                total_score += 0.94;
                worst_kind = worse_kind(worst_kind, FuzzyMatchKind::Orthographic);
                continue;
            }

            // 3. Romanized -> Devanagari orthographic fold substring (`nepaal` -> `नेपाल`)
            if let Some(ref rom_dev_fold) = qtok.rom_dev_fold
                && (nf.contains(rom_dev_fold.as_str())
                    || ef.is_some_and(|f| f.contains(rom_dev_fold.as_str())))
            {
                total_score += 0.92;
                worst_kind = worse_kind(worst_kind, FuzzyMatchKind::RomanizedPhonetic);
                continue;
            }

            // Lazily materialize phonetic skeleton for steps 4 & 5
            let ns = nep_skel.get_or_insert_with(|| phonetic_skeleton(nepali));
            let es = en.map(|e| en_skel.get_or_insert_with(|| phonetic_skeleton(e)).as_str());

            // 4. Shared phonetic skeleton substring (`samjhauta` <-> `सम्झौता`, `karyalaya` <-> `कार्यालय`)
            // `skel` is guaranteed pure ASCII so byte length == char length.
            let q_skel_len = qtok.skel.len();
            if q_skel_len >= 2 {
                // Require word-prefix or exact skeleton word match for 2-char skeletons to prevent noise;
                // allow any substring match for 3+ char skeletons.
                let matched_skel = if q_skel_len == 2 {
                    ns.split_whitespace().any(|w| w.starts_with(&qtok.skel))
                        || es.is_some_and(|s| s.split_whitespace().any(|w| w.starts_with(&qtok.skel)))
                } else {
                    ns.contains(&qtok.skel) || es.is_some_and(|s| s.contains(&qtok.skel))
                };
                if matched_skel {
                    total_score += 0.85;
                    worst_kind = worse_kind(worst_kind, FuzzyMatchKind::RomanizedPhonetic);
                    continue;
                }
            }

            // 5. Bounded Levenshtein fuzzy edit distance against folded words & phonetic skeletons
            let q_fold_len = qtok.folded_chars.len();
            let mut best_fuzzy: Option<f32> = None;

            if q_fold_len >= 4 {
                let max_d = if q_fold_len >= 7 { 2 } else { 1 };
                check_folded_fuzzy(nf, qtok, max_d, &mut best_fuzzy);
                if let Some(f) = ef {
                    check_folded_fuzzy(f, qtok, max_d, &mut best_fuzzy);
                }
            }
            if best_fuzzy.is_none() && q_skel_len >= 3 {
                let max_d = if q_skel_len >= 6 { 2 } else { 1 };
                let q_skel_bytes = qtok.skel.as_bytes();
                check_skel_fuzzy(ns, q_skel_bytes, qtok.skel_mask, max_d, &mut best_fuzzy);
                if let Some(s) = es {
                    check_skel_fuzzy(s, q_skel_bytes, qtok.skel_mask, max_d, &mut best_fuzzy);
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

        let avg = total_score / self.tokens.len().max(1) as f32;
        Some(FuzzyMatch {
            score: avg,
            kind: worst_kind,
        })
    }
}

#[inline]
fn check_folded_fuzzy(
    folded_text: &str,
    qtok: &CompiledQueryToken,
    max_d: usize,
    best_fuzzy: &mut Option<f32>,
) {
    let q_chars = &qtok.folded_chars;
    let q_len = q_chars.len();
    for w in folded_text.split_whitespace() {
        // Sound script-disjoint pruning: if query is pure ASCII, each non-ASCII char in `w`
        // forces at least one edit. If `w` is pure ASCII and query has no ASCII, each char in `w`
        // forces at least one edit.
        if qtok.folded_is_ascii {
            if w.is_ascii() {
                if let Some(d) = bounded_levenshtein_bytes(qtok.folded.as_bytes(), w.as_bytes(), max_d)
                {
                    let s = 0.78 - (d as f32 * 0.08);
                    *best_fuzzy = Some(best_fuzzy.map_or(s, |prev| prev.max(s)));
                }
                continue;
            }
            let non_ascii = w.chars().filter(|c| !c.is_ascii()).take(max_d + 1).count();
            if non_ascii > max_d {
                continue;
            }
        } else if !qtok.folded_has_ascii && w.is_ascii() && w.len() > max_d {
            continue;
        }

        // Quick byte-length upper/lower sanity check (UTF-8 char is 1..=4 bytes).
        if w.len() < q_len.saturating_sub(max_d) || w.len() > (q_len + max_d) * 4 {
            continue;
        }

        if let Some(d) = bounded_levenshtein_chars_str(
            q_chars,
            qtok.folded_dev_mask,
            qtok.folded_ascii_mask,
            w,
            max_d,
        ) {
            let s = 0.78 - (d as f32 * 0.08);
            *best_fuzzy = Some(best_fuzzy.map_or(s, |prev| prev.max(s)));
        }
    }
}

#[inline]
fn check_skel_fuzzy(
    skel_text: &str,
    q_skel_bytes: &[u8],
    q_skel_mask: u64,
    max_d: usize,
    best_fuzzy: &mut Option<f32>,
) {
    let q_len = q_skel_bytes.len();
    for w in skel_text.split_whitespace() {
        let wb = w.as_bytes();
        // Also allow prefix comparison for compound Nepali words (e.g. `समझौतापत्रमा`)
        let candidate = if wb.len() > q_len + max_d {
            &wb[..q_len]
        } else {
            wb
        };
        if q_len.abs_diff(candidate.len()) > max_d {
            continue;
        }
        // Sound character-set bitmask lower bound: every distinct char in `q` missing from `candidate`
        // (or vice versa) requires at least 1 edit.
        let c_mask = skel_byte_mask(candidate);
        let missing_from_c = (q_skel_mask & !c_mask).count_ones() as usize;
        let extra_in_c = (c_mask & !q_skel_mask).count_ones() as usize;
        if missing_from_c > max_d || extra_in_c > max_d {
            continue;
        }
        if let Some(d) = bounded_levenshtein_bytes(q_skel_bytes, candidate, max_d) {
            let s = 0.74 - (d as f32 * 0.08);
            *best_fuzzy = Some(best_fuzzy.map_or(s, |prev| prev.max(s)));
        }
    }
}

/// Fold Devanagari orthographic variants & numerals so `बिक्री`/`विक्रि`, `शर्त`/`सर्त`,
/// `२०८१`/`2081`, and case variants compare identically.
pub fn nepali_orthographic_fold(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copy_start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b < 128 {
            if b.is_ascii_uppercase() {
                if copy_start < i {
                    out.push_str(&input[copy_start..i]);
                }
                out.push((b + 32) as char);
                i += 1;
                copy_start = i;
            } else {
                i += 1;
            }
            continue;
        }
        if b == 0xE0 && i + 2 < bytes.len() {
            let b1 = bytes[i + 1];
            let b2 = bytes[i + 2];
            let repl: Option<&str> = match (b1, b2) {
                (0xA4, 0x81) => Some("ं"),         // ँ -> ं
                (0xA4, 0x88) => Some("इ"),         // ई -> इ
                (0xA4, 0x8A) => Some("उ"),         // ऊ -> उ
                (0xA4, 0x90) => Some("ए"),         // ऐ -> ए
                (0xA4, 0x94) => Some("ओ"),         // औ -> ओ
                (0xA4, 0x99 | 0x9E | 0xA3) => Some("न"), // ङ|ञ|ण -> न
                (0xA4, 0xB5) => Some("ब"),         // व -> ब
                (0xA4, 0xB6 | 0xB7) => Some("स"),  // श|ष -> स
                (0xA5, 0x80) => Some("ि"),         // ी -> ि
                (0xA5, 0x82) => Some("ु"),         // ू -> ु
                (0xA5, 0x88) => Some("े"),         // ै -> े
                (0xA5, 0x8C) => Some("ो"),         // ौ -> ो
                (0xA5, 0xA6..=0xAF) => {
                    if copy_start < i {
                        out.push_str(&input[copy_start..i]);
                    }
                    out.push((b'0' + (b2 - 0xA6)) as char);
                    i += 3;
                    copy_start = i;
                    continue;
                }
                _ => None,
            };
            if let Some(r) = repl {
                if copy_start < i {
                    out.push_str(&input[copy_start..i]);
                }
                out.push_str(r);
                i += 3;
                copy_start = i;
            } else {
                i += 3;
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }

    if copy_start < bytes.len() {
        out.push_str(&input[copy_start..]);
    }
    out
}

/// Project BOTH Devanagari and Romanized Nepali / English text into a shared phonetic ASCII
/// consonant+digit skeleton (vowel-stripped, aspirate-folded, geminate-collapsed) so casual
/// Romanized spellings (`samjhauta`, `karyalaya`, `nepal`, `bikri`, `samman`) match
/// Devanagari (`सम्झौता`, `कार्यालय`, `नेपाल`, `विक्रि`, `सम्मान`) cleanly.
pub fn phonetic_skeleton(input: &str) -> String {
    let mut out = String::with_capacity(input.len() / 2 + 8);
    push_phonetic_skeleton_inner::<true>(input, &mut out);
    out
}

#[inline]
fn push_skel_byte(out: &mut String, prev: &mut u8, need_space: &mut bool, b: u8) {
    if !b.is_ascii_digit() && *prev == b {
        return;
    }
    if *need_space {
        out.push(' ');
        *need_space = false;
    }
    out.push(b as char);
    *prev = b;
}

/// Single-pass streaming phonetic skeletonizer over `input` (zero intermediate allocations,
/// 3-char lookahead + on-the-fly geminate collapsing). When `SPLIT_TOKENS` is `true`,
/// non-alphanumeric / non-Devanagari separators reset geminate tracking and emit spaces.
fn push_phonetic_skeleton_inner<const SPLIT_TOKENS: bool>(input: &str, out: &mut String) {
    let mut chars = input.chars();
    let mut c0 = chars.next();
    let mut c1 = chars.next();
    let mut c2 = chars.next();
    let mut prev = 0u8;
    let mut need_space = false;

    macro_rules! advance {
        (1) => {{
            c0 = c1;
            c1 = c2;
            c2 = chars.next();
        }};
        (2) => {{
            c0 = c2;
            c1 = chars.next();
            c2 = chars.next();
        }};
        (3) => {{
            c0 = chars.next();
            c1 = chars.next();
            c2 = chars.next();
        }};
    }

    while let Some(ch) = c0 {
        // Devanagari numerals -> ASCII digits
        if ('०'..='९').contains(&ch) {
            push_skel_byte(
                out,
                &mut prev,
                &mut need_space,
                b'0' + (ch as u32 - '०' as u32) as u8,
            );
            advance!(1);
            continue;
        }
        if ch.is_ascii_digit() {
            push_skel_byte(out, &mut prev, &mut need_space, ch as u8);
            advance!(1);
            continue;
        }

        // Devanagari consonants & signs -> canonical phonetic ASCII
        if ('\u{0900}'..='\u{097F}').contains(&ch) {
            // Check special conjuncts first
            if ch == 'क' && c1 == Some('\u{094D}') && c2 == Some('ष') {
                push_skel_byte(out, &mut prev, &mut need_space, b'k');
                push_skel_byte(out, &mut prev, &mut need_space, b's');
                advance!(3);
                continue;
            }
            if ch == 'ज' && c1 == Some('\u{094D}') && c2 == Some('ञ') {
                push_skel_byte(out, &mut prev, &mut need_space, b'g');
                push_skel_byte(out, &mut prev, &mut need_space, b'n');
                advance!(3);
                continue;
            }
            let mapped = match ch {
                'क' | 'ख' => Some(b'k'),
                'ग' | 'घ' => Some(b'g'),
                'ङ' | 'ञ' | 'ण' | 'न' | 'ं' | 'ँ' => Some(b'n'),
                'च' | 'छ' => Some(b'c'),
                'ज' | 'झ' => Some(b'j'),
                'ट' | 'ठ' | 'त' | 'थ' => Some(b't'),
                'ड' | 'ढ' | 'द' | 'ध' => Some(b'd'),
                'प' | 'फ' => Some(b'p'),
                'ब' | 'भ' | 'व' => Some(b'b'),
                'म' => Some(b'm'),
                'य' => Some(b'y'),
                'र' | 'ऋ' | 'ृ' => Some(b'r'),
                'ल' => Some(b'l'),
                'श' | 'ष' | 'स' => Some(b's'),
                'ह' | 'ः' => Some(b'h'),
                // Skip Devanagari vowels & halant
                _ => None,
            };
            if let Some(b) = mapped {
                push_skel_byte(out, &mut prev, &mut need_space, b);
            }
            advance!(1);
            continue;
        }

        // Latin / Romanized Nepali digraphs & consonants
        if ch.is_ascii_alphabetic() {
            let l0 = ch.to_ascii_lowercase();
            let l1 = c1.map(|c| c.to_ascii_lowercase());
            let l2 = c2.map(|c| c.to_ascii_lowercase());

            if l0 == 'k' && l1 == Some('s') && l2 == Some('h') {
                push_skel_byte(out, &mut prev, &mut need_space, b'k');
                push_skel_byte(out, &mut prev, &mut need_space, b's');
                advance!(3);
                continue;
            }
            if l0 == 'c' && l1 == Some('h') && l2 == Some('h') {
                push_skel_byte(out, &mut prev, &mut need_space, b'c');
                advance!(3);
                continue;
            }
            if let Some(next_l) = l1 {
                let consumed = match (l0, next_l) {
                    ('g', 'y') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'g');
                        push_skel_byte(out, &mut prev, &mut need_space, b'n');
                        true
                    }
                    ('c', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'c');
                        true
                    }
                    ('k', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'k');
                        true
                    }
                    ('g', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'g');
                        true
                    }
                    ('j', 'h') | ('z', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'j');
                        true
                    }
                    ('t', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b't');
                        true
                    }
                    ('d', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'd');
                        true
                    }
                    ('p', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'p');
                        true
                    }
                    ('b', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'b');
                        true
                    }
                    ('s', 'h') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b's');
                        true
                    }
                    ('n', 'g') => {
                        push_skel_byte(out, &mut prev, &mut need_space, b'n');
                        true
                    }
                    _ => false,
                };
                if consumed {
                    advance!(2);
                    continue;
                }
            }

            match l0 {
                'a' | 'e' | 'i' | 'o' | 'u' => {} // skip vowels
                'v' | 'w' => push_skel_byte(out, &mut prev, &mut need_space, b'b'),
                'f' => push_skel_byte(out, &mut prev, &mut need_space, b'p'),
                'z' => push_skel_byte(out, &mut prev, &mut need_space, b'j'),
                'q' => push_skel_byte(out, &mut prev, &mut need_space, b'k'),
                'x' => {
                    push_skel_byte(out, &mut prev, &mut need_space, b'k');
                    push_skel_byte(out, &mut prev, &mut need_space, b's');
                }
                other => push_skel_byte(out, &mut prev, &mut need_space, other as u8),
            }
            advance!(1);
            continue;
        }

        // Token separator (`!is_alphanumeric() && !Devanagari`): reset geminate tracking and
        // emit a single space before the next emitted token.
        if SPLIT_TOKENS && !ch.is_alphanumeric() {
            prev = 0;
            if !out.is_empty() {
                need_space = true;
            }
        }
        advance!(1);
    }
}

fn token_phonetic_skeleton(tok: &str) -> String {
    let mut out = String::with_capacity(tok.len());
    push_phonetic_skeleton_inner::<false>(tok, &mut out);
    out
}

const STACK_LEV_CAP: usize = 64;

/// Bounded Levenshtein distance over pure-ASCII byte slices using stack-allocated scratch rows
/// (zero heap allocations for all words up to 63 bytes).
#[inline]
fn bounded_levenshtein_bytes(a: &[u8], b: &[u8], max_dist: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > max_dist {
        return None;
    }
    let m = b.len();
    if m < STACK_LEV_CAP {
        let mut prev = [0usize; STACK_LEV_CAP];
        let mut curr = [0usize; STACK_LEV_CAP];
        bounded_levenshtein_slice_with_rows(a, b, max_dist, &mut prev[..=m], &mut curr[..=m])
    } else {
        let mut prev = vec![0usize; m + 1];
        let mut curr = vec![0usize; m + 1];
        bounded_levenshtein_slice_with_rows(a, b, max_dist, &mut prev, &mut curr)
    }
}

/// Bounded Levenshtein distance between pre-decoded query `char`s and a UTF-8 word `&str`,
/// using stack buffers for words up to 63 chars and sound `u128` bitmask lower-bound pruning.
#[inline]
fn bounded_levenshtein_chars_str(
    a: &[char],
    a_dev_mask: u128,
    a_ascii_mask: u128,
    b_str: &str,
    max_dist: usize,
) -> Option<usize> {
    let mut stack_b = ['\0'; STACK_LEV_CAP];
    let mut b_len = 0usize;
    let mut overflow_b: Option<Vec<char>> = None;
    let mut b_dev_mask = 0u128;
    let mut b_ascii_mask = 0u128;

    for ch in b_str.chars() {
        b_dev_mask |= dev_char_bit(ch);
        b_ascii_mask |= ascii_char_bit(ch);
        if let Some(ref mut vec) = overflow_b {
            vec.push(ch);
        } else if b_len < STACK_LEV_CAP {
            stack_b[b_len] = ch;
            b_len += 1;
        } else {
            let mut v = Vec::with_capacity(STACK_LEV_CAP * 2);
            v.extend_from_slice(&stack_b);
            v.push(ch);
            overflow_b = Some(v);
        }
        // Early abort if `b` is already guaranteed too long.
        let cur_len = overflow_b.as_ref().map_or(b_len, Vec::len);
        if cur_len > a.len() + max_dist {
            return None;
        }
    }

    let b: &[char] = match overflow_b.as_deref() {
        Some(slice) => slice,
        None => &stack_b[..b_len],
    };
    if a.len().abs_diff(b.len()) > max_dist {
        return None;
    }

    // Sound character-set lower bound across Devanagari + ASCII codepoints.
    let missing = (a_dev_mask & !b_dev_mask).count_ones() as usize
        + (a_ascii_mask & !b_ascii_mask).count_ones() as usize;
    if missing > max_dist {
        return None;
    }
    let extra = (b_dev_mask & !a_dev_mask).count_ones() as usize
        + (b_ascii_mask & !a_ascii_mask).count_ones() as usize;
    if extra > max_dist {
        return None;
    }

    let m = b.len();
    if m < STACK_LEV_CAP {
        let mut prev = [0usize; STACK_LEV_CAP];
        let mut curr = [0usize; STACK_LEV_CAP];
        bounded_levenshtein_slice_with_rows(a, b, max_dist, &mut prev[..=m], &mut curr[..=m])
    } else {
        let mut prev = vec![0usize; m + 1];
        let mut curr = vec![0usize; m + 1];
        bounded_levenshtein_slice_with_rows(a, b, max_dist, &mut prev, &mut curr)
    }
}

#[inline]
fn bounded_levenshtein_slice_with_rows<'a, T: Eq + Copy>(
    a: &[T],
    b: &[T],
    max_dist: usize,
    mut prev: &'a mut [usize],
    mut curr: &'a mut [usize],
) -> Option<usize> {
    for (j, slot) in prev.iter_mut().enumerate() {
        *slot = j;
    }
    for (i, &ac) in a.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &bc) in b.iter().enumerate() {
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
    let d = prev[b.len()];
    (d <= max_dist).then_some(d)
}

/// Score a multi-word Devanagari, Romanized Nepali, or English query against a block's text.
/// Returns `None` if any query token fails to match, or `Some(FuzzyMatch)` with relevance `0.0..=1.0`.
pub fn fuzzy_match_block(query: &str, text: &str) -> Option<FuzzyMatch> {
    CompiledFuzzyQuery::new(query)?.match_block(text, None)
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

    #[test]
    fn compiled_query_matches_bilingual_blocks_identically() {
        let q = CompiledFuzzyQuery::new("nepal apartment").expect("non-empty query");
        let m = q
            .match_block("नेपाल सरकारको सम्झौता", Some("Apartment Purchase Deed"))
            .expect("should match across nepali + english");
        assert!(m.score >= 0.85);
        assert!(CompiledFuzzyQuery::new("   ").is_none());
    }

    #[test]
    fn fold_and_skeleton_handle_all_variants_and_separators() {
        assert_eq!(
            nepali_orthographic_fold("बिक्री विक्रि शर्त षड्यन्त्र २०८१ ईऊऐऔ ङञण ँ ABC"),
            "बिक्रि बिक्रि सर्त सड्यन्त्र 2081 इउएओ ननन ं abc"
        );
        assert_eq!(phonetic_skeleton("सम्झौता-पत्र २०८१"), "smjt ptr 2081");
        assert_eq!(phonetic_skeleton("samman, kshatriya! gyaan"), "smn kstry gn");
        assert_eq!(phonetic_skeleton("क्षत्रिय ज्ञान"), "kstry gn");
    }
}
