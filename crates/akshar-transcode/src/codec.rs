//! Zero-cost script codec type classes (`ScriptCodec` + capability sub-traits),
//! sealed script markers, phantom-typed text wrappers (`LegacyText<S>`, `UnicodeText<S>`),
//! and generic `proptest` trait-law verification.
//!
//! Making script and encoding state explicit in the type system prevents:
//! - passing unconverted legacy ASCII bytes to Unicode-only scanners (`scan_issues`),
//! - double-converting already-Unicode text, and
//! - stubbing unsupported capabilities (e.g., IME/grammar/reverse) with panics.

#![forbid(unsafe_code)]

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use akshar_types::{ConfidenceReport, LegacyFont};

use crate::{
    GrammarMode, GrammarReport, KannadaFont, check_nepali_grammar, contains_devanagari,
    convert_bijoy_mixed, convert_bijoy_to_unicode, convert_kannada_mixed,
    convert_kannada_to_unicode, has_bengali_unicode, has_kannada_unicode, lint_unicode_confidence,
    looks_like_bijoy, looks_like_kannada_legacy, looks_like_legacy_preeti,
    romanized_to_devanagari, scan_bijoy_unmapped, scan_kannada_unmapped, transcode,
    transcode_mixed, unicode_to_preeti,
};

mod sealed {
    pub trait Sealed {}
}

/// High-level script mode selector shared across Rust core, Web UI, Python, and Wasm bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptMode {
    #[default]
    Nepali,
    Bangla,
    Kannada,
}

impl ScriptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nepali => "nepali",
            Self::Bangla => "bangla",
            Self::Kannada => "kannada",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nepali => "Nepali (Devanagari / Preeti)",
            Self::Bangla => "Bangla (Bengali / Bijoy)",
            Self::Kannada => "Kannada (Nudi / Baraha)",
        }
    }

    /// Zero-allocation parser accepting canonical names, ISO/BCP-47 tags, and legacy font aliases.
    pub fn from_label(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("nepali")
            || s.eq_ignore_ascii_case("ne")
            || s.eq_ignore_ascii_case("ne-np")
            || s.eq_ignore_ascii_case("ne-in")
            || s.eq_ignore_ascii_case("devanagari")
            || s.eq_ignore_ascii_case("preeti")
        {
            Some(Self::Nepali)
        } else if s.eq_ignore_ascii_case("bangla")
            || s.eq_ignore_ascii_case("bn")
            || s.eq_ignore_ascii_case("bn-bd")
            || s.eq_ignore_ascii_case("bn-in")
            || s.eq_ignore_ascii_case("bengali")
            || s.eq_ignore_ascii_case("bijoy")
            || s.eq_ignore_ascii_case("sutonnymj")
            || s.eq_ignore_ascii_case("sutonnyomj")
        {
            Some(Self::Bangla)
        } else if s.eq_ignore_ascii_case("kannada")
            || s.eq_ignore_ascii_case("kn")
            || s.eq_ignore_ascii_case("kn-in")
            || s.eq_ignore_ascii_case("nudi")
            || s.eq_ignore_ascii_case("baraha")
            || s.eq_ignore_ascii_case("kuvempu")
        {
            Some(Self::Kannada)
        } else {
            None
        }
    }
}

/// Sealed marker trait identifying a target script family at compile time.
pub trait ScriptTag: sealed::Sealed + Copy + Eq + fmt::Debug + 'static {
    const MODE: ScriptMode;
}

/// Compile-time marker for Nepali (Devanagari).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NepaliScript;

impl sealed::Sealed for NepaliScript {}
impl ScriptTag for NepaliScript {
    const MODE: ScriptMode = ScriptMode::Nepali;
}

/// Compile-time marker for Bangla (Bengali).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BanglaScript;

impl sealed::Sealed for BanglaScript {}
impl ScriptTag for BanglaScript {
    const MODE: ScriptMode = ScriptMode::Bangla;
}

/// Compile-time marker for Kannada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KannadaScript;

impl sealed::Sealed for KannadaScript {}
impl ScriptTag for KannadaScript {
    const MODE: ScriptMode = ScriptMode::Kannada;
}

/// Zero-cost borrowed wrapper marking text as unconverted legacy encoding bytes
/// belonging to script `S`.
///
/// Deliberately does **not** implement `Deref<Target = str>` so legacy values cannot
/// implicitly coerce to `&str` and bypass Unicode-only APIs.
#[repr(transparent)]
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
///
/// Deliberately does **not** implement `Deref<Target = str>`, `From<String>`, or `Deserialize`
/// so untrusted raw bytes cannot silently masquerade as decoded Unicode.
#[repr(transparent)]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnicodeText<S: ScriptTag>(String, PhantomData<S>);

impl<S: ScriptTag> UnicodeText<S> {
    /// Crate-internal constructor used by verified decoder implementations.
    #[inline]
    pub(crate) fn from_decoded(text: String) -> Self {
        Self(text, PhantomData)
    }

    /// Explicit escape hatch for callers already holding verified Unicode text in script `S`.
    ///
    /// # Invariants
    /// Caller guarantees `text` is already decoded Unicode (not raw legacy ANSI bytes).
    #[inline]
    pub fn assume_unicode(text: impl Into<String>) -> Self {
        Self(text.into(), PhantomData)
    }

    /// Validated constructor that rejects inputs looking like unconverted legacy text.
    pub fn try_from_str<C: ScriptCodec<Script = S>>(
        codec: &C,
        text: impl Into<String>,
    ) -> Result<Self, String> {
        let s = text.into();
        if !codec.contains_unicode(&s) && codec.looks_like_legacy(&s) {
            return Err(s);
        }
        Ok(Self(s, PhantomData))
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

impl<S: ScriptTag> From<UnicodeText<S>> for String {
    #[inline]
    fn from(value: UnicodeText<S>) -> Self {
        value.0
    }
}

impl<S: ScriptTag> Borrow<str> for UnicodeText<S> {
    #[inline]
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl<S: ScriptTag> Hash for UnicodeText<S> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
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

/// Lightweight summary interface for codec issue reports.
pub trait IssueSummary {
    fn issue_count(&self) -> usize;

    #[inline]
    fn is_clean(&self) -> bool {
        self.issue_count() == 0
    }
}

impl IssueSummary for ConfidenceReport {
    #[inline]
    fn issue_count(&self) -> usize {
        self.issues.len()
    }

    #[inline]
    fn is_clean(&self) -> bool {
        !self.needs_review && self.issues.is_empty()
    }
}

impl IssueSummary for BTreeMap<char, usize> {
    #[inline]
    fn issue_count(&self) -> usize {
        self.len()
    }
}

/// Core type class implemented by every legacy-to-Unicode script codec.
pub trait ScriptCodec {
    /// Target script family marker.
    type Script: ScriptTag;
    /// Legacy font selector for this codec.
    type Font: Copy + Eq + fmt::Debug;
    /// Structural defect / unmapped-byte report returned by [`Self::scan_issues`].
    type IssueReport: IssueSummary;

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
    fn convert(
        &self,
        text: LegacyText<'_, Self::Script>,
        font: Self::Font,
    ) -> UnicodeText<Self::Script>;

    /// Converts mixed legacy + English / already-Unicode text token-by-token.
    fn convert_mixed(&self, text: &str, font: Self::Font) -> UnicodeText<Self::Script>;

    /// Scans **already-decoded** Unicode text for structural defects or leftover legacy bytes.
    ///
    /// Taking `&UnicodeText<Self::Script>` prevents passing raw unconverted input at compile time.
    fn scan_issues(&self, unicode: &UnicodeText<Self::Script>) -> Self::IssueReport;
}

/// Optional capability: reverse Unicode → legacy encoding conversion.
/// Returns `None` when the requested `font` has no supported reverse mapping.
pub trait ReversibleCodec: ScriptCodec {
    fn to_legacy(&self, unicode: &UnicodeText<Self::Script>, font: Self::Font) -> Option<String>;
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

/// Runtime-dispatched helper delegating directly to [`should_convert`] for the given [`ScriptMode`].
#[inline]
pub fn should_convert_as(mode: ScriptMode, text: &str, font_hint: Option<bool>) -> bool {
    match mode {
        ScriptMode::Nepali => should_convert(&NepaliCodec, text, font_hint),
        ScriptMode::Bangla => should_convert(&BanglaCodec, text, font_hint),
        ScriptMode::Kannada => should_convert(&KannadaCodec, text, font_hint),
    }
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
        let raw = text.as_str();
        let decoded = match font {
            f if f.is_legacy_nepali() => transcode(raw, f),
            LegacyFont::Unicode => raw.to_owned(),
            LegacyFont::Latin | LegacyFont::Unknown => transcode(raw, LegacyFont::Preeti),
            _ => transcode(raw, font),
        };
        UnicodeText::from_decoded(decoded)
    }

    #[inline]
    fn convert_mixed(&self, text: &str, font: Self::Font) -> UnicodeText<Self::Script> {
        UnicodeText::from_decoded(transcode_mixed(text, font))
    }

    #[inline]
    fn scan_issues(&self, unicode: &UnicodeText<Self::Script>) -> Self::IssueReport {
        lint_unicode_confidence(unicode.as_str())
    }
}

impl ReversibleCodec for NepaliCodec {
    #[inline]
    fn to_legacy(&self, unicode: &UnicodeText<Self::Script>, font: Self::Font) -> Option<String> {
        match font {
            LegacyFont::Preeti | LegacyFont::Kanchan => Some(unicode_to_preeti(unicode.as_str())),
            LegacyFont::Kantipur
            | LegacyFont::FontasyHimaliTt
            | LegacyFont::Sagarmatha
            | LegacyFont::PcsNepali
            | LegacyFont::Siddhi
            | LegacyFont::Unicode
            | LegacyFont::Latin
            | LegacyFont::Unknown => None,
        }
    }
}

impl PhoneticIme for NepaliCodec {
    #[inline]
    fn romanized_to_unicode(&self, input: &str) -> UnicodeText<Self::Script> {
        UnicodeText::from_decoded(romanized_to_devanagari(input))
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

/// Bangla font selector for [`BanglaCodec`].
///
/// Note: `Bijoy` and `SutonnyMj` are legacy ANSI encodings, whereas `SutonnyOmj`
/// ("OpenType MJ") is a native Unicode Bengali font and passes through untouched.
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
            Self::SutonnyOmj => "SutonnyOMJ (Unicode)",
        }
    }

    /// Zero-allocation parser using a stack buffer to fold ASCII alphanumerics.
    pub fn from_label(raw: &str) -> Option<Self> {
        let mut buf = [0u8; 16];
        let mut len = 0usize;
        for b in raw.bytes() {
            if b.is_ascii_alphanumeric() {
                if len >= buf.len() {
                    return None;
                }
                buf[len] = b.to_ascii_lowercase();
                len += 1;
            }
        }
        match &buf[..len] {
            b"bijoy" => Some(Self::Bijoy),
            b"sutonnymj" => Some(Self::SutonnyMj),
            b"sutonnyomj" => Some(Self::SutonnyOmj),
            _ => None,
        }
    }
}

/// Zero-sized codec instance for Bangla encodings (`Bijoy`, `SutonnyMJ`, `SutonnyOMJ`).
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
        font: Self::Font,
    ) -> UnicodeText<Self::Script> {
        let decoded = match font {
            BanglaFont::Bijoy | BanglaFont::SutonnyMj => convert_bijoy_to_unicode(text.as_str()),
            // SutonnyOMJ is a native Unicode Bengali OpenType font.
            BanglaFont::SutonnyOmj => text.as_str().to_owned(),
        };
        UnicodeText::from_decoded(decoded)
    }

    #[inline]
    fn convert_mixed(&self, text: &str, font: Self::Font) -> UnicodeText<Self::Script> {
        let decoded = match font {
            BanglaFont::Bijoy | BanglaFont::SutonnyMj => convert_bijoy_mixed(text),
            BanglaFont::SutonnyOmj => text.to_owned(),
        };
        UnicodeText::from_decoded(decoded)
    }

    #[inline]
    fn scan_issues(&self, unicode: &UnicodeText<Self::Script>) -> Self::IssueReport {
        scan_bijoy_unmapped(unicode.as_str())
    }
}

/// Zero-sized codec instance for Kannada legacy fonts (`Nudi`, `Baraha`, `Kuvempu`, `Unicode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KannadaCodec;

impl ScriptCodec for KannadaCodec {
    type Script = KannadaScript;
    type Font = KannadaFont;
    type IssueReport = BTreeMap<char, usize>;

    #[inline]
    fn contains_unicode(&self, text: &str) -> bool {
        has_kannada_unicode(text)
    }

    #[inline]
    fn looks_like_legacy(&self, text: &str) -> bool {
        looks_like_kannada_legacy(text)
    }

    #[inline]
    fn convert(
        &self,
        text: LegacyText<'_, Self::Script>,
        font: Self::Font,
    ) -> UnicodeText<Self::Script> {
        UnicodeText::from_decoded(convert_kannada_to_unicode(text.as_str(), font))
    }

    #[inline]
    fn convert_mixed(&self, text: &str, font: Self::Font) -> UnicodeText<Self::Script> {
        UnicodeText::from_decoded(convert_kannada_mixed(text, font))
    }

    #[inline]
    fn scan_issues(&self, unicode: &UnicodeText<Self::Script>) -> Self::IssueReport {
        scan_kannada_unmapped(unicode.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn assert_basic_laws<C: ScriptCodec>(
        codec: &C,
        font: C::Font,
        sample: &str,
        hint: Option<bool>,
    ) {
        // Empty input never converts
        assert!(!should_convert(codec, "", hint));
        // Dispatch coherence
        assert_eq!(
            should_convert(codec, sample, hint),
            should_convert_as(codec.mode(), sample, hint)
        );
        // Hint overrides heuristics on non-empty text
        if !sample.is_empty() {
            if let Some(h) = hint {
                assert_eq!(should_convert(codec, sample, Some(h)), h);
            } else if codec.contains_unicode(sample) || !codec.looks_like_legacy(sample) {
                assert!(!should_convert(codec, sample, None));
            }
        }
        let legacy = LegacyText::<C::Script>::new(sample);
        let decoded = codec.convert(legacy, font);
        assert_eq!(decoded.to_string(), decoded.as_str());
        assert_eq!(decoded.as_ref(), decoded.as_str());
        let _ = codec.scan_issues(&decoded).issue_count();
        let mixed = codec.convert_mixed(sample, font);
        let _ = codec.scan_issues(&mixed).is_clean();
    }

    #[test]
    fn concrete_codecs_satisfy_typed_api() {
        let nepali_in = LegacyText::<NepaliScript>::new("g]kfn ;/sf/");
        let nepali_out = NepaliCodec.convert(nepali_in, LegacyFont::Preeti);
        assert_eq!(nepali_out.as_str(), "नेपाल सरकार");
        assert!(NepaliCodec.scan_issues(&nepali_out).is_clean());
        assert!(NepaliCodec.to_legacy(&nepali_out, LegacyFont::Preeti).is_some());
        assert!(NepaliCodec.to_legacy(&nepali_out, LegacyFont::Siddhi).is_none());
        let ime = NepaliCodec.romanized_to_unicode("nepaal");
        assert!(ime.as_str().contains("नेपाल"));
        let gr = NepaliCodec.check_grammar(&nepali_out, GrammarMode::Editorial);
        assert!(gr.clean);

        // PUA-shifted Preeti must be detected by looks_like_legacy_preeti / should_convert
        let pua_preeti = "\u{F067}\u{F05D}\u{F06B}\u{F066}\u{F06E} \u{F03B}\u{F02F}\u{F073}\u{F066}\u{F02F}";
        assert!(NepaliCodec.looks_like_legacy(pua_preeti));
        assert!(should_convert(&NepaliCodec, pua_preeti, None));

        // SutonnyOMJ is Unicode OpenType — must NOT run Bijoy conversion on ASCII
        let omj_out = BanglaCodec.convert(LegacyText::new("Act 2026"), BanglaFont::SutonnyOmj);
        assert_eq!(omj_out.as_str(), "Act 2026");

        let bangla_in = LegacyText::<BanglaScript>::new("Avgvi †mvbvi evsjv");
        let bangla_out = BanglaCodec.convert(bangla_in, BanglaFont::Bijoy);
        assert_eq!(bangla_out.as_str(), "আমার সোনার বাংলা");
        assert!(BanglaCodec.scan_issues(&bangla_out).is_clean());
        assert_eq!(BanglaFont::from_label("SutonnyMJ"), Some(BanglaFont::SutonnyMj));
        assert_eq!(BanglaFont::from_label("SutonnyOMJ"), Some(BanglaFont::SutonnyOmj));
        assert_eq!(BanglaFont::from_label("very-long-invalid-font-name"), None);
        assert_eq!(ScriptMode::from_label("bn-BD"), Some(ScriptMode::Bangla));
        assert_eq!(ScriptMode::from_label("ne-NP"), Some(ScriptMode::Nepali));
        assert_eq!(ScriptMode::from_label("kn-IN"), Some(ScriptMode::Kannada));
        // Kannada codec check
        let kn_out = KannadaCodec.convert(LegacyText::new("Ph\u{00F0}"), KannadaFont::Nudi);
        assert_eq!(kn_out.as_str(), "ಕರ್ಮ");
        assert!(KannadaCodec.scan_issues(&kn_out).is_clean());
        assert!(UnicodeText::try_from_str(&KannadaCodec, "Ph\u{00F0}").is_err());
        assert!(UnicodeText::try_from_str(&KannadaCodec, "ಕರ್ಮ").is_ok());
        // try_from_str rejects raw Bijoy bytes
        assert!(UnicodeText::try_from_str(&BanglaCodec, "Avgvi †mvbvi evsjv").is_err());
        assert!(UnicodeText::try_from_str(&BanglaCodec, "আমার বাংলা").is_ok());
    }

    proptest! {
        #[test]
        fn prop_nepali_codec_laws(s in "\\PC{0,100}", hint in any::<Option<bool>>()) {
            assert_basic_laws(&NepaliCodec, LegacyFont::Preeti, &s, hint);
            prop_assert_eq!(NepaliCodec.mode(), ScriptMode::Nepali);
        }

        #[test]
        fn prop_bangla_codec_laws(
            s in "\\PC{0,100}",
            hint in any::<Option<bool>>(),
            font_idx in 0usize..3
        ) {
            let font = [BanglaFont::Bijoy, BanglaFont::SutonnyMj, BanglaFont::SutonnyOmj][font_idx];
            assert_basic_laws(&BanglaCodec, font, &s, hint);
            prop_assert_eq!(BanglaCodec.mode(), ScriptMode::Bangla);
        }

        #[test]
        fn prop_kannada_codec_laws(
            s in "\\PC{0,100}",
            hint in any::<Option<bool>>(),
            font_idx in 0usize..4
        ) {
            let font = [
                KannadaFont::Nudi,
                KannadaFont::Baraha,
                KannadaFont::Kuvempu,
                KannadaFont::Unicode,
            ][font_idx];
            assert_basic_laws(&KannadaCodec, font, &s, hint);
            prop_assert_eq!(KannadaCodec.mode(), ScriptMode::Kannada);
        }

        #[test]
        fn prop_bangla_codec_pure_unicode_idempotent(
            s in "[\\u{0985}-\\u{09B9}\\u{09BE}-\\u{09CC} \\u{0964}—–“”]{0,80}"
        ) {
            let out = BanglaCodec.convert_mixed(&s, BanglaFont::Bijoy);
            prop_assert_eq!(out.as_str(), s.as_str());
            prop_assert!(BanglaCodec.scan_issues(&out).is_clean());
        }

        #[test]
        fn prop_nepali_codec_pure_unicode_idempotent(
            s in "[\\u{0905}-\\u{0939}\\u{093E}-\\u{094D} \\u{0964}]{1,80}"
        ) {
            let out = NepaliCodec.convert_mixed(&s, LegacyFont::Preeti);
            prop_assert_eq!(out.as_str(), s.as_str());
        }

        #[test]
        fn prop_nepali_reversible_roundtrip_simple(
            s in "([क-ह][ािीुूेैोौ]?){1,10}( ([क-ह][ािीुूेैोौ]?){1,10}){0,3}"
        ) {
            let u = UnicodeText::<NepaliScript>::assume_unicode(s);
            let raw = NepaliCodec.to_legacy(&u, LegacyFont::Preeti).expect("Preeti is reversible");
            let back = NepaliCodec.convert(LegacyText::new(&raw), LegacyFont::Preeti);
            prop_assert_eq!(back.as_str(), u.as_str());
        }
    }
}
