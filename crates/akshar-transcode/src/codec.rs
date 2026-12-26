//! Zero-cost script codec type classes (`ScriptCodec` + capability sub-traits),
//! phantom-typed text wrappers (`LegacyText<S>`, `UnicodeText<S>`), and generic
//! `proptest` trait-law verification.
//!
//! Making script and encoding state explicit in the type system prevents:
//! - passing unconverted legacy ASCII bytes to Unicode-only scanners (`scan_issues`),
//! - double-converting already-Unicode text, and
//! - stubbing unsupported capabilities (e.g., IME/grammar/reverse) with panics.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use akshar_types::{ConfidenceReport, LegacyFont};

use crate::{
    GrammarMode, GrammarReport, ScriptMode, check_nepali_grammar, contains_devanagari,
    convert_bijoy_mixed, convert_bijoy_to_unicode, has_bengali_unicode, lint_unicode_confidence,
    looks_like_bijoy, looks_like_legacy_preeti, romanized_to_devanagari, scan_bijoy_unmapped,
    transcode, transcode_mixed, unicode_to_preeti,
};

/// Marker trait identifying a target script family at compile time.
pub trait ScriptTag: Copy + Eq + fmt::Debug + 'static {
    const MODE: ScriptMode;
}

/// Compile-time marker for Nepali (Devanagari).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NepaliScript;

impl ScriptTag for NepaliScript {
    const MODE: ScriptMode = ScriptMode::Nepali;
}

/// Compile-time marker for Bangla (Bengali).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BanglaScript;

impl ScriptTag for BanglaScript {
    const MODE: ScriptMode = ScriptMode::Bangla;
}

/// Zero-cost borrowed wrapper marking text as unconverted legacy encoding bytes
/// belonging to script `S`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyText<'a, S: ScriptTag>(&'a str, PhantomData<S>);

impl<'a, S: ScriptTag> LegacyText<'a, S> {
    #[inline]
    pub const fn new(raw: &'a str) -> Self {
        Self(raw, PhantomData)
    }

    #[inline]
    pub const fn as_str(&self) -> &'a str {
        self.0
    }
}

impl<S: ScriptTag> AsRef<str> for LegacyText<'_, S> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.0
    }
}

impl<S: ScriptTag> fmt::Display for LegacyText<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// Zero-cost owned wrapper marking text as decoded Unicode belonging to script `S`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnicodeText<S: ScriptTag>(String, PhantomData<S>);

impl<S: ScriptTag> UnicodeText<S> {
    #[inline]
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into(), PhantomData)
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[inline]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl<S: ScriptTag> AsRef<str> for UnicodeText<S> {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<S: ScriptTag> fmt::Display for UnicodeText<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Core type class implemented by every legacy-to-Unicode script codec.
pub trait ScriptCodec {
    /// Target script family marker.
    type Script: ScriptTag;
    /// Legacy font selector for this codec.
    type Font: Copy + Eq + fmt::Debug;
    /// Structural defect / unmapped-byte report returned by [`Self::scan_issues`].
    type IssueReport;

    /// Returns the runtime [`ScriptMode`] tag corresponding to [`Self::Script`].
    #[inline]
    fn mode(&self) -> ScriptMode {
        Self::Script::MODE
    }

    /// Returns `true` if `text` already contains Unicode characters in [`Self::Script`].
    fn contains_unicode(&self, text: &str) -> bool;

    /// Returns `true` if `text` exhibits legacy encoding byte markers for this codec.
    fn looks_like_legacy(&self, text: &str) -> bool;

    /// Strictly converts legacy-encoded text into [`UnicodeText<Self::Script>`].
    fn convert(&self, text: LegacyText<'_, Self::Script>, font: Self::Font) -> UnicodeText<Self::Script>;

    /// Converts mixed legacy + English / already-Unicode text token-by-token.
    fn convert_mixed(&self, text: &str, font: Self::Font) -> UnicodeText<Self::Script>;

    /// Scans **already-decoded** Unicode text for structural defects or leftover legacy bytes.
    ///
    /// Taking `&UnicodeText<Self::Script>` prevents passing raw unconverted input at compile time.
    fn scan_issues(&self, unicode: &UnicodeText<Self::Script>) -> Self::IssueReport;
}

/// Optional capability: reverse Unicode → legacy encoding conversion.
pub trait ReversibleCodec: ScriptCodec {
    fn to_legacy(&self, unicode: &UnicodeText<Self::Script>, font: Self::Font) -> String;
}

/// Optional capability: phonetic Romanized keyboard → Unicode IME.
pub trait PhoneticIme: ScriptCodec {
    fn romanized_to_unicode(&self, input: &str) -> UnicodeText<Self::Script>;
}

/// Optional capability: orthotactic / editorial grammar linting on decoded Unicode.
pub trait GrammarLinter: ScriptCodec {
    type Mode: Copy + Eq + fmt::Debug;
    type Report;

    fn check_grammar(&self, unicode: &UnicodeText<Self::Script>, mode: Self::Mode) -> Self::Report;
}

/// Generic conversion decision parameterized by any [`ScriptCodec`].
#[inline]
pub fn should_convert<C: ScriptCodec>(codec: &C, text: &str, font_hint: Option<bool>) -> bool {
    if text.is_empty() {
        return false;
    }
    if let Some(hint) = font_hint {
        return hint;
    }
    !codec.contains_unicode(text) && codec.looks_like_legacy(text)
}

/// Zero-sized codec instance for Nepali legacy TTF fonts (`Preeti`, `Kantipur`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NepaliCodec;

impl ScriptCodec for NepaliCodec {
    type Script = NepaliScript;
    type Font = LegacyFont;
    type IssueReport = ConfidenceReport;

    #[inline]
    fn contains_unicode(&self, text: &str) -> bool {
        contains_devanagari(text)
    }

    #[inline]
    fn looks_like_legacy(&self, text: &str) -> bool {
        looks_like_legacy_preeti(text)
    }

    #[inline]
    fn convert(
        &self,
        text: LegacyText<'_, Self::Script>,
        font: Self::Font,
    ) -> UnicodeText<Self::Script> {
        UnicodeText::new(transcode(text.as_str(), font))
    }

    #[inline]
    fn convert_mixed(&self, text: &str, font: Self::Font) -> UnicodeText<Self::Script> {
        UnicodeText::new(transcode_mixed(text, font))
    }

    #[inline]
    fn scan_issues(&self, unicode: &UnicodeText<Self::Script>) -> Self::IssueReport {
        lint_unicode_confidence(unicode.as_str())
    }
}

impl ReversibleCodec for NepaliCodec {
    #[inline]
    fn to_legacy(&self, unicode: &UnicodeText<Self::Script>, _font: Self::Font) -> String {
        unicode_to_preeti(unicode.as_str())
    }
}

impl PhoneticIme for NepaliCodec {
    #[inline]
    fn romanized_to_unicode(&self, input: &str) -> UnicodeText<Self::Script> {
        UnicodeText::new(romanized_to_devanagari(input))
    }
}

impl GrammarLinter for NepaliCodec {
    type Mode = GrammarMode;
    type Report = GrammarReport;

    #[inline]
    fn check_grammar(&self, unicode: &UnicodeText<Self::Script>, mode: Self::Mode) -> Self::Report {
        check_nepali_grammar(unicode.as_str(), mode)
    }
}

/// Legacy Bangla font selector for [`BanglaCodec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BanglaFont {
    #[default]
    Bijoy,
    SutonnyMj,
    SutonnyOmj,
}

impl BanglaFont {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bijoy => "bijoy",
            Self::SutonnyMj => "sutonnymj",
            Self::SutonnyOmj => "sutonnyomj",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bijoy => "Bijoy",
            Self::SutonnyMj => "SutonnyMJ",
            Self::SutonnyOmj => "SutonnyOMJ",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .as_str()
        {
            "bijoy" => Some(Self::Bijoy),
            "sutonnymj" => Some(Self::SutonnyMj),
            "sutonnyomj" => Some(Self::SutonnyOmj),
            _ => None,
        }
    }
}

/// Zero-sized codec instance for Bangla legacy encodings (`Bijoy`, `SutonnyMJ`, `SutonnyOMJ`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BanglaCodec;

impl ScriptCodec for BanglaCodec {
    type Script = BanglaScript;
    type Font = BanglaFont;
    type IssueReport = BTreeMap<char, usize>;

    #[inline]
    fn contains_unicode(&self, text: &str) -> bool {
        has_bengali_unicode(text)
    }

    #[inline]
    fn looks_like_legacy(&self, text: &str) -> bool {
        looks_like_bijoy(text)
    }

    #[inline]
    fn convert(
        &self,
        text: LegacyText<'_, Self::Script>,
        _font: Self::Font,
    ) -> UnicodeText<Self::Script> {
        UnicodeText::new(convert_bijoy_to_unicode(text.as_str()))
    }

    #[inline]
    fn convert_mixed(&self, text: &str, _font: Self::Font) -> UnicodeText<Self::Script> {
        UnicodeText::new(convert_bijoy_mixed(text))
    }

    #[inline]
    fn scan_issues(&self, unicode: &UnicodeText<Self::Script>) -> Self::IssueReport {
        scan_bijoy_unmapped(unicode.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn assert_basic_laws<C: ScriptCodec>(codec: &C, font: C::Font, sample: &str, hint: Option<bool>) {
        // Empty input never converts
        assert!(!should_convert(codec, "", hint));
        // Explicit hint overrides heuristics on non-empty text
        if !sample.is_empty()
            && let Some(h) = hint
        {
            assert_eq!(should_convert(codec, sample, Some(h)), h);
        }
        let legacy = LegacyText::<C::Script>::new(sample);
        let decoded = codec.convert(legacy, font);
        let _ = codec.scan_issues(&decoded);
        let mixed = codec.convert_mixed(sample, font);
        let _ = codec.scan_issues(&mixed);
    }

    #[test]
    fn concrete_codecs_satisfy_typed_api() {
        let nepali_in = LegacyText::<NepaliScript>::new("g]kfn ;/sf/");
        let nepali_out = NepaliCodec.convert(nepali_in, LegacyFont::Preeti);
        assert_eq!(nepali_out.as_str(), "नेपाल सरकार");
        let _ = NepaliCodec.scan_issues(&nepali_out);
        assert!(!NepaliCodec.to_legacy(&nepali_out, LegacyFont::Preeti).is_empty());
        let ime = NepaliCodec.romanized_to_unicode("nepaal");
        assert!(ime.as_str().contains("नेपाल"));
        let gr = NepaliCodec.check_grammar(&nepali_out, GrammarMode::Editorial);
        assert!(gr.clean);

        let bangla_in = LegacyText::<BanglaScript>::new("Avgvi †mvbvi evsjv");
        let bangla_out = BanglaCodec.convert(bangla_in, BanglaFont::Bijoy);
        assert_eq!(bangla_out.as_str(), "আমার সোনার বাংলা");
        assert!(BanglaCodec.scan_issues(&bangla_out).is_empty());
        assert_eq!(BanglaFont::from_label("SutonnyMJ"), Some(BanglaFont::SutonnyMj));
        assert_eq!(BanglaFont::from_label("SutonnyOMJ"), Some(BanglaFont::SutonnyOmj));
    }

    proptest! {
        #[test]
        fn prop_nepali_codec_laws(s in "\\PC{0,100}", hint in any::<Option<bool>>()) {
            assert_basic_laws(&NepaliCodec, LegacyFont::Preeti, &s, hint);
            prop_assert_eq!(NepaliCodec.mode(), ScriptMode::Nepali);
        }

        #[test]
        fn prop_bangla_codec_laws(s in "\\PC{0,100}", hint in any::<Option<bool>>()) {
            assert_basic_laws(&BanglaCodec, BanglaFont::SutonnyMj, &s, hint);
            prop_assert_eq!(BanglaCodec.mode(), ScriptMode::Bangla);
        }

        #[test]
        fn prop_bangla_codec_pure_unicode_idempotent(
            s in "[\\u{0985}-\\u{09B9}\\u{09BE}-\\u{09CC} \\u{0964}—–“”]{0,80}"
        ) {
            let out = BanglaCodec.convert_mixed(&s, BanglaFont::Bijoy);
            prop_assert_eq!(out.as_str(), s.as_str());
            prop_assert!(BanglaCodec.scan_issues(&out).is_empty());
        }

        #[test]
        fn prop_nepali_codec_pure_unicode_idempotent(
            s in "[\\u{0905}-\\u{0939}\\u{093E}-\\u{094D} \\u{0964}]{0,80}"
        ) {
            let out = NepaliCodec.convert_mixed(&s, LegacyFont::Preeti);
            prop_assert_eq!(out.as_str(), s.as_str());
        }
    }
}
