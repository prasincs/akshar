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
        // Independent vowels (Devanagari & assigned Bengali)
        '\u{0904}'..='\u{0914}'
        | '\u{0960}'..='\u{0961}'
        | '\u{0972}'..='\u{0977}'
        | '\u{0985}'..='\u{098C}'
        | '\u{098F}'..='\u{0990}'
        | '\u{0993}'..='\u{0994}'
        | '\u{09E0}'..='\u{09E1}' => IndicSyllableClass::IndependentVowel,
        // Pre-base matras (Devanagari `ि`/`ॎ`, Bengali `ি`/`ৈ`)
        '\u{093F}' | '\u{094E}' | '\u{09BF}' | '\u{09C8}' => IndicSyllableClass::PreBaseMatra,
        // Bengali left half of two-part matra (`ে` U+09C7 -> `ো`/`ৌ`)
        '\u{09C7}' => IndicSyllableClass::SplitLeftMatra,
        // Bengali right half of two-part matra (`া` U+09BE, `ৗ` U+09D7)
        '\u{09BE}' | '\u{09D7}' => IndicSyllableClass::SplitRightMatra,
        // Post-base / above / below matras
        '\u{093A}'..='\u{093B}'
        | '\u{093E}'
        | '\u{0940}'..='\u{094C}'
        | '\u{094F}'
        | '\u{0955}'..='\u{0957}'
        | '\u{0962}'..='\u{0963}'
        | '\u{09C0}'..='\u{09C4}'
        | '\u{09CB}'..='\u{09CC}'
        | '\u{09E2}'..='\u{09E3}' => IndicSyllableClass::PostBaseMatra,
        // Virama / Halant
        '\u{094D}' | '\u{09CD}' => IndicSyllableClass::Halant,
        // Nukta
        '\u{093C}' | '\u{09BC}' => IndicSyllableClass::Nukta,
        // Candrabindu (incl. Devanagari inverted U+0900), Anusvara, Visarga
        '\u{0900}'..='\u{0903}' | '\u{0981}'..='\u{0983}' => IndicSyllableClass::BinduVisarga,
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
/// cluster ordering rules. Zero allocation on clean/non-Indic strings (SIMD `memchr` fast-path).
pub fn validate_indic_clusters(text: &str) -> Vec<ClusterDefect> {
    if memchr::memchr(0xE0, text.as_bytes()).is_none() {
        return Vec::new();
    }
    let mut defects = Vec::new();
    let mut prev: Option<(char, IndicSyllableClass)> = None;
    let mut has_base_for_pre_matra = false;
    let mut open_bengali_e_matra = false;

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
                open_bengali_e_matra = ch == '\u{09C7}';
                has_base_for_pre_matra = false;
            }
            IndicSyllableClass::SplitRightMatra => {
                if open_bengali_e_matra && matches!(ch, '\u{09BE}' | '\u{09D7}') {
                    defects.push(ClusterDefect {
                        char_index: idx,
                        kind: ClusterDefectKind::SplitBengaliTwoPartMatra,
                    });
                }
                open_bengali_e_matra = false;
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
                open_bengali_e_matra = false;
                has_base_for_pre_matra = false;
            }
            IndicSyllableClass::Consonant => {
                has_base_for_pre_matra = true;
                open_bengali_e_matra = false;
            }
            IndicSyllableClass::Nukta => {
                // Nukta preserves base eligibility if immediately following a consonant
                has_base_for_pre_matra = matches!(prev, Some((_, IndicSyllableClass::Consonant)));
                // Also preserve open `ে` if nukta sits between `ে` and `া`/`ৗ`
            }
            IndicSyllableClass::BinduVisarga => {
                has_base_for_pre_matra = false;
                // Preserve `open_bengali_e_matra` so `কেঁা` / `কেঁৗ` are still caught!
            }
            IndicSyllableClass::IndependentVowel
            | IndicSyllableClass::PostBaseMatra
            | IndicSyllableClass::Joiner
            | IndicSyllableClass::Other => {
                has_base_for_pre_matra = false;
                open_bengali_e_matra = false;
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
