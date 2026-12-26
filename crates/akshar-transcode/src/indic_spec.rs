//! Normative **Unicode** (UAX #15, UAX #44) and **OpenType / TrueType**
//! (`cmap` Symbol `3/0`, `dev2`, `bng2`) invariants, types, and validators.
//!
//! Pure-Rust, zero-unsafe, zero-allocation fast-paths for both native and `wasm32`.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use crate::normalize_pua_cow;

// ---------------------------------------------------------------------------
// 1. OpenType `cmap` Symbol Encoding (`Platform ID 3`, `Encoding ID 0`)
// ---------------------------------------------------------------------------

/// Borrowed/owned text guaranteed to contain **zero** Windows Symbol-CMap PUA
/// codepoints (`U+F020..=U+F0FF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PuaNormalized<'a>(Cow<'a, str>);

impl<'a> PuaNormalized<'a> {
    /// Un-lifts `U+F020..=U+F0FF` by subtracting `0xF000` (SIMD `memchr` fast-path;
    /// zero allocation when no PUA byte is present).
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

/// Normalize Bengali nukta letters according to `policy`.
///
/// Zero-allocation (`Cow::Borrowed`) when no convertible sequence exists.
pub fn normalize_bengali_nukta(text: &str, policy: NuktaPolicy) -> Cow<'_, str> {
    match policy {
        NuktaPolicy::Precomposed => {
            if !text.contains(BENGALI_NUKTA) {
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
            let needs_decomp = text
                .chars()
                .any(|c| matches!(c, '\u{09DC}' | '\u{09DD}' | '\u{09DF}'));
            if !needs_decomp {
                return Cow::Borrowed(text);
            }
            let mut out = String::with_capacity(text.len() + 6);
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
// 3. UAX #44 `Indic_Syllabic_Category` + OpenType `dev2`/`bng2` Cluster Checks
// ---------------------------------------------------------------------------

/// Simplified UAX #44 `Indic_Syllabic_Category` covering Devanagari & Bengali.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicSyllableClass {
    Consonant,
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
        // Devanagari consonants + nukta-precomposed consonants
        '\u{0915}'..='\u{0939}' | '\u{0958}'..='\u{095F}' => IndicSyllableClass::Consonant,
        // Bengali consonants + ড়/ঢ়/য়/ৎ
        '\u{0995}'..='\u{09B9}' | '\u{09CE}' | '\u{09DC}' | '\u{09DD}' | '\u{09DF}' => {
            IndicSyllableClass::Consonant
        }
        // Independent vowels (Devanagari & Bengali)
        '\u{0904}'..='\u{0914}' | '\u{0960}'..='\u{0961}' | '\u{0985}'..='\u{0994}' | '\u{09E0}'..='\u{09E1}' => {
            IndicSyllableClass::IndependentVowel
        }
        // Pre-base matras (Devanagari `ि`, Bengali `ি`, `ৈ`)
        '\u{093F}' | '\u{09BF}' | '\u{09C8}' => IndicSyllableClass::PreBaseMatra,
        // Bengali left half of two-part matra (`ে` U+09C7 -> `ো`/`ৌ`)
        '\u{09C7}' => IndicSyllableClass::SplitLeftMatra,
        // Bengali right half of two-part matra (`া` U+09BE, `ৗ` U+09D7)
        '\u{09BE}' | '\u{09D7}' => IndicSyllableClass::SplitRightMatra,
        // Post-base / above / below matras
        '\u{093E}'
        | '\u{0940}'..='\u{094C}'
        | '\u{0962}'..='\u{0963}'
        | '\u{09C0}'..='\u{09C4}'
        | '\u{09CB}'..='\u{09CC}'
        | '\u{09E2}'..='\u{09E3}' => IndicSyllableClass::PostBaseMatra,
        // Virama / Halant
        '\u{094D}' | '\u{09CD}' => IndicSyllableClass::Halant,
        // Nukta
        '\u{093C}' | '\u{09BC}' => IndicSyllableClass::Nukta,
        // Candrabindu, Anusvara, Visarga
        '\u{0901}'..='\u{0903}' | '\u{0981}'..='\u{0983}' => IndicSyllableClass::BinduVisarga,
        // ZWNJ / ZWJ
        '\u{200C}' | '\u{200D}' => IndicSyllableClass::Joiner,
        _ => IndicSyllableClass::Other,
    }
}

/// Specific OpenType `dev2`/`bng2` cluster ordering defect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterDefectKind {
    OrphanPreBaseMatra,
    SplitBengaliTwoPartMatra,
    DoubleHalantWithoutJoiner,
    HalantAfterBoundaryOrVowel,
}

/// Location and kind of a detected cluster defect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterDefect {
    pub char_index: usize,
    pub kind: ClusterDefectKind,
}

/// Validate a Unicode Devanagari/Bengali string against core OpenType `dev2`/`bng2`
/// cluster ordering rules. Zero allocation on clean strings (empty `Vec`).
pub fn validate_indic_clusters(text: &str) -> Vec<ClusterDefect> {
    let mut defects = Vec::new();
    let mut prev: Option<(char, IndicSyllableClass)> = None;

    for (idx, ch) in text.chars().enumerate() {
        let cls = classify_indic_syllable(ch);
        match (prev, ch, cls) {
            // Pre-base matra at start-of-string or immediately after whitespace/Other
            (None, _, IndicSyllableClass::PreBaseMatra | IndicSyllableClass::SplitLeftMatra)
            | (
                Some((_, IndicSyllableClass::Other)),
                _,
                IndicSyllableClass::PreBaseMatra | IndicSyllableClass::SplitLeftMatra,
            ) => defects.push(ClusterDefect {
                char_index: idx,
                kind: ClusterDefectKind::OrphanPreBaseMatra,
            }),
            // Unmerged Bengali two-part matra (`ে` + `া` or `ে` + `ৗ`)
            (Some(('\u{09C7}', _)), '\u{09BE}' | '\u{09D7}', _) => defects.push(ClusterDefect {
                char_index: idx,
                kind: ClusterDefectKind::SplitBengaliTwoPartMatra,
            }),
            // Double halant without ZWJ/ZWNJ
            (Some((_, IndicSyllableClass::Halant)), _, IndicSyllableClass::Halant) => {
                defects.push(ClusterDefect {
                    char_index: idx,
                    kind: ClusterDefectKind::DoubleHalantWithoutJoiner,
                })
            }
            // Halant at BOS or immediately after whitespace / independent vowel
            (None, _, IndicSyllableClass::Halant)
            | (
                Some((_, IndicSyllableClass::Other | IndicSyllableClass::IndependentVowel)),
                _,
                IndicSyllableClass::Halant,
            ) => defects.push(ClusterDefect {
                char_index: idx,
                kind: ClusterDefectKind::HalantAfterBoundaryOrVowel,
            }),
            _ => {}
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

        // UAX #15 nukta exclusions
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

        // OpenType cluster validator
        assert!(validate_indic_clusters("नेपाल सरकार আমার সোনার বাংলা").is_empty());
        assert_eq!(
            validate_indic_clusters("\u{09C7}\u{09BE}")[0].kind,
            ClusterDefectKind::OrphanPreBaseMatra
        );
        assert_eq!(
            validate_indic_clusters("ক\u{09C7}\u{09BE}")[0].kind,
            ClusterDefectKind::SplitBengaliTwoPartMatra
        );
        assert_eq!(
            validate_indic_clusters("ক\u{09CD}\u{09CD}ক")[0].kind,
            ClusterDefectKind::DoubleHalantWithoutJoiner
        );
        assert_eq!(
            validate_indic_clusters("अ\u{094D}क")[0].kind,
            ClusterDefectKind::HalantAfterBoundaryOrVowel
        );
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
        }

        #[test]
        fn prop_bengali_nukta_policy_bijection(
            s in "[\\u{09DC}\\u{09DD}\\u{09DF}কখগডঢয ]{0,60}"
        ) {
            let dec = normalize_bengali_nukta(&s, NuktaPolicy::NfcDecomposed);
            let has_pre = dec
                .chars()
                .any(|c| matches!(c, '\u{09DC}' | '\u{09DD}' | '\u{09DF}'));
            prop_assert!(!has_pre);
            let back = normalize_bengali_nukta(&dec, NuktaPolicy::Precomposed);
            prop_assert_eq!(back.as_ref(), s.as_str());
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
