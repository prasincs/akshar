//! Pure-Rust embedded-TrueType `/ToUnicode` CMap repair and Kalimati Devanagari
//! visual-to-logical normalization for Type0 CIDFont PDFs.
//!
//! Many public-domain Nepali `.gov.np` PDFs (OAG, MoF, Federal Parliament, modern
//! Nepal Rajpatra) embed subsetted `Kalimati` (or `Mangal` / `Kokila` / `NotoSansDevanagari`)
//! Type0 CIDFonts with either:
//! - a **missing** `/ToUnicode` CMap stream,
//! - an **incomplete or corrupted** `/ToUnicode` CMap (dropping conjuncts, mapping glyphs
//!   to `\u{FFFD}` / NUL / PUA `U+E000..=U+F8FF`), or
//! - **visual-order Devanagari sequences** such as pre-base `ि` (`U+093F`) before a consonant
//!   cluster or post-base `e-matra + repha` (`े` + `र्` / `र्` + `े`) emitted by shaped glyphs.
//!
//! This module recovers `CID -> GID -> Unicode` purely in Rust (100% `wasm32-unknown-unknown`
//! compatible, zero `unsafe`) by inspecting `/CIDToGIDMap` and inverting the embedded
//! `/FontFile2` TrueType font's `cmap`, OpenType `GSUB`, and `post` v2.0 glyph-name tables.

use akshar_transcode::{contains_devanagari, is_devanagari, strip_subset_prefix};
use akshar_types::CmapHealth;
use lopdf::{Dictionary, Document, Object};
use rustybuzz::ttf_parser::{
    self, Face, GlyphId, Tag,
    gsub::SubstitutionSubtable,
    opentype_layout::{Coverage, LookupIndex},
};
use std::collections::{HashMap, HashSet};

/// Internal sentinel emitted during Type0 CID decoding for a visually pre-positioned
/// short-i matra (`ि`, `U+093F`) that must be reordered after its host consonant cluster.
/// Always resolved before leaving extraction.
pub(crate) const PRE_I_MARK: char = '\u{E03F}';

/// Internal sentinel emitted during Type0 CID decoding for a visually post-positioned
/// repha (`र्`) glyph (from OpenType `rphf` or `eMatra_reph` ligatures) that must be
/// reordered before its host consonant cluster. Always resolved before leaving extraction.
pub(crate) const REPH_MARK: char = '\u{E052}';

/// Parsed `/CIDToGIDMap` from a descendant `CIDFontType2` dictionary.
#[derive(Debug, Clone)]
pub enum CidToGidMap {
    /// `/CIDToGIDMap /Identity` (or omitted, which defaults to Identity for CIDFontType2).
    Identity,
    /// Explicit big-endian `u16` GID table indexed by CID.
    Table(Vec<u16>),
}

impl CidToGidMap {
    /// Map a 16-bit PDF CID to a TrueType GID.
    pub fn map(&self, cid: u16) -> Option<u16> {
        match self {
            Self::Identity => Some(cid),
            Self::Table(entries) => entries.get(cid as usize).copied().filter(|&gid| gid != 0),
        }
    }
}

/// Result of decoding a raw 2-byte Type0 CID string with optional embedded-TTF repair.
#[derive(Debug, Clone, Default)]
pub struct DecodedCidRun {
    /// Decoded text (may still contain `PRE_I_MARK` / `REPH_MARK` until finalized across `TJ`).
    pub text: String,
    /// Number of CIDs missing or corrupted in `/ToUnicode` that were recovered via embedded TTF.
    pub recovered_cids: usize,
    /// Number of CIDs that remained unmapped even after embedded-TTF recovery (`\u{FFFD}` emitted).
    pub unresolved_cids: usize,
}

/// Per-font Type0 CIDFont CMap repair state built from the PDF font dictionary and embedded TTF.
#[derive(Debug, Clone)]
pub struct Type0CmapRepair {
    pub is_devanagari_font: bool,
    pub has_to_unicode: bool,
    pub prefer_ttf_over_to_unicode: bool,
    pub ascii_digits_are_devanagari: bool,
    cid_to_gid: CidToGidMap,
    direct_cmap: HashMap<u16, char>,
    gid_to_unicode: HashMap<u16, String>,
}

impl Type0CmapRepair {
    /// Inspect a Type0 font dictionary's descendant `CIDFont`, `/CIDToGIDMap`, and `/FontFile2`
    /// stream to prepare embedded-TTF fallback recovery.
    pub fn from_type0_dict(
        doc: &Document,
        font_dict: &Dictionary,
        base_font: &str,
        has_to_unicode: bool,
    ) -> Self {
        let mut is_devanagari_font = is_devanagari_unicode_font_name(base_font);
        let mut cid_to_gid = CidToGidMap::Identity;
        let mut direct_cmap = HashMap::new();
        let mut gid_to_unicode = HashMap::new();
        let mut ascii_digits_are_devanagari = false;

        if let Some(cid_dict) = resolve_descendant_cid_font(doc, font_dict) {
            if let Some(map) = parse_cid_to_gid_map(doc, cid_dict) {
                cid_to_gid = map;
            }
            if let Some(ttf_bytes) = extract_descendant_fontfile2(doc, cid_dict) {
                let tables = build_ttf_unicode_tables(&ttf_bytes);
                if tables.has_devanagari {
                    is_devanagari_font = true;
                }
                direct_cmap = tables.direct_cmap;
                gid_to_unicode = tables.gid_to_unicode;
                ascii_digits_are_devanagari = tables.ascii_digits_are_devanagari;
            }
        }

        Self {
            is_devanagari_font,
            has_to_unicode,
            prefer_ttf_over_to_unicode: false,
            ascii_digits_are_devanagari,
            cid_to_gid,
            direct_cmap,
            gid_to_unicode,
        }
    }

    /// Cross-check the PDF's `/ToUnicode` CMap against the embedded TTF's own direct `cmap`.
    ///
    /// MS Word's PDF exporter occasionally writes a non-empty, non-PUA `/ToUnicode` CMap for
    /// subsetted Devanagari (e.g. `ABCDEE+Kalimati`) or legacy Nepali (`ABCEEE+Fontasy Himali`)
    /// Type0 fonts that actively contradicts `/FontFile2`'s own `cmap` (mapping `त` to `" "`,
    /// `द`/`ख` to `ि`, `य` to `र्`, `ि` to `क्ष`, or remapping ASCII digits to `"0"`).
    /// When `>= 2` Devanagari `direct_cmap` entries (or `>= 3` ASCII digits on a non-Devanagari
    /// Type0 font) directly contradict `/ToUnicode`, prefer the embedded TTF table first.
    pub fn detect_poisoned_to_unicode(&mut self, to_unicode_map: &HashMap<u16, String>) {
        if to_unicode_map.is_empty()
            || (self.direct_cmap.is_empty() && self.gid_to_unicode.is_empty())
        {
            return;
        }
        let mut dev_contradictions = 0usize;
        let mut ascii_digit_contradictions = 0usize;

        for (&cid, mapped) in to_unicode_map {
            if !is_healthy_to_unicode_value(mapped) {
                continue;
            }
            let Some(gid) = self.cid_to_gid.map(cid) else {
                continue;
            };
            if let Some(&ttf_ch) = self.direct_cmap.get(&gid) {
                if is_devanagari(ttf_ch) {
                    let mut iter = mapped
                        .chars()
                        .filter(|&c| !matches!(c, '\u{200C}' | '\u{200D}'));
                    let agrees =
                        matches!((iter.next(), iter.next()), (Some(c), None) if c == ttf_ch);
                    if !agrees {
                        dev_contradictions += 1;
                    }
                } else if !self.is_devanagari_font && ttf_ch.is_ascii_digit() {
                    let mut iter = mapped.chars();
                    let agrees =
                        matches!((iter.next(), iter.next()), (Some(c), None) if c == ttf_ch);
                    if !agrees {
                        ascii_digit_contradictions += 1;
                    }
                }
            } else if self.is_devanagari_font
                && let Some(recovered) = self.gid_to_unicode.get(&gid)
                && is_unambiguous_gsub_contradiction(recovered, mapped)
            {
                dev_contradictions += 1;
            }
        }

        if dev_contradictions >= 2
            || (!self.is_devanagari_font && ascii_digit_contradictions >= 3)
        {
            self.prefer_ttf_over_to_unicode = true;
        }
    }

    /// Return the CID corresponding to ASCII space (`' '`) according to the embedded TTF's
    /// direct `cmap` when available. Used when `/ToUnicode` is poisoned (e.g. maps `त` to `" "`)
    /// so space-width heuristics never pick a consonant's advance width.
    pub(crate) fn space_cid(&self) -> Option<u16> {
        let space_gid = self
            .direct_cmap
            .iter()
            .find_map(|(&gid, &ch)| (ch == ' ').then_some(gid))?;
        match &self.cid_to_gid {
            CidToGidMap::Identity => Some(space_gid),
            CidToGidMap::Table(entries) => entries
                .iter()
                .enumerate()
                .find_map(|(cid, &gid)| (gid == space_gid).then_some(cid as u16)),
        }
    }

    /// Returns `true` if embedded-TTF fallback mappings were extracted from `/FontFile2`.
    pub fn has_ttf_fallback(&self) -> bool {
        !self.gid_to_unicode.is_empty()
    }

    /// Decode a 2-byte big-endian CID byte slice using `/ToUnicode` first (or embedded TTF first
    /// when `prefer_ttf_over_to_unicode` detected a poisoned `/ToUnicode` CMap), falling back to
    /// embedded-TTF `CID -> GID -> Unicode` recovery for any missing/corrupted CID, and emitting
    /// `\u{FFFD}` for truly unrecoverable CIDs so they are never silently dropped.
    pub fn decode_cid_bytes(
        &self,
        bytes: &[u8],
        to_unicode_map: &HashMap<u16, String>,
    ) -> DecodedCidRun {
        let mut run = DecodedCidRun::default();
        if bytes.len() < 2 || !bytes.len().is_multiple_of(2) {
            return run;
        }

        for chunk in bytes.as_chunks::<2>().0 {
            let cid = u16::from_be_bytes([chunk[0], chunk[1]]);

            if self.prefer_ttf_over_to_unicode {
                // 1. Poisoned /ToUnicode detected: trust embedded TTF (cmap + GSUB + post) first.
                if let Some(gid) = self.cid_to_gid.map(cid)
                    && let Some(recovered) = self.gid_to_unicode.get(&gid)
                {
                    if self.ascii_digits_are_devanagari {
                        push_with_devanagari_digits(&mut run.text, recovered);
                    } else {
                        run.text.push_str(recovered);
                    }
                    let overridden = match to_unicode_map.get(&cid) {
                        None => true,
                        Some(mapped) => {
                            !is_healthy_to_unicode_value(mapped)
                                || !ttf_and_to_unicode_agree(recovered, mapped)
                        }
                    };
                    if overridden {
                        run.recovered_cids += 1;
                    }
                    continue;
                }

                // 2. Fallback to /ToUnicode only when embedded TTF had no mapping for this GID.
                if let Some(mapped) = to_unicode_map.get(&cid)
                    && is_healthy_to_unicode_value(mapped)
                {
                    self.push_to_unicode_value(&mut run.text, mapped);
                    continue;
                }

                run.text.push('\u{FFFD}');
                run.unresolved_cids += 1;
                continue;
            }

            // 1. Try existing /ToUnicode mapping if healthy (non-empty, no FFFD, no NUL, no PUA).
            if let Some(mapped) = to_unicode_map.get(&cid)
                && is_healthy_to_unicode_value(mapped)
            {
                self.push_to_unicode_value(&mut run.text, mapped);
                continue;
            }

            // 2. Fallback: recover via CID -> GID -> embedded TTF (cmap + GSUB + post).
            if let Some(gid) = self.cid_to_gid.map(cid)
                && let Some(recovered) = self.gid_to_unicode.get(&gid)
            {
                if self.ascii_digits_are_devanagari {
                    push_with_devanagari_digits(&mut run.text, recovered);
                } else {
                    run.text.push_str(recovered);
                }
                run.recovered_cids += 1;
                continue;
            }

            // 3. Truly unrecoverable CID: emit replacement character so confidence linter flags it.
            run.text.push('\u{FFFD}');
            run.unresolved_cids += 1;
        }

        run
    }

    fn push_to_unicode_value(&self, out: &mut String, mapped: &str) {
        if self.ascii_digits_are_devanagari && mapped.bytes().any(|b| b.is_ascii_digit()) {
            let mut remapped = String::with_capacity(mapped.len() * 3);
            push_with_devanagari_digits(&mut remapped, mapped);
            if self.is_devanagari_font {
                push_normalized_cmap_glyph(out, &remapped);
            } else {
                out.push_str(&remapped);
            }
        } else if self.is_devanagari_font {
            push_normalized_cmap_glyph(out, mapped);
        } else {
            out.push_str(mapped);
        }
    }

    /// Compute the `CmapHealth` summary for a font given cumulative recovered/unresolved counts.
    pub fn classify_health(&self, recovered_cids: usize, unresolved_cids: usize) -> CmapHealth {
        if unresolved_cids > 0 {
            CmapHealth::UnresolvedCids
        } else if recovered_cids > 0 {
            if self.has_to_unicode {
                CmapHealth::PartialToUnicodeRepaired
            } else {
                CmapHealth::MissingToUnicodeRepaired
            }
        } else {
            CmapHealth::Ok
        }
    }
}

/// Finalize a decoded Type0 span (after assembling any multi-part `TJ` array): resolves visual
/// `PRE_I_MARK`/`REPH_MARK` sentinels and repairs Kalimati visual-order Devanagari sequences.
///
/// When `repair_word_final_reph` is `false`, Pass 5 (`repair_word_final_matra_reph`) is skipped
/// so valid clean-Unicode 2-consonant Nepali verbs ending in `<top_matra> + र्` (`बेहोर्`, `निचोर्`,
/// `चिथोर्`, `नहेर्`) are never rewritten.
pub fn finalize_decoded_cid_text_with_options(
    raw: &str,
    is_devanagari_font: bool,
    repair_word_final_reph: bool,
) -> String {
    if is_devanagari_font
        || raw.contains(PRE_I_MARK)
        || raw.contains(REPH_MARK)
        || contains_devanagari(raw)
    {
        normalize_kalimati_devanagari_with_options(raw, repair_word_final_reph)
    } else {
        raw.to_string()
    }
}

/// Finalize a decoded Type0 span with all Kalimati repair passes enabled (including Pass 5).
pub fn finalize_decoded_cid_text(raw: &str, is_devanagari_font: bool) -> String {
    finalize_decoded_cid_text_with_options(raw, is_devanagari_font, true)
}

/// Returns `true` when `raw_font_name` refers to a known Unicode Devanagari font family
/// (such as `Kalimati`, `Mangal`, `Kokila`, `NotoSansDevanagari`, `Mukta`, `Annapurna`, etc.).
pub fn is_devanagari_unicode_font_name(raw_font_name: &str) -> bool {
    let clean = strip_subset_prefix(raw_font_name);
    let compact: String = clean
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if compact.is_empty() {
        return false;
    }
    compact.contains("kalimati")
        || compact.contains("devanagari")
        || compact.contains("mangal")
        || compact.contains("kokila")
        || compact.contains("aparajita")
        || compact.contains("utsaah")
        || compact.contains("mukta")
        || compact.contains("lohit")
        || compact.contains("annapurna")
        || compact.contains("nirmala")
        || compact.contains("kohinoor")
        || compact.contains("siddhanta")
        || compact.contains("chandas")
        || compact.contains("gargi")
        || compact.contains("samanata")
        || compact.contains("shobhika")
        || compact.contains("tirodevanagari")
        || compact.contains("sanskrit2003")
        || compact.contains("poppins")
}

/// Returns `true` if a `/ToUnicode` value is valid and does not require embedded-TTF repair.
fn is_healthy_to_unicode_value(val: &str) -> bool {
    if val.is_empty() {
        return false;
    }
    !val.chars()
        .any(|c| c == '\u{FFFD}' || c == '\u{0000}' || ('\u{E000}'..='\u{F8FF}').contains(&c))
}

/// Append a single-CID `/ToUnicode` value for a Devanagari font, tagging standalone or
/// matra-combined visual repha ligatures (`"र्"`, `"ेर्"`, `"र्े"`, etc.) with `REPH_MARK`
/// so logical reordering places `र्` before the host consonant cluster without affecting
/// multi-CID logical sequences like `हेर्नु` or `कार्की`.
/// Returns `true` when a GSUB/post-recovered glyph unambiguously contradicts a
/// `/ToUnicode` CMap entry (e.g., `iMatra.wide` mapped to `"न"` or `"र"`,
/// `reph` / `eMatra_reph` mapped to `"ा"`, or half-consonant `न्` / conjunct `न्म`
/// mapped to `"ध"` / `"धम"`).
fn is_unambiguous_gsub_contradiction(recovered: &str, to_unicode: &str) -> bool {
    if recovered.is_empty() {
        return false;
    }
    let rec_has_dev = contains_devanagari(recovered)
        || recovered.contains(PRE_I_MARK)
        || recovered.contains(REPH_MARK);
    if !rec_has_dev {
        return false;
    }
    if to_unicode.trim().is_empty() {
        return true;
    }
    if recovered.contains(PRE_I_MARK) && !to_unicode.contains('\u{093F}') {
        return true;
    }
    if recovered.contains(REPH_MARK)
        && (!to_unicode.contains('\u{0930}') || !to_unicode.contains('\u{094D}'))
    {
        return true;
    }
    if !recovered.contains(PRE_I_MARK) && !recovered.contains(REPH_MARK) {
        // Healthy PDF writers (e.g. krilla / HarfBuzz) often attach a leading reph ("र्")
        // to the host consonant's /ToUnicode entry (e.g. recovered="द" vs mapped="र्दे",
        // recovered="य" vs mapped="र्या"). Strip a leading reph before comparing consonants.
        let effective_map = to_unicode.strip_prefix("\u{0930}\u{094D}").unwrap_or(to_unicode);
        let mut rec_cons = recovered.chars().filter(|&c| is_devanagari_consonant(c));
        let mut map_cons = effective_map.chars().filter(|&c| is_devanagari_consonant(c));
        let first_rec = rec_cons.next();
        if first_rec.is_some() {
            let mut r = first_rec;
            let mut m = map_cons.next();
            while r.is_some() || m.is_some() {
                if r != m {
                    return true;
                }
                r = rec_cons.next();
                m = map_cons.next();
            }
        }
    }
    false
}

fn push_normalized_cmap_glyph(out: &mut String, val: &str) {
    // Single CID mapping directly to repha ("र्")
    if val == "\u{0930}\u{094D}" {
        out.push(REPH_MARK);
        return;
    }
    // Single CID mapping to `<matra/bindu>+र्` (e.g. Kalimati `eMatra_reph` -> "ेर्",
    // or `iMatra_reph` -> "िर्")
    if let Some(prefix) = val.strip_suffix("\u{0930}\u{094D}")
        && !prefix.is_empty()
        && prefix.chars().all(is_devanagari_post_sign)
    {
        for ch in prefix.chars() {
            if ch == '\u{093F}' {
                out.push(PRE_I_MARK);
            } else {
                out.push(ch);
            }
        }
        out.push(REPH_MARK);
        return;
    }
    // Single CID mapping to `र्+<matra/bindu>` (e.g. broken CMap `eMatra_reph` -> "र्े",
    // or `iMatra_reph` -> "र्ि")
    if let Some(suffix) = val.strip_prefix("\u{0930}\u{094D}")
        && !suffix.is_empty()
        && suffix.chars().all(is_devanagari_post_sign)
    {
        for ch in suffix.chars() {
            if ch == '\u{093F}' {
                out.push(PRE_I_MARK);
            } else {
                out.push(ch);
            }
        }
        out.push(REPH_MARK);
        return;
    }
    out.push_str(val);
}

/// Compare a TTF-recovered glyph string (which may carry `PRE_I_MARK`/`REPH_MARK`)
/// against a `/ToUnicode` value to detect whether the TTF overrode a contradicting entry.
fn ttf_and_to_unicode_agree(ttf_val: &str, to_unicode_val: &str) -> bool {
    let mut normalized = String::with_capacity(ttf_val.len() + 4);
    for c in ttf_val.chars() {
        if c == PRE_I_MARK {
            normalized.push('\u{093F}');
        } else if c == REPH_MARK {
            normalized.push_str("\u{0930}\u{094D}");
        } else {
            normalized.push(c);
        }
    }
    normalized == to_unicode_val
}

/// Append `s` to `out`, converting ASCII digits `0..=9` to Devanagari digits `०..=९`.
pub(crate) fn push_with_devanagari_digits(out: &mut String, s: &str) {
    for c in s.chars() {
        if c.is_ascii_digit() {
            let dev = char::from_u32('०' as u32 + (c as u32 - '0' as u32)).unwrap_or(c);
            out.push(dev);
        } else {
            out.push(c);
        }
    }
}

/// Detect whether a TrueType font's ASCII digit slots (`U+0030..=U+0039`) visually draw the
/// same Devanagari numerals as its Devanagari digit slots (`U+0966..=U+096F`) — as in `Kalimati`
/// — by comparing glyph bounding boxes directly in the embedded TTF.
///
/// Fonts with genuine Latin numerals at `0..=9` (like `NotoSansDevanagari`, `Mangal`, `Times`)
/// have completely distinct glyph widths, heights, and descenders and return `false`.
pub(crate) fn ttf_ascii_digits_are_devanagari(ttf_bytes: &[u8]) -> bool {
    let Ok(face) = Face::parse(ttf_bytes, 0) else {
        return false;
    };
    face_ascii_digits_are_devanagari(&face)
}

fn face_ascii_digits_are_devanagari(face: &Face<'_>) -> bool {
    let mut compared = 0usize;
    let mut matched = 0usize;
    for d in 0u32..10 {
        let Some(ascii_gid) = face.glyph_index(char::from_u32('0' as u32 + d).unwrap()) else {
            continue;
        };
        let Some(deva_gid) = face.glyph_index(char::from_u32('०' as u32 + d).unwrap()) else {
            continue;
        };
        if ascii_gid.0 == 0 || deva_gid.0 == 0 {
            continue;
        }
        let (Some(ab), Some(db)) = (
            face.glyph_bounding_box(ascii_gid),
            face.glyph_bounding_box(deva_gid),
        ) else {
            continue;
        };
        compared += 1;
        let aw = (ab.x_max - ab.x_min).abs() as i32;
        let dw = (db.x_max - db.x_min).abs() as i32;
        let ah = (ab.y_max - ab.y_min).abs() as i32;
        let dh = (db.y_max - db.y_min).abs() as i32;
        let w_tol = (dw / 40).max(12);
        let h_tol = (dh / 40).max(12);
        let y_tol = (dh / 25).max(20);
        if (aw - dw).abs() <= w_tol
            && (ah - dh).abs() <= h_tol
            && (ab.y_min as i32 - db.y_min as i32).abs() <= y_tol
            && (ab.y_max as i32 - db.y_max as i32).abs() <= y_tol
        {
            matched += 1;
        }
    }
    compared >= 3 && matched * 2 >= compared && matched >= 3
}

struct TtfUnicodeTables {
    direct_cmap: HashMap<u16, char>,
    gid_to_unicode: HashMap<u16, String>,
    has_devanagari: bool,
    ascii_digits_are_devanagari: bool,
}

/// Build an inverse `GID -> Unicode` lookup table from an embedded TrueType (`FontFile2`) binary
/// by combining:
/// 1. Direct `cmap` Unicode mappings (`iMatra` `U+093F` tagged with `PRE_I_MARK` for Devanagari),
/// 2. Iterative OpenType `GSUB` inversion (`Single`, `Ligature`, `Alternate`, `Multiple`,
///    `ReverseChainSingle`) with feature awareness (`rphf` -> `REPH_MARK`, `blwf` rakar, skipping `aalt`),
/// 3. TrueType `post` format 2.0 glyph-name parsing (`uni0915`, `ka_virama_ssa`, `dvE_Reph`, etc.).
///
/// Returns `(gid_to_unicode, has_devanagari_coverage)`.
pub fn build_gid_to_unicode_from_ttf(ttf_bytes: &[u8]) -> (HashMap<u16, String>, bool) {
    let tables = build_ttf_unicode_tables(ttf_bytes);
    (tables.gid_to_unicode, tables.has_devanagari)
}

fn build_ttf_unicode_tables(ttf_bytes: &[u8]) -> TtfUnicodeTables {
    let Ok(face) = Face::parse(ttf_bytes, 0) else {
        return TtfUnicodeTables {
            direct_cmap: HashMap::new(),
            gid_to_unicode: HashMap::new(),
            has_devanagari: false,
            ascii_digits_are_devanagari: false,
        };
    };

    let mut direct_cmap: HashMap<u16, char> = HashMap::new();
    let mut pua_fallback_cmap: HashMap<u16, char> = HashMap::new();

    if let Some(cmap) = face.tables().cmap {
        // Pass 1: Unicode subtables (platform 0 or Windows 3/1, 3/10)
        for subtable in cmap.subtables {
            if !subtable.is_unicode() {
                continue;
            }
            subtable.codepoints(|cp| {
                let Some(ch) = char::from_u32(cp) else {
                    return;
                };
                if ch == '\u{0000}' || ch == '\u{FFFD}' {
                    return;
                }
                let Some(gid) = subtable.glyph_index(cp) else {
                    return;
                };
                if gid.0 == 0 {
                    return;
                }
                if ('\u{E000}'..='\u{F8FF}').contains(&ch) {
                    pua_fallback_cmap.entry(gid.0).or_insert(ch);
                    return;
                }
                match direct_cmap.get(&gid.0).copied() {
                    None => {
                        direct_cmap.insert(gid.0, ch);
                    }
                    Some(existing) if prefer_codepoint(ch, existing) => {
                        direct_cmap.insert(gid.0, ch);
                    }
                    _ => {}
                }
            });
        }
    }

    let has_devanagari = direct_cmap.values().any(|&c| is_devanagari(c));

    let mut gid_to_unicode: HashMap<u16, String> = HashMap::with_capacity(direct_cmap.len() * 2);
    for (&gid, &ch) in &direct_cmap {
        if has_devanagari && ch == '\u{093F}' {
            // In a visual TrueType glyph stream, `ि` (`U+093F`) sits before its host cluster.
            gid_to_unicode.insert(gid, PRE_I_MARK.to_string());
        } else {
            gid_to_unicode.insert(gid, ch.to_string());
        }
    }

    // Parse `post` format 2.0 glyph names once; use them both for:
    // - Pre-GSUB semantic anchors: deletion placeholders (`NullMark` -> `""`) and contextual
    //   pre-base `iMatra` ligatures (`iMatra_reph`, `iMatra_anusvara`, `dvI_Reph`) where a
    //   Chained Contextual `SingleSubst` alone cannot see the absorbed mark.
    // - Post-GSUB fallback: any remaining GIDs when `GSUB` is stripped by a PDF subsetter.
    let post_names = parse_post_v2_glyph_names(ttf_bytes);
    if !post_names.is_empty() {
        for (gid_idx, name) in post_names.iter().enumerate() {
            let gid = gid_idx as u16;
            if gid == 0 || gid_to_unicode.contains_key(&gid) || name.is_empty() {
                continue;
            }
            if is_null_mark_glyph_name(name) {
                gid_to_unicode.insert(gid, String::new());
            } else if is_contextual_imatra_combo_name(name)
                && let Some(decoded) = parse_devanagari_glyph_name(name)
            {
                gid_to_unicode.insert(gid, decoded);
            }
        }
    }

    // Layer 2: OpenType GSUB inversion (fixed-point propagation across chained Devanagari lookups)
    if let Some(gsub) = face.tables().gsub {
        // Structurally detect GSUB deletion-sink glyphs (like `NullMark` when `post` is stripped):
        // non-cmap glyphs with zero outline and zero advance width targeted by >= 2 distinct
        // `SingleSubst` inputs map to `""` so one mark never hijacks another.
        detect_structural_null_marks(&face, &gsub, &mut gid_to_unicode);

        let mut rphf_lookups: HashSet<LookupIndex> = HashSet::new();
        let mut blwf_lookups: HashSet<LookupIndex> = HashSet::new();
        let mut core_lookups: HashSet<LookupIndex> = HashSet::new();
        let mut aalt_only_lookups: HashSet<LookupIndex> = HashSet::new();
        let mut non_aalt_lookups: HashSet<LookupIndex> = HashSet::new();

        for feature in gsub.features {
            let tag = feature.tag.to_bytes();
            let is_aalt = &tag == b"aalt";
            let is_rphf = &tag == b"rphf";
            let is_blwf = &tag == b"blwf" || &tag == b"rkrf" || &tag == b"vatu";
            let is_core = matches!(
                &tag,
                b"locl"
                    | b"nukt"
                    | b"akhn"
                    | b"rphf"
                    | b"rkrf"
                    | b"pref"
                    | b"blwf"
                    | b"abvf"
                    | b"half"
                    | b"pstf"
                    | b"vatu"
                    | b"cjct"
                    | b"init"
                    | b"pres"
                    | b"abvs"
                    | b"blws"
                    | b"psts"
                    | b"haln"
                    | b"calt"
                    | b"ccmp"
                    | b"liga"
                    | b"rlig"
            );
            for li in feature.lookup_indices {
                if is_rphf {
                    rphf_lookups.insert(li);
                }
                if is_blwf {
                    blwf_lookups.insert(li);
                }
                if is_core {
                    core_lookups.insert(li);
                }
                if is_aalt {
                    aalt_only_lookups.insert(li);
                } else {
                    non_aalt_lookups.insert(li);
                }
            }
        }
        // Only exclude lookups that belong *exclusively* to `aalt`.
        aalt_only_lookups.retain(|li| !non_aalt_lookups.contains(li));

        // Collect child lookups referenced by Context / ChainContext rules inside core lookups
        // so contextual single/ligature substitutions (like width-selected `iMatra` or `reph`
        // variants) are included in the core pass.
        let total_lookups = gsub.lookups.len();
        let mut ordered_lookups: Vec<LookupIndex> = Vec::with_capacity(total_lookups as usize);
        let mut seen: HashSet<LookupIndex> = HashSet::new();

        // Priority 1: `rphf` and `blwf` first so `reph` -> `REPH_MARK` and `rakar` -> `्र`
        // are established before `abvs`/`pres`/`cjct` ligatures combine them.
        for li in 0..total_lookups {
            if (rphf_lookups.contains(&li) || blwf_lookups.contains(&li)) && seen.insert(li) {
                ordered_lookups.push(li);
            }
        }
        // Priority 2: remaining core Devanagari shaping features.
        for li in 0..total_lookups {
            if core_lookups.contains(&li) && seen.insert(li) {
                ordered_lookups.push(li);
            }
        }
        // Priority 3: all other non-`aalt` lookups (includes contextual child lookups).
        for li in 0..total_lookups {
            if !aalt_only_lookups.contains(&li) && seen.insert(li) {
                ordered_lookups.push(li);
            }
        }

        // Fixed-point GSUB inversion (up to 8 passes for multi-stage conjuncts & matra+reph).
        for _round in 0..8 {
            let mut inserted = 0usize;
            for &li in &ordered_lookups {
                let Some(lookup) = gsub.lookups.get(li) else {
                    continue;
                };
                let is_rphf = rphf_lookups.contains(&li);
                let is_blwf = blwf_lookups.contains(&li);

                for subtable in lookup.subtables.into_iter::<SubstitutionSubtable<'_>>() {
                    inserted += apply_gsub_subtable_inverse(
                        subtable,
                        is_rphf,
                        is_blwf,
                        has_devanagari,
                        &mut gid_to_unicode,
                    );
                }
            }
            if inserted == 0 {
                break;
            }
        }
    }

    // Layer 3: TrueType `post` format 2.0 glyph names fallback (essential when GSUB is stripped).
    if !post_names.is_empty() {
        for (gid_idx, name) in post_names.iter().enumerate() {
            let gid = gid_idx as u16;
            if gid == 0 || gid_to_unicode.contains_key(&gid) || name.is_empty() {
                continue;
            }
            if let Some(decoded) = parse_devanagari_glyph_name(name) {
                gid_to_unicode.insert(gid, decoded);
            }
        }
    }

    // If `post` names revealed Devanagari even when `cmap` was sparse, propagate coverage flag.
    let final_has_dev = has_devanagari
        || gid_to_unicode
            .values()
            .any(|v| contains_devanagari(v) || v.contains(PRE_I_MARK) || v.contains(REPH_MARK));
    let ascii_digits_are_devanagari = final_has_dev && face_ascii_digits_are_devanagari(&face);

    TtfUnicodeTables {
        direct_cmap,
        gid_to_unicode,
        has_devanagari: final_has_dev,
        ascii_digits_are_devanagari,
    }
}

fn is_null_mark_glyph_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "nullmark" | "null" | ".null" | "del" | "deleted" | "empty" | "emptyglyph"
    )
}

fn is_contextual_imatra_combo_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    (lower.starts_with("imatra_") || lower.starts_with("dvi_"))
        && (lower.contains("reph") || lower.contains("anusvara") || lower.contains("candrabindu"))
}

fn detect_structural_null_marks(
    face: &Face<'_>,
    gsub: &ttf_parser::opentype_layout::LayoutTable<'_>,
    gid_to_unicode: &mut HashMap<u16, String>,
) {
    let mut incoming: HashMap<u16, HashSet<u16>> = HashMap::new();
    for li in 0..gsub.lookups.len() {
        let Some(lookup) = gsub.lookups.get(li) else {
            continue;
        };
        for subtable in lookup.subtables.into_iter::<SubstitutionSubtable<'_>>() {
            if let SubstitutionSubtable::Single(single) = subtable {
                use ttf_parser::gsub::SingleSubstitution;
                match single {
                    SingleSubstitution::Format1 { coverage, delta } => {
                        for (_, in_gid) in coverage_glyphs(coverage) {
                            let out_gid = in_gid.0.wrapping_add(delta as u16);
                            if out_gid != 0 && !gid_to_unicode.contains_key(&out_gid) {
                                incoming.entry(out_gid).or_default().insert(in_gid.0);
                            }
                        }
                    }
                    SingleSubstitution::Format2 {
                        coverage,
                        substitutes,
                    } => {
                        for (cov_idx, in_gid) in coverage_glyphs(coverage) {
                            if let Some(out_gid) = substitutes.get(cov_idx)
                                && out_gid.0 != 0
                                && !gid_to_unicode.contains_key(&out_gid.0)
                            {
                                incoming.entry(out_gid.0).or_default().insert(in_gid.0);
                            }
                        }
                    }
                }
            }
        }
    }

    for (out_gid, sources) in incoming {
        if sources.len() >= 2
            && face.glyph_bounding_box(GlyphId(out_gid)).is_none()
            && face.glyph_hor_advance(GlyphId(out_gid)) == Some(0)
        {
            gid_to_unicode.insert(out_gid, String::new());
        }
    }
}

fn prefer_codepoint(candidate: char, existing: char) -> bool {
    if candidate == ' ' && existing != ' ' {
        return true;
    }
    if existing == ' ' {
        return false;
    }
    let cand_dev = is_devanagari(candidate);
    let exist_dev = is_devanagari(existing);
    if cand_dev != exist_dev {
        return cand_dev;
    }
    (candidate as u32) < (existing as u32)
}

fn apply_gsub_subtable_inverse(
    subtable: SubstitutionSubtable<'_>,
    is_rphf: bool,
    is_blwf: bool,
    has_devanagari: bool,
    gid_to_unicode: &mut HashMap<u16, String>,
) -> usize {
    let mut inserted = 0usize;
    match subtable {
        SubstitutionSubtable::Ligature(lig_sub) => {
            for (cov_idx, first_gid) in coverage_glyphs(lig_sub.coverage) {
                let Some(lig_set) = lig_sub.ligature_sets.get(cov_idx) else {
                    continue;
                };
                for lig in lig_set {
                    let out_gid = lig.glyph.0;
                    if out_gid == 0 || gid_to_unicode.contains_key(&out_gid) {
                        continue;
                    }
                    let Some(first_str) = gid_to_unicode.get(&first_gid.0) else {
                        continue;
                    };
                    let mut combined = String::with_capacity(first_str.len() + 8);
                    combined.push_str(first_str);
                    let mut all_known = true;
                    for comp in lig.components {
                        if let Some(s) = gid_to_unicode.get(&comp.0) {
                            combined.push_str(s);
                        } else {
                            all_known = false;
                            break;
                        }
                    }
                    if !all_known || combined.is_empty() {
                        continue;
                    }

                    let value = if has_devanagari && is_rphf && combined == "\u{0930}\u{094D}" {
                        REPH_MARK.to_string()
                    } else if has_devanagari && is_blwf && combined == "\u{0930}\u{094D}" {
                        // Indic v1 `deva` blwf ligates `[र, ्]` into subjoined rakar (`्र`).
                        "\u{094D}\u{0930}".to_string()
                    } else {
                        combined
                    };
                    gid_to_unicode.insert(out_gid, value);
                    inserted += 1;
                }
            }
        }
        SubstitutionSubtable::Single(single) => {
            use ttf_parser::gsub::SingleSubstitution;
            match single {
                SingleSubstitution::Format1 { coverage, delta } => {
                    for (_, in_gid) in coverage_glyphs(coverage) {
                        let out_gid = in_gid.0.wrapping_add(delta as u16);
                        if out_gid == 0 || gid_to_unicode.contains_key(&out_gid) {
                            continue;
                        }
                        if let Some(val) = gid_to_unicode.get(&in_gid.0).cloned() {
                            gid_to_unicode.insert(out_gid, val);
                            inserted += 1;
                        }
                    }
                }
                SingleSubstitution::Format2 {
                    coverage,
                    substitutes,
                } => {
                    for (cov_idx, in_gid) in coverage_glyphs(coverage) {
                        let Some(out_gid) = substitutes.get(cov_idx) else {
                            continue;
                        };
                        if out_gid.0 == 0 || gid_to_unicode.contains_key(&out_gid.0) {
                            continue;
                        }
                        if let Some(val) = gid_to_unicode.get(&in_gid.0).cloned() {
                            gid_to_unicode.insert(out_gid.0, val);
                            inserted += 1;
                        }
                    }
                }
            }
        }
        SubstitutionSubtable::Alternate(alt) => {
            for (cov_idx, in_gid) in coverage_glyphs(alt.coverage) {
                let Some(val) = gid_to_unicode.get(&in_gid.0).cloned() else {
                    continue;
                };
                let Some(alt_set) = alt.alternate_sets.get(cov_idx) else {
                    continue;
                };
                for alt_gid in alt_set.alternates {
                    if alt_gid.0 != 0 && !gid_to_unicode.contains_key(&alt_gid.0) {
                        gid_to_unicode.insert(alt_gid.0, val.clone());
                        inserted += 1;
                    }
                }
            }
        }
        SubstitutionSubtable::Multiple(mult) => {
            for (cov_idx, in_gid) in coverage_glyphs(mult.coverage) {
                let Some(val) = gid_to_unicode.get(&in_gid.0).cloned() else {
                    continue;
                };
                let Some(seq) = mult.sequences.get(cov_idx) else {
                    continue;
                };
                if seq.substitutes.len() == 1
                    && let Some(out_gid) = seq.substitutes.get(0)
                    && out_gid.0 != 0
                    && !gid_to_unicode.contains_key(&out_gid.0)
                {
                    gid_to_unicode.insert(out_gid.0, val);
                    inserted += 1;
                }
            }
        }
        SubstitutionSubtable::ReverseChainSingle(rev) => {
            for (cov_idx, in_gid) in coverage_glyphs(rev.coverage) {
                let Some(out_gid) = rev.substitutes.get(cov_idx) else {
                    continue;
                };
                if out_gid.0 == 0 || gid_to_unicode.contains_key(&out_gid.0) {
                    continue;
                }
                if let Some(val) = gid_to_unicode.get(&in_gid.0).cloned() {
                    gid_to_unicode.insert(out_gid.0, val);
                    inserted += 1;
                }
            }
        }
        SubstitutionSubtable::Context(_) | SubstitutionSubtable::ChainContext(_) => {
            // Contextual subtables delegate actual glyph replacements to child lookups in
            // `gsub.lookups`, which are already processed directly in our fixed-point loop.
        }
    }
    inserted
}

/// Enumerate `(coverage_index, GlyphId)` pairs from an OpenType `Coverage` table.
fn coverage_glyphs(coverage: Coverage<'_>) -> Vec<(u16, GlyphId)> {
    let mut out = Vec::new();
    match coverage {
        Coverage::Format1 { glyphs } => {
            out.reserve(glyphs.len() as usize);
            for (i, gid) in glyphs.into_iter().enumerate() {
                out.push((i as u16, gid));
            }
        }
        Coverage::Format2 { records } => {
            for rec in records {
                let start = rec.start.0;
                let end = rec.end.0;
                if end < start {
                    continue;
                }
                for offset in 0..=(end - start) {
                    if let Some(cov_idx) = rec.value.checked_add(offset) {
                        out.push((cov_idx, GlyphId(start + offset)));
                    }
                }
            }
        }
    }
    out
}

/// Pure-Rust TrueType `post` format 2.0 glyph-name table parser (zero unsafe, `wasm32`-safe).
fn parse_post_v2_glyph_names(ttf_bytes: &[u8]) -> Vec<String> {
    let Ok(raw_face) = ttf_parser::RawFace::parse(ttf_bytes, 0) else {
        return Vec::new();
    };
    let Some(post) = raw_face.table(Tag::from_bytes(b"post")) else {
        return Vec::new();
    };
    if post.len() < 34 {
        return Vec::new();
    }
    let version = u32::from_be_bytes([post[0], post[1], post[2], post[3]]);
    if version != 0x0002_0000 {
        return Vec::new();
    }
    let num_glyphs = u16::from_be_bytes([post[32], post[33]]) as usize;
    let idx_end = 34 + num_glyphs * 2;
    if idx_end > post.len() {
        return Vec::new();
    }

    // Parse Pascal strings after the glyphNameIndex array
    let mut extra_names: Vec<String> = Vec::new();
    let mut cursor = idx_end;
    while cursor < post.len() {
        let len = post[cursor] as usize;
        cursor += 1;
        if cursor + len > post.len() {
            break;
        }
        extra_names.push(String::from_utf8_lossy(&post[cursor..cursor + len]).to_string());
        cursor += len;
    }

    let mut result = Vec::with_capacity(num_glyphs);
    for i in 0..num_glyphs {
        let off = 34 + i * 2;
        let name_idx = u16::from_be_bytes([post[off], post[off + 1]]) as usize;
        if name_idx >= 258 {
            let s = extra_names
                .get(name_idx - 258)
                .cloned()
                .unwrap_or_default();
            result.push(s);
        } else {
            result.push(mac_standard_glyph_name(name_idx).unwrap_or_default().to_string());
        }
    }
    result
}

fn mac_standard_glyph_name(idx: usize) -> Option<&'static str> {
    // Minimal subset of standard Mac glyph indices (3..97 correspond to ASCII 0x20..0x7E)
    match idx {
        3 => Some("space"),
        4..=97 => {
            // Standard Mac order for indices 4..=97 matches ASCII 0x21..=0x7E
            const TABLE: [&str; 94] = [
                "exclam", "quotedbl", "numbersign", "dollar", "percent", "ampersand",
                "quotesingle", "parenleft", "parenright", "asterisk", "plus", "comma",
                "hyphen", "period", "slash", "zero", "one", "two", "three", "four", "five",
                "six", "seven", "eight", "nine", "colon", "semicolon", "less", "equal",
                "greater", "question", "at", "A", "B", "C", "D", "E", "F", "G", "H", "I", "J",
                "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
                "bracketleft", "backslash", "bracketright", "asciicircum", "underscore",
                "grave", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n",
                "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "braceleft", "bar",
                "braceright", "asciitilde",
            ];
            Some(TABLE[idx - 4])
        }
        _ => None,
    }
}

/// Parse standard Adobe/Google/Microsoft/Kalimati Devanagari & AGL glyph names into Unicode.
///
/// Examples:
/// - `uni0915` -> `"क"`, `uni0915094D0937` -> `"क्ष"`
/// - `ka_virama_ssa`, `dvK_SSA`, `k_ssa-deva` -> `"क्ष"`
/// - `eMatra_reph`, `dvE_Reph`, `eMatra_reph-deva` -> `"े\u{E052}"`
/// - `iMatra.wide`, `dvI.1`, `uni093F.alt` -> `"\u{E03F}"`
/// - `ka.half`, `dvKA.half` -> `"क्"`
pub fn parse_devanagari_glyph_name(raw_name: &str) -> Option<String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || trimmed == ".notdef" || trimmed == ".null" {
        return None;
    }

    // Split optional `.variant` suffix (e.g. `.half`, `.wide`, `.1`, `.loclNEP`)
    let (stem_raw, dot_suffix) = match trimmed.split_once('.') {
        Some((s, suf)) => (s, Some(suf)),
        None => (trimmed, None),
    };
    let is_half_suffix = dot_suffix.is_some_and(|s| {
        let lower = s.to_ascii_lowercase();
        lower == "half" || lower.starts_with("half")
    });

    // Strip trailing `-deva` or `_deva` script tag (Google/Noto/Kalimati naming)
    let stem = stem_raw
        .strip_suffix("-deva")
        .or_else(|| stem_raw.strip_suffix("_deva"))
        .or_else(|| stem_raw.strip_suffix("-dev"))
        .unwrap_or(stem_raw);

    // Strip leading `dv` Adobe/Noto Devanagari prefix (only when followed by uppercase or known stem)
    let (had_dv_prefix, stem_body) = if let Some(rest) = stem.strip_prefix("dv")
        && rest.chars().next().is_some_and(|c| c.is_ascii_uppercase())
    {
        (true, rest)
    } else {
        (false, stem)
    };

    // Fast path: single ASCII letter or AGL punctuation
    if !had_dv_prefix
        && !is_half_suffix
        && let Some(agl) = agl_basic_glyph(stem_body)
    {
        return Some(agl.to_string());
    }

    // Split ligature components on `_` (e.g. `ka_virama_ssa`, `uni0915_uni094D_uni0937`, `E_Reph`)
    let parts: Vec<&str> = stem_body.split('_').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }

    let mut out = String::new();
    for (idx, part) in parts.iter().enumerate() {
        if let Some(hex_decoded) = parse_uni_hex_component(part) {
            for ch in hex_decoded.chars() {
                if ch == '\u{093F}' {
                    out.push(PRE_I_MARK);
                } else {
                    out.push(ch);
                }
            }
            continue;
        }
        if let Some(dev_piece) = parse_devanagari_name_token(part, had_dv_prefix, idx + 1 < parts.len())
        {
            out.push_str(dev_piece);
            continue;
        }
        return None;
    }

    if is_half_suffix && out.chars().last().is_some_and(is_devanagari_consonant) {
        out.push('\u{094D}');
    }

    if out.is_empty() { None } else { Some(out) }
}

fn parse_uni_hex_component(tok: &str) -> Option<String> {
    if let Some(hex) = tok.strip_prefix("uni")
        && hex.len() >= 4
        && hex.len().is_multiple_of(4)
        && hex.chars().all(|c| c.is_ascii_hexdigit())
    {
        let mut s = String::new();
        for i in (0..hex.len()).step_by(4) {
            let cp = u32::from_str_radix(&hex[i..i + 4], 16).ok()?;
            let ch = char::from_u32(cp)?;
            if ('\u{E000}'..='\u{F8FF}').contains(&ch) || ch == '\u{FFFD}' {
                return None;
            }
            s.push(ch);
        }
        return Some(s);
    }
    if let Some(hex) = tok.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && hex.chars().all(|c| c.is_ascii_hexdigit())
    {
        let cp = u32::from_str_radix(hex, 16).ok()?;
        let ch = char::from_u32(cp)?;
        if ('\u{E000}'..='\u{F8FF}').contains(&ch) || ch == '\u{FFFD}' {
            return None;
        }
        return Some(ch.to_string());
    }
    None
}

fn agl_basic_glyph(name: &str) -> Option<&'static str> {
    if name.len() == 1 {
        let b = name.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return match b {
                b'A' => Some("A"), b'B' => Some("B"), b'C' => Some("C"), b'D' => Some("D"),
                b'E' => Some("E"), b'F' => Some("F"), b'G' => Some("G"), b'H' => Some("H"),
                b'I' => Some("I"), b'J' => Some("J"), b'K' => Some("K"), b'L' => Some("L"),
                b'M' => Some("M"), b'N' => Some("N"), b'O' => Some("O"), b'P' => Some("P"),
                b'Q' => Some("Q"), b'R' => Some("R"), b'S' => Some("S"), b'T' => Some("T"),
                b'U' => Some("U"), b'V' => Some("V"), b'W' => Some("W"), b'X' => Some("X"),
                b'Y' => Some("Y"), b'Z' => Some("Z"), b'a' => Some("a"), b'b' => Some("b"),
                b'c' => Some("c"), b'd' => Some("d"), b'e' => Some("e"), b'f' => Some("f"),
                b'g' => Some("g"), b'h' => Some("h"), b'i' => Some("i"), b'j' => Some("j"),
                b'k' => Some("k"), b'l' => Some("l"), b'm' => Some("m"), b'n' => Some("n"),
                b'o' => Some("o"), b'p' => Some("p"), b'q' => Some("q"), b'r' => Some("r"),
                b's' => Some("s"), b't' => Some("t"), b'u' => Some("u"), b'v' => Some("v"),
                b'w' => Some("w"), b'x' => Some("x"), b'y' => Some("y"), b'z' => Some("z"),
                _ => None,
            };
        }
    }
    match name {
        "space" | "uni0020" => Some(" "),
        "period" => Some("."),
        "comma" => Some(","),
        "colon" => Some(":"),
        "semicolon" => Some(";"),
        "hyphen" | "minus" => Some("-"),
        "endash" => Some("–"),
        "emdash" => Some("—"),
        "slash" => Some("/"),
        "parenleft" => Some("("),
        "parenright" => Some(")"),
        "bracketleft" => Some("["),
        "bracketright" => Some("]"),
        "percent" => Some("%"),
        "plus" => Some("+"),
        "equal" => Some("="),
        "question" => Some("?"),
        "exclam" => Some("!"),
        "zero" => Some("0"),
        "one" => Some("1"),
        "two" => Some("2"),
        "three" => Some("3"),
        "four" => Some("4"),
        "five" => Some("5"),
        "six" => Some("6"),
        "seven" => Some("7"),
        "eight" => Some("8"),
        "nine" => Some("9"),
        _ => None,
    }
}

fn parse_devanagari_name_token(
    tok: &str,
    had_dv_prefix: bool,
    has_following_part: bool,
) -> Option<&'static str> {
    let lower = tok.to_ascii_lowercase();
    match lower.as_str() {
        // Reph & Rakar & Halant/Virama
        "reph" | "repha" => Some("\u{E052}"),
        "rakar" | "vattu" => Some("\u{094D}\u{0930}"),
        "virama" | "halant" => Some("\u{094D}"),
        "nukta" => Some("\u{093C}"),
        "anusvara" | "bindu" => Some("\u{0902}"),
        "candrabindu" | "chandrabindu" => Some("\u{0901}"),
        "visarga" => Some("\u{0903}"),
        "danda" => Some("।"),
        "ddanda" | "doubledanda" => Some("॥"),

        // Matras (both Adobe `dvE` / `dvII` and Noto/Kalimati `eMatra` / `iiMatra`)
        "aamatra" | "m_aa" => Some("ा"),
        "imatra" | "m_i" => Some("\u{E03F}"),
        "iimatra" | "m_ii" => Some("ी"),
        "umatra" | "m_u" => Some("ु"),
        "uumatra" | "m_uu" => Some("ू"),
        "rmatra" | "rvocalicmatra" | "m_vr" => Some("ृ"),
        "ematra" | "m_e" => Some("े"),
        "aimatra" | "m_ai" => Some("ै"),
        "omatra" | "m_o" => Some("ो"),
        "aumatra" | "m_au" => Some("ौ"),

        // Adobe `dv`-prefixed short matra tokens (`dvE_Reph`, `dvI`, `dvII_Reph`, `dvAA`, `dvO`)
        "e" if had_dv_prefix => Some("े"),
        "ai" if had_dv_prefix => Some("ै"),
        "o" if had_dv_prefix => Some("ो"),
        "au" if had_dv_prefix => Some("ौ"),
        "aa" if had_dv_prefix => Some("ा"),
        "i" if had_dv_prefix => Some("\u{E03F}"),
        "ii" if had_dv_prefix => Some("ी"),
        "u" if had_dv_prefix => Some("ु"),
        "uu" if had_dv_prefix => Some("ू"),

        // Independent vowels
        "a" | "adev" | "avowel" => Some("अ"),
        "aa" | "aavowel" => Some("आ"),
        "i" | "ivowel" => Some("इ"),
        "ii" | "iivowel" => Some("ई"),
        "u" | "uvowel" => Some("उ"),
        "uu" | "uuvowel" => Some("ऊ"),
        "rvocalic" | "ri" => Some("ऋ"),
        "e" | "evowel" => Some("ए"),
        "ai" | "aivowel" => Some("ऐ"),
        "o" | "ovowel" => Some("ओ"),
        "au" | "auvowel" => Some("औ"),

        // Consonants (full forms)
        "ka" => Some("क"),
        "kha" => Some("ख"),
        "ga" => Some("ग"),
        "gha" => Some("घ"),
        "nga" => Some("ङ"),
        "ca" | "cha" if lower == "ca" => Some("च"),
        "cha" => Some("छ"),
        "chha" => Some("छ"),
        "ja" => Some("ज"),
        "jha" => Some("झ"),
        "nya" => Some("ञ"),
        "tta" => Some("ट"),
        "ttha" => Some("ठ"),
        "dda" => Some("ड"),
        "ddha" => Some("ढ"),
        "nna" => Some("ण"),
        "ta" => Some("त"),
        "tha" => Some("थ"),
        "da" => Some("द"),
        "dha" => Some("ध"),
        "na" => Some("न"),
        "pa" => Some("प"),
        "pha" => Some("फ"),
        "ba" => Some("ब"),
        "bha" => Some("भ"),
        "ma" => Some("म"),
        "ya" => Some("य"),
        "ra" => Some("र"),
        "la" => Some("ल"),
        "va" | "wa" => Some("व"),
        "sha" => Some("श"),
        "ssa" => Some("ष"),
        "sa" => Some("स"),
        "ha" => Some("ह"),
        "lla" => Some("ळ"),

        // Common Devanagari conjunct stems (`dvK_SSA`, `k_ssa`, `j_nya`, `t_ra`, `sh_ra`)
        "k" if had_dv_prefix || has_following_part => Some("क्"),
        "kh" if had_dv_prefix || has_following_part => Some("ख्"),
        "g" if had_dv_prefix || has_following_part => Some("ग्"),
        "gh" if had_dv_prefix || has_following_part => Some("घ्"),
        "c" if had_dv_prefix || has_following_part => Some("च्"),
        "j" if had_dv_prefix || has_following_part => Some("ज्"),
        "jh" if had_dv_prefix || has_following_part => Some("झ्"),
        "tt" if had_dv_prefix || has_following_part => Some("ट्"),
        "dd" if had_dv_prefix || has_following_part => Some("ड्"),
        "nn" if had_dv_prefix || has_following_part => Some("ण्"),
        "t" if had_dv_prefix || has_following_part => Some("त्"),
        "th" if had_dv_prefix || has_following_part => Some("थ्"),
        "d" if had_dv_prefix || has_following_part => Some("द्"),
        "dh" if had_dv_prefix || has_following_part => Some("ध्"),
        "n" if had_dv_prefix || has_following_part => Some("न्"),
        "p" if had_dv_prefix || has_following_part => Some("प्"),
        "ph" if had_dv_prefix || has_following_part => Some("फ्"),
        "b" if had_dv_prefix || has_following_part => Some("ब्"),
        "bh" if had_dv_prefix || has_following_part => Some("भ्"),
        "m" if had_dv_prefix || has_following_part => Some("म्"),
        "y" if had_dv_prefix || has_following_part => Some("य्"),
        "l" if had_dv_prefix || has_following_part => Some("ल्"),
        "v" if had_dv_prefix || has_following_part => Some("व्"),
        "sh" if had_dv_prefix || has_following_part => Some("श्"),
        "ss" if had_dv_prefix || has_following_part => Some("ष्"),
        "s" if had_dv_prefix || has_following_part => Some("स्"),
        "h" if had_dv_prefix || has_following_part => Some("ह्"),

        // Named conjunct ligatures
        "kssa" | "ksha" => Some("क्ष"),
        "jnya" | "gya" => Some("ज्ञ"),
        "tra" => Some("त्र"),
        "shra" => Some("श्र"),

        // Devanagari digits
        "zerodeva" | "devanagarizero" => Some("०"),
        "onedeva" | "devanagarione" => Some("१"),
        "twodeva" | "devanagaritwo" => Some("२"),
        "threedeva" | "devanagarithree" => Some("३"),
        "fourdeva" | "devanagarifour" => Some("४"),
        "fivedeva" | "devanagarifive" => Some("५"),
        "sixdeva" | "devanagarisix" => Some("६"),
        "sevendeva" | "devanagariseven" => Some("७"),
        "eightdeva" | "devanagarieight" => Some("८"),
        "ninedeva" | "devanagarinine" => Some("९"),

        _ => None,
    }
}

/// Repair malformed visual-order Devanagari sequences commonly extracted from Kalimati and
/// Type0 CIDFont PDFs, while leaving valid logical Unicode Devanagari 100% untouched.
///
/// Handles:
/// 1. Visual pre-base `iMatra` (`PRE_I_MARK`, or an illegally placed `ि` not following a consonant)
///    reordered after its host consonant cluster `(C ़? ्)* C ़?`.
/// 2. Visual post-base `reph` (`REPH_MARK`) moved before its host consonant cluster `(C ़? ्)* C ़?`
///    (skipping backward across attached matras/bindus `ा ि ी ु ू ृ े ै ो ौ ं ँ ः`).
/// 3. Broken Kalimati `र् + matra` (e.g., `पनर्े` -> `पर्ने`, `निदर्ेशन` -> `निर्देशन`, `कायर्ालय` -> `कार्यालय`)
///    and `र् + ं/ँ` (illegal halant+matra/bindu sequences).
/// 4. Trailing visual `e-matra + repha` (`[ेैीोौ]र्` at word boundary after 2+ consonants, e.g.,
///    `पनेर्` -> `पर्ने`, `गनेर्` -> `गर्ने`, while preserving 1-consonant imperatives like `हेर्`).
/// 5. Duplicate halants (`््+` -> `्`) and double subjoined ra (`्र्र` -> `्र`).
pub fn normalize_kalimati_devanagari(input: &str) -> String {
    normalize_kalimati_devanagari_with_options(input, true)
}

/// Safe variant of [`normalize_kalimati_devanagari`] for clean Unicode Devanagari fonts:
/// skips heuristic Pass 5 (`repair_word_final_matra_reph`) so valid 2-consonant verbs/imperatives
/// ending in `<top_matra> + र्` (`बेहोर्`, `निचोर्`, `चिथोर्`, `नहेर्`) are preserved verbatim.
pub fn normalize_kalimati_devanagari_safe(input: &str) -> String {
    normalize_kalimati_devanagari_with_options(input, false)
}

fn normalize_kalimati_devanagari_with_options(
    input: &str,
    repair_word_final_reph: bool,
) -> String {
    if input.is_empty() {
        return String::new();
    }

    // Fast-path: avoid 5 Vec<char> allocations + 6 `.replace()` scans on already-clean Unicode.
    let mut needs_work = false;
    let mut prev = '\0';
    for c in input.chars() {
        if c == PRE_I_MARK
            || c == REPH_MARK
            || c == '\u{093F}'
            || (c == '\u{094D}' && (prev == '\u{094D}' || prev == '\u{0930}'))
            || (prev == '\u{090F}' && c == '\u{0947}')
            || (prev == '\u{0905}' && matches!(c, '\u{093E}' | '\u{094B}' | '\u{094C}'))
        {
            needs_work = true;
            break;
        }
        prev = c;
    }
    if !needs_work {
        return input.to_owned();
    }

    let mut chars: Vec<char> = input.chars().collect();

    // Pass 1: Collapse duplicate halants (`््+` -> `्`) before cluster scanning.
    collapse_duplicate_halants(&mut chars);

    // Pass 2: Reorder visual pre-base `PRE_I_MARK` and illegally-placed literal `ि` (`U+093F`)
    // across the immediately following consonant cluster `(C ़? ्)* C ़?`.
    chars = reorder_pre_base_short_i(&chars);

    // Pass 3: Reorder `REPH_MARK` backward before its host consonant cluster.
    chars = reorder_reph_marks(&chars);

    // Pass 4: Repair plain-Unicode illegal `र् + <matra/bindu>` (`पनर्े` -> `पर्ने`,
    // `निदर्ेशन` -> `निर्देशन`, `कायर्ालय` -> `कार्यालय`).
    chars = repair_halant_before_matra_reph(&chars);

    // Pass 5: Repair word-final visual `<matra> + र्` (`पनेर्` -> `पर्ने`, `गनेर्` -> `गर्ने`)
    // only for fonts with repaired/broken CMaps (preserving valid Unicode words like `बेहोर्`,
    // `निचोर्`, `चिथोर्`, `नहेर्`).
    if repair_word_final_reph {
        chars = repair_word_final_matra_reph(&chars);
    }

    // Pass 6: Final cleanup of duplicate halants, double subjoined ra (`्र्र` -> `्र`),
    // and OpenType `ccmp`-decomposed independent vowels (`एे` -> `ऐ`, `अाे` -> `ओ`,
    // `अाै` -> `औ`, `अा` -> `आ`).
    collapse_duplicate_halants(&mut chars);
    let mut out: String = chars.into_iter().collect();
    while out.contains("\u{094D}\u{0930}\u{094D}\u{0930}") {
        out = out.replace("\u{094D}\u{0930}\u{094D}\u{0930}", "\u{094D}\u{0930}");
    }
    if out.contains('\u{090F}') || out.contains('\u{0905}') {
        out = out
            .replace("\u{090F}\u{0947}", "\u{0910}") // ए + े -> ऐ
            .replace("\u{0905}\u{093E}\u{0947}", "\u{0913}") // अ + ा + े -> ओ
            .replace("\u{0905}\u{093E}\u{0948}", "\u{0914}") // अ + ा + ै -> औ
            .replace("\u{0905}\u{094B}", "\u{0913}") // अ + ो -> ओ
            .replace("\u{0905}\u{094C}", "\u{0914}") // अ + ौ -> औ
            .replace("\u{0905}\u{093E}", "\u{0906}"); // अ + ा -> आ
    }
    out
}

fn collapse_duplicate_halants(chars: &mut Vec<char>) {
    let mut write = 0usize;
    let mut prev_halant = false;
    for read in 0..chars.len() {
        let c = chars[read];
        if c == '\u{094D}' {
            if prev_halant {
                continue;
            }
            prev_halant = true;
        } else {
            prev_halant = false;
        }
        chars[write] = c;
        write += 1;
    }
    chars.truncate(write);
}

fn reorder_pre_base_short_i(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        let is_pre_i_sentinel = c == PRE_I_MARK;
        let is_illegal_literal_i = c == '\u{093F}' && {
            // Valid logical `ि` ALWAYS follows a Devanagari consonant (or consonant + nukta).
            let prev = out.last().copied();
            let follows_consonant = match prev {
                Some(p) if is_devanagari_consonant(p) => true,
                Some('\u{093C}') => out
                    .len()
                    .checked_sub(2)
                    .and_then(|idx| out.get(idx).copied())
                    .is_some_and(is_devanagari_consonant),
                _ => false,
            };
            !follows_consonant
        };

        if is_pre_i_sentinel {
            // Collect optional marks bundled onto a pre-base `iMatra` ligature glyph
            // (e.g. `iMatra_reph` -> PRE_I_MARK + REPH_MARK,
            //  `iMatra_anusvara` -> PRE_I_MARK + 'ं',
            //  `iMatra_reph_anusvara` -> PRE_I_MARK + REPH_MARK + 'ं').
            let mut k = i + 1;
            let mut has_reph = false;
            let mut trailing_nasals: Vec<char> = Vec::new();
            while k < chars.len() {
                if chars[k] == REPH_MARK && !has_reph {
                    has_reph = true;
                    k += 1;
                } else if matches!(chars[k], '\u{0901}' | '\u{0902}') {
                    trailing_nasals.push(chars[k]);
                    k += 1;
                } else {
                    break;
                }
            }
            if let Some(cluster_end) = scan_consonant_cluster_forward(chars, k) {
                if has_reph {
                    out.push('\u{0930}');
                    out.push('\u{094D}');
                }
                out.extend_from_slice(&chars[k..cluster_end]);
                out.push('\u{093F}');
                out.extend_from_slice(&trailing_nasals);
                i = cluster_end;
                continue;
            }
            if has_reph {
                out.push('\u{0930}');
                out.push('\u{094D}');
            }
            out.push('\u{093F}');
            out.extend_from_slice(&trailing_nasals);
            i = k;
            continue;
        }

        if is_illegal_literal_i {
            if let Some(cluster_end) = scan_consonant_cluster_forward(chars, i + 1) {
                out.extend_from_slice(&chars[i + 1..cluster_end]);
                out.push('\u{093F}');
                i = cluster_end;
                continue;
            }
            out.push('\u{093F}');
            i += 1;
            continue;
        }

        out.push(c);
        i += 1;
    }
    out
}

fn reorder_reph_marks(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len() + 4);
    for &c in chars {
        if c == REPH_MARK {
            // In Kalimati/Preeti-converted PDFs, long independent vowel `ई` (U+0908) is often
            // encoded visually as `इ` (U+0907) + reph glyph (`REPH_MARK`), e.g. `लगाई`, `दुई`.
            if out.last() == Some(&'\u{0907}') {
                *out.last_mut().unwrap() = '\u{0908}';
            } else if let Some(insert_pos) = find_host_cluster_start(&out) {
                out.insert(insert_pos, '\u{094D}');
                out.insert(insert_pos, '\u{0930}');
            } else {
                out.push('\u{0930}');
                out.push('\u{094D}');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Repair unambiguous illegal `<host_cluster> + र् + <matra/bindu>` -> `र् + <host_cluster> + <matra/bindu>`.
/// Example: `पनर्े` -> `पर्ने`, `निदर्ेशन` -> `निर्देशन`, `कायर्ालय` -> `कार्यालय`.
fn repair_halant_before_matra_reph(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        if i + 2 < chars.len()
            && chars[i] == '\u{0930}'
            && chars[i + 1] == '\u{094D}'
            && is_devanagari_post_sign(chars[i + 2])
            && let Some(insert_pos) = find_host_cluster_start(&out)
        {
            out.insert(insert_pos, '\u{094D}');
            out.insert(insert_pos, '\u{0930}');
            // Consume the trailing matras/bindus attached to the repha glyph
            i += 2;
            while i < chars.len() && is_devanagari_post_sign(chars[i]) {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Repair word-final visual `<matra> + र्` (`पनेर्` -> `पर्ने`, `गनेर्` -> `गर्ने`) when the
/// current word has at least 2 Devanagari consonants before the matra (preserving valid
/// single-consonant Nepali imperatives like `हेर्`, `फेर्`, `घेर्`).
fn repair_word_final_matra_reph(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        let is_reph_pair =
            i + 1 < chars.len() && chars[i] == '\u{0930}' && chars[i + 1] == '\u{094D}';
        let at_word_end = i + 2 >= chars.len() || !is_devanagari(chars[i + 2]);
        let preceded_by_top_matra = out.last().copied().is_some_and(|m| {
            matches!(
                m,
                '\u{0947}' | '\u{0948}' | '\u{094B}' | '\u{094C}' | '\u{0940}' | '\u{093F}'
            )
        });

        if is_reph_pair && at_word_end && preceded_by_top_matra {
            // Count Devanagari consonants in the current word already in `out`
            let word_consonants = out
                .iter()
                .rev()
                .take_while(|&&c| is_devanagari(c))
                .filter(|&&c| is_devanagari_consonant(c))
                .count();
            if word_consonants >= 2
                && let Some(insert_pos) = find_host_cluster_start(&out)
            {
                out.insert(insert_pos, '\u{094D}');
                out.insert(insert_pos, '\u{0930}');
                i += 2;
                continue;
            }
        }

        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Scan forward from `start` over a Devanagari consonant cluster `(C ़? (् ZWJ? C ़?)*)`.
/// Stops at `ZWNJ` (`U+200C`), which explicitly breaks a conjunct boundary.
/// Returns the exclusive end index if at least one consonant matched.
fn scan_consonant_cluster_forward(chars: &[char], start: usize) -> Option<usize> {
    let mut p = start;
    if p >= chars.len() || !is_devanagari_consonant(chars[p]) {
        return None;
    }
    p += 1;
    if p < chars.len() && chars[p] == '\u{093C}' {
        p += 1;
    }
    loop {
        let saved = p;
        if p < chars.len() && chars[p] == '\u{094D}' {
            p += 1;
            if p < chars.len() && chars[p] == '\u{200D}' {
                p += 1;
            }
            if p < chars.len() && is_devanagari_consonant(chars[p]) {
                p += 1;
                if p < chars.len() && chars[p] == '\u{093C}' {
                    p += 1;
                }
                continue;
            }
        }
        p = saved;
        break;
    }
    Some(p)
}

/// Scan backward from the end of `buf` over attached post-signs/matras and the preceding
/// Devanagari consonant cluster `(C ़? ् ZWJ?)* C ़?`, returning the index right before that
/// cluster. Stops at `ZWNJ` (`U+200C`), which explicitly breaks a conjunct boundary.
fn find_host_cluster_start(buf: &[char]) -> Option<usize> {
    let mut p = buf.len();
    // Skip trailing dependent signs / vowel matras / bindus / visarga
    while p > 0 && is_devanagari_post_sign(buf[p - 1]) {
        p -= 1;
    }
    // Skip optional nukta on the base consonant
    if p > 0 && buf[p - 1] == '\u{093C}' {
        p -= 1;
    }
    // Must land on a Devanagari consonant
    if p == 0 || !is_devanagari_consonant(buf[p - 1]) {
        return None;
    }
    p -= 1;

    // Walk backward across preceding half-consonants `(C ़? ् ZWJ?)` belonging to the same conjunct
    loop {
        let mut q = p;
        if q > 0 && buf[q - 1] == '\u{200D}' {
            q -= 1;
        }
        if q > 0 && buf[q - 1] == '\u{094D}' {
            q -= 1;
            if q > 0 && buf[q - 1] == '\u{093C}' {
                q -= 1;
            }
            if q > 0 && is_devanagari_consonant(buf[q - 1]) {
                p = q - 1;
                continue;
            }
        }
        break;
    }
    Some(p)
}

#[inline]
fn is_devanagari_consonant(c: char) -> bool {
    matches!(c, '\u{0915}'..='\u{0939}' | '\u{0958}'..='\u{095F}')
}

#[inline]
fn is_devanagari_post_sign(c: char) -> bool {
    matches!(
        c,
        '\u{0901}'..='\u{0903}'
            | '\u{093C}'
            | '\u{093E}'..='\u{094C}'
            | '\u{0951}'..='\u{0957}'
            | '\u{0962}'..='\u{0963}'
    )
}

fn deref<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Object> {
    match obj {
        Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

fn resolve_descendant_cid_font<'a>(
    doc: &'a Document,
    font_dict: &'a Dictionary,
) -> Option<&'a Dictionary> {
    let first = font_dict
        .get(b"DescendantFonts")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_array().ok())?
        .first()?;
    deref(doc, first)?.as_dict().ok()
}

fn parse_cid_to_gid_map(doc: &Document, cid_dict: &Dictionary) -> Option<CidToGidMap> {
    let obj = cid_dict.get(b"CIDToGIDMap").ok().and_then(|o| deref(doc, o))?;
    match obj {
        Object::Name(n) if n.as_slice() == b"Identity" => Some(CidToGidMap::Identity),
        Object::Stream(stream) => {
            let bytes = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            let mut entries = Vec::with_capacity(bytes.len() / 2);
            for chunk in bytes.as_chunks::<2>().0 {
                entries.push(u16::from_be_bytes([chunk[0], chunk[1]]));
            }
            Some(CidToGidMap::Table(entries))
        }
        _ => None,
    }
}

fn extract_descendant_fontfile2(doc: &Document, cid_dict: &Dictionary) -> Option<Vec<u8>> {
    let fd = cid_dict
        .get(b"FontDescriptor")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_dict().ok())?;
    let stream = fd
        .get(b"FontFile2")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_stream().ok())?;
    let bytes = stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone());
    if bytes.len() >= 64 { Some(bytes) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_repair(
        direct_cmap: HashMap<u16, char>,
        gid_to_unicode: HashMap<u16, String>,
    ) -> Type0CmapRepair {
        Type0CmapRepair {
            is_devanagari_font: true,
            has_to_unicode: true,
            prefer_ttf_over_to_unicode: false,
            ascii_digits_are_devanagari: false,
            cid_to_gid: CidToGidMap::Identity,
            direct_cmap,
            gid_to_unicode,
        }
    }

    #[test]
    fn detect_poisoned_catches_gsub_only_contradictions() {
        // Simulate a Kalimati subset where direct `cmap` glyphs are healthy,
        // while GSUB/post glyphs (`reph`, `na.half`, `iMatra.wide`, `na_virama_ma`)
        // are poisoned in `/ToUnicode` (producing "धमा", "जधम नमनत", "नागररक").
        let gid_to_unicode = HashMap::from([
            (10, "ध".to_string()),
            (11, "म".to_string()),
            (12, "ज".to_string()),
            (13, "त".to_string()),
            (14, "न".to_string()),
            (15, "ा".to_string()),
            (16, "ग".to_string()),
            (17, "र".to_string()),
            (18, "क".to_string()),
            (20, REPH_MARK.to_string()),       // GSUB reph
            (21, "न्".to_string()),             // GSUB na.half
            (22, PRE_I_MARK.to_string()),      // GSUB iMatra.wide
            (23, "न्म".to_string()),            // GSUB na_virama_ma
        ]);
        let poisoned_to_unicode = HashMap::from([
            (10, "ध".to_string()),
            (11, "म".to_string()),
            (12, "ज".to_string()),
            (13, "त".to_string()),
            (14, "न".to_string()),
            (15, "ा".to_string()),
            (16, "ग".to_string()),
            (17, "र".to_string()),
            (18, "क".to_string()),
            (20, "ा".to_string()), // reph poisoned as aa-matra -> "धमा"
            (21, "ध".to_string()), // na.half poisoned as dha -> "जधम"
            (22, "न".to_string()), // iMatra poisoned as na -> "नमनत"
        ]);

        let mut repair = synthetic_repair(HashMap::new(), gid_to_unicode);
        repair.detect_poisoned_to_unicode(&poisoned_to_unicode);
        assert!(
            repair.prefer_ttf_over_to_unicode,
            "poisoned GSUB-only /ToUnicode entries must trigger TTF recovery"
        );

        // Decode `[ध, म, reph]` -> "धर्म"
        let dharma_bytes = [0, 10, 0, 11, 0, 20];
        let dharma_run = repair.decode_cid_bytes(&dharma_bytes, &poisoned_to_unicode);
        assert_eq!(finalize_decoded_cid_text(&dharma_run.text, true), "धर्म");

        // Decode `[ज, na_virama_ma, ' ', iMatra, म, iMatra, त]` -> "जन्म मिति"
        let janma_bytes = [0, 12, 0, 23, 0, 22, 0, 11, 0, 22, 0, 13];
        let janma_run = repair.decode_cid_bytes(&janma_bytes, &poisoned_to_unicode);
        assert_eq!(finalize_decoded_cid_text(&janma_run.text, true), "जन्ममिति");

        // Decode `[न, ा, ग, iMatra, र, क]` -> "नागरिक"
        let nagarik_bytes = [0, 14, 0, 15, 0, 16, 0, 22, 0, 17, 0, 18];
        let nagarik_run = repair.decode_cid_bytes(&nagarik_bytes, &poisoned_to_unicode);
        assert_eq!(finalize_decoded_cid_text(&nagarik_run.text, true), "नागरिक");
    }

    #[test]
    fn detect_poisoned_ignores_healthy_gsub_variants() {
        let gid_to_unicode = HashMap::from([
            (20, REPH_MARK.to_string()),
            (21, "न्".to_string()),
            (22, PRE_I_MARK.to_string()),
            (23, "क्त".to_string()),
            (24, "\u{094D}\u{0930}".to_string()), // rakar
            (25, String::new()),                  // NullMark
        ]);
        let healthy_to_unicode = HashMap::from([
            (20, "र्".to_string()),
            (21, "न्\u{200D}".to_string()),
            (22, "ि".to_string()),
            (23, "क्\u{200D}त".to_string()),
            (24, "्र".to_string()),
            (25, " ".to_string()),
        ]);

        let mut repair = synthetic_repair(HashMap::new(), gid_to_unicode);
        repair.detect_poisoned_to_unicode(&healthy_to_unicode);
        assert!(
            !repair.prefer_ttf_over_to_unicode,
            "healthy GSUB /ToUnicode variants must not trigger poisoned-CMap override"
        );
    }

    #[test]
    fn push_normalized_cmap_glyph_preserves_pre_i_with_reph() {
        let mut out = String::new();
        push_normalized_cmap_glyph(&mut out, "िर्");
        out.push('म');
        assert_eq!(finalize_decoded_cid_text(&out, true), "र्मि");

        let mut out_rev = String::new();
        push_normalized_cmap_glyph(&mut out_rev, "र्ि");
        out_rev.push('म');
        assert_eq!(finalize_decoded_cid_text(&out_rev, true), "र्मि");
    }
}
