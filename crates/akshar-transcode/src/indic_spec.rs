//! Normative **Unicode** (UAX #15, UAX #44) and **OpenType / TrueType**
//! (`cmap` Symbol `3/0`, `dev2`, `bng2`, `tml2`, `tel2`, `knd2`, `mlm2`)
//! invariants, types, and validators.
//!
//! Pure-Rust, zero-unsafe, zero-allocation fast-paths for both native and `wasm32`.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use crate::normalize_pua_cow;

/// Indic script family identifier shared across `indic_spec` validators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndicScript {
    Devanagari,
    Bengali,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
}

impl IndicScript {
    /// Classify a Unicode scalar into its [`IndicScript`] block, if any.
    #[inline]
    pub const fn from_char(ch: char) -> Option<Self> {
        match ch {
            '\u{0900}'..='\u{097F}' => Some(Self::Devanagari),
            '\u{0980}'..='\u{09FF}' => Some(Self::Bengali),
            '\u{0B80}'..='\u{0BFF}' => Some(Self::Tamil),
            '\u{0C00}'..='\u{0C7F}' => Some(Self::Telugu),
            '\u{0C80}'..='\u{0CFF}' => Some(Self::Kannada),
            '\u{0D00}'..='\u{0D7F}' => Some(Self::Malayalam),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// 1. OpenType `cmap` Symbol Encoding (`Platform ID 3`, `Encoding ID 0`)
// ---------------------------------------------------------------------------

/// Borrowed/owned text guaranteed to contain **zero** Windows Symbol-CMap PUA
/// codepoints (`U+F020..=U+F0FF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PuaNormalized<'a>(Cow<'a, str>);

impl<'a> PuaNormalized<'a> {
    /// Un-lifts `U+F020..=U+F0FF` (Windows-1252 mapping for `U+F080..=U+F09F`,
    /// direct `-0xF000` for Latin-1; SIMD `memchr` fast-path, zero allocation when absent).
    #[inline]
    pub fn from_raw(raw: &'a str) -> Self {
        Self(normalize_pua_cow(raw))
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[inline]
    pub fn is_borrowed(&self) -> bool {
        matches!(self.0, Cow::Borrowed(_))
    }

    #[inline]
    pub fn into_cow(self) -> Cow<'a, str> {
        self.0
    }

    #[inline]
    pub fn into_string(self) -> String {
        self.0.into_owned()
    }
}

impl AsRef<str> for PuaNormalized<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

// ---------------------------------------------------------------------------
// 2. Unicode UAX #15 — Bengali Nukta Composition Exclusions
//    (`U+09DC` ড়, `U+09DD` ঢ়, `U+09DF` য়)
// ---------------------------------------------------------------------------

/// Explicit policy for Bengali nukta letters listed in Unicode UAX #15
/// `CompositionExclusions.txt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NuktaPolicy {
    /// Preserve precomposed `U+09DC` (ড়), `U+09DD` (ঢ়), `U+09DF` (য়) — matches `bijoy-rs`.
    #[default]
    Precomposed,
    /// Use NFC-decomposed `U+09A1/09A2/09AF + U+09BC` — matches Unicode NFC & modern OS IMEs.
    NfcDecomposed,
}

const BENGALI_NUKTA: char = '\u{09BC}';
const BENGALI_NUKTA_UTF8: &[u8] = &[0xE0, 0xA6, 0xBC];

/// Fast byte scan for any convertible 6-byte `{09A1|09A2|09AF} + 09BC` sequence.
fn has_convertible_bengali_nukta(bytes: &[u8]) -> bool {
    let mut i = 0;
    while let Some(off) = memchr::memmem::find(&bytes[i..], BENGALI_NUKTA_UTF8) {
        let nukta_pos = i + off;
        if nukta_pos >= 3
            && bytes[nukta_pos - 3] == 0xE0
            && bytes[nukta_pos - 2] == 0xA6
            && matches!(bytes[nukta_pos - 1], 0xA1 | 0xA2 | 0xAF)
        {
            return true;
        }
        i = nukta_pos + 3;
    }
    false
}

/// Normalize Bengali nukta letters according to `policy`.
///
/// Zero-allocation (`Cow::Borrowed`) when no convertible sequence exists.
pub fn normalize_bengali_nukta(text: &str, policy: NuktaPolicy) -> Cow<'_, str> {
    match policy {
        NuktaPolicy::Precomposed => {
            if !has_convertible_bengali_nukta(text.as_bytes()) {
                return Cow::Borrowed(text);
            }
            let mut out = String::with_capacity(text.len());
            let mut chars = text.chars().peekable();
            while let Some(c) = chars.next() {
                let composed = match (c, chars.peek().copied()) {
                    ('\u{09A1}', Some(BENGALI_NUKTA)) => Some('\u{09DC}'),
                    ('\u{09A2}', Some(BENGALI_NUKTA)) => Some('\u{09DD}'),
                    ('\u{09AF}', Some(BENGALI_NUKTA)) => Some('\u{09DF}'),
                    _ => None,
                };
                if let Some(pre) = composed {
                    chars.next();
                    out.push(pre);
                } else {
                    out.push(c);
                }
            }
            Cow::Owned(out)
        }
        NuktaPolicy::NfcDecomposed => {
            let bytes = text.as_bytes();
            if memchr::memchr(0xA7, bytes).is_none() {
                return Cow::Borrowed(text);
            }
            let mut count = 0usize;
            for c in text.chars() {
                if matches!(c, '\u{09DC}' | '\u{09DD}' | '\u{09DF}') {
                    count += 1;
                }
            }
            if count == 0 {
                return Cow::Borrowed(text);
            }
            let mut out = String::with_capacity(text.len() + count * 3);
            for c in text.chars() {
                match c {
                    '\u{09DC}' => {
                        out.push('\u{09A1}');
                        out.push(BENGALI_NUKTA);
                    }
                    '\u{09DD}' => {
                        out.push('\u{09A2}');
                        out.push(BENGALI_NUKTA);
                    }
                    '\u{09DF}' => {
                        out.push('\u{09AF}');
                        out.push(BENGALI_NUKTA);
                    }
                    _ => out.push(c),
                }
            }
            Cow::Owned(out)
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Unicode UAX #15 — Malayalam Atomic Chillus vs. Legacy Virama + ZWJ
//    (Unicode 5.1: `U+0D7A..=U+0D7F`, Unicode 9.0: `U+0D54..=U+0D56`)
// ---------------------------------------------------------------------------

/// Explicit policy for Malayalam chillu letters.
///
/// Pre-5.1 `<Consonant, U+0D4D, U+200D>` sequences are **not** canonically
/// equivalent to atomic chillu codepoints (`U+0D7A..=U+0D7F`, `U+0D54..=U+0D56`)
/// under NFC/NFD due to Unicode stability policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChilluPolicy {
    /// Normalize legacy `<C, 0D4D, ZWJ>` to atomic chillu codepoints — modern Unicode 5.1+/9.0+.
    #[default]
    Atomic,
    /// Expand atomic chillu codepoints to legacy `<C, 0D4D, ZWJ>` sequences.
    ViramaZwj,
}

const MALAYALAM_VIRAMA: char = '\u{0D4D}';
const ZWJ: char = '\u{200D}';
const ML_VIRAMA_ZWJ_UTF8: &[u8] = &[0xE0, 0xB5, 0x8D, 0xE2, 0x80, 0x8D];

#[inline]
fn chillu_from_base(base: char) -> Option<char> {
    match base {
        '\u{0D23}' => Some('\u{0D7A}'), // ണ -> ൺ
        '\u{0D28}' => Some('\u{0D7B}'), // ന -> ൻ
        '\u{0D30}' | '\u{0D31}' => Some('\u{0D7C}'), // ര / റ -> ർ
        '\u{0D32}' => Some('\u{0D7D}'), // ല -> ൽ
        '\u{0D33}' => Some('\u{0D7E}'), // ള -> ൾ
        '\u{0D15}' => Some('\u{0D7F}'), // ക -> ൿ
        '\u{0D2E}' => Some('\u{0D54}'), // മ -> ൔ
        '\u{0D2F}' => Some('\u{0D55}'), // യ -> ൕ
        '\u{0D34}' => Some('\u{0D56}'), // ഴ -> ൖ
        _ => None,
    }
}

#[inline]
fn chillu_to_base(ch: char) -> Option<char> {
    match ch {
        '\u{0D7A}' => Some('\u{0D23}'), // ൺ -> ണ
        '\u{0D7B}' => Some('\u{0D28}'), // ൻ -> ന
        '\u{0D7C}' => Some('\u{0D30}'), // ർ -> ര
        '\u{0D7D}' => Some('\u{0D32}'), // ൽ -> ല
        '\u{0D7E}' => Some('\u{0D33}'), // ൾ -> ള
        '\u{0D7F}' => Some('\u{0D15}'), // ൿ -> ക
        '\u{0D54}' => Some('\u{0D2E}'), // ൔ -> മ
        '\u{0D55}' => Some('\u{0D2F}'), // ൕ -> യ
        '\u{0D56}' => Some('\u{0D34}'), // ൖ -> ഴ
        _ => None,
    }
}

/// Normalize Malayalam chillu letters according to `policy`.
///
/// Zero-allocation (`Cow::Borrowed`) when no convertible sequence exists.
pub fn normalize_malayalam_chillus(text: &str, policy: ChilluPolicy) -> Cow<'_, str> {
    match policy {
        ChilluPolicy::Atomic => {
            if memchr::memmem::find(text.as_bytes(), ML_VIRAMA_ZWJ_UTF8).is_none() {
                return Cow::Borrowed(text);
            }
            let chars: Vec<char> = text.chars().collect();
            let mut changed = false;
            let mut out = String::with_capacity(text.len());
            let mut i = 0usize;
            while i < chars.len() {
                if i + 2 < chars.len()
                    && chars[i + 1] == MALAYALAM_VIRAMA
                    && chars[i + 2] == ZWJ
                    && let Some(atomic) = chillu_from_base(chars[i])
                {
                    out.push(atomic);
                    i += 3;
                    changed = true;
                    continue;
                }
                out.push(chars[i]);
                i += 1;
            }
            if changed {
                Cow::Owned(out)
            } else {
                Cow::Borrowed(text)
            }
        }
        ChilluPolicy::ViramaZwj => {
            if memchr::memchr(0xE0, text.as_bytes()).is_none() {
                return Cow::Borrowed(text);
            }
            let count = text.chars().filter(|&c| chillu_to_base(c).is_some()).count();
            if count == 0 {
                return Cow::Borrowed(text);
            }
            let mut out = String::with_capacity(text.len() + count * 6);
            for ch in text.chars() {
                if let Some(base) = chillu_to_base(ch) {
                    out.push(base);
                    out.push(MALAYALAM_VIRAMA);
                    out.push(ZWJ);
                } else {
                    out.push(ch);
                }
            }
            Cow::Owned(out)
        }
    }
}

// ---------------------------------------------------------------------------
// 4. UAX #44 `Indic_Syllabic_Category` + OpenType Indic-2 Cluster Checks
// ---------------------------------------------------------------------------

/// Simplified UAX #44 `Indic_Syllabic_Category` covering Devanagari, Bengali,
/// Tamil, Telugu, Kannada, and Malayalam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicSyllableClass {
    Consonant,
    Chillu,
    IndependentVowel,
    PreBaseMatra,
    PostBaseMatra,
    SplitLeftMatra,
    SplitRightMatra,
    Halant,
    Nukta,
    BinduVisarga,
    Joiner,
    Other,
}

/// Classify a Unicode scalar into its OpenType Indic shaping category.
#[inline]
pub fn classify_indic_syllable(ch: char) -> IndicSyllableClass {
    match ch {
        // Devanagari consonants + nukta-precomposed consonants + extensions
        '\u{0915}'..='\u{0939}' | '\u{0958}'..='\u{095F}' | '\u{0978}'..='\u{097F}' => {
            IndicSyllableClass::Consonant
        }
        // Bengali/Assamese assigned consonants + ড়/ঢ়/য়/ৎ/ৰ/ৱ (excluding unassigned holes)
        '\u{0995}'..='\u{09A8}'
        | '\u{09AA}'..='\u{09B0}'
        | '\u{09B2}'
        | '\u{09B6}'..='\u{09B9}'
        | '\u{09CE}'
        | '\u{09DC}'
        | '\u{09DD}'
        | '\u{09DF}'
        | '\u{09F0}'
        | '\u{09F1}' => IndicSyllableClass::Consonant,
        // Tamil assigned consonants (note: U+0B83 aytham is `cat=Lo`, NOT combining)
        '\u{0B95}'
        | '\u{0B99}'..='\u{0B9A}'
        | '\u{0B9C}'
        | '\u{0B9E}'..='\u{0B9F}'
        | '\u{0BA3}'..='\u{0BA4}'
        | '\u{0BA8}'..='\u{0BAA}'
        | '\u{0BAE}'..='\u{0BB9}' => IndicSyllableClass::Consonant,
        // Telugu consonants
        '\u{0C15}'..='\u{0C28}' | '\u{0C2A}'..='\u{0C39}' | '\u{0C58}'..='\u{0C5A}' => {
            IndicSyllableClass::Consonant
        }
        // Kannada consonants (incl. obsolete U+0CDE ೞ)
        '\u{0C95}'..='\u{0CA8}'
        | '\u{0CAA}'..='\u{0CB3}'
        | '\u{0CB5}'..='\u{0CB9}'
        | '\u{0CDD}'..='\u{0CDE}' => IndicSyllableClass::Consonant,
        // Malayalam consonants (note: U+0D4E dot reph is `cat=Lo`, handled as Other)
        '\u{0D15}'..='\u{0D3A}' => IndicSyllableClass::Consonant,
        // Malayalam atomic chillus (Unicode 5.1 & 9.0)
        '\u{0D54}'..='\u{0D56}' | '\u{0D7A}'..='\u{0D7F}' => IndicSyllableClass::Chillu,
        // Independent vowels across all 6 Indic scripts
        '\u{0904}'..='\u{0914}'
        | '\u{0960}'..='\u{0961}'
        | '\u{0972}'..='\u{0977}'
        | '\u{0985}'..='\u{098C}'
        | '\u{098F}'..='\u{0990}'
        | '\u{0993}'..='\u{0994}'
        | '\u{09E0}'..='\u{09E1}'
        | '\u{0B85}'..='\u{0B8A}'
        | '\u{0B8E}'..='\u{0B90}'
        | '\u{0B92}'..='\u{0B94}'
        | '\u{0C05}'..='\u{0C0C}'
        | '\u{0C0E}'..='\u{0C10}'
        | '\u{0C12}'..='\u{0C14}'
        | '\u{0C60}'..='\u{0C61}'
        | '\u{0C85}'..='\u{0C8C}'
        | '\u{0C8E}'..='\u{0C90}'
        | '\u{0C92}'..='\u{0C94}'
        | '\u{0CE0}'..='\u{0CE1}'
        | '\u{0D05}'..='\u{0D0C}'
        | '\u{0D0E}'..='\u{0D10}'
        | '\u{0D12}'..='\u{0D14}'
        | '\u{0D5F}'..='\u{0D61}' => IndicSyllableClass::IndependentVowel,
        // Pre-base matras (Devanagari, Bengali, Tamil, Malayalam; Kannada/Telugu have none!)
        '\u{093F}' | '\u{094E}' | '\u{09BF}' | '\u{09C8}' | '\u{0BC8}' | '\u{0D48}' => {
            IndicSyllableClass::PreBaseMatra
        }
        // Left halves of split two-part matras (Bengali `ে`, Tamil `ெ`/`ே`, Malayalam `െ`/`േ`)
        '\u{09C7}' | '\u{0BC6}' | '\u{0BC7}' | '\u{0D46}' | '\u{0D47}' => {
            IndicSyllableClass::SplitLeftMatra
        }
        // Right halves of split two-part matras (Bengali `া`/`ৗ`, Tamil `ா`/`ௗ`, Malayalam `ാ`/`ൗ`)
        '\u{09BE}' | '\u{09D7}' | '\u{0BBE}' | '\u{0BD7}' | '\u{0D3E}' | '\u{0D57}' => {
            IndicSyllableClass::SplitRightMatra
        }
        // Post-base / above / below matras (incl. Kannada U+0CC6 & Telugu U+0C46/0C55/0C56)
        '\u{093A}'..='\u{093B}'
        | '\u{093E}'
        | '\u{0940}'..='\u{094C}'
        | '\u{094F}'
        | '\u{0955}'..='\u{0957}'
        | '\u{0962}'..='\u{0963}'
        | '\u{09C0}'..='\u{09C4}'
        | '\u{09CB}'..='\u{09CC}'
        | '\u{09E2}'..='\u{09E3}'
        | '\u{0BBF}'..='\u{0BC2}'
        | '\u{0BCA}'..='\u{0BCC}'
        | '\u{0C3E}'..='\u{0C44}'
        | '\u{0C46}'..='\u{0C48}'
        | '\u{0C4A}'..='\u{0C4C}'
        | '\u{0C55}'..='\u{0C56}'
        | '\u{0C62}'..='\u{0C63}'
        | '\u{0CBE}'..='\u{0CC4}'
        | '\u{0CC6}'..='\u{0CC8}'
        | '\u{0CCA}'..='\u{0CCC}'
        | '\u{0CD5}'..='\u{0CD6}'
        | '\u{0CE2}'..='\u{0CE3}'
        | '\u{0D3F}'..='\u{0D44}'
        | '\u{0D4A}'..='\u{0D4C}'
        | '\u{0D62}'..='\u{0D63}' => IndicSyllableClass::PostBaseMatra,
        // Virama / Halant / Pulli / Chandrakkala
        '\u{094D}' | '\u{09CD}' | '\u{0BCD}' | '\u{0C4D}' | '\u{0CCD}' | '\u{0D3B}'
        | '\u{0D3C}' | '\u{0D4D}' => IndicSyllableClass::Halant,
        // Nukta
        '\u{093C}' | '\u{09BC}' | '\u{0C3C}' | '\u{0CBC}' => IndicSyllableClass::Nukta,
        // Candrabindu, Anusvara, Visarga (excluding Tamil U+0B83 aytham which is `cat=Lo`)
        '\u{0900}'..='\u{0903}'
        | '\u{0981}'..='\u{0983}'
        | '\u{0B82}'
        | '\u{0C00}'..='\u{0C04}'
        | '\u{0C80}'..='\u{0C83}'
        | '\u{0D00}'..='\u{0D03}' => IndicSyllableClass::BinduVisarga,
        // ZWNJ / ZWJ
        '\u{200C}' | '\u{200D}' => IndicSyllableClass::Joiner,
        _ => IndicSyllableClass::Other,
    }
}

/// Specific OpenType Indic-2 cluster ordering defect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterDefectKind {
    OrphanPreBaseMatra,
    SplitBengaliTwoPartMatra,
    SplitTwoPartMatra,
    DoubleHalantWithoutJoiner,
    HalantAfterBoundaryOrVowel,
}

/// Location and kind of a detected cluster defect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterDefect {
    pub char_index: usize,
    pub kind: ClusterDefectKind,
}

#[inline]
fn split_defect_for_pair(left: char, right: char) -> Option<ClusterDefectKind> {
    match (left, right) {
        ('\u{09C7}', '\u{09BE}' | '\u{09D7}') => Some(ClusterDefectKind::SplitBengaliTwoPartMatra),
        ('\u{0BC6}', '\u{0BBE}' | '\u{0BD7}')
        | ('\u{0BC7}', '\u{0BBE}')
        | ('\u{0D46}', '\u{0D3E}' | '\u{0D57}')
        | ('\u{0D47}', '\u{0D3E}') => Some(ClusterDefectKind::SplitTwoPartMatra),
        _ => None,
    }
}

/// Validate a Unicode Indic string (Devanagari, Bengali, Tamil, Telugu, Kannada, Malayalam)
/// against core OpenType Indic-2 cluster ordering rules.
/// Zero allocation on clean/non-Indic strings (SIMD `memchr` fast-path).
pub fn validate_indic_clusters(text: &str) -> Vec<ClusterDefect> {
    if memchr::memchr(0xE0, text.as_bytes()).is_none() {
        return Vec::new();
    }
    let mut defects = Vec::new();
    let mut prev: Option<(char, IndicSyllableClass)> = None;
    let mut has_base_for_pre_matra = false;
    let mut open_split_left: Option<char> = None;

    let mut chars = text.chars().enumerate().peekable();
    while let Some((idx, ch)) = chars.next() {
        let cls = classify_indic_syllable(ch);
        let next_ch = chars.peek().map(|&(_, c)| c);

        match cls {
            IndicSyllableClass::PreBaseMatra | IndicSyllableClass::SplitLeftMatra => {
                if !has_base_for_pre_matra {
                    defects.push(ClusterDefect {
                        char_index: idx,
                        kind: ClusterDefectKind::OrphanPreBaseMatra,
                    });
                }
                open_split_left = if cls == IndicSyllableClass::SplitLeftMatra {
                    Some(ch)
                } else {
                    None
                };
                has_base_for_pre_matra = false;
            }
            IndicSyllableClass::SplitRightMatra => {
                if let Some(left) = open_split_left
                    && let Some(kind) = split_defect_for_pair(left, ch)
                {
                    defects.push(ClusterDefect {
                        char_index: idx,
                        kind,
                    });
                }
                open_split_left = None;
                has_base_for_pre_matra = false;
            }
            IndicSyllableClass::Halant => {
                if matches!(prev, Some((_, IndicSyllableClass::Halant))) {
                    defects.push(ClusterDefect {
                        char_index: idx,
                        kind: ClusterDefectKind::DoubleHalantWithoutJoiner,
                    });
                } else {
                    let is_bengali_ae_ya_phalaa =
                        matches!(prev, Some(('\u{0985}' | '\u{098F}', _)))
                            && ch == '\u{09CD}'
                            && next_ch == Some('\u{09AF}');
                    if !is_bengali_ae_ya_phalaa
                        && matches!(
                            prev,
                            None | Some((
                                _,
                                IndicSyllableClass::Other | IndicSyllableClass::IndependentVowel
                            ))
                        )
                    {
                        defects.push(ClusterDefect {
                            char_index: idx,
                            kind: ClusterDefectKind::HalantAfterBoundaryOrVowel,
                        });
                    }
                }
                open_split_left = None;
                has_base_for_pre_matra = false;
            }
            IndicSyllableClass::Consonant => {
                has_base_for_pre_matra = true;
                open_split_left = None;
            }
            IndicSyllableClass::Chillu => {
                has_base_for_pre_matra = false;
                open_split_left = None;
            }
            IndicSyllableClass::Nukta => {
                // Nukta preserves base eligibility if immediately following a consonant
                has_base_for_pre_matra = matches!(prev, Some((_, IndicSyllableClass::Consonant)));
                // Also preserve open split-left matra if nukta sits between left and right halves
            }
            IndicSyllableClass::BinduVisarga => {
                has_base_for_pre_matra = false;
                // Preserve `open_split_left` so `কেঁা` / `কেঁৗ` are still caught!
            }
            IndicSyllableClass::IndependentVowel
            | IndicSyllableClass::PostBaseMatra
            | IndicSyllableClass::Joiner
            | IndicSyllableClass::Other => {
                has_base_for_pre_matra = false;
                open_split_left = None;
            }
        }
        prev = Some((ch, cls));
    }

    defects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BanglaCodec, BanglaFont, LegacyText, NepaliCodec, ScriptCodec, should_convert,
    };
    use akshar_types::LegacyFont;
    use proptest::prelude::*;

    fn shift_to_pua(ascii: &str) -> String {
        ascii
            .chars()
            .map(|c| {
                let code = c as u32;
                if (0x20..=0x7E).contains(&code) {
                    char::from_u32(code + 0xF000).unwrap_or(c)
                } else {
                    c
                }
            })
            .collect()
    }

    #[test]
    fn unit_spec_checks() {
        // PUA un-lifting
        let pua = shift_to_pua("g]kfn ;/sf/");
        let norm = PuaNormalized::from_raw(&pua);
        assert_eq!(norm.as_str(), "g]kfn ;/sf/");
        assert!(!norm.is_borrowed());
        assert!(PuaNormalized::from_raw("plain ascii").is_borrowed());

        // UAX #15 nukta exclusions + zero-alloc on non-convertible U+09BC
        let pre = "\u{09DC}\u{09DD}\u{09DF}";
        let dec = "\u{09A1}\u{09BC}\u{09A2}\u{09BC}\u{09AF}\u{09BC}";
        assert_eq!(
            normalize_bengali_nukta(pre, NuktaPolicy::NfcDecomposed).as_ref(),
            dec
        );
        assert_eq!(
            normalize_bengali_nukta(dec, NuktaPolicy::Precomposed).as_ref(),
            pre
        );
        assert!(matches!(
            normalize_bengali_nukta("ফ\u{09BC}ারসি", NuktaPolicy::Precomposed),
            Cow::Borrowed(_)
        ));

        // OpenType cluster validator: valid Bengali /æ/ (অ্যাডভোকেট, এ্যাডভোকেট) & Assamese ৰ/ৱ
        assert!(validate_indic_clusters("नेपाल सरकार আমার সোনার বাংলা").is_empty());
        assert!(validate_indic_clusters("অ্যাডভোকেট এ্যাডভোকেট ৰি ৱে কেঁদে লেখা").is_empty());
        assert_eq!(
            validate_indic_clusters("\u{09C7}\u{09BE}")[0].kind,
            ClusterDefectKind::OrphanPreBaseMatra
        );
        assert_eq!(
            validate_indic_clusters("ক\u{09C7}\u{09BE}")[0].kind,
            ClusterDefectKind::SplitBengaliTwoPartMatra
        );
        // Chandrabindu between `ে` and `া` is also caught
        assert_eq!(
            validate_indic_clusters("ক\u{09C7}\u{0981}\u{09BE}")[0].kind,
            ClusterDefectKind::SplitBengaliTwoPartMatra
        );
        // Pre-base matra after halant is caught
        assert_eq!(
            validate_indic_clusters("ক\u{09CD}\u{09C7}")[0].kind,
            ClusterDefectKind::OrphanPreBaseMatra
        );
        assert_eq!(
            validate_indic_clusters("ক\u{09CD}\u{09CD}ক")[0].kind,
            ClusterDefectKind::DoubleHalantWithoutJoiner
        );
        assert_eq!(
            validate_indic_clusters("अ\u{094D}क")[0].kind,
            ClusterDefectKind::HalantAfterBoundaryOrVowel
        );

        // South Indian Indic-2 checks: valid strings
        assert!(validate_indic_clusters("ಕರ್ನಾಟಕ ಸರ್ಕಾರ தமிழ் മലയാളം తెలుగు").is_empty());
        // Malayalam chillu normalization (Unicode 5.1 & 9.0)
        let atomic = "\u{0D7A}\u{0D7B}\u{0D7C}\u{0D7D}\u{0D7E}\u{0D7F}\u{0D54}\u{0D55}\u{0D56}";
        let legacy_zwj = "\u{0D23}\u{0D4D}\u{200D}\u{0D28}\u{0D4D}\u{200D}\u{0D30}\u{0D4D}\u{200D}\u{0D32}\u{0D4D}\u{200D}\u{0D33}\u{0D4D}\u{200D}\u{0D15}\u{0D4D}\u{200D}\u{0D2E}\u{0D4D}\u{200D}\u{0D2F}\u{0D4D}\u{200D}\u{0D34}\u{0D4D}\u{200D}";
        assert_eq!(
            normalize_malayalam_chillus(legacy_zwj, ChilluPolicy::Atomic).as_ref(),
            atomic
        );
        assert_eq!(
            normalize_malayalam_chillus(atomic, ChilluPolicy::ViramaZwj).as_ref(),
            legacy_zwj
        );
        assert!(matches!(
            normalize_malayalam_chillus("plain ascii", ChilluPolicy::Atomic),
            Cow::Borrowed(_)
        ));
        // Tamil & Malayalam split two-part matra detection
        assert_eq!(
            validate_indic_clusters("\u{0B95}\u{0BC6}\u{0BBE}")[0].kind,
            ClusterDefectKind::SplitTwoPartMatra
        );
        assert_eq!(
            validate_indic_clusters("\u{0D15}\u{0D46}\u{0D3E}")[0].kind,
            ClusterDefectKind::SplitTwoPartMatra
        );
        // Tamil aytham U+0B83 is `Other`, not combining; Kannada U+0CC6 is PostBaseMatra, not PreBaseMatra
        assert_eq!(classify_indic_syllable('\u{0B83}'), IndicSyllableClass::Other);
        assert_eq!(classify_indic_syllable('\u{0CC6}'), IndicSyllableClass::PostBaseMatra);
        assert_eq!(classify_indic_syllable('\u{0D7B}'), IndicSyllableClass::Chillu);
        assert_eq!(IndicScript::from_char('ಕ'), Some(IndicScript::Kannada));
        assert_eq!(IndicScript::from_char('ത'), Some(IndicScript::Malayalam));
        assert_eq!(IndicScript::from_char('த'), Some(IndicScript::Tamil));
        assert_eq!(IndicScript::from_char('త'), Some(IndicScript::Telugu));
    }

    proptest! {
        #[test]
        fn prop_pua_normalized_contains_no_symbol_pua(s in "\\PC{0,100}") {
            let norm = PuaNormalized::from_raw(&s);
            let has_pua = norm
                .as_str()
                .chars()
                .any(|c| ('\u{F020}'..='\u{F0FF}').contains(&c));
            prop_assert!(!has_pua);
        }

        #[test]
        fn prop_pua_shift_invariance_nepali_and_bangla(s in "[g\\]kfn ;/sf/Avgvievj ]{1,40}") {
            let shifted = shift_to_pua(&s);
            let ne_shifted = NepaliCodec.convert(LegacyText::new(&shifted), LegacyFont::Preeti);
            let ne_plain = NepaliCodec.convert(LegacyText::new(&s), LegacyFont::Preeti);
            prop_assert_eq!(ne_shifted.as_str(), ne_plain.as_str());
            prop_assert_eq!(
                NepaliCodec.looks_like_legacy(&shifted),
                NepaliCodec.looks_like_legacy(&s)
            );
            prop_assert_eq!(
                should_convert(&NepaliCodec, &shifted, None),
                should_convert(&NepaliCodec, &s, None)
            );
            let bn_shifted = BanglaCodec.convert(LegacyText::new(&shifted), BanglaFont::Bijoy);
            let bn_plain = BanglaCodec.convert(LegacyText::new(&s), BanglaFont::Bijoy);
            prop_assert_eq!(bn_shifted.as_str(), bn_plain.as_str());
            prop_assert_eq!(
                BanglaCodec.looks_like_legacy(&shifted),
                BanglaCodec.looks_like_legacy(&s)
            );
            prop_assert_eq!(
                should_convert(&BanglaCodec, &shifted, None),
                should_convert(&BanglaCodec, &s, None)
            );
        }

        #[test]
        fn prop_bengali_nukta_policy_bijection(
            s in "[\\u{09DC}\\u{09DD}\\u{09DF}\\u{09BC}কখগডঢয ]{0,60}"
        ) {
            let pre1 = normalize_bengali_nukta(&s, NuktaPolicy::Precomposed);
            let dec = normalize_bengali_nukta(&pre1, NuktaPolicy::NfcDecomposed);
            let has_pre = dec
                .chars()
                .any(|c| matches!(c, '\u{09DC}' | '\u{09DD}' | '\u{09DF}'));
            prop_assert!(!has_pre);
            let pre2 = normalize_bengali_nukta(&dec, NuktaPolicy::Precomposed);
            prop_assert_eq!(pre2.as_ref(), pre1.as_ref());
        }

        #[test]
        fn prop_bangla_codec_output_has_no_decomposed_nukta_after_d_dh_y(
            prefix in "[Avgvi ]{0,8}",
            suffix in "[ evsjv]{0,8}"
        ) {
            let sample = format!("{prefix}o p wek¦we`¨vjq{suffix}");
            let out = BanglaCodec.convert(LegacyText::new(&sample), BanglaFont::Bijoy);
            let has_nukta = out.as_str().contains('\u{09BC}');
            prop_assert!(!has_nukta);
        }

        #[test]
        fn prop_validate_indic_clusters_never_panics(s in "\\PC{0,100}") {
            let _ = validate_indic_clusters(&s);
        }
    }
}
