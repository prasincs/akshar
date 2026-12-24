pub mod image_crop;
pub use image_crop::{AutoCropMode, CropRect, detect_document_crop_rgba};
#[cfg(feature = "image-preprocess")]
pub mod image_preprocess;
#[cfg(feature = "image-preprocess")]
pub use image_preprocess::{
    PreprocessOptions, Quad, detect_document_quad_rgba, detect_text_line_bboxes_rgba,
    estimate_deskew_angle_rgba, rotate_rgba_bilinear, sauvola_binarize_rgba,
    suppress_stamps_rgba, warp_perspective_rgba,
};

use nepdate::NepaliDate;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Full build version string embedded at compile time via `build.rs`
/// (matches `scripts/auto-version.sh` when full git history is present).
pub const BUILD_VERSION: &str = env!("AKSHAR_BUILD_VERSION");
/// Short display version (e.g. `v0.61.0` or `v0.1.0`).
pub const BUILD_SHORT_VERSION: &str = env!("AKSHAR_BUILD_SHORT_VERSION");
/// Git short commit hash (with `-dirty` when built with tracked edits), or `"unknown"`.
pub const BUILD_GIT_SHA: &str = env!("AKSHAR_GIT_SHA");
/// Concise UI/CLI display label combining short version and commit hash (e.g. `v0.61.0 (3a529a6)`).
pub const BUILD_DISPLAY: &str = env!("AKSHAR_BUILD_DISPLAY");
/// Cargo build profile (`debug` or `release`).
pub const BUILD_PROFILE: &str = env!("AKSHAR_BUILD_PROFILE");
/// Compile target triple (e.g. `aarch64-apple-darwin` or `wasm32-unknown-unknown`).
pub const BUILD_TARGET: &str = env!("AKSHAR_BUILD_TARGET");
/// Detailed version string including target triple and profile.
pub const BUILD_LONG_VERSION: &str = env!("AKSHAR_BUILD_LONG_VERSION");

/// GitHub commit URL for a commit SHA when it is a clean hex hash (7–64 hex chars).
pub fn commit_url_for_sha(sha: &str) -> Option<String> {
    if (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("https://github.com/prasincs/akshar/commit/{sha}"))
    } else {
        None
    }
}

/// GitHub commit URL for the embedded build SHA when it is a clean hex commit hash.
pub fn build_commit_url() -> Option<String> {
    commit_url_for_sha(BUILD_GIT_SHA)
}

/// Encoding provenance of a PDF font — whether its glyphs were stored as native Unicode,
/// remapped via a legacy ASCII/non-Unicode Nepali TTF encoding, or plain Latin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum FontEncodingKind {
    /// Legacy ASCII-mapped Nepali TTF (`Preeti`, `Kantipur`, `FONTASY_HIMALI_TT`, `Sagarmatha`, `Kanchan`, `PCS NEPALI`, `Siddhi`).
    LegacyAscii,
    /// Native Unicode Devanagari OpenType font (`Kalimati`, `NotoSansDevanagari`, `Mukta`, `Mangal`, etc.).
    Unicode,
    /// Standard Latin / English font (`Helvetica`, `Times`, `Calibri`, etc.).
    Latin,
    /// Unclassified font.
    Unknown,
}

impl FontEncodingKind {
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::LegacyAscii => "ASCII",
            Self::Unicode => "Unicode",
            Self::Latin => "Latin",
            Self::Unknown => "Unknown",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::LegacyAscii => "Legacy ASCII-mapped Nepali TTF",
            Self::Unicode => "Native Unicode Devanagari",
            Self::Latin => "Latin / English",
            Self::Unknown => "Unclassified encoding",
        }
    }
}

/// Strip a PDF 6-letter subset prefix (e.g. `ABCDEE+Kalimati` -> `Kalimati`) and leading `/`.
pub fn clean_pdf_font_name(raw: &str) -> &str {
    let trimmed = raw.trim().trim_start_matches('/');
    let bytes = trimmed.as_bytes();
    if bytes.len() > 7
        && bytes[6] == b'+'
        && bytes[..6].iter().all(|b| b.is_ascii_uppercase())
    {
        &trimmed[7..]
    } else {
        trimmed
    }
}

/// Supported legacy Nepali TTF encodings and script classifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum LegacyFont {
    Preeti,
    Kantipur,
    FontasyHimaliTt,
    Sagarmatha,
    Kanchan,
    PcsNepali,
    Siddhi,
    Unicode,
    Latin,
    Unknown,
}

impl LegacyFont {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Preeti => "Preeti",
            Self::Kantipur => "Kantipur",
            Self::FontasyHimaliTt => "FONTASY_HIMALI_TT",
            Self::Sagarmatha => "Sagarmatha",
            Self::Kanchan => "Kanchan",
            Self::PcsNepali => "PCS NEPALI",
            Self::Siddhi => "Siddhi",
            Self::Unicode => "Unicode",
            Self::Latin => "Latin",
            Self::Unknown => "Unknown",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        let lower = label.trim().to_ascii_lowercase();
        match lower.as_str() {
            "preeti" => Some(Self::Preeti),
            "kantipur" => Some(Self::Kantipur),
            "fontasy_himali_tt" | "fontasy himali tt" | "himali" | "fontasyhimalitt" => {
                Some(Self::FontasyHimaliTt)
            }
            "sagarmatha" => Some(Self::Sagarmatha),
            "kanchan" => Some(Self::Kanchan),
            "pcs nepali" | "pcs_nepali" | "pcsnepali" | "pcs nepal" | "pcs_nepal" | "pcsnepal" => {
                Some(Self::PcsNepali)
            }
            "siddhi" => Some(Self::Siddhi),
            "unicode" => Some(Self::Unicode),
            "latin" => Some(Self::Latin),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    pub fn is_legacy_nepali(&self) -> bool {
        matches!(
            self,
            Self::Preeti
                | Self::Kantipur
                | Self::FontasyHimaliTt
                | Self::Sagarmatha
                | Self::Kanchan
                | Self::PcsNepali
                | Self::Siddhi
        )
    }

    pub fn encoding_kind(&self) -> FontEncodingKind {
        if self.is_legacy_nepali() {
            FontEncodingKind::LegacyAscii
        } else {
            match self {
                Self::Unicode => FontEncodingKind::Unicode,
                Self::Latin => FontEncodingKind::Latin,
                _ => FontEncodingKind::Unknown,
            }
        }
    }

    pub fn encoding_short_label(&self) -> &'static str {
        self.encoding_kind().short_label()
    }

    pub fn selectable_legacy_fonts() -> &'static [LegacyFont] {
        &[
            LegacyFont::Preeti,
            LegacyFont::Kantipur,
            LegacyFont::FontasyHimaliTt,
            LegacyFont::Sagarmatha,
            LegacyFont::Kanchan,
            LegacyFont::PcsNepali,
            LegacyFont::Siddhi,
            LegacyFont::Unicode,
            LegacyFont::Latin,
        ]
    }
}

impl fmt::Display for LegacyFont {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which tier of the 3-tier font resolution pipeline resolved a span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum FontResolutionTier {
    FontNameMatch,
    FingerprintMatch,
    HeuristicFallback,
    AlreadyUnicode,
    PreservedLatin,
    ManualOverride,
}

impl FontResolutionTier {
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::FontNameMatch => "Font name",
            Self::FingerprintMatch => "Fingerprint",
            Self::HeuristicFallback => "Heuristic",
            Self::AlreadyUnicode => "Native Unicode",
            Self::PreservedLatin => "Latin passthrough",
            Self::ManualOverride => "Manual override",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceIssueKind {
    OrphanedMatra,
    ScriptThrashing,
    HighUnmappedRatio,
    DuplicateHalant,
    UnresolvedPua,
    UnresolvedCid,
    EmptyOutput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct ConfidenceIssue {
    pub kind: ConfidenceIssueKind,
    pub message: String,
    pub penalty: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct ConfidenceReport {
    /// Overall quality score in `0.0..=1.0`.
    pub score: f32,
    pub issues: Vec<ConfidenceIssue>,
    pub needs_review: bool,
}

impl ConfidenceReport {
    pub fn perfect() -> Self {
        Self {
            score: 1.0,
            issues: Vec::new(),
            needs_review: false,
        }
    }
}

/// Normalized bounding box in page space (`0.0..=1.0`, top-left origin).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct BBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl BBox {
    pub fn clamped(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let min_x = x0.min(x1).clamp(0.0, 1.0);
        let max_x = x0.max(x1).clamp(0.0, 1.0);
        let min_y = y0.min(y1).clamp(0.0, 1.0);
        let max_y = y0.max(y1).clamp(0.0, 1.0);
        Self {
            x0: min_x,
            y0: min_y,
            x1: max_x,
            y1: max_y,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum DomainTag {
    Rajpatra,
    SupremeCourtNkp,
    CivilCode,
    NrbDirective,
    MalpotTemplate,
    Private,
}

impl DomainTag {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rajpatra => "rajpatra",
            Self::SupremeCourtNkp => "supreme_court_nkp",
            Self::CivilCode => "civil_code",
            Self::NrbDirective => "nrb_directive",
            Self::MalpotTemplate => "malpot_template",
            Self::Private => "private",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "rajpatra" => Self::Rajpatra,
            "supreme_court_nkp" => Self::SupremeCourtNkp,
            "civil_code" => Self::CivilCode,
            "nrb_directive" => Self::NrbDirective,
            "malpot_template" => Self::MalpotTemplate,
            _ => Self::Private,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum VerificationState {
    Unverified,
    NeedsArena,
    Proposed,
    VerifiedGold,
}

impl VerificationState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::NeedsArena => "needs_arena",
            Self::Proposed => "proposed",
            Self::VerifiedGold => "verified_gold",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "needs_arena" => Self::NeedsArena,
            "proposed" => Self::Proposed,
            "verified_gold" => Self::VerifiedGold,
            _ => Self::Unverified,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum FailureTag {
    WrongFont,
    BrokenConjunct,
    MangledEnglish,
    OcrTypo,
    WrongDigit,
}

impl FailureTag {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WrongFont => "wrong_font",
            Self::BrokenConjunct => "broken_conjunct",
            Self::MangledEnglish => "mangled_english",
            Self::OcrTypo => "ocr_typo",
            Self::WrongDigit => "wrong_digit",
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::WrongFont => "Wrong Font",
            Self::BrokenConjunct => "Broken Conjunct",
            Self::MangledEnglish => "English Span Mangled",
            Self::OcrTypo => "OCR Typo",
            Self::WrongDigit => "Digit Swap",
        }
    }

    pub fn all() -> &'static [FailureTag] {
        &[
            FailureTag::WrongFont,
            FailureTag::BrokenConjunct,
            FailureTag::MangledEnglish,
            FailureTag::OcrTypo,
            FailureTag::WrongDigit,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum ArenaCandidateChoice {
    Transcode,
    VisionOcr,
    CustomEdit,
}

impl ArenaCandidateChoice {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Transcode => "transcode",
            Self::VisionOcr => "vision_ocr",
            Self::CustomEdit => "custom_edit",
        }
    }
}

/// Extracted Bikram Sambat date with Gregorian (AD) conversion via `nepdate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct BsDateMention {
    pub raw_bs: String,
    pub bs_year: i32,
    pub bs_month: u8,
    pub bs_day: u8,
    pub ad_iso: String,
}

/// Convert a Bikram Sambat `(year, month, day)` triple to an ISO `YYYY-MM-DD` Gregorian date.
pub fn bs_to_ad_iso(year: i32, month: u8, day: u8) -> Option<String> {
    let year_u16 = u16::try_from(year).ok()?;
    let bs = NepaliDate::new(year_u16, month, day).ok()?;
    let ad = bs.to_gregorian();
    Some(format!("{:04}-{:02}-{:02}", ad.year(), ad.month(), ad.day()))
}

/// Convert Devanagari digits (`०-९`) inside a string into ASCII digits (`0-9`).
pub fn devanagari_digits_to_ascii(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            '०'..='९' => char::from(b'0' + (c as u32 - '०' as u32) as u8),
            other => other,
        })
        .collect()
}

/// Extract valid Bikram Sambat dates (`YYYY/MM/DD`, `YYYY-MM-DD`, `YYYY.MM.DD`) in either
/// Devanagari or ASCII numerals from Unicode text and resolve them to Gregorian AD dates.
pub fn extract_bs_dates(text: &str) -> Vec<BsDateMention> {
    let mut results = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut prev_is_digit = false;

    while pos < bytes.len() {
        let b = bytes[pos];
        let (ch, ch_len, digit) = if b < 128 {
            let d = if b.is_ascii_digit() {
                Some((b - b'0', false))
            } else {
                None
            };
            (b as char, 1usize, d)
        } else {
            let c = text[pos..].chars().next().unwrap();
            (c, c.len_utf8(), parse_any_digit(c))
        };

        let Some((d0, is_dev0)) = digit else {
            prev_is_digit = false;
            pos += ch_len;
            continue;
        };

        if !prev_is_digit
            && let Some((end_rel, year, month, day, ad_iso)) =
                try_parse_bs_date_at(&text[pos..], d0, is_dev0, ch_len)
        {
            let raw_bs_slice = &text[pos..pos + end_rel];
            if !results
                .iter()
                .any(|d: &BsDateMention| d.raw_bs == raw_bs_slice && d.ad_iso == ad_iso)
            {
                results.push(BsDateMention {
                    raw_bs: raw_bs_slice.to_string(),
                    bs_year: year,
                    bs_month: month,
                    bs_day: day,
                    ad_iso,
                });
            }
            pos += end_rel;
            prev_is_digit = true;
            continue;
        }

        let _ = ch;
        prev_is_digit = true;
        pos += ch_len;
    }

    results
}

#[inline]
fn parse_any_digit(c: char) -> Option<(u8, bool)> {
    if c.is_ascii_digit() {
        Some((c as u8 - b'0', false))
    } else if ('०'..='९').contains(&c) {
        Some(((c as u32 - '०' as u32) as u8, true))
    } else {
        None
    }
}

fn try_parse_bs_date_at(
    sub: &str,
    d0: u8,
    is_dev0: bool,
    first_len: usize,
) -> Option<(usize, i32, u8, u8, String)> {
    let mut it = sub[first_len..].char_indices();

    let mut year = i32::from(d0);
    let mut is_dev_year = is_dev0;
    for _ in 0..3 {
        let (_, c) = it.next()?;
        let (d, is_dev) = parse_any_digit(c)?;
        year = year * 10 + i32::from(d);
        is_dev_year &= is_dev;
    }

    if !(1970..=2100).contains(&year) {
        return None;
    }
    // Avoid falsely converting modern Gregorian AD dates (e.g. "2024-07-30")
    // unless written in Devanagari numerals or in unmistakable BS range (>= 2045).
    if !is_dev_year && year < 2045 {
        return None;
    }

    let (_, sep) = it.next()?;
    if !matches!(sep, '/' | '-' | '.' | '–') {
        return None;
    }

    // Parse 1-2 month digits followed by matching separator
    let (_, c1) = it.next()?;
    let (m1, _) = parse_any_digit(c1)?;
    let mut month = m1;
    let (_, next_after_m1) = it.next()?;
    if next_after_m1 != sep {
        let (m2, _) = parse_any_digit(next_after_m1)?;
        month = month * 10 + m2;
        let (_, sep2) = it.next()?;
        if sep2 != sep {
            return None;
        }
    }

    // Parse 1-2 day digits not immediately followed by another digit
    let (idx_d1, cd1) = it.next()?;
    let (day1, _) = parse_any_digit(cd1)?;
    let mut day = day1;
    let mut end_rel = first_len + idx_d1 + cd1.len_utf8();

    if let Some((idx_next, c_next)) = it.next()
        && let Some((day2, _)) = parse_any_digit(c_next)
    {
        day = day * 10 + day2;
        end_rel = first_len + idx_next + c_next.len_utf8();
        if let Some((_, c_after)) = it.next()
            && parse_any_digit(c_after).is_some()
        {
            return None;
        }
    }

    let ad_iso = bs_to_ad_iso(year, month, day)?;
    Some((end_rel, year, month, day, ad_iso))
}

/// Health status of a PDF font's `/ToUnicode` CMap during extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum CmapHealth {
    /// Simple font or healthy Type0 `/ToUnicode` CMap requiring no repair.
    #[default]
    Ok,
    /// Type0 CIDFont lacked `/ToUnicode` and was fully recovered from its embedded TTF.
    MissingToUnicodeRepaired,
    /// Type0 CIDFont had an incomplete/corrupted `/ToUnicode` and missing CIDs were recovered from its embedded TTF.
    PartialToUnicodeRepaired,
    /// One or more CIDs could not be decoded even after embedded-TTF CMap recovery (`\u{FFFD}` emitted).
    UnresolvedCids,
}

impl CmapHealth {
    pub fn short_label(&self) -> Option<&'static str> {
        match self {
            Self::Ok => None,
            Self::MissingToUnicodeRepaired => Some("CMap rebuilt"),
            Self::PartialToUnicodeRepaired => Some("CMap repaired"),
            Self::UnresolvedCids => Some("Unresolved CIDs"),
        }
    }

    pub fn severity(&self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::PartialToUnicodeRepaired => 1,
            Self::MissingToUnicodeRepaired => 2,
            Self::UnresolvedCids => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct FontAuditEntry {
    pub raw_font_name: String,
    pub font_fingerprint: String,
    pub resolved_font: LegacyFont,
    pub tier: FontResolutionTier,
    pub span_count: usize,
    #[serde(default)]
    pub cmap_health: CmapHealth,
    #[serde(default)]
    pub recovered_cid_count: usize,
    #[serde(default)]
    pub unresolved_cid_count: usize,
}

/// Aggregated exact PDF font & encoding provenance summary for display in Library and Workbench views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct DocumentFontInfo {
    /// Exact font name with any 6-letter PDF subset prefix stripped (e.g. `Kalimati`, `Preeti`).
    pub display_name: String,
    /// Original PDF `/BaseFont` name (e.g. `ABCDEE+Kalimati`).
    pub raw_font_name: String,
    /// Resolved font family / transcoding rule (`Preeti`, `Unicode`, `Latin`, etc.).
    pub resolved_font: LegacyFont,
    /// Source encoding provenance (`legacy_ascii`, `unicode`, `latin`, `unknown`).
    pub encoding: FontEncodingKind,
    /// Resolution tier that classified this font.
    pub tier: FontResolutionTier,
    /// Worst CMap repair/health status observed across pages.
    #[serde(default)]
    pub cmap_health: CmapHealth,
    /// Total spans using this font across pages.
    #[serde(default)]
    pub span_count: usize,
    #[serde(default)]
    pub recovered_cid_count: usize,
    #[serde(default)]
    pub unresolved_cid_count: usize,
}

impl DocumentFontInfo {
    pub fn from_audit_entry(entry: &FontAuditEntry) -> Self {
        let cleaned = clean_pdf_font_name(&entry.raw_font_name);
        let display_name = if cleaned.is_empty() {
            entry.resolved_font.as_str().to_string()
        } else {
            cleaned.to_string()
        };
        Self {
            display_name,
            raw_font_name: entry.raw_font_name.clone(),
            resolved_font: entry.resolved_font,
            encoding: entry.resolved_font.encoding_kind(),
            tier: entry.tier,
            cmap_health: entry.cmap_health,
            span_count: entry.span_count,
            recovered_cid_count: entry.recovered_cid_count,
            unresolved_cid_count: entry.unresolved_cid_count,
        }
    }

    /// Primary font label for badges: shows the exact font name (e.g. `Kalimati`, `Preeti`),
    /// or `F1 → Preeti` when an obfuscated PDF font key was resolved to a legacy Nepali mapping.
    pub fn badge_name(&self) -> String {
        if self.resolved_font.is_legacy_nepali() {
            let norm_display: String = self
                .display_name
                .to_ascii_lowercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect();
            let norm_resolved: String = self
                .resolved_font
                .as_str()
                .to_ascii_lowercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect();
            let already_named = !norm_resolved.is_empty()
                && (norm_display.contains(&norm_resolved)
                    || (self.resolved_font == LegacyFont::FontasyHimaliTt
                        && (norm_display.contains("himali") || norm_display.contains("fontasy")))
                    || (self.resolved_font == LegacyFont::PcsNepali
                        && norm_display.contains("pcs")
                        && norm_display.contains("nepal")));
            if !already_named {
                return format!("{} → {}", self.display_name, self.resolved_font.as_str());
            }
        }
        self.display_name.clone()
    }

    /// Short encoding provenance tag (`Unicode`, `ASCII`, `Latin`, plus CMap repair note when applicable).
    pub fn provenance_tag(&self) -> String {
        let base = self.encoding.short_label();
        match self.cmap_health.short_label() {
            Some(cmap) => format!("{base} · {cmap}"),
            None => base.to_string(),
        }
    }

    /// Detailed hover tooltip describing the PDF font, encoding provenance, resolution tier, and CMap status.
    pub fn tooltip(&self) -> String {
        let mut parts = vec![
            format!("PDF font: {}", self.raw_font_name),
            format!(
                "Provenance: {} ({})",
                self.encoding.short_label(),
                self.encoding.description()
            ),
            format!(
                "Classifier: {} ({})",
                self.resolved_font.as_str(),
                self.tier.short_label()
            ),
        ];
        if self.span_count > 0 {
            parts.push(format!("{} spans", self.span_count));
        }
        if let Some(cmap) = self.cmap_health.short_label() {
            let detail = if self.unresolved_cid_count > 0 {
                format!("{cmap} ({} unresolved)", self.unresolved_cid_count)
            } else if self.recovered_cid_count > 0 {
                format!("{cmap} ({} CIDs recovered)", self.recovered_cid_count)
            } else {
                cmap.to_string()
            };
            parts.push(detail);
        }
        parts.join(" · ")
    }
}

/// Merge per-page `FontAuditEntry` slices into deduplicated, span-ranked `DocumentFontInfo` items.
pub fn aggregate_document_fonts<'a>(
    audits: impl IntoIterator<Item = &'a FontAuditEntry>,
) -> Vec<DocumentFontInfo> {
    let mut merged: Vec<(String, DocumentFontInfo)> = Vec::new();
    for entry in audits {
        let info = DocumentFontInfo::from_audit_entry(entry);
        let key = format!(
            "{}::{}",
            info.display_name.to_ascii_lowercase(),
            info.resolved_font.as_str()
        );
        if let Some((_, existing)) = merged.iter_mut().find(|(k, _)| *k == key) {
            existing.span_count += info.span_count;
            existing.recovered_cid_count += info.recovered_cid_count;
            existing.unresolved_cid_count += info.unresolved_cid_count;
            if info.cmap_health.severity() > existing.cmap_health.severity() {
                existing.cmap_health = info.cmap_health;
            }
        } else {
            merged.push((key, info));
        }
    }
    let mut out: Vec<DocumentFontInfo> = merged.into_iter().map(|(_, v)| v).collect();
    out.sort_by(|a, b| {
        b.span_count
            .cmp(&a.span_count)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct DocumentSummary {
    pub id: String,
    pub filename: String,
    pub sha256: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default = "default_true")]
    pub has_pdf: bool,
    pub domain_tag: DomainTag,
    pub is_gold_honeypot_doc: bool,
    pub page_count: usize,
    pub status: String,
    pub bs_dates: Vec<BsDateMention>,
    pub tags: Vec<String>,
    pub fonts: Vec<String>,
    #[serde(default)]
    pub font_provenance: Vec<DocumentFontInfo>,
    pub notes: String,
    pub total_blocks: usize,
    pub verified_blocks: usize,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct PageSummary {
    pub id: String,
    pub document_id: String,
    pub page_number: usize,
    #[serde(default = "default_page_width")]
    pub width_pt: f32,
    #[serde(default = "default_page_height")]
    pub height_pt: f32,
    pub extraction_mode: String,
    pub font_audit: Vec<FontAuditEntry>,
    pub approved: bool,
}

fn default_page_width() -> f32 {
    595.0
}

fn default_page_height() -> f32 {
    842.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

impl TextAlign {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::Justify => "justify",
        }
    }
}

/// Editable per-block typographic formatting preserved across extraction, Workbench sidebar,
/// and layout-preserving PDF exports (both Unicode TTF and Original-TTF).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct BlockStyle {
    #[serde(default = "default_font_size_pt")]
    pub font_size_pt: f32,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub align: TextAlign,
    #[serde(default)]
    pub indent_pt: f32,
    #[serde(default = "default_line_spacing")]
    pub line_spacing: f32,
}

fn default_font_size_pt() -> f32 {
    10.5
}

fn default_line_spacing() -> f32 {
    1.35
}

impl Default for BlockStyle {
    fn default() -> Self {
        Self {
            font_size_pt: default_font_size_pt(),
            bold: false,
            italic: false,
            underline: false,
            align: TextAlign::Left,
            indent_pt: 0.0,
            line_spacing: default_line_spacing(),
        }
    }
}

impl BlockStyle {
    /// Infer accurate original formatting from a block's normalized page bounding box, font name,
    /// text length, page median box height, and page left margin.
    pub fn infer_from_geometry(
        bbox: BBox,
        page_width_pt: f32,
        page_height_pt: f32,
        font_name: &str,
        text: &str,
        median_box_h_pt: f32,
        page_left_x0: f32,
    ) -> Self {
        let box_h_pt = (bbox.y1 - bbox.y0).abs() * page_height_pt.max(100.0);
        let med_h = median_box_h_pt.max(8.0);
        let base_body = (med_h * 0.56).clamp(9.2, 11.2);
        let rel_scale = (box_h_pt / med_h).clamp(0.88, 1.55);
        let font_size_pt = ((base_body * rel_scale).clamp(8.5, 18.0) * 2.0).round() / 2.0;

        let lower_font = font_name.to_ascii_lowercase();
        let font_is_bold = lower_font.contains("bold")
            || lower_font.contains("black")
            || lower_font.contains("heavy")
            || lower_font.contains("demi")
            || lower_font.contains("semi");
        let italic = lower_font.contains("italic")
            || lower_font.contains("oblique")
            || lower_font.contains("slant");

        let trimmed = text.trim();
        let has_dual_col = trimmed.contains("      ");
        let starts_with_list_num = {
            let mut chars = trimmed.chars();
            match chars.next() {
                Some(c) if ('०'..='९').contains(&c) || c.is_ascii_digit() => {
                    // Clause/list prefixes like `१.`, `९.१.२`, `14.3.2` are never centered headings
                    trimmed.chars().take(10).any(|k| k == '.' || k == '।' || k == ')')
                }
                Some('(') => trimmed.chars().take(5).any(|k| k == ')'),
                _ => false,
            }
        };
        let center_x = (bbox.x0 + bbox.x1) * 0.5;
        let left_right_sym = (bbox.x0 - (1.0 - bbox.x1)).abs();
        let char_len = trimmed.chars().count();
        let is_short_centered = bbox.x0 > 0.30
            && bbox.x1 < 0.78
            && (center_x - 0.5).abs() < 0.06
            && char_len <= 42;
        let is_symmetric_heading = bbox.x0 > 0.19
            && bbox.x1 < 0.82
            && (center_x - 0.5).abs() < 0.04
            && left_right_sym < 0.055
            && char_len <= 68;
        let is_centered_short =
            !has_dual_col && !starts_with_list_num && (is_short_centered || is_symmetric_heading);
        let is_right_aligned = !has_dual_col && bbox.x0 > 0.58 && bbox.x1 > 0.82;

        let align = if is_centered_short {
            TextAlign::Center
        } else if is_right_aligned {
            TextAlign::Right
        } else {
            TextAlign::Left
        };

        let bold = font_is_bold || rel_scale >= 1.16 || (is_centered_short && char_len <= 36);

        let raw_indent = if align == TextAlign::Left {
            ((bbox.x0 - page_left_x0).max(0.0) * page_width_pt.max(100.0)).min(300.0)
        } else {
            0.0
        };
        // Snap tiny < 5pt jitter to 0, otherwise round to 2pt increments
        let indent_pt = if raw_indent < 5.0 {
            0.0
        } else {
            (raw_indent / 2.0).round() * 2.0
        };

        Self {
            font_size_pt,
            bold,
            italic,
            underline: false,
            align,
            indent_pt,
            line_spacing: 1.35,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct BlockDto {
    pub id: String,
    pub page_id: String,
    pub block_order: usize,
    pub bbox: BBox,
    pub raw_text: String,
    pub font_name: String,
    pub font_fingerprint: String,
    pub transcoded_text: String,
    pub vision_ocr_text: Option<String>,
    pub current_unicode_text: String,
    pub english_text: Option<String>,
    pub confidence_score: f32,
    pub verification_state: VerificationState,
    pub is_honeypot: bool,
    #[serde(default)]
    pub style: BlockStyle,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct PageDetail {
    pub page: PageSummary,
    pub blocks: Vec<BlockDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct DocumentDetail {
    pub document: DocumentSummary,
    pub pages: Vec<PageDetail>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct RevisionDto {
    pub id: String,
    pub block_id: String,
    pub previous_text: String,
    pub new_text: String,
    pub font_override: Option<String>,
    pub reason: String,
    pub created_at: String,
}

/// Explicit verification state transition requested when updating a block.
/// Keeps native SQLite and static-Wasm IndexedDB backends strictly consistent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum VerificationAction {
    /// Keep the block's existing `verification_state` unchanged (default for Save/formatting).
    #[default]
    Preserve,
    /// Promote the block to `VerificationState::VerifiedGold`.
    MarkVerified,
    /// Demote the block back to `VerificationState::Unverified` (used by `rollback_revision`).
    DemoteToUnverified,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct UpdateBlockRequest {
    pub current_unicode_text: String,
    pub english_text: Option<String>,
    pub font_override: Option<String>,
    pub reason: Option<String>,
    pub mark_verified: Option<bool>,
    #[serde(default)]
    pub verification_action: Option<VerificationAction>,
    #[serde(default)]
    pub style: Option<BlockStyle>,
}

impl UpdateBlockRequest {
    /// Resolve the effective `VerificationAction`, preserving backwards compatibility with
    /// legacy `mark_verified`: `Some(true)` promotes to `VerifiedGold`; `Some(false)` or `None`
    /// preserves the existing state so plain Save/formatting never silently un-verifies a block.
    pub fn resolved_verification_action(&self) -> VerificationAction {
        if let Some(action) = self.verification_action {
            return action;
        }
        match self.mark_verified {
            Some(true) => VerificationAction::MarkVerified,
            Some(false) | None => VerificationAction::Preserve,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct UpdateDocumentMetaRequest {
    pub filename: Option<String>,
    pub status: Option<String>,
    pub domain_tag: Option<DomainTag>,
    pub tags: Option<Vec<String>>,
    pub notes: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
}

/// Request payload for `POST /api/documents/import-url` and PDF URL attachment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct ImportUrlRequest {
    pub url: String,
    #[serde(default)]
    pub domain_tag: Option<DomainTag>,
}

pub const PORTABLE_STATE_SCHEMA_VERSION: u32 = 1;

pub type DocumentStatus = String;

fn default_portable_schema_version() -> u32 {
    PORTABLE_STATE_SCHEMA_VERSION
}

fn default_domain_tag_str() -> String {
    DomainTag::Private.as_str().to_string()
}

fn default_document_status() -> DocumentStatus {
    "ingested".to_string()
}

fn default_extraction_mode() -> String {
    "native_spans".to_string()
}

fn default_confidence() -> f32 {
    1.0
}

fn default_verification_state() -> VerificationState {
    VerificationState::Unverified
}

/// Versioned portable document state (`.akshar.json`) for exporting, sharing, and overlaying
/// edited Devanagari blocks, styles, notes, tags, and page approvals across browser & native instances.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct PortableDocumentState {
    #[serde(default = "default_portable_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub exported_at: String,
    pub filename: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default = "default_domain_tag_str")]
    pub domain_tag: String,
    #[serde(default = "default_document_status")]
    pub status: DocumentStatus,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub pages: Vec<PortablePageState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct PortablePageState {
    pub page_number: usize,
    #[serde(default = "default_page_width")]
    pub width_pt: f32,
    #[serde(default = "default_page_height")]
    pub height_pt: f32,
    #[serde(default = "default_extraction_mode")]
    pub extraction_mode: String,
    #[serde(default)]
    pub approved: bool,
    #[serde(default)]
    pub font_audit: Vec<FontAuditEntry>,
    #[serde(default)]
    pub blocks: Vec<PortableBlockState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct PortableBlockState {
    pub block_order: usize,
    pub bbox: BBox,
    #[serde(default)]
    pub raw_text: String,
    #[serde(default)]
    pub font_name: String,
    #[serde(default)]
    pub font_fingerprint: String,
    #[serde(default)]
    pub transcoded_text: String,
    pub current_unicode_text: String,
    #[serde(default)]
    pub english_text: Option<String>,
    #[serde(default)]
    pub style: BlockStyle,
    #[serde(default = "default_confidence")]
    pub confidence: f32,
    #[serde(default = "default_verification_state")]
    pub verification_state: VerificationState,
    #[serde(default)]
    pub edited: bool,
}

impl PortableDocumentState {
    /// Build a versioned `.akshar.json` snapshot from a full `DocumentDetail`.
    pub fn from_detail(detail: &DocumentDetail, exported_at: String) -> Self {
        let pages = detail
            .pages
            .iter()
            .map(|pd| PortablePageState {
                page_number: pd.page.page_number,
                width_pt: pd.page.width_pt,
                height_pt: pd.page.height_pt,
                extraction_mode: pd.page.extraction_mode.clone(),
                approved: pd.page.approved,
                font_audit: pd.page.font_audit.clone(),
                blocks: pd
                    .blocks
                    .iter()
                    .map(|b| PortableBlockState {
                        block_order: b.block_order,
                        bbox: b.bbox,
                        raw_text: b.raw_text.clone(),
                        font_name: b.font_name.clone(),
                        font_fingerprint: b.font_fingerprint.clone(),
                        transcoded_text: b.transcoded_text.clone(),
                        current_unicode_text: b.current_unicode_text.clone(),
                        english_text: b.english_text.clone(),
                        style: b.style.clone(),
                        confidence: b.confidence_score,
                        verification_state: b.verification_state,
                        edited: b.current_unicode_text.trim() != b.transcoded_text.trim(),
                    })
                    .collect(),
            })
            .collect();

        Self {
            schema_version: PORTABLE_STATE_SCHEMA_VERSION,
            exported_at,
            filename: detail.document.filename.clone(),
            sha256: detail.document.sha256.clone(),
            source_url: detail.document.source_url.clone(),
            domain_tag: detail.document.domain_tag.as_str().to_string(),
            status: detail.document.status.clone(),
            tags: detail.document.tags.clone(),
            notes: detail.document.notes.clone(),
            pages,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct UpdatePageRequest {
    pub approved: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct SearchHitDto {
    pub document_id: String,
    pub filename: String,
    pub domain_tag: DomainTag,
    pub page_number: usize,
    pub block_id: String,
    pub snippet_nepali: String,
    pub snippet_english: Option<String>,
    #[serde(default)]
    pub bbox: Option<BBox>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct ArenaTaskDto {
    pub block_id: String,
    pub document_id: String,
    pub document_filename: String,
    pub domain_tag: DomainTag,
    pub page_number: usize,
    pub bbox: BBox,
    pub crop_url: String,
    pub raw_text: String,
    pub font_name: String,
    pub font_fingerprint: String,
    pub candidate_a_transcode: String,
    pub candidate_b_vision_ocr: Option<String>,
    pub current_unicode_text: String,
    pub confidence_score: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct ArenaVoteRequest {
    pub block_id: String,
    pub session_token: String,
    pub candidate_chosen: ArenaCandidateChoice,
    pub proposed_text: String,
    pub font_override: Option<String>,
    pub failure_tags: Vec<FailureTag>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct ArenaVoteResponse {
    pub accepted: bool,
    pub promoted_to_gold: bool,
    pub new_verification_state: VerificationState,
    pub session_trust_score: f32,
    pub agreement_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct ArenaStatsDto {
    pub total_blocks: usize,
    pub needs_arena: usize,
    pub proposed: usize,
    pub verified_gold: usize,
    pub total_votes: usize,
    pub active_sessions: usize,
}

/// Wire protocol format for AI model endpoints (no hardcoded vendor presets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum ApiFormat {
    /// Standard OpenAI-compatible API (`/v1/chat/completions`, `/v1/models`):
    /// works with OpenAI, Together AI, OpenRouter, Groq, vLLM, SGLang, Ollama, and local `llama.cpp`.
    #[default]
    #[serde(rename = "openai_compatible", alias = "open_ai_compatible")]
    OpenAiCompatible,
    /// Native Anthropic Messages API (`/v1/messages`, `/v1/models`) for Claude.
    #[serde(rename = "anthropic_messages")]
    AnthropicMessages,
}

impl ApiFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai_compatible",
            Self::AnthropicMessages => "anthropic_messages",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "OpenAI-Compatible (/v1/chat/completions)",
            Self::AnthropicMessages => "Anthropic Messages (/v1/messages)",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "anthropic_messages" | "claude" => Self::AnthropicMessages,
            _ => Self::OpenAiCompatible,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct AvailableModelDto {
    pub id: String,
    pub owned_by: Option<String>,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default = "default_true")]
    pub supports_text: bool,
    #[serde(default)]
    pub is_local: bool,
    /// Input cost in USD per 1M tokens (0.0 for local endpoints, None if unknown).
    #[serde(default)]
    pub input_cost_per_mtok: Option<f64>,
    /// Output cost in USD per 1M tokens (0.0 for local endpoints, None if unknown).
    #[serde(default)]
    pub output_cost_per_mtok: Option<f64>,
    /// True when cost came from reference pricing table rather than live API metadata.
    #[serde(default)]
    pub pricing_estimated: bool,
    /// Optional context window size in tokens (e.g. 131072 -> "128K ctx").
    #[serde(default)]
    pub context_length: Option<u32>,
}

impl AvailableModelDto {
    pub fn context_label(&self) -> Option<String> {
        let ctx = self.context_length?;
        if ctx == 0 {
            return None;
        }
        if ctx >= 1_000_000 {
            Some(format!("{}M ctx", ctx / 1_000_000))
        } else if ctx >= 1000 {
            Some(format!("{}K ctx", (ctx + 512) / 1024))
        } else {
            Some(format!("{ctx} ctx"))
        }
    }
    pub fn cost_label(&self) -> String {
        if self.is_local {
            return "Local · Free ($0)".to_string();
        }
        match (self.input_cost_per_mtok, self.output_cost_per_mtok) {
            (Some(inp), Some(out)) if inp == 0.0 && out == 0.0 => "Free ($0)".to_string(),
            (Some(inp), Some(out)) => {
                let prefix = if self.pricing_estimated { "~" } else { "" };
                format!(
                    "{prefix}${}/{}/1M",
                    format_usd(inp),
                    format_usd(out)
                )
            }
            (Some(inp), None) => {
                let prefix = if self.pricing_estimated { "~" } else { "" };
                format!("{prefix}${}/1M in", format_usd(inp))
            }
            _ => "Cost N/A".to_string(),
        }
    }

    pub fn capability_label(&self) -> &'static str {
        match (self.supports_vision, self.supports_text) {
            (true, true) => "Vision + Text",
            (true, false) => "Vision only",
            (false, true) => "Text only",
            (false, false) => "Other",
        }
    }
}

fn format_usd(v: f64) -> String {
    if v >= 0.01 {
        format!("{v:.2}")
    } else if v > 0.0 {
        format!("{v:.4}")
    } else {
        "0".to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct FetchModelsRequest {
    pub api_format: Option<ApiFormat>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct FetchModelsResponse {
    pub models: Vec<AvailableModelDto>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct SettingsDto {
    pub api_format: ApiFormat,
    pub openai_base_url: String,
    pub openai_api_key_set: bool,
    pub vision_model: String,
    pub text_model: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct UpdateSettingsRequest {
    pub api_format: Option<ApiFormat>,
    pub openai_base_url: Option<String>,
    pub openai_api_key: Option<String>,
    pub vision_model: Option<String>,
    pub text_model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct TestLlmResponse {
    pub ok: bool,
    pub api_format: ApiFormat,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct LocalModelInfo {
    pub filename: String,
    pub path: String,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub size_bytes: u64,
    pub is_mmproj: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalLlamaRunState<'a> {
    ServerMissing,
    Stopped,
    Running {
        base_url: &'a str,
        active_model: Option<&'a str>,
        active_mmproj: Option<&'a str>,
    },
    InconsistentRunningWithoutUrl,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct LocalLlamaStatus {
    pub llama_server_found: bool,
    pub llama_server_path: Option<String>,
    pub running: bool,
    pub base_url: Option<String>,
    pub active_model: Option<String>,
    pub active_mmproj: Option<String>,
    pub models: Vec<LocalModelInfo>,
}

impl LocalLlamaStatus {
    /// Typed projection over `llama_server_found`, `running`, and `base_url` so callers
    /// cannot silently miss contradictory combinations while keeping the wire JSON backwards-compatible.
    pub fn run_state(&self) -> LocalLlamaRunState<'_> {
        if !self.llama_server_found {
            return LocalLlamaRunState::ServerMissing;
        }
        if !self.running {
            return LocalLlamaRunState::Stopped;
        }
        match self.base_url.as_deref().filter(|s| !s.is_empty()) {
            Some(base_url) => LocalLlamaRunState::Running {
                base_url,
                active_model: self.active_model.as_deref(),
                active_mmproj: self.active_mmproj.as_deref(),
            },
            None => LocalLlamaRunState::InconsistentRunningWithoutUrl,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct DownloadLocalModelRequest {
    pub url: String,
    pub filename: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct StartLocalLlamaRequest {
    pub model_filename: String,
    pub mmproj_filename: Option<String>,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmEndpointState<'a> {
    Unconfigured,
    Configured {
        format: ApiFormat,
        base_url: &'a str,
    },
    ConfiguredIncomplete,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct AppConfigDto {
    pub public_corpus: bool,
    pub llm_configured: bool,
    pub llm_format: Option<ApiFormat>,
    pub llm_base_url: Option<String>,
    pub version: String,
}

impl AppConfigDto {
    /// Typed projection over `llm_configured`, `llm_format`, and `llm_base_url` while keeping
    /// the wire JSON backwards-compatible.
    pub fn llm_state(&self) -> LlmEndpointState<'_> {
        if !self.llm_configured {
            return LlmEndpointState::Unconfigured;
        }
        match (
            self.llm_format,
            self.llm_base_url.as_deref().filter(|s| !s.is_empty()),
        ) {
            (Some(format), Some(base_url)) => LlmEndpointState::Configured { format, base_url },
            _ => LlmEndpointState::ConfiguredIncomplete,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct LlmActionResponse {
    pub block_id: String,
    pub text: String,
    pub used_llm: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct CorpusManifest {
    pub schema_version: u32,
    pub description: String,
    pub documents: Vec<CorpusManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct CorpusManifestEntry {
    pub id: String,
    pub title: String,
    pub domain_tag: DomainTag,
    pub source_url: String,
    pub pdf_url: String,
    pub sha256: Option<String>,
    pub is_gold_honeypot_doc: bool,
    pub notes: String,
}

/// Deterministic regression record exported by `akshar export-feedback --target rust-tests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct RegressionRecord {
    pub raw_text: String,
    pub font_name: String,
    pub font_fingerprint: Option<String>,
    pub expected_unicode: String,
    pub failure_tags: Vec<FailureTag>,
}

/// Hugging Face multimodal preference record exported by `akshar export-feedback --target hf-preference`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct HfPreferenceRecord {
    pub image_path: String,
    pub doc_domain: DomainTag,
    pub raw_pdf_span: String,
    pub prompt: String,
    pub chosen_text: String,
    pub rejected_text: String,
    pub normalized_edit_distance: f32,
    pub failure_tags: Vec<FailureTag>,
    pub annotator_agreement: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_bs_dates_in_devanagari_and_ascii() {
        let text = "मिति २०८१/०४/१५ गते तथा 2072-06-03 को संविधान।";
        let dates = extract_bs_dates(text);
        assert_eq!(dates.len(), 2);
        assert_eq!(dates[0].bs_year, 2081);
        assert_eq!(dates[0].bs_month, 4);
        assert_eq!(dates[0].bs_day, 15);
        assert_eq!(dates[0].ad_iso, "2024-07-30");
        assert_eq!(dates[1].bs_year, 2072);
        assert_eq!(dates[1].ad_iso, "2015-09-20");
    }

    #[test]
    fn extract_bs_dates_edge_cases() {
        let text = "AD 2024-07-30 ignore; dev २०२०/४/५ ok; dash 2081–4–15 ok; bad 2081/04/156 skip; dup 2081/04/15 and 2081/04/15; adj 2081/04/15/2082/05/16";
        let dates = extract_bs_dates(text);
        assert_eq!(dates.len(), 4, "got {dates:?}");
        assert_eq!(dates[0].raw_bs, "२०२०/४/५");
        assert_eq!(dates[1].raw_bs, "2081–4–15");
        assert_eq!(dates[2].raw_bs, "2081/04/15");
        assert_eq!(dates[3].raw_bs, "2082/05/16");
    }

    #[test]
    fn aggregates_exact_fonts_and_provenance_across_pages() {
        let audits = vec![
            FontAuditEntry {
                raw_font_name: "ABCDEE+Kalimati".to_string(),
                font_fingerprint: "fp1".to_string(),
                resolved_font: LegacyFont::Unicode,
                tier: FontResolutionTier::FontNameMatch,
                span_count: 120,
                cmap_health: CmapHealth::Ok,
                recovered_cid_count: 0,
                unresolved_cid_count: 0,
            },
            FontAuditEntry {
                raw_font_name: "XYZABC+Kalimati".to_string(),
                font_fingerprint: "fp1".to_string(),
                resolved_font: LegacyFont::Unicode,
                tier: FontResolutionTier::FontNameMatch,
                span_count: 80,
                cmap_health: CmapHealth::PartialToUnicodeRepaired,
                recovered_cid_count: 14,
                unresolved_cid_count: 0,
            },
            FontAuditEntry {
                raw_font_name: "Preeti".to_string(),
                font_fingerprint: "fp2".to_string(),
                resolved_font: LegacyFont::Preeti,
                tier: FontResolutionTier::FontNameMatch,
                span_count: 45,
                cmap_health: CmapHealth::Ok,
                recovered_cid_count: 0,
                unresolved_cid_count: 0,
            },
            FontAuditEntry {
                raw_font_name: "F1".to_string(),
                font_fingerprint: "fp3".to_string(),
                resolved_font: LegacyFont::Kantipur,
                tier: FontResolutionTier::HeuristicFallback,
                span_count: 12,
                cmap_health: CmapHealth::Ok,
                recovered_cid_count: 0,
                unresolved_cid_count: 0,
            },
        ];

        let summary = aggregate_document_fonts(&audits);
        assert_eq!(summary.len(), 3);

        // Kalimati merged across subset prefixes, ranked first by total span count, keeps worst CMap health
        assert_eq!(summary[0].display_name, "Kalimati");
        assert_eq!(summary[0].badge_name(), "Kalimati");
        assert_eq!(summary[0].encoding, FontEncodingKind::Unicode);
        assert_eq!(summary[0].provenance_tag(), "Unicode · CMap repaired");
        assert_eq!(summary[0].span_count, 200);
        assert_eq!(summary[0].recovered_cid_count, 14);

        // Preeti marked as ASCII legacy
        assert_eq!(summary[1].display_name, "Preeti");
        assert_eq!(summary[1].badge_name(), "Preeti");
        assert_eq!(summary[1].encoding, FontEncodingKind::LegacyAscii);
        assert_eq!(summary[1].provenance_tag(), "ASCII");

        // Obfuscated F1 shows mapping provenance `F1 → Kantipur` + `ASCII`
        assert_eq!(summary[2].badge_name(), "F1 → Kantipur");
        assert_eq!(summary[2].provenance_tag(), "ASCII");
        assert!(summary[2].tooltip().contains("PDF font: F1"));
        assert!(summary[2].tooltip().contains("ASCII"));
        assert!(summary[2].tooltip().contains("Heuristic"));
    }

    #[test]
    fn clean_pdf_font_name_strips_only_valid_subset_prefixes() {
        assert_eq!(clean_pdf_font_name("ABCDEE+Kalimati"), "Kalimati");
        assert_eq!(clean_pdf_font_name("/XYZABC+Preeti-Bold"), "Preeti-Bold");
        assert_eq!(clean_pdf_font_name("Preeti"), "Preeti");
        assert_eq!(clean_pdf_font_name("SHORT+Kalimati"), "SHORT+Kalimati");
        assert_eq!(clean_pdf_font_name("abcdef+Kalimati"), "abcdef+Kalimati");
    }

    #[test]
    fn encoding_provenance_covers_all_legacy_unicode_latin_fonts() {
        for legacy in [
            LegacyFont::Preeti,
            LegacyFont::Kantipur,
            LegacyFont::FontasyHimaliTt,
            LegacyFont::Sagarmatha,
            LegacyFont::Kanchan,
            LegacyFont::PcsNepali,
            LegacyFont::Siddhi,
        ] {
            assert_eq!(legacy.encoding_kind(), FontEncodingKind::LegacyAscii);
            assert_eq!(legacy.encoding_short_label(), "ASCII");
        }
        assert_eq!(LegacyFont::Unicode.encoding_kind(), FontEncodingKind::Unicode);
        assert_eq!(LegacyFont::Unicode.encoding_short_label(), "Unicode");
        assert_eq!(LegacyFont::Latin.encoding_kind(), FontEncodingKind::Latin);
        assert_eq!(LegacyFont::Latin.encoding_short_label(), "Latin");
        assert_eq!(LegacyFont::Unknown.encoding_kind(), FontEncodingKind::Unknown);
        assert_eq!(LegacyFont::Unknown.encoding_short_label(), "Unknown");
    }

    #[test]
    fn cmap_health_severity_orders_worst_first_in_aggregation() {
        let base = |health: CmapHealth, rec: usize, unres: usize| FontAuditEntry {
            raw_font_name: "ABCDEE+Kalimati".to_string(),
            font_fingerprint: "fp".to_string(),
            resolved_font: LegacyFont::Unicode,
            tier: FontResolutionTier::FontNameMatch,
            span_count: 10,
            cmap_health: health,
            recovered_cid_count: rec,
            unresolved_cid_count: unres,
        };
        let rebuilt = aggregate_document_fonts(&[
            base(CmapHealth::Ok, 0, 0),
            base(CmapHealth::PartialToUnicodeRepaired, 3, 0),
            base(CmapHealth::MissingToUnicodeRepaired, 5, 0),
        ]);
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(rebuilt[0].cmap_health, CmapHealth::MissingToUnicodeRepaired);
        assert_eq!(rebuilt[0].provenance_tag(), "Unicode · CMap rebuilt");
        assert_eq!(rebuilt[0].recovered_cid_count, 8);

        let unresolved = aggregate_document_fonts(&[
            base(CmapHealth::MissingToUnicodeRepaired, 5, 0),
            base(CmapHealth::UnresolvedCids, 1, 2),
        ]);
        assert_eq!(unresolved[0].cmap_health, CmapHealth::UnresolvedCids);
        assert_eq!(unresolved[0].provenance_tag(), "Unicode · Unresolved CIDs");
        assert_eq!(unresolved[0].unresolved_cid_count, 2);
        assert!(unresolved[0].tooltip().contains("2 unresolved"));
    }

    #[test]
    fn update_block_verification_action_resolution_is_backwards_compatible() {
        let base = UpdateBlockRequest {
            current_unicode_text: "नेपाल".to_string(),
            english_text: None,
            font_override: None,
            reason: None,
            mark_verified: None,
            verification_action: None,
            style: None,
        };
        assert_eq!(base.resolved_verification_action(), VerificationAction::Preserve);

        let mut legacy_false = base.clone();
        legacy_false.mark_verified = Some(false);
        assert_eq!(
            legacy_false.resolved_verification_action(),
            VerificationAction::Preserve
        );

        let mut legacy_true = base.clone();
        legacy_true.mark_verified = Some(true);
        assert_eq!(
            legacy_true.resolved_verification_action(),
            VerificationAction::MarkVerified
        );

        let mut explicit_demote = legacy_true.clone();
        explicit_demote.verification_action = Some(VerificationAction::DemoteToUnverified);
        assert_eq!(
            explicit_demote.resolved_verification_action(),
            VerificationAction::DemoteToUnverified
        );
    }

    #[test]
    fn issue41_typed_status_projections() {
        let missing = LocalLlamaStatus {
            llama_server_found: false,
            llama_server_path: None,
            running: false,
            base_url: None,
            active_model: None,
            active_mmproj: None,
            models: Vec::new(),
        };
        assert_eq!(missing.run_state(), LocalLlamaRunState::ServerMissing);

        let inconsistent = LocalLlamaStatus {
            llama_server_found: true,
            running: true,
            base_url: None,
            ..missing.clone()
        };
        assert_eq!(
            inconsistent.run_state(),
            LocalLlamaRunState::InconsistentRunningWithoutUrl
        );

        let running = LocalLlamaStatus {
            llama_server_found: true,
            running: true,
            base_url: Some("http://127.0.0.1:8091/v1".to_string()),
            active_model: Some("model.gguf".to_string()),
            ..missing
        };
        assert_eq!(
            running.run_state(),
            LocalLlamaRunState::Running {
                base_url: "http://127.0.0.1:8091/v1",
                active_model: Some("model.gguf"),
                active_mmproj: None,
            }
        );

        let unconf = AppConfigDto {
            public_corpus: false,
            llm_configured: false,
            llm_format: None,
            llm_base_url: None,
            version: "0.1.0".to_string(),
        };
        assert_eq!(unconf.llm_state(), LlmEndpointState::Unconfigured);

        let incomplete = AppConfigDto {
            llm_configured: true,
            llm_format: Some(ApiFormat::OpenAiCompatible),
            llm_base_url: None,
            ..unconf.clone()
        };
        assert_eq!(incomplete.llm_state(), LlmEndpointState::ConfiguredIncomplete);

        let configured = AppConfigDto {
            llm_configured: true,
            llm_format: Some(ApiFormat::AnthropicMessages),
            llm_base_url: Some("https://api.anthropic.com".to_string()),
            ..unconf
        };
        assert_eq!(
            configured.llm_state(),
            LlmEndpointState::Configured {
                format: ApiFormat::AnthropicMessages,
                base_url: "https://api.anthropic.com",
            }
        );
    }

    #[test]
    fn build_metadata_is_populated() {
        assert!(!BUILD_VERSION.is_empty());
        assert!(BUILD_SHORT_VERSION.starts_with('v'));
        assert!(!BUILD_GIT_SHA.is_empty());
        assert!(BUILD_DISPLAY.starts_with(BUILD_SHORT_VERSION));
        assert!(!BUILD_PROFILE.is_empty());
        assert!(!BUILD_TARGET.is_empty());
        assert!(BUILD_LONG_VERSION.contains(BUILD_VERSION));
        assert!(BUILD_LONG_VERSION.contains(BUILD_TARGET));
        if (7..=64).contains(&BUILD_GIT_SHA.len())
            && BUILD_GIT_SHA.bytes().all(|b| b.is_ascii_hexdigit())
        {
            assert!(build_commit_url().is_some());
        } else {
            assert!(build_commit_url().is_none());
        }

        // Deterministic validation cases for commit_url_for_sha
        assert_eq!(
            commit_url_for_sha("3a529a6").as_deref(),
            Some("https://github.com/prasincs/akshar/commit/3a529a6")
        );
        assert_eq!(
            commit_url_for_sha("3a529a6275ab").as_deref(),
            Some("https://github.com/prasincs/akshar/commit/3a529a6275ab")
        );
        assert!(commit_url_for_sha("3a529a6-dirty").is_none());
        assert!(commit_url_for_sha("unknown").is_none());
        assert!(commit_url_for_sha("3a529a").is_none());
        assert!(commit_url_for_sha(&"a".repeat(65)).is_none());
        assert!(commit_url_for_sha("javascript:alert(1)").is_none());
        assert!(commit_url_for_sha("3a529a6/../../evil").is_none());
    }
}
