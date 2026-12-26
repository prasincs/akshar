//! Pure-Rust visual-semantic PDF verification comparator (`#![forbid(unsafe_code)]`, Wasm-clean).
//!
//! Compares **how a human reads the original PDF** (rasterized via `hayro`) against **how the
//! parsed Unicode text renders** (shaped via `krilla` + `rustybuzz` with `NotoSansDevanagari` /
//! `NotoSans`, then rasterized via `hayro`), using font-family-tolerant perceptual metrics:
//!
//! 1. **Word-gap / Shirorekha alignment (`word_gap_score`)**: catches missing word spaces
//!    (e.g. `थियो । उपाध्यक्ष` -> `थियो।उपाध्यक्ष`) and spurious mid-word splits.
//! 2. **Local-shift blurred ink correlation + bidirectional Chamfer distance (`glyph_shape_score`)**:
//!    tolerates stylistic differences between `Kalimati`/`Preeti` and `NotoSansDevanagari` while
//!    catching poisoned CMaps, untranscoded legacy ASCII, and wrong letters.
//! 3. **Devanagari 3-band anatomical zone correlation (`zone_profile_score`)**: compares above-headline
//!    matras (`े ै ि ी र् ं`), core consonant stems, and below-baseline matras (`ु ू ृ ्`) to catch
//!    matra scrambling (`नेपाल` -> `नपाले`).
//! 4. **Tight-ink aspect ratio consistency (`aspect_score`)**: catches truncation or duplication.
//!
//! Also provides `semantic_text_similarity` for comparing a human or Vision-LLM transcription
//! against `akshar`'s extracted Unicode text (Devanagari-aware CER/WER).

use crate::export::{EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode, export_unicode_pdf};
use crate::extract::{ExtractedBlock, ExtractedDocument, extract_document_from_bytes};
use akshar_types::{BBox, BlockStyle, TextAlign};
use anyhow::{Context, Result, anyhow, bail};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::Pixmap;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

/// Configuration for render-to-render visual-semantic comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualVerifyConfig {
    /// Rasterization DPI for both original PDF and re-rendered Unicode reference (default `180.0`).
    pub dpi: f32,
    /// Optional 1-based page numbers to check (`None` = all pages).
    pub pages: Option<Vec<usize>>,
    /// Maximum number of blocks to evaluate per page (`None` = all text blocks).
    pub max_blocks_per_page: Option<usize>,
    /// Minimum per-block visual score to be classified as `Pass` (default `0.62`).
    pub pass_threshold: f32,
    /// Minimum per-block visual score to be classified as `Warn` rather than `Fail` (default `0.48`).
    pub warn_threshold: f32,
    /// Whether to include base64-encodable side-by-side diff PNG bytes on each block report.
    pub include_diff_pngs: bool,
}

impl Default for VisualVerifyConfig {
    fn default() -> Self {
        Self {
            dpi: 180.0,
            pages: None,
            max_blocks_per_page: None,
            pass_threshold: 0.62,
            warn_threshold: 0.48,
            include_diff_pngs: false,
        }
    }
}

/// Pass / Warn / Fail verdict for a visually compared text block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualVerdict {
    Pass,
    Warn,
    Fail,
    Skipped,
}

/// Overall evaluation status for a page or document visual verification report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualReportStatus {
    /// At least one text block was visually evaluated and mean score met the pass threshold.
    Pass,
    /// At least one text block was visually evaluated and mean score fell below the pass threshold.
    Fail,
    /// No text blocks were evaluated (e.g. blank or image-only page/document); never treated as a pass.
    NotEvaluated,
}

impl VisualReportStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotEvaluated => "not_evaluated",
        }
    }
}

/// Per-block visual-semantic comparison scores and diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockVisualReport {
    pub page_number: usize,
    pub block_order: usize,
    pub bbox: BBox,
    pub font_name: String,
    pub parsed_text: String,
    pub visual_score: f32,
    pub glyph_shape_score: f32,
    pub zone_profile_score: f32,
    pub word_gap_score: f32,
    pub aspect_score: f32,
    pub orig_word_segments: usize,
    pub parsed_word_segments: usize,
    pub verdict: VisualVerdict,
    pub flags: Vec<String>,
    /// Optional PNG bytes showing Original PDF crop, Parsed Unicode render, and Red/Blue Ink Diff.
    #[serde(skip_serializing)]
    pub diff_strip_png: Option<Vec<u8>>,
}

/// Page-level aggregation of visual verification results.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageVisualReport {
    pub page_number: usize,
    pub extraction_mode: String,
    pub status: VisualReportStatus,
    pub evaluated_blocks: usize,
    pub passed_blocks: usize,
    pub warned_blocks: usize,
    pub failed_blocks: usize,
    pub mean_visual_score: Option<f32>,
    pub min_visual_score: Option<f32>,
    pub blocks: Vec<BlockVisualReport>,
}

/// Document-level visual-semantic verification report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentVisualReport {
    pub page_count: usize,
    pub evaluated_pages: usize,
    pub status: VisualReportStatus,
    pub evaluated_blocks: usize,
    pub passed_blocks: usize,
    pub warned_blocks: usize,
    pub failed_blocks: usize,
    pub mean_visual_score: Option<f32>,
    pub min_visual_score: Option<f32>,
    pub pages: Vec<PageVisualReport>,
}

/// Devanagari akshara-level structural error categories (inspired by `arXiv:2606.29213`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AksharaErrorKind {
    /// Missing, fused, or spurious inserted whitespace (`थियो । उपाध्यक्ष` vs `थियो।उपाध्यक्ष`, Typst word splits).
    WhitespaceSplit,
    /// Dependent vowel sign (*matra*) dropped, inserted, substituted, or reordered (`दिन` vs `दीन`).
    MatraOrder,
    /// Virama/halant (`्`, `U+094D`), ZWJ/ZWNJ, or conjunct join/break mismatch (`क्त` vs `कत`).
    ConjunctHalant,
    /// *Reph* (`र्`) or subscript/eyelash *ra* (`्र`) drop, substitution, or reordering (`कार्य` vs `काय`).
    RephR,
    /// Nukta (`़`, `U+0958..=U+095F`, Bengali `U+09BC`/`U+09DC`/`U+09DD`/`U+09DF`), chandrabindu, anusvara, or visarga.
    NuktaBindu,
    /// Devanagari (`०-९`), Bengali (`০-৯`), or ASCII (`0-9`) digit mismatch or numeric error.
    DigitScript,
    /// Cross-script Indic ↔ ASCII Latin substitution (e.g. English-as-Preeti/Bijoy or untranscoded ASCII).
    LatinMistranscode,
    /// Core Devanagari or Bengali consonant or independent vowel error.
    ConsonantVowel,
    /// Danda (`।`/`॥`), quotes, dashes, or other punctuation/symbol mismatch.
    PunctuationOther,
}

impl AksharaErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WhitespaceSplit => "whitespace_split",
            Self::MatraOrder => "matra_order",
            Self::ConjunctHalant => "conjunct_halant",
            Self::RephR => "reph_r",
            Self::NuktaBindu => "nukta_bindu",
            Self::DigitScript => "digit_script",
            Self::LatinMistranscode => "latin_mistranscode",
            Self::ConsonantVowel => "consonant_vowel",
            Self::PunctuationOther => "punctuation_other",
        }
    }
}

/// Akshara-level error breakdown over normalized character edits.
///
/// Invariant: the sum of all 9 category counts always equals `total_edits`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AksharaErrorTaxonomy {
    pub total_edits: usize,
    pub whitespace_split: usize,
    pub matra_order: usize,
    pub conjunct_halant: usize,
    pub reph_r: usize,
    pub nukta_bindu: usize,
    pub digit_script: usize,
    pub latin_mistranscode: usize,
    pub consonant_vowel: usize,
    pub punctuation_other: usize,
    /// Number of adjacent character transpositions detected during alignment.
    pub transpositions: usize,
    /// Highest-count error category (`None` when `total_edits == 0`).
    pub dominant_kind: Option<AksharaErrorKind>,
}

impl AksharaErrorTaxonomy {
    pub fn count(&self, kind: AksharaErrorKind) -> usize {
        match kind {
            AksharaErrorKind::WhitespaceSplit => self.whitespace_split,
            AksharaErrorKind::MatraOrder => self.matra_order,
            AksharaErrorKind::ConjunctHalant => self.conjunct_halant,
            AksharaErrorKind::RephR => self.reph_r,
            AksharaErrorKind::NuktaBindu => self.nukta_bindu,
            AksharaErrorKind::DigitScript => self.digit_script,
            AksharaErrorKind::LatinMistranscode => self.latin_mistranscode,
            AksharaErrorKind::ConsonantVowel => self.consonant_vowel,
            AksharaErrorKind::PunctuationOther => self.punctuation_other,
        }
    }

    pub fn as_ordered_pairs(&self) -> [(AksharaErrorKind, usize); 9] {
        [
            (AksharaErrorKind::WhitespaceSplit, self.whitespace_split),
            (AksharaErrorKind::MatraOrder, self.matra_order),
            (AksharaErrorKind::ConjunctHalant, self.conjunct_halant),
            (AksharaErrorKind::RephR, self.reph_r),
            (AksharaErrorKind::NuktaBindu, self.nukta_bindu),
            (AksharaErrorKind::DigitScript, self.digit_script),
            (AksharaErrorKind::LatinMistranscode, self.latin_mistranscode),
            (AksharaErrorKind::ConsonantVowel, self.consonant_vowel),
            (AksharaErrorKind::PunctuationOther, self.punctuation_other),
        ]
    }

    pub fn merge(&mut self, other: &Self) {
        self.total_edits += other.total_edits;
        self.whitespace_split += other.whitespace_split;
        self.matra_order += other.matra_order;
        self.conjunct_halant += other.conjunct_halant;
        self.reph_r += other.reph_r;
        self.nukta_bindu += other.nukta_bindu;
        self.digit_script += other.digit_script;
        self.latin_mistranscode += other.latin_mistranscode;
        self.consonant_vowel += other.consonant_vowel;
        self.punctuation_other += other.punctuation_other;
        self.transpositions += other.transpositions;
        self.recompute_dominant();
    }

    fn record(&mut self, kind: AksharaErrorKind, is_transposition: bool) {
        self.total_edits += 1;
        if is_transposition {
            self.transpositions += 1;
        }
        match kind {
            AksharaErrorKind::WhitespaceSplit => self.whitespace_split += 1,
            AksharaErrorKind::MatraOrder => self.matra_order += 1,
            AksharaErrorKind::ConjunctHalant => self.conjunct_halant += 1,
            AksharaErrorKind::RephR => self.reph_r += 1,
            AksharaErrorKind::NuktaBindu => self.nukta_bindu += 1,
            AksharaErrorKind::DigitScript => self.digit_script += 1,
            AksharaErrorKind::LatinMistranscode => self.latin_mistranscode += 1,
            AksharaErrorKind::ConsonantVowel => self.consonant_vowel += 1,
            AksharaErrorKind::PunctuationOther => self.punctuation_other += 1,
        }
    }

    fn dominant_tie_priority(kind: AksharaErrorKind) -> usize {
        match kind {
            AksharaErrorKind::MatraOrder => 0,
            AksharaErrorKind::ConjunctHalant => 1,
            AksharaErrorKind::RephR => 2,
            AksharaErrorKind::NuktaBindu => 3,
            AksharaErrorKind::WhitespaceSplit => 4,
            AksharaErrorKind::DigitScript => 5,
            AksharaErrorKind::LatinMistranscode => 6,
            AksharaErrorKind::ConsonantVowel => 7,
            AksharaErrorKind::PunctuationOther => 8,
        }
    }

    fn recompute_dominant(&mut self) {
        self.dominant_kind = if self.total_edits == 0 {
            None
        } else {
            // Tie-break toward structural Devanagari buckets before whitespace/script/catch-all.
            self.as_ordered_pairs()
                .into_iter()
                .filter(|(_, count)| *count > 0)
                .max_by(|(ka, a), (kb, b)| {
                    a.cmp(b)
                        .then_with(|| Self::dominant_tie_priority(*kb).cmp(&Self::dominant_tie_priority(*ka)))
                })
                .map(|(kind, _)| kind)
        };
    }
}

/// Semantic text similarity metrics (for comparing a human or Vision-LLM transcription
/// against `akshar`'s extracted Unicode text).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticTextSimilarity {
    /// `1.0 - CER` on normalized Devanagari/Latin characters (`0.0..=1.0`).
    pub char_similarity: f32,
    /// `1.0 - WER` on whitespace-delimited words (`0.0..=1.0`).
    pub word_similarity: f32,
    /// Character similarity after stripping all spaces (high while `word_similarity` is low -> missing spaces!).
    pub spaceless_char_similarity: f32,
    /// Weighted human-reading semantic score (`0.0..=1.0`).
    pub semantic_score: f32,
    /// True when letters match closely but word spaces were dropped or fused.
    pub missing_space_suspected: bool,
    /// True when Devanagari (`०-९`) vs ASCII (`0-9`) digit scripts disagree.
    pub digit_script_mismatch: bool,
    /// Fine-grained Devanagari akshara-level error counts across normalized edits.
    #[serde(default)]
    pub error_taxonomy: AksharaErrorTaxonomy,
}

/// Internal grayscale ink bitmap (`0.0` = paper/watermark background, `1.0` = solid dark ink).
#[derive(Debug, Clone)]
struct InkGrid {
    width: usize,
    height: usize,
    /// Row-major ink values in `0.0..=1.0`.
    ink: Vec<f32>,
}

impl InkGrid {
    fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            ink: Vec::new(),
        }
    }

    #[inline]
    fn get(&self, x: usize, y: usize) -> f32 {
        self.ink[y * self.width + x]
    }

    /// Convert a cropped sub-rectangle of a `hayro::Pixmap` into a watermark-filtered ink grid.
    ///
    /// Pixels lighter than `luma > 185` (typical light-gray diagonal watermarks like `.gov.np`
    /// drafts and paper backgrounds) are zeroed out so only dark printed text contributes ink.
    fn from_pixmap_crop(pixmap: &Pixmap, bbox: BBox, pad_x: f32, pad_y: f32) -> Self {
        let full_w = pixmap.width() as usize;
        let full_h = pixmap.height() as usize;
        if full_w == 0 || full_h == 0 {
            return Self::empty();
        }
        let x0 = ((bbox.x0 - pad_x).clamp(0.0, 1.0) * full_w as f32).floor() as usize;
        let y0 = ((bbox.y0 - pad_y).clamp(0.0, 1.0) * full_h as f32).floor() as usize;
        let x1 = ((bbox.x1 + pad_x).clamp(0.0, 1.0) * full_w as f32)
            .ceil()
            .min(full_w as f32) as usize;
        let y1 = ((bbox.y1 + pad_y).clamp(0.0, 1.0) * full_h as f32)
            .ceil()
            .min(full_h as f32) as usize;
        if x1 <= x0 || y1 <= y0 {
            return Self::empty();
        }
        let w = x1 - x0;
        let h = y1 - y0;
        let rgba = pixmap.data_as_u8_slice();
        let mut ink = vec![0.0f32; w * h];
        const WATERMARK_LUMA_FLOOR: f32 = 185.0;
        for row in 0..h {
            let src_y = y0 + row;
            for col in 0..w {
                let src_x = x0 + col;
                let off = (src_y * full_w + src_x) * 4;
                let r = rgba[off] as f32;
                let g = rgba[off + 1] as f32;
                let b = rgba[off + 2] as f32;
                let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                let val = if luma >= WATERMARK_LUMA_FLOOR {
                    0.0
                } else {
                    ((WATERMARK_LUMA_FLOOR - luma) / WATERMARK_LUMA_FLOOR).clamp(0.0, 1.0)
                };
                ink[row * w + col] = val;
            }
        }
        Self {
            width: w,
            height: h,
            ink,
        }
    }

    /// Crop tightly around the primary text line's ink, stripping:
    /// 1. Isolated border specks or tiny tips bleeding in from adjacent PDF lines (separated
    ///    from the main horizontal text band by an empty gap), and
    /// 2. Continuous horizontal underline/table-border rules at the top/bottom edges so
    ///    underlined headings don't bridge word spaces or distort line height.
    fn tight_crop(&self) -> Self {
        if self.width == 0 || self.height == 0 {
            return Self::empty();
        }
        let mut row_sums = vec![0.0f32; self.height];
        let mut row_active_cols = vec![0usize; self.height];
        for y in 0..self.height {
            let mut rs = 0.0f32;
            let mut active = 0usize;
            for x in 0..self.width {
                let v = self.get(x, y);
                if v > 0.14 {
                    rs += v;
                    active += 1;
                }
            }
            row_sums[y] = rs;
            row_active_cols[y] = active;
        }

        // First find active X span so we can recognize full-width horizontal underlines/rules.
        let mut rough_x0 = self.width;
        let mut rough_x1 = 0usize;
        for (y, &rs) in row_sums.iter().enumerate() {
            if rs < 0.45 {
                continue;
            }
            for x in 0..self.width {
                if self.get(x, y) > 0.14 {
                    rough_x0 = rough_x0.min(x);
                    rough_x1 = rough_x1.max(x);
                }
            }
        }
        if rough_x0 > rough_x1 {
            return Self::empty();
        }
        let active_span_w = (rough_x1 - rough_x0 + 1).max(1);

        // Identify candidate text rows (ignoring tiny < 0.45 specks).
        let active_rows: Vec<usize> = (0..self.height)
            .filter(|&y| row_sums[y] >= 0.45)
            .collect();
        if active_rows.is_empty() {
            return Self::empty();
        }
        let first_active = *active_rows.first().unwrap();
        let last_active = *active_rows.last().unwrap();
        let active_h = (last_active - first_active + 1).max(1);

        // Mask out continuous horizontal underline / border rows near the bottom 20% or top 12%
        // of the line (rows covering >= 85% of the line width). Real Devanagari text only reaches
        // high horizontal density at the shirorekha (~20%..42% from top), never at the bottom edge.
        let mut is_rule_row = vec![false; self.height];
        if active_span_w >= 24 {
            for y in first_active..=last_active {
                let rel_y = (y - first_active) as f32 / active_h as f32;
                let fill_ratio = row_active_cols[y] as f32 / active_span_w as f32;
                if fill_ratio >= 0.85 && (rel_y >= 0.78 || rel_y <= 0.10) {
                    is_rule_row[y] = true;
                }
            }
        }

        // Find the primary vertical text band: allow 1-2px gaps (e.g. between a consonant and its
        // detached anusvara dot or lower u-matra), while dropping isolated stray specks separated
        // by a wider blank gap from the main line body.
        let mut bands: Vec<(usize, usize, f32)> = Vec::new();
        let max_internal_gap = ((active_h as f32) * 0.10).round().clamp(2.0, 4.0) as usize;
        let mut cur_start: Option<usize> = None;
        let mut cur_end = 0usize;
        let mut cur_energy = 0.0f32;
        for y in 0..self.height {
            let valid = !is_rule_row[y] && row_sums[y] >= 0.45;
            if valid {
                match cur_start {
                    None => {
                        cur_start = Some(y);
                        cur_end = y;
                        cur_energy = row_sums[y];
                    }
                    Some(s) => {
                        if y - cur_end <= max_internal_gap + 1 {
                            cur_end = y;
                            cur_energy += row_sums[y];
                        } else {
                            bands.push((s, cur_end, cur_energy));
                            cur_start = Some(y);
                            cur_end = y;
                            cur_energy = row_sums[y];
                        }
                    }
                }
            }
        }
        if let Some(s) = cur_start {
            bands.push((s, cur_end, cur_energy));
        }
        let Some(&(min_y, max_y, _)) = bands
            .iter()
            .max_by(|a, b| a.2.total_cmp(&b.2))
        else {
            return Self::empty();
        };

        // Re-tighten X and Y strictly inside the primary text band (excluding any masked rule rows).
        let mut tx0 = self.width;
        let mut tx1 = 0usize;
        let mut ty0 = max_y;
        let mut ty1 = min_y;
        let mut found = false;
        for (y, &is_rule) in is_rule_row.iter().enumerate().take(max_y + 1).skip(min_y) {
            if is_rule {
                continue;
            }
            for x in 0..self.width {
                if self.get(x, y) > 0.14 {
                    tx0 = tx0.min(x);
                    tx1 = tx1.max(x);
                    ty0 = ty0.min(y);
                    ty1 = ty1.max(y);
                    found = true;
                }
            }
        }
        if !found || tx0 > tx1 || ty0 > ty1 {
            return Self::empty();
        }

        let w = tx1 - tx0 + 1;
        let h = ty1 - ty0 + 1;
        let mut out = vec![0.0f32; w * h];
        for y in 0..h {
            let src_y = ty0 + y;
            if is_rule_row[src_y] {
                continue;
            }
            let src_start = src_y * self.width + tx0;
            let dst_start = y * w;
            out[dst_start..dst_start + w].copy_from_slice(&self.ink[src_start..src_start + w]);
        }
        Self {
            width: w,
            height: h,
            ink: out,
        }
    }

    fn total_ink(&self) -> f32 {
        self.ink.iter().sum()
    }

    /// Bilinear resize into `(new_w, new_h)`.
    fn resize(&self, new_w: usize, new_h: usize) -> Self {
        if self.width == 0 || self.height == 0 || new_w == 0 || new_h == 0 {
            return Self::empty();
        }
        let mut out = vec![0.0f32; new_w * new_h];
        let sx = self.width as f32 / new_w as f32;
        let sy = self.height as f32 / new_h as f32;
        for y in 0..new_h {
            let fy = ((y as f32 + 0.5) * sy - 0.5).clamp(0.0, (self.height - 1) as f32);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(self.height - 1);
            let wy = fy - y0 as f32;
            for x in 0..new_w {
                let fx = ((x as f32 + 0.5) * sx - 0.5).clamp(0.0, (self.width - 1) as f32);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(self.width - 1);
                let wx = fx - x0 as f32;

                let v00 = self.get(x0, y0);
                let v10 = self.get(x1, y0);
                let v01 = self.get(x0, y1);
                let v11 = self.get(x1, y1);
                let top = v00 * (1.0 - wx) + v10 * wx;
                let bot = v01 * (1.0 - wx) + v11 * wx;
                out[y * new_w + x] = top * (1.0 - wy) + bot * wy;
            }
        }
        Self {
            width: new_w,
            height: new_h,
            ink: out,
        }
    }

    /// Separable `[1, 2, 1] / 4` Gaussian blur pass to smooth minor font-weight/serif differences.
    fn blur_3x3(&self) -> Self {
        if self.width < 3 || self.height < 3 {
            return self.clone();
        }
        let w = self.width;
        let h = self.height;
        let mut tmp = vec![0.0f32; w * h];
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let xl = x.saturating_sub(1);
                let xr = (x + 1).min(w - 1);
                tmp[row + x] =
                    (self.ink[row + xl] + 2.0 * self.ink[row + x] + self.ink[row + xr]) * 0.25;
            }
        }
        let mut out = vec![0.0f32; w * h];
        for y in 0..h {
            let yu = y.saturating_sub(1) * w;
            let yc = y * w;
            let yd = (y + 1).min(h - 1) * w;
            for x in 0..w {
                out[yc + x] = (tmp[yu + x] + 2.0 * tmp[yc + x] + tmp[yd + x]) * 0.25;
            }
        }
        Self {
            width: w,
            height: h,
            ink: out,
        }
    }
}

/// Detect inter-word whitespace gaps (normalized center positions in `0.0..=1.0`) from the
/// vertical column-max projection of a tight-cropped single-line ink grid.
fn detect_word_gaps(tight: &InkGrid) -> Vec<f32> {
    if tight.width < 4 || tight.height < 4 {
        return Vec::new();
    }
    let mut col_max = vec![0.0f32; tight.width];
    for y in 0..tight.height {
        for (x, cm) in col_max.iter_mut().enumerate() {
            let v = tight.get(x, y);
            if v > *cm {
                *cm = v;
            }
        }
    }
    // A real inter-word gap is wider than ~20% of the tight line height (at least 2px).
    // In Devanagari, intra-word glyphs join along the shirorekha, so gaps stay tiny.
    let min_gap_px = ((tight.height as f32) * 0.20).round().max(2.0) as usize;
    let mut gaps = Vec::new();
    let mut run_start: Option<usize> = None;
    for (x, &m) in col_max.iter().enumerate() {
        if m < 0.14 {
            if run_start.is_none() {
                run_start = Some(x);
            }
        } else if let Some(start) = run_start.take() {
            let len = x - start;
            if start > 0 && len >= min_gap_px {
                let center = (start as f32 + len as f32 * 0.5) / tight.width as f32;
                gaps.push(center);
            }
        }
    }
    gaps
}

fn compute_word_gap_score(orig_gaps: &[f32], parsed_gaps: &[f32]) -> (f32, usize, usize) {
    let orig_words = orig_gaps.len() + 1;
    let parsed_words = parsed_gaps.len() + 1;
    if orig_words == 1 && parsed_words == 1 {
        return (1.0, 1, 1);
    }
    let count_sim = (orig_words.min(parsed_words) as f32) / (orig_words.max(parsed_words) as f32);
    if orig_gaps.is_empty() || parsed_gaps.is_empty() {
        // One side has multiple clear words while the other fused everything into 1 run!
        return ((count_sim * 0.55).clamp(0.0, 1.0), orig_words, parsed_words);
    }

    // Greedy nearest-neighbor matching of normalized gap centers within ±0.065 line width.
    let tol = 0.065f32;
    let mut used = vec![false; parsed_gaps.len()];
    let mut matched = 0usize;
    for &og in orig_gaps {
        let mut best: Option<(usize, f32)> = None;
        for (j, &pg) in parsed_gaps.iter().enumerate() {
            if used[j] {
                continue;
            }
            let d = (og - pg).abs();
            if d <= tol && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((j, d));
            }
        }
        if let Some((j, _)) = best {
            used[j] = true;
            matched += 1;
        }
    }
    let precision = matched as f32 / parsed_gaps.len() as f32;
    let recall = matched as f32 / orig_gaps.len() as f32;
    let f1 = if precision + recall > 0.0 {
        2.0 * precision * recall / (precision + recall)
    } else {
        0.0
    };
    let score = (0.60 * count_sim + 0.40 * f1).clamp(0.0, 1.0);
    (score, orig_words, parsed_words)
}

/// Compute 2-pass Chamfer (L1/octagonal) distance transform in `O(W * H)` on a binarized ink grid.
fn distance_transform(grid: &InkGrid, threshold: f32) -> Vec<f32> {
    let w = grid.width;
    let h = grid.height;
    let inf = (w + h) as f32;
    let mut dt = vec![inf; w * h];
    for i in 0..dt.len() {
        if grid.ink[i] >= threshold {
            dt[i] = 0.0;
        }
    }
    // Forward pass
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let mut d = dt[idx];
            if x > 0 {
                d = d.min(dt[idx - 1] + 1.0);
            }
            if y > 0 {
                d = d.min(dt[idx - w] + 1.0);
                if x > 0 {
                    d = d.min(dt[idx - w - 1] + 1.414);
                }
                if x + 1 < w {
                    d = d.min(dt[idx - w + 1] + 1.414);
                }
            }
            dt[idx] = d;
        }
    }
    // Backward pass
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let idx = y * w + x;
            let mut d = dt[idx];
            if x + 1 < w {
                d = d.min(dt[idx + 1] + 1.0);
            }
            if y + 1 < h {
                d = d.min(dt[idx + w] + 1.0);
                if x > 0 {
                    d = d.min(dt[idx + w - 1] + 1.414);
                }
                if x + 1 < w {
                    d = d.min(dt[idx + w + 1] + 1.414);
                }
            }
            dt[idx] = d;
        }
    }
    dt
}

/// Bidirectional Chamfer edge similarity between two normalized-size ink grids (`0.0..=1.0`).
fn bidirectional_chamfer_similarity(a: &InkGrid, b: &InkGrid) -> f32 {
    let thresh = 0.24;
    let dt_a = distance_transform(a, thresh);
    let dt_b = distance_transform(b, thresh);

    let mut sum_ab = 0.0f32;
    let mut cnt_a = 0usize;
    let mut sum_ba = 0.0f32;
    let mut cnt_b = 0usize;

    for i in 0..a.ink.len() {
        if a.ink[i] >= thresh {
            sum_ab += dt_b[i];
            cnt_a += 1;
        }
        if b.ink[i] >= thresh {
            sum_ba += dt_a[i];
            cnt_b += 1;
        }
    }
    if cnt_a == 0 || cnt_b == 0 {
        return 0.0;
    }
    let mean_dist = 0.5 * (sum_ab / cnt_a as f32 + sum_ba / cnt_b as f32);
    // Tight scale (~6% of canonical height, ~2.2px at H=36) so only genuine matching strokes score high.
    let scale = (a.height as f32 * 0.062).max(1.8);
    (-mean_dist / scale).exp().clamp(0.0, 1.0)
}

/// Local-window shift-tolerant zero-mean Normalized Cross-Correlation (Pearson r, clamped `0..=1`)
/// on lightly blurred ink maps. Zero-mean centering ensures unrelated letter shapes (e.g. raw
/// Preeti ASCII `g]kfn` vs Devanagari `नेपाल`) score near `0.0–0.25`, while matching Devanagari
/// glyphs across different font families (`Kalimati` vs `NotoSansDevanagari`) remain high.
fn local_shift_cosine_similarity(a: &InkGrid, b: &InkGrid) -> f32 {
    let w = a.width;
    let h = a.height;
    if w == 0 || h == 0 {
        return 0.0;
    }
    let win_w = 28usize.min(w);
    let stride = 14usize.max(win_w / 2);
    let mut starts = Vec::new();
    let mut x = 0usize;
    while x + win_w <= w {
        starts.push(x);
        x += stride;
    }
    if starts.last().copied().unwrap_or(0) + win_w < w {
        starts.push(w - win_w);
    }

    let mut weighted_sum = 0.0f32;
    let mut total_weight = 0.0f32;

    for x0 in starts {
        let x1 = x0 + win_w;
        let mut energy = 0.0f32;
        for y in 0..h {
            for col in x0..x1 {
                energy += a.get(col, y) + b.get(col, y);
            }
        }
        if energy < 1.0 {
            continue;
        }

        let mut best_ncc = 0.0f32;
        for dy in -1i32..=1i32 {
            for dx in -3i32..=3i32 {
                let mut sum_a = 0.0f32;
                let mut sum_b = 0.0f32;
                let mut count = 0usize;
                for y in 0..h {
                    let by = y as i32 + dy;
                    if by < 0 || by >= h as i32 {
                        continue;
                    }
                    let by_u = by as usize;
                    for col in x0..x1 {
                        let bx = col as i32 + dx;
                        if bx < 0 || bx >= w as i32 {
                            continue;
                        }
                        sum_a += a.get(col, y);
                        sum_b += b.get(bx as usize, by_u);
                        count += 1;
                    }
                }
                if count == 0 {
                    continue;
                }
                let mean_a = sum_a / count as f32;
                let mean_b = sum_b / count as f32;
                let mut dot = 0.0f32;
                let mut va2 = 0.0f32;
                let mut vb2 = 0.0f32;
                for y in 0..h {
                    let by = y as i32 + dy;
                    if by < 0 || by >= h as i32 {
                        continue;
                    }
                    let by_u = by as usize;
                    for col in x0..x1 {
                        let bx = col as i32 + dx;
                        if bx < 0 || bx >= w as i32 {
                            continue;
                        }
                        let da = a.get(col, y) - mean_a;
                        let db = b.get(bx as usize, by_u) - mean_b;
                        dot += da * db;
                        va2 += da * da;
                        vb2 += db * db;
                    }
                }
                let denom = (va2 * vb2).sqrt();
                if denom > 1e-6 {
                    let ncc = (dot / denom).clamp(0.0, 1.0);
                    if ncc > best_ncc {
                        best_ncc = ncc;
                    }
                }
            }
        }
        weighted_sum += best_ncc * energy;
        total_weight += energy;
    }

    if total_weight > 0.0 {
        (weighted_sum / total_weight).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Zero-mean Pearson correlation of two 1D signals with small shift search (`-max_shift..=max_shift`).
fn pearson_1d_shifted(pa: &[f32], pb: &[f32], max_shift: i32) -> f32 {
    let n = pa.len().min(pb.len());
    if n < 3 {
        return 0.0;
    }
    let mut best = 0.0f32;
    for dx in -max_shift..=max_shift {
        let mut sum_a = 0.0f32;
        let mut sum_b = 0.0f32;
        let mut cnt = 0usize;
        for (x, &va) in pa.iter().enumerate().take(n) {
            let bx = x as i32 + dx;
            if bx < 0 || bx >= n as i32 {
                continue;
            }
            sum_a += va;
            sum_b += pb[bx as usize];
            cnt += 1;
        }
        if cnt < 3 {
            continue;
        }
        let ma = sum_a / cnt as f32;
        let mb = sum_b / cnt as f32;
        let mut dot = 0.0f32;
        let mut va2 = 0.0f32;
        let mut vb2 = 0.0f32;
        for (x, &va_raw) in pa.iter().enumerate().take(n) {
            let bx = x as i32 + dx;
            if bx < 0 || bx >= n as i32 {
                continue;
            }
            let da = va_raw - ma;
            let db = pb[bx as usize] - mb;
            dot += da * db;
            va2 += da * da;
            vb2 += db * db;
        }
        let denom = (va2 * vb2).sqrt();
        if denom > 1e-6 {
            best = best.max((dot / denom).clamp(0.0, 1.0));
        }
    }
    best
}

/// Compare Devanagari anatomical horizontal bands (top matra/reph zone, core body zone,
/// bottom vowel/halant zone) plus vertical row-profile (shirorekha headline position)
/// via zero-mean Pearson correlation.
fn devanagari_zone_profile_score(a: &InkGrid, b: &InkGrid) -> f32 {
    let w = a.width;
    let h = a.height;
    if w < 4 || h < 6 {
        return 0.0;
    }
    let y_top_end = ((h as f32) * 0.30).round() as usize;
    let y_core_end = ((h as f32) * 0.76).round() as usize;

    let bands: [(usize, usize, f32); 3] = [
        (0, y_top_end.max(1), 0.30),
        (y_top_end.max(1), y_core_end.max(y_top_end + 1).min(h), 0.32),
        (y_core_end.min(h.saturating_sub(1)), h, 0.16),
    ];

    let mut weighted_score = 0.0f32;
    let mut weight_sum = 0.0f32;

    for (y0, y1, weight) in bands {
        if y1 <= y0 {
            continue;
        }
        let mut pa = vec![0.0f32; w];
        let mut pb = vec![0.0f32; w];
        let mut ea = 0.0f32;
        let mut eb = 0.0f32;
        for y in y0..y1 {
            for x in 0..w {
                let va = a.get(x, y);
                let vb = b.get(x, y);
                pa[x] += va;
                pb[x] += vb;
                ea += va;
                eb += vb;
            }
        }
        if ea < 1.5 && eb < 1.5 {
            continue;
        }
        if ea < 1.5 || eb < 1.5 {
            weight_sum += weight;
            continue;
        }
        let r = pearson_1d_shifted(&pa, &pb, 2);
        weighted_score += r * weight;
        weight_sum += weight;
    }

    // Vertical row-projection profile (captures Devanagari shirorekha headline bar vs Latin)
    let mut row_a = vec![0.0f32; h];
    let mut row_b = vec![0.0f32; h];
    for y in 0..h {
        for x in 0..w {
            row_a[y] += a.get(x, y);
            row_b[y] += b.get(x, y);
        }
    }
    let row_r = pearson_1d_shifted(&row_a, &row_b, 2);
    weighted_score += row_r * 0.22;
    weight_sum += 0.22;

    if weight_sum > 0.0 {
        (weighted_score / weight_sum).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Compare tight-ink aspect ratios with a generous cross-font metric tolerance knee (`>= 0.80` -> `~1.0`).
fn aspect_ratio_score(orig: &InkGrid, parsed: &InkGrid) -> f32 {
    if orig.width == 0 || orig.height == 0 || parsed.width == 0 || parsed.height == 0 {
        return 0.0;
    }
    let r_orig = orig.width as f32 / orig.height as f32;
    let r_parsed = parsed.width as f32 / parsed.height as f32;
    let raw = r_orig.min(r_parsed) / r_orig.max(r_parsed).max(1e-6);
    // Allow up to ~18% font width variation (e.g. Kalimati vs NotoSansDevanagari) without steep penalty.
    if raw >= 0.82 {
        1.0
    } else {
        (raw / 0.82).clamp(0.0, 1.0)
    }
}

/// Encode a 3-row visual diff strip PNG:
/// - Row 1: Original PDF block ink crop
/// - Row 2: Re-rendered parsed Unicode ink crop
/// - Row 3: Red/Blue ink overlay (dark gray = match, red = missing from parsed, blue = extra in parsed)
fn render_diff_strip_png(orig: &InkGrid, parsed: &InkGrid) -> Result<Vec<u8>> {
    let w = orig.width;
    let h = orig.height;
    let pad = 6usize;
    let out_w = w + pad * 2;
    let out_h = h * 3 + pad * 4;
    let mut rgb = vec![255u8; out_w * out_h * 3];

    // Subtle separator lines
    for sep_y in [pad + h + pad / 2, pad * 2 + h * 2 + pad / 2] {
        for x in 0..out_w {
            let off = (sep_y * out_w + x) * 3;
            rgb[off] = 226;
            rgb[off + 1] = 232;
            rgb[off + 2] = 240;
        }
    }

    for y in 0..h {
        for x in 0..w {
            let va = orig.get(x, y).clamp(0.0, 1.0);
            let vb = parsed.get(x, y).clamp(0.0, 1.0);

            // Row 1: Original
            let g1 = ((1.0 - va) * 255.0).round() as u8;
            let o1 = ((pad + y) * out_w + (pad + x)) * 3;
            rgb[o1] = g1;
            rgb[o1 + 1] = g1;
            rgb[o1 + 2] = g1;

            // Row 2: Parsed
            let g2 = ((1.0 - vb) * 255.0).round() as u8;
            let o2 = ((pad * 2 + h + y) * out_w + (pad + x)) * 3;
            rgb[o2] = g2;
            rgb[o2 + 1] = g2;
            rgb[o2 + 2] = g2;

            // Row 3: Diff overlay (common -> charcoal, orig-only -> red, parsed-only -> blue)
            let common = va.min(vb);
            let only_orig = (va - vb).max(0.0);
            let only_parsed = (vb - va).max(0.0);
            let r = (255.0 - common * 215.0 - only_parsed * 220.0 - only_orig * 35.0)
                .clamp(0.0, 255.0) as u8;
            let g = (255.0 - common * 215.0 - only_orig * 210.0 - only_parsed * 170.0)
                .clamp(0.0, 255.0) as u8;
            let b = (255.0 - common * 215.0 - only_orig * 210.0 - only_parsed * 20.0)
                .clamp(0.0, 255.0) as u8;
            let o3 = ((pad * 3 + h * 2 + y) * out_w + (pad + x)) * 3;
            rgb[o3] = r;
            rgb[o3 + 1] = g;
            rgb[o3 + 2] = b;
        }
    }

    let mut png = Vec::with_capacity(out_w * out_h);
    let encoder = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(&rgb, out_w as u32, out_h as u32, ExtendedColorType::Rgb8)
        .context("failed to encode visual diff strip PNG")?;
    Ok(png)
}

struct TightCompareResult {
    visual_score: f32,
    glyph_shape_score: f32,
    zone_profile_score: f32,
    word_gap_score: f32,
    aspect_score: f32,
    orig_word_segments: usize,
    parsed_word_segments: usize,
    verdict: VisualVerdict,
    flags: Vec<String>,
    diff_strip_png: Option<Vec<u8>>,
}

/// Compare two tight-cropped single-line ink grids (`orig_tight` vs `parsed_tight`) and compute
/// the perceptual visual-semantic similarity metrics.
fn compare_tight_ink_grids(
    orig_tight: &InkGrid,
    parsed_tight: &InkGrid,
    cfg: &VisualVerifyConfig,
) -> TightCompareResult {
    let orig_ink = orig_tight.total_ink();
    let parsed_ink = parsed_tight.total_ink();
    if orig_ink < 6.0 && parsed_ink < 6.0 {
        return TightCompareResult {
            visual_score: 1.0,
            glyph_shape_score: 1.0,
            zone_profile_score: 1.0,
            word_gap_score: 1.0,
            aspect_score: 1.0,
            orig_word_segments: 0,
            parsed_word_segments: 0,
            verdict: VisualVerdict::Skipped,
            flags: vec!["no_ink".to_string()],
            diff_strip_png: None,
        };
    }
    if orig_ink < 6.0 || parsed_ink < 6.0 {
        let flag = if parsed_ink < 6.0 {
            "empty_parsed_text"
        } else {
            "empty_original_crop"
        };
        return TightCompareResult {
            visual_score: 0.0,
            glyph_shape_score: 0.0,
            zone_profile_score: 0.0,
            word_gap_score: 0.0,
            aspect_score: 0.0,
            orig_word_segments: 0,
            parsed_word_segments: 0,
            verdict: VisualVerdict::Fail,
            flags: vec![flag.to_string()],
            diff_strip_png: None,
        };
    }

    let orig_gaps = detect_word_gaps(orig_tight);
    let parsed_gaps = detect_word_gaps(parsed_tight);
    let (word_gap_score, orig_words, parsed_words) = compute_word_gap_score(&orig_gaps, &parsed_gaps);
    let aspect_score = aspect_ratio_score(orig_tight, parsed_tight);

    // Canonicalize both crops to a shared height & proportional width so cross-font comparisons are scale-invariant.
    let canon_h = 36usize;
    let orig_aspect = orig_tight.width as f32 / orig_tight.height.max(1) as f32;
    let parsed_aspect = parsed_tight.width as f32 / parsed_tight.height.max(1) as f32;
    let avg_aspect = 0.5 * (orig_aspect + parsed_aspect);
    let canon_w = ((avg_aspect * canon_h as f32).round() as usize).clamp(24, 560);

    let orig_norm = orig_tight.resize(canon_w, canon_h);
    let parsed_norm = parsed_tight.resize(canon_w, canon_h);

    let orig_blur = orig_norm.blur_3x3();
    let parsed_blur = parsed_norm.blur_3x3();

    let local_ncc = local_shift_cosine_similarity(&orig_blur, &parsed_blur);
    let chamfer = bidirectional_chamfer_similarity(&orig_norm, &parsed_norm);
    let glyph_shape_score = (0.55 * local_ncc + 0.45 * chamfer).clamp(0.0, 1.0);
    let zone_profile_score = devanagari_zone_profile_score(&orig_blur, &parsed_blur);

    let mut visual_score = (0.45 * glyph_shape_score
        + 0.25 * zone_profile_score
        + 0.20 * word_gap_score
        + 0.10 * aspect_score)
        .clamp(0.0, 1.0);

    let mut flags = Vec::new();
    if word_gap_score < 0.45 {
        visual_score = visual_score.min(word_gap_score + 0.10);
        flags.push(format!(
            "word_spacing_mismatch(orig={orig_words},parsed={parsed_words})"
        ));
    }
    if aspect_score < 0.55 {
        visual_score = visual_score.min(aspect_score + 0.10);
        flags.push("length_mismatch".to_string());
    }
    if glyph_shape_score < 0.45 {
        visual_score = visual_score.min(glyph_shape_score + 0.10);
        flags.push("glyph_shape_mismatch".to_string());
    }
    if zone_profile_score < 0.45 {
        flags.push("matra_or_zone_mismatch".to_string());
    }

    let verdict = if visual_score >= cfg.pass_threshold {
        VisualVerdict::Pass
    } else if visual_score >= cfg.warn_threshold {
        VisualVerdict::Warn
    } else {
        VisualVerdict::Fail
    };

    let diff_strip_png = if cfg.include_diff_pngs {
        render_diff_strip_png(&orig_norm, &parsed_norm).ok()
    } else {
        None
    };

    TightCompareResult {
        visual_score,
        glyph_shape_score,
        zone_profile_score,
        word_gap_score,
        aspect_score,
        orig_word_segments: orig_words,
        parsed_word_segments: parsed_words,
        verdict,
        flags,
        diff_strip_png,
    }
}

/// Render a list of single-line Unicode strings into one temporary stacked `krilla` PDF page
/// (each string on its own non-overlapping horizontal band) and return each string's tight `InkGrid`.
fn render_reference_unicode_lines(
    texts: &[(&str, bool)],
    fonts: &EmbeddedFontBytes,
    dpi: f32,
) -> Result<Vec<InkGrid>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let page_w = 1800.0f32;
    let row_h = 34.0f32;
    let margin_y = 18.0f32;
    let page_h = (margin_y * 2.0 + texts.len() as f32 * row_h).max(120.0);

    let mut export_blocks = Vec::with_capacity(texts.len());
    for (idx, &(text, bold)) in texts.iter().enumerate() {
        let y0_pt = margin_y + idx as f32 * row_h;
        let y1_pt = y0_pt + 20.0;
        let style = BlockStyle {
            font_size_pt: 14.0,
            bold,
            italic: false,
            underline: false,
            align: TextAlign::Left,
            indent_pt: 0.0,
            line_spacing: 1.2,
        };
        export_blocks.push(ExportPdfBlock {
            page_number: 1,
            nepali: text.to_string(),
            english: None,
            bbox: Some(BBox::clamped(
                24.0 / page_w,
                y0_pt / page_h,
                (page_w - 24.0) / page_w,
                y1_pt / page_h,
            )),
            page_width_pt: Some(page_w),
            page_height_pt: Some(page_h),
            style: Some(style),
        });
    }

    let ref_pdf_bytes =
        export_unicode_pdf("visual-verify-ref", &export_blocks, ExportPdfMode::Nepali, fonts)?;
    let ref_pdf = Pdf::new(Arc::new(ref_pdf_bytes))
        .map_err(|e| anyhow!("hayro failed to parse reference PDF: {e:?}"))?;
    let page = ref_pdf
        .pages()
        .first()
        .ok_or_else(|| anyhow!("reference PDF has no page"))?;
    let scale = (dpi / 72.0).clamp(1.0, 4.0);
    let cache = RenderCache::new();
    let pixmap = render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );

    let mut out = Vec::with_capacity(texts.len());
    for (idx, _) in texts.iter().enumerate() {
        let band_y0 = ((margin_y + idx as f32 * row_h) - 6.0).max(0.0) / page_h;
        let band_y1 = ((margin_y + (idx + 1) as f32 * row_h) - 2.0).min(page_h) / page_h;
        let bbox = BBox::clamped(0.0, band_y0, 1.0, band_y1);
        let grid = InkGrid::from_pixmap_crop(&pixmap, bbox, 0.0, 0.0).tight_crop();
        out.push(grid);
    }
    Ok(out)
}

/// Visually compare a single block crop from `original_pdf_bytes` against arbitrary candidate
/// Unicode text (useful for fault-injection tests and comparing `before` vs `after` extraction!).
pub fn compare_block_visual_against_text(
    original_pdf_bytes: &[u8],
    page_number_1based: usize,
    bbox: BBox,
    candidate_text: &str,
    bold: bool,
    fonts: &EmbeddedFontBytes,
    cfg: &VisualVerifyConfig,
) -> Result<BlockVisualReport> {
    if page_number_1based == 0 {
        bail!("page_number_1based must be >= 1");
    }
    let orig_pdf = Pdf::new(Arc::new(original_pdf_bytes.to_vec()))
        .map_err(|e| anyhow!("hayro failed to parse original PDF: {e:?}"))?;
    let page = orig_pdf
        .pages()
        .get(page_number_1based - 1)
        .ok_or_else(|| anyhow!("page {page_number_1based} out of range"))?;
    let scale = (cfg.dpi / 72.0).clamp(1.0, 4.0);
    let cache = RenderCache::new();
    let orig_pixmap = render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );

    let orig_tight = InkGrid::from_pixmap_crop(&orig_pixmap, bbox, 0.004, 0.004).tight_crop();
    let parsed_grids = render_reference_unicode_lines(&[(candidate_text, bold)], fonts, cfg.dpi)?;
    let parsed_tight = parsed_grids.into_iter().next().unwrap_or_else(InkGrid::empty);

    let cmp = compare_tight_ink_grids(&orig_tight, &parsed_tight, cfg);

    Ok(BlockVisualReport {
        page_number: page_number_1based,
        block_order: 0,
        bbox,
        font_name: String::new(),
        parsed_text: candidate_text.to_string(),
        visual_score: cmp.visual_score,
        glyph_shape_score: cmp.glyph_shape_score,
        zone_profile_score: cmp.zone_profile_score,
        word_gap_score: cmp.word_gap_score,
        aspect_score: cmp.aspect_score,
        orig_word_segments: cmp.orig_word_segments,
        parsed_word_segments: cmp.parsed_word_segments,
        verdict: cmp.verdict,
        flags: cmp.flags,
        diff_strip_png: cmp.diff_strip_png,
    })
}

/// Extract a PDF via `akshar-pdf` and visually verify every selected page and block against
/// the original PDF rendering.
pub fn verify_document_visually(
    original_pdf_bytes: &[u8],
    fonts: &EmbeddedFontBytes,
    cfg: &VisualVerifyConfig,
) -> Result<DocumentVisualReport> {
    let extracted = extract_document_from_bytes(original_pdf_bytes, None)?;
    verify_extracted_document_visually(original_pdf_bytes, &extracted, fonts, cfg)
}

/// Visually verify an already-extracted `ExtractedDocument` against `original_pdf_bytes`.
pub fn verify_extracted_document_visually(
    original_pdf_bytes: &[u8],
    extracted: &ExtractedDocument,
    fonts: &EmbeddedFontBytes,
    cfg: &VisualVerifyConfig,
) -> Result<DocumentVisualReport> {
    let orig_pdf = Pdf::new(Arc::new(original_pdf_bytes.to_vec()))
        .map_err(|e| anyhow!("hayro failed to parse original PDF: {e:?}"))?;
    let hayro_pages = orig_pdf.pages();
    let scale = (cfg.dpi / 72.0).clamp(1.0, 4.0);
    let cache = RenderCache::new();
    let interp = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let pixmap_settings = PixmapSettings {
        x_scale: scale,
        y_scale: scale,
        bg_color: WHITE,
    };

    let available_pages = extracted.page_count.min(hayro_pages.len());
    let page_filter: Option<HashSet<usize>> = if let Some(ref requested) = cfg.pages {
        if requested.is_empty() {
            bail!("requested page list is empty");
        }
        let mut out_of_range: Vec<usize> = requested
            .iter()
            .copied()
            .filter(|&p| p == 0 || p > available_pages)
            .collect();
        if !out_of_range.is_empty() {
            out_of_range.sort_unstable();
            out_of_range.dedup();
            bail!(
                "requested page(s) {:?} out of range (document has {} page(s))",
                out_of_range,
                available_pages
            );
        }
        Some(requested.iter().copied().collect())
    } else {
        None
    };

    let mut page_reports = Vec::new();
    let mut doc_eval_blocks = 0usize;
    let mut doc_passed = 0usize;
    let mut doc_warned = 0usize;
    let mut doc_failed = 0usize;
    let mut doc_score_sum = 0.0f32;
    let mut doc_min_score = 1.0f32;

    for ep in &extracted.pages {
        if let Some(ref allowed) = page_filter
            && !allowed.contains(&ep.page_number)
        {
            continue;
        }
        let Some(hpage) = hayro_pages.get(ep.page_number.saturating_sub(1)) else {
            continue;
        };

        let orig_pixmap = render(hpage, &cache, &interp, &render_settings, &pixmap_settings);

        let candidate_blocks: Vec<&ExtractedBlock> = ep
            .blocks
            .iter()
            .filter(|b| !b.transcoded_text.trim().is_empty())
            .take(cfg.max_blocks_per_page.unwrap_or(usize::MAX))
            .collect();

        let ref_inputs: Vec<(&str, bool)> = candidate_blocks
            .iter()
            .map(|b| (b.transcoded_text.trim(), b.style.bold))
            .collect();
        let ref_grids = render_reference_unicode_lines(&ref_inputs, fonts, cfg.dpi)?;

        let mut block_reports = Vec::with_capacity(candidate_blocks.len());
        let mut p_eval = 0usize;
        let mut p_pass = 0usize;
        let mut p_warn = 0usize;
        let mut p_fail = 0usize;
        let mut p_sum = 0.0f32;
        let mut p_min = 1.0f32;

        for (blk, parsed_tight) in candidate_blocks.into_iter().zip(ref_grids) {
            let orig_tight =
                InkGrid::from_pixmap_crop(&orig_pixmap, blk.bbox, 0.004, 0.004).tight_crop();
            let cmp = compare_tight_ink_grids(&orig_tight, &parsed_tight, cfg);

            if cmp.verdict != VisualVerdict::Skipped {
                p_eval += 1;
                p_sum += cmp.visual_score;
                p_min = p_min.min(cmp.visual_score);
                match cmp.verdict {
                    VisualVerdict::Pass => p_pass += 1,
                    VisualVerdict::Warn => p_warn += 1,
                    VisualVerdict::Fail => p_fail += 1,
                    VisualVerdict::Skipped => {}
                }
            }

            block_reports.push(BlockVisualReport {
                page_number: ep.page_number,
                block_order: blk.block_order,
                bbox: blk.bbox,
                font_name: blk.font_name.clone(),
                parsed_text: blk.transcoded_text.clone(),
                visual_score: cmp.visual_score,
                glyph_shape_score: cmp.glyph_shape_score,
                zone_profile_score: cmp.zone_profile_score,
                word_gap_score: cmp.word_gap_score,
                aspect_score: cmp.aspect_score,
                orig_word_segments: cmp.orig_word_segments,
                parsed_word_segments: cmp.parsed_word_segments,
                verdict: cmp.verdict,
                flags: cmp.flags,
                diff_strip_png: cmp.diff_strip_png,
            });
        }

        doc_eval_blocks += p_eval;
        doc_passed += p_pass;
        doc_warned += p_warn;
        doc_failed += p_fail;
        doc_score_sum += p_sum;
        if p_eval > 0 {
            doc_min_score = doc_min_score.min(p_min);
        }

        let (p_mean, p_min_opt, p_status) = if p_eval > 0 {
            let mean = p_sum / p_eval as f32;
            let status = if mean >= cfg.pass_threshold {
                VisualReportStatus::Pass
            } else {
                VisualReportStatus::Fail
            };
            (Some(mean), Some(p_min), status)
        } else {
            (None, None, VisualReportStatus::NotEvaluated)
        };

        page_reports.push(PageVisualReport {
            page_number: ep.page_number,
            extraction_mode: ep.extraction_mode.clone(),
            status: p_status,
            evaluated_blocks: p_eval,
            passed_blocks: p_pass,
            warned_blocks: p_warn,
            failed_blocks: p_fail,
            mean_visual_score: p_mean,
            min_visual_score: p_min_opt,
            blocks: block_reports,
        });
    }

    let (doc_mean, doc_min_opt, doc_status) = if doc_eval_blocks > 0 {
        let mean = doc_score_sum / doc_eval_blocks as f32;
        let status = if mean >= cfg.pass_threshold {
            VisualReportStatus::Pass
        } else {
            VisualReportStatus::Fail
        };
        (Some(mean), Some(doc_min_score), status)
    } else {
        (None, None, VisualReportStatus::NotEvaluated)
    };

    Ok(DocumentVisualReport {
        page_count: extracted.page_count,
        evaluated_pages: page_reports.len(),
        status: doc_status,
        evaluated_blocks: doc_eval_blocks,
        passed_blocks: doc_passed,
        warned_blocks: doc_warned,
        failed_blocks: doc_failed,
        mean_visual_score: doc_mean,
        min_visual_score: doc_min_opt,
        pages: page_reports,
    })
}

/// Decompose Unicode Canonical Composition Exclusion Devanagari nukta code points
/// (`U+0929`, `U+0931`, `U+0934`, `U+0958..=U+095F`) to official NFC `base + U+093C`.
#[inline]
fn decompose_devanagari_nukta(ch: char) -> Option<(char, char)> {
    let pair = match ch {
        '\u{0929}' => ('\u{0928}', '\u{093C}'), // ऩ -> न + ़
        '\u{0931}' => ('\u{0930}', '\u{093C}'), // ऱ -> र + ़
        '\u{0934}' => ('\u{0933}', '\u{093C}'), // ऴ -> ळ + ़
        '\u{0958}' => ('\u{0915}', '\u{093C}'), // क़ -> क + ़
        '\u{0959}' => ('\u{0916}', '\u{093C}'), // ख़ -> ख + ़
        '\u{095A}' => ('\u{0917}', '\u{093C}'), // ग़ -> ग + ़
        '\u{095B}' => ('\u{091C}', '\u{093C}'), // ज़ -> ज + ़
        '\u{095C}' => ('\u{0921}', '\u{093C}'), // ड़ -> ड + ़
        '\u{095D}' => ('\u{0922}', '\u{093C}'), // ढ़ -> ढ + ़
        '\u{095E}' => ('\u{092B}', '\u{093C}'), // फ़ -> फ + ़
        '\u{095F}' => ('\u{092F}', '\u{093C}'), // य़ -> य + ़
        '\u{09DC}' => ('\u{09A1}', '\u{09BC}'), // ড় -> ড + ়
        '\u{09DD}' => ('\u{09A2}', '\u{09BC}'), // ঢ় -> ঢ + ়
        '\u{09DF}' => ('\u{09AF}', '\u{09BC}'), // য় -> য + ়
        _ => return None,
    };
    Some(pair)
}

/// Normalize text for human-reading semantic comparison:
/// collapses all Unicode whitespace, strips soft hyphens / invisible formatters,
/// canonicalizes excluded Devanagari nukta code points to NFC `base + U+093C`,
/// and normalizes punctuation dashes/quotes and spacing around dandas (`।`),
/// while strictly preserving every Devanagari letter, matra, halant, bindu, and digit script.
fn normalize_semantic_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if matches!(ch, '\u{00AD}' | '\u{200B}' | '\u{2060}' | '\u{FEFF}') {
            continue;
        }
        if let Some((base, nukta)) = decompose_devanagari_nukta(ch) {
            out.push(base);
            out.push(nukta);
            prev_space = false;
            continue;
        }
        let mapped = if ch.is_whitespace() {
            ' '
        } else {
            match ch {
                '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
                '\u{2018}' | '\u{2019}' => '\'',
                '\u{201C}' | '\u{201D}' => '"',
                other => other,
            }
        };
        if mapped == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            // Normalize harmless space immediately before punctuation (e.g. `थियो ।` vs `थियो।`)
            if matches!(mapped, '।' | '॥' | ',' | '.' | ';' | ':' | '?' | '!' | ')')
                && out.ends_with(' ')
            {
                out.pop();
            }
            out.push(mapped);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn levenshtein_distance<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    let mut prefix = 0usize;
    let min_len = a.len().min(b.len());
    while prefix < min_len && a[prefix] == b[prefix] {
        prefix += 1;
    }
    if prefix == a.len() && prefix == b.len() {
        return 0;
    }
    let a = &a[prefix..];
    let b = &b[prefix..];
    let mut suffix = 0usize;
    let max_suffix = a.len().min(b.len());
    while suffix < max_suffix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    let a = &a[..a.len() - suffix];
    let b = &b[..b.len() - suffix];
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let (a, b) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn norm_similarity<T: PartialEq>(a: &[T], b: &[T]) -> f32 {
    let max_len = a.len().max(b.len());
    if max_len == 0 {
        return 1.0;
    }
    let dist = levenshtein_distance(a, b);
    (1.0 - dist as f32 / max_len as f32).clamp(0.0, 1.0)
}

/// Compare a human/Vision-LLM reading (`expected_human_text`) against `akshar`'s extracted text.
pub fn semantic_text_similarity(
    expected_human_text: &str,
    parsed_text: &str,
) -> SemanticTextSimilarity {
    let norm_a = normalize_semantic_text(expected_human_text);
    let norm_b = normalize_semantic_text(parsed_text);

    let chars_a: Vec<char> = norm_a.chars().collect();
    let chars_b: Vec<char> = norm_b.chars().collect();
    let error_taxonomy = classify_akshara_error_chars(&chars_a, &chars_b);
    let max_chars = chars_a.len().max(chars_b.len());
    let char_similarity = if max_chars == 0 {
        1.0
    } else {
        (1.0 - error_taxonomy.total_edits as f32 / max_chars as f32).clamp(0.0, 1.0)
    };

    let words_a: Vec<&str> = norm_a.split_whitespace().collect();
    let words_b: Vec<&str> = norm_b.split_whitespace().collect();
    let word_similarity = norm_similarity(&words_a, &words_b);

    let spaceless_a: Vec<char> = chars_a.iter().copied().filter(|c| !c.is_whitespace()).collect();
    let spaceless_b: Vec<char> = chars_b.iter().copied().filter(|c| !c.is_whitespace()).collect();
    let spaceless_char_similarity = norm_similarity(&spaceless_a, &spaceless_b);

    let missing_space_suspected = spaceless_char_similarity >= 0.90
        && word_similarity < 0.65
        && words_a.len().abs_diff(words_b.len()) >= 2;

    let digit_script_mismatch = if error_taxonomy.digit_script > 0 {
        let script_mask = |chars: &[char]| -> u8 {
            let mut m = 0u8;
            for &c in chars {
                if c.is_ascii_digit() {
                    m |= 1;
                } else if ('\u{0966}'..='\u{096F}').contains(&c) {
                    m |= 2;
                } else if ('\u{09E6}'..='\u{09EF}').contains(&c) {
                    m |= 4;
                }
            }
            m
        };
        let (ma, mb) = (script_mask(&chars_a), script_mask(&chars_b));
        (ma & !mb) != 0 || (mb & !ma) != 0 || (ma & mb).count_ones() > 1
    } else {
        false
    };

    let semantic_score = (0.60 * char_similarity + 0.40 * word_similarity).clamp(0.0, 1.0);

    SemanticTextSimilarity {
        char_similarity,
        word_similarity,
        spaceless_char_similarity,
        semantic_score,
        missing_space_suspected,
        digit_script_mismatch,
        error_taxonomy,
    }
}

#[inline]
fn is_devanagari_char(ch: char) -> bool {
    matches!(ch, '\u{0900}'..='\u{097F}' | '\u{0980}'..='\u{09FF}')
}

#[inline]
fn is_devanagari_matra(ch: char) -> bool {
    matches!(
        ch,
        '\u{093E}'..='\u{094C}'
            | '\u{0962}'
            | '\u{0963}'
            | '\u{09BE}'..='\u{09CC}'
            | '\u{09D7}'
            | '\u{09E2}'
            | '\u{09E3}'
    )
}

#[inline]
fn is_nukta_or_bindu(ch: char) -> bool {
    matches!(
        ch,
        '\u{0900}'..='\u{0903}'
            | '\u{093C}'
            | '\u{0958}'..='\u{095F}'
            | '\u{0981}'..='\u{0983}'
            | '\u{09BC}'
            | '\u{09DC}'
            | '\u{09DD}'
            | '\u{09DF}'
    )
}

#[inline]
fn is_halant_or_joiner(ch: char) -> bool {
    matches!(ch, '\u{094D}' | '\u{09CD}' | '\u{200C}' | '\u{200D}')
}

#[inline]
fn is_digit_any(ch: char) -> bool {
    ch.is_ascii_digit()
        || ('\u{0966}'..='\u{096F}').contains(&ch)
        || ('\u{09E6}'..='\u{09EF}').contains(&ch)
}

#[inline]
fn is_devanagari_letter(ch: char) -> bool {
    matches!(
        ch,
        '\u{0904}'..='\u{0914}'
            | '\u{0915}'..='\u{0939}'
            | '\u{0960}'
            | '\u{0961}'
            | '\u{0985}'..='\u{09B9}'
            | '\u{09CE}'
            | '\u{09E0}'
            | '\u{09E1}'
            | '\u{09F0}'
            | '\u{09F1}'
    )
}

#[inline]
fn is_danda_or_punct(ch: char) -> bool {
    matches!(ch, '।' | '॥' | '\u{0970}') || ch.is_ascii_punctuation()
}

#[inline]
fn is_preeti_only_symbol(ch: char) -> bool {
    matches!(
        ch,
        ']' | '[' | '{' | '}' | '\\' | '|' | '/' | '^' | '~' | '`' | '@' | '#' | '$' | '%' | '&' | '*' | '+' | '=' | '<' | '>' | '_'
    )
}

#[inline]
fn is_combining_or_joiner(ch: char) -> bool {
    is_devanagari_matra(ch)
        || is_halant_or_joiner(ch)
        || matches!(
            ch,
            '\u{0900}'..='\u{0903}' | '\u{093C}' | '\u{0981}'..='\u{0983}' | '\u{09BC}'
        )
}

#[inline]
fn is_indic_nukta(ch: char) -> bool {
    matches!(ch, '\u{093C}' | '\u{09BC}')
}

#[inline]
fn is_ra_halant_pair(a: char, b: char) -> bool {
    (a == 'र' && b == '\u{094D}') || (a == 'র' && b == '\u{09CD}')
}

fn has_devanagari_near(seq: &[char], idx: usize, radius: usize) -> bool {
    let lo = idx.saturating_sub(radius);
    let hi = idx.saturating_add(radius + 1).min(seq.len());
    seq[lo..hi].iter().any(|&c| is_devanagari_char(c))
}

fn is_ra_halant_context(seq: &[char], idx: usize) -> bool {
    let ch = seq[idx];
    let prev = idx.checked_sub(1).and_then(|p| seq.get(p).copied());
    let next = seq.get(idx + 1).copied();
    match ch {
        'र' => prev == Some('\u{094D}') || next == Some('\u{094D}'),
        'র' => prev == Some('\u{09CD}') || next == Some('\u{09CD}'),
        '\u{094D}' => prev == Some('र') || next == Some('र'),
        '\u{09CD}' => prev == Some('র') || next == Some('র'),
        // Eyelash-ra (`र्‍`) or Bengali `র‍্য`: ZWJ adjacent to ra+halant.
        '\u{200D}' => {
            (idx >= 2 && seq[idx - 2] == 'र' && seq[idx - 1] == '\u{094D}')
                || (idx >= 1 && seq[idx - 1] == 'র' && next == Some('\u{09CD}'))
        }
        _ => false,
    }
}

/// Check whether `seq[idx..idx+2]` is an intact Devanagari or Bengali *reph* pair.
#[inline]
fn is_reph_at(seq: &[char], idx: usize) -> bool {
    idx + 1 < seq.len() && is_ra_halant_pair(seq[idx], seq[idx + 1])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RephSide {
    Before,
    After,
}

/// Return the start of an intact *reph* pair immediately after `pos`,
/// allowing an optional single Indic nukta (`U+093C`/`U+09BC`) between the edited letter and *reph*.
#[inline]
fn reph_after_pos(seq: &[char], pos: usize) -> Option<usize> {
    if is_reph_at(seq, pos) {
        Some(pos)
    } else if seq.get(pos).copied().is_some_and(is_indic_nukta) && is_reph_at(seq, pos + 1) {
        Some(pos + 1)
    } else {
        None
    }
}

/// Return the start of an intact *reph* pair immediately before `pos`,
/// allowing an optional single Indic nukta (`U+093C`/`U+09BC`) between *reph* and the edited letter.
#[inline]
fn reph_before_pos(seq: &[char], pos: usize) -> Option<usize> {
    if pos >= 2 && is_reph_at(seq, pos - 2) {
        Some(pos - 2)
    } else if pos >= 3 && is_indic_nukta(seq[pos - 1]) && is_reph_at(seq, pos - 3) {
        Some(pos - 3)
    } else {
        None
    }
}

/// Record the matched `(RephSide, reph_a, reph_b)` anchor if `Del`/`Ins` sits immediately before
/// or after an intact *reph* pair `['र', '\u{094D}']` aligned across both `a` and `b`.
fn reph_del_anchor(a: &[char], b: &[char], a_idx: usize, j: usize) -> Option<(RephSide, usize, usize)> {
    if let (Some(ra), Some(rb)) = (reph_before_pos(a, a_idx), reph_before_pos(b, j)) {
        Some((RephSide::After, ra, rb))
    } else if let (Some(ra), Some(rb)) = (reph_after_pos(a, a_idx + 1), reph_after_pos(b, j)) {
        Some((RephSide::Before, ra, rb))
    } else {
        None
    }
}

fn reph_ins_anchor(a: &[char], b: &[char], i: usize, b_idx: usize) -> Option<(RephSide, usize, usize)> {
    if let (Some(ra), Some(rb)) = (reph_before_pos(a, i), reph_before_pos(b, b_idx)) {
        Some((RephSide::After, ra, rb))
    } else if let (Some(ra), Some(rb)) = (reph_after_pos(a, i), reph_after_pos(b, b_idx + 1)) {
        Some((RephSide::Before, ra, rb))
    } else {
        None
    }
}

fn classify_single_char(ch: char, in_ra_halant_ctx: bool, cross_script_dev: bool) -> AksharaErrorKind {
    if ch.is_whitespace() {
        AksharaErrorKind::WhitespaceSplit
    } else if is_digit_any(ch) {
        AksharaErrorKind::DigitScript
    } else if in_ra_halant_ctx {
        AksharaErrorKind::RephR
    } else if is_halant_or_joiner(ch) {
        AksharaErrorKind::ConjunctHalant
    } else if is_nukta_or_bindu(ch) {
        AksharaErrorKind::NuktaBindu
    } else if is_devanagari_matra(ch) {
        AksharaErrorKind::MatraOrder
    } else if is_devanagari_letter(ch) {
        AksharaErrorKind::ConsonantVowel
    } else if cross_script_dev && (ch.is_ascii_alphabetic() || is_preeti_only_symbol(ch)) {
        AksharaErrorKind::LatinMistranscode
    } else {
        AksharaErrorKind::PunctuationOther
    }
}

fn classify_edit_pair(
    ca: char,
    cb: char,
    ra_ctx_a: bool,
    ra_ctx_b: bool,
) -> AksharaErrorKind {
    if ca.is_whitespace() || cb.is_whitespace() {
        return AksharaErrorKind::WhitespaceSplit;
    }
    if is_digit_any(ca) || is_digit_any(cb) {
        return AksharaErrorKind::DigitScript;
    }
    let a_dev = is_devanagari_char(ca);
    let b_dev = is_devanagari_char(cb);
    if (a_dev && cb.is_ascii_alphabetic()) || (b_dev && ca.is_ascii_alphabetic()) {
        return AksharaErrorKind::LatinMistranscode;
    }
    if is_danda_or_punct(ca) && is_danda_or_punct(cb) {
        return AksharaErrorKind::PunctuationOther;
    }
    if (a_dev && is_preeti_only_symbol(cb)) || (b_dev && is_preeti_only_symbol(ca)) {
        return AksharaErrorKind::LatinMistranscode;
    }
    if ra_ctx_a || ra_ctx_b {
        return AksharaErrorKind::RephR;
    }
    if is_halant_or_joiner(ca) || is_halant_or_joiner(cb) {
        return AksharaErrorKind::ConjunctHalant;
    }
    if is_nukta_or_bindu(ca) || is_nukta_or_bindu(cb) {
        return AksharaErrorKind::NuktaBindu;
    }
    if is_devanagari_matra(ca) || is_devanagari_matra(cb) {
        return AksharaErrorKind::MatraOrder;
    }
    if is_devanagari_letter(ca) || is_devanagari_letter(cb) {
        return AksharaErrorKind::ConsonantVowel;
    }
    AksharaErrorKind::PunctuationOther
}

/// Snap `idx` strictly inside `(1..seq.len())` to avoid splitting a Devanagari combining
/// sequence or `['र', '्']` / `['्', 'र']` pair when bisecting in Hirschberg alignment.
fn snap_to_cluster_boundary(seq: &[char], idx: usize) -> usize {
    let len = seq.len();
    let clamped = idx.clamp(1, len - 1);
    let is_split_bad = |p: usize| -> bool {
        if p == 0 || p >= len {
            return false;
        }
        is_combining_or_joiner(seq[p])
            || (seq[p - 1] == '\u{094D}' && seq[p] == 'र')
            || (seq[p - 1] == 'र' && seq[p] == '\u{094D}')
    };
    if !is_split_bad(clamped) {
        return clamped;
    }
    for delta in 1..=8usize {
        if clamped + delta < len && !is_split_bad(clamped + delta) {
            return clamped + delta;
        }
        if clamped > delta && !is_split_bad(clamped - delta) {
            return clamped - delta;
        }
    }
    clamped
}

/// Trim identical prefix/suffix from `(a, b)` while keeping 2 chars of *reph* context and
/// never cutting inside a Devanagari combining sequence.
fn trim_shared_context<'a>(a: &'a [char], b: &'a [char]) -> (&'a [char], &'a [char]) {
    let min_len = a.len().min(b.len());
    let mut prefix = 0usize;
    while prefix < min_len && a[prefix] == b[prefix] {
        prefix += 1;
    }
    if prefix == a.len() && prefix == b.len() {
        return (&[], &[]);
    }
    let mut start = prefix.saturating_sub(2);
    let min_start = start.saturating_sub(6);
    while start > min_start
        && (is_combining_or_joiner(a[start])
            || (a[start - 1] == '\u{094D}' && a[start] == 'र'))
    {
        start -= 1;
    }

    let max_suffix = (a.len() - start).min(b.len() - start);
    let mut suffix = 0usize;
    while suffix < max_suffix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    let mut keep_suffix = suffix.saturating_sub(2);
    let min_keep = keep_suffix.saturating_sub(6);
    while keep_suffix > min_keep {
        let pos_a = a.len() - keep_suffix;
        if pos_a < a.len()
            && (is_combining_or_joiner(a[pos_a])
                || (pos_a > 0 && a[pos_a - 1] == '\u{094D}' && a[pos_a] == 'र'))
        {
            keep_suffix -= 1;
        } else {
            break;
        }
    }
    (&a[start..a.len() - keep_suffix], &b[start..b.len() - keep_suffix])
}

/// Extract whitespace-delimited token byte spans `(start, end)` from `seq`.
fn whitespace_tokens(seq: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < seq.len() {
        while i < seq.len() && seq[i].is_whitespace() {
            i += 1;
        }
        let start = i;
        while i < seq.len() && !seq[i].is_whitespace() {
            i += 1;
        }
        if i > start {
            out.push((start, i));
        }
    }
    out
}

/// Patience-LIS backbone: return strictly ordered `(a_start, a_end, b_start, b_end)` anchors
/// for tokens occurring **exactly once** in `a` and **exactly once** in `b`.
fn patience_unique_anchors(a: &[char], b: &[char]) -> Vec<(usize, usize, usize, usize)> {
    let toks_a = whitespace_tokens(a);
    let toks_b = whitespace_tokens(b);
    if toks_a.is_empty() || toks_b.is_empty() {
        return Vec::new();
    }
    let mut map_a: std::collections::HashMap<&[char], (usize, usize, usize)> =
        std::collections::HashMap::with_capacity(toks_a.len());
    for (s, e) in toks_a {
        let slice = &a[s..e];
        map_a
            .entry(slice)
            .and_modify(|entry| entry.0 += 1)
            .or_insert((1, s, e));
    }
    let mut map_b: std::collections::HashMap<&[char], (usize, usize, usize)> =
        std::collections::HashMap::with_capacity(toks_b.len());
    for (s, e) in toks_b {
        let slice = &b[s..e];
        map_b
            .entry(slice)
            .and_modify(|entry| entry.0 += 1)
            .or_insert((1, s, e));
    }
    let mut pairs: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (slice, (cnt_a, sa, ea)) in &map_a {
        if *cnt_a == 1
            && let Some((cnt_b, sb, eb)) = map_b.get(slice)
            && *cnt_b == 1
        {
            pairs.push((*sa, *ea, *sb, *eb));
        }
    }
    if pairs.is_empty() {
        return Vec::new();
    }
    pairs.sort_unstable_by_key(|&(sa, _, _, _)| sa);

    // Classic O(K log K) patience sorting LIS on `sb`.
    let mut tails: Vec<usize> = Vec::with_capacity(pairs.len());
    let mut prev: Vec<Option<usize>> = vec![None; pairs.len()];
    for (idx, &(_, _, sb, _)) in pairs.iter().enumerate() {
        let pos = tails.partition_point(|&ti| pairs[ti].2 < sb);
        if pos > 0 {
            prev[idx] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(idx);
        } else {
            tails[pos] = idx;
        }
    }
    let mut anchors = Vec::new();
    let mut cur = tails.last().copied();
    while let Some(idx) = cur {
        anchors.push(pairs[idx]);
        cur = prev[idx];
    }
    anchors.reverse();
    anchors
}

/// Forward last-row Levenshtein distance from `a` to every prefix of `b`.
fn lev_row_fwd(a: &[char], b: &[char]) -> Vec<u32> {
    let n = b.len();
    let mut prev: Vec<u32> = (0..=n as u32).collect();
    let mut curr = vec![0u32; n + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = (i + 1) as u32;
        for (j, &cb) in b.iter().enumerate() {
            let cost = u32::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev
}

/// Reverse last-row Levenshtein distance from `a` to every suffix of `b` (indexed by suffix split `j`).
fn lev_row_rev(a: &[char], b: &[char]) -> Vec<u32> {
    let n = b.len();
    let mut prev: Vec<u32> = (0..=n as u32).collect();
    let mut curr = vec![0u32; n + 1];
    for (i, &ca) in a.iter().rev().enumerate() {
        curr[0] = (i + 1) as u32;
        for (j, &cb) in b.iter().rev().enumerate() {
            let cost = u32::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev
}

/// Recursively classify `(a, b)` via Hirschberg linear-space global bisection down to
/// `<= DIRECT_MAX` exact OSA leaves.
fn classify_gap_hirschberg(a: &[char], b: &[char], merged: &mut AksharaErrorTaxonomy) {
    const DIRECT_MAX: usize = 512;
    const LEAF_MAX: usize = 256;

    let (a, b) = trim_shared_context(a, b);
    if a.is_empty() && b.is_empty() {
        return;
    }
    if a.is_empty() {
        for chunk in b.chunks(LEAF_MAX) {
            merged.merge(&classify_akshara_error_chunk(&[], chunk));
        }
        return;
    }
    if b.is_empty() {
        for chunk in a.chunks(LEAF_MAX) {
            merged.merge(&classify_akshara_error_chunk(chunk, &[]));
        }
        return;
    }
    if a.len() <= DIRECT_MAX && b.len() <= DIRECT_MAX {
        merged.merge(&classify_akshara_error_chunk(a, b));
        return;
    }

    if a.len() >= b.len() {
        let mid = snap_to_cluster_boundary(a, a.len() / 2);
        let fwd = lev_row_fwd(&a[..mid], b);
        let rev = lev_row_rev(&a[mid..], b);
        let n = b.len();
        let mut best_j = 0usize;
        let mut best_cost = u32::MAX;
        let mut best_is_ws = false;
        for j in 0..=n {
            let cost = fwd[j].saturating_add(rev[n - j]);
            let is_ws = j == 0 || j == n || b[j].is_whitespace() || b[j - 1].is_whitespace();
            if cost < best_cost || (cost == best_cost && is_ws && !best_is_ws) {
                best_cost = cost;
                best_j = j;
                best_is_ws = is_ws;
            }
        }
        classify_gap_hirschberg(&a[..mid], &b[..best_j], merged);
        classify_gap_hirschberg(&a[mid..], &b[best_j..], merged);
    } else {
        let mid = snap_to_cluster_boundary(b, b.len() / 2);
        let fwd = lev_row_fwd(&b[..mid], a);
        let rev = lev_row_rev(&b[mid..], a);
        let m = a.len();
        let mut best_i = 0usize;
        let mut best_cost = u32::MAX;
        let mut best_is_ws = false;
        for i in 0..=m {
            let cost = fwd[i].saturating_add(rev[m - i]);
            let is_ws = i == 0 || i == m || a[i].is_whitespace() || a[i - 1].is_whitespace();
            if cost < best_cost || (cost == best_cost && is_ws && !best_is_ws) {
                best_cost = cost;
                best_i = i;
                best_is_ws = is_ws;
            }
        }
        classify_gap_hirschberg(&a[..best_i], &b[..mid], merged);
        classify_gap_hirschberg(&a[best_i..], &b[mid..], merged);
    }
}

#[derive(Clone, Copy)]
enum EditOp {
    Transpose(AksharaErrorKind),
    Sub(AksharaErrorKind),
    Del {
        ch: char,
        kind: AksharaErrorKind,
        reph_anchor: Option<(RephSide, usize, usize)>,
    },
    Ins {
        ch: char,
        kind: AksharaErrorKind,
        reph_anchor: Option<(RephSide, usize, usize)>,
    },
}

/// Classify Akshara-level differences between `expected_human_text` and `parsed_text`
/// using normalized Optimal String Alignment (OSA / restricted Damerau-Levenshtein) backtracking.
///
/// Long inputs (`> 512` chars) trim shared prefix/suffix (cluster- and *reph*-safe), align
/// globally unique whitespace tokens via Patience-LIS (eliminating repeated boilerplate ambiguity
/// at arbitrary drift), and bisect remaining gaps with Hirschberg linear-space global alignment
/// down to `<= 512`-char exact OSA leaves merged via [`AksharaErrorTaxonomy::merge`].
pub fn classify_akshara_errors(
    expected_human_text: &str,
    parsed_text: &str,
) -> AksharaErrorTaxonomy {
    let norm_a = normalize_semantic_text(expected_human_text);
    let norm_b = normalize_semantic_text(parsed_text);
    let chars_a: Vec<char> = norm_a.chars().collect();
    let chars_b: Vec<char> = norm_b.chars().collect();
    classify_akshara_error_chars(&chars_a, &chars_b)
}

fn classify_akshara_error_chars(a: &[char], b: &[char]) -> AksharaErrorTaxonomy {
    const DIRECT_MAX: usize = 512;
    if a.is_empty() && b.is_empty() {
        return AksharaErrorTaxonomy::default();
    }

    let (a, b) = trim_shared_context(a, b);
    if a.is_empty() && b.is_empty() {
        return AksharaErrorTaxonomy::default();
    }
    if a.len() <= DIRECT_MAX && b.len() <= DIRECT_MAX {
        return classify_akshara_error_chunk(a, b);
    }

    let anchors = patience_unique_anchors(a, b);
    let mut merged = AksharaErrorTaxonomy::default();
    let mut ai = 0usize;
    let mut bi = 0usize;
    for (sa, ea, sb, eb) in anchors {
        if ai < sa || bi < sb {
            classify_gap_hirschberg(&a[ai..sa], &b[bi..sb], &mut merged);
        }
        // `a[sa..ea] == b[sb..eb]` is an exact zero-edit match.
        ai = ea;
        bi = eb;
    }
    if ai < a.len() || bi < b.len() {
        classify_gap_hirschberg(&a[ai..], &b[bi..], &mut merged);
    }
    merged
}

/// Check whether `a[i-4..i]` and `b[j-4..j]` swap an intact Devanagari *reph* pair `['र', '्']`
/// with a 2-char matra-bearing syllable `[C, M]` (e.g., `पर्ने` <-> `पनेर्`, `कार्यालय` <-> `कायार्लय`).
#[inline]
fn is_reph_syllable_swap(a: &[char], b: &[char], i: usize, j: usize) -> bool {
    if i < 4 || j < 4 {
        return false;
    }
    let a_reph_first = is_reph_at(a, i - 4)
        && is_reph_at(b, j - 2)
        && a[i - 2] == b[j - 4]
        && a[i - 1] == b[j - 3]
        && is_devanagari_letter(a[i - 2])
        && is_devanagari_matra(a[i - 1]);
    let b_reph_first = is_reph_at(b, j - 4)
        && is_reph_at(a, i - 2)
        && b[j - 2] == a[i - 4]
        && b[j - 1] == a[i - 3]
        && is_devanagari_letter(b[j - 2])
        && is_devanagari_matra(b[j - 1]);
    a_reph_first || b_reph_first
}

fn classify_akshara_error_chunk(a: &[char], b: &[char]) -> AksharaErrorTaxonomy {
    let mut tax = AksharaErrorTaxonomy::default();
    let m = a.len();
    let n = b.len();

    if m == 0 && n == 0 {
        return tax;
    }

    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];
    for i in 0..=m {
        dp[i * stride] = i as u32;
    }
    for (j, cell) in dp.iter_mut().enumerate().take(n + 1) {
        *cell = j as u32;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = u32::from(a[i - 1] != b[j - 1]);
            let mut best = (dp[(i - 1) * stride + j] + 1)
                .min(dp[i * stride + (j - 1)] + 1)
                .min(dp[(i - 1) * stride + (j - 1)] + cost);
            if i >= 2
                && j >= 2
                && a[i - 1] == b[j - 2]
                && a[i - 2] == b[j - 1]
                && a[i - 1] != a[i - 2]
            {
                best = best.min(dp[(i - 2) * stride + (j - 2)] + 1);
            }
            if is_reph_syllable_swap(a, b, i, j) {
                best = best.min(dp[(i - 4) * stride + (j - 4)] + 2);
            }
            dp[i * stride + j] = best;
        }
    }

    // Backtrack optimal edit script.
    let mut ops: Vec<EditOp> = Vec::new();
    let mut i = m;
    let mut j = n;
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && a[i - 1] == b[j - 1] {
            i -= 1;
            j -= 1;
            continue;
        }
        let cur = dp[i * stride + j];
        let ws_mismatch = i > 0 && j > 0 && (a[i - 1].is_whitespace() != b[j - 1].is_whitespace());
        if is_reph_syllable_swap(a, b, i, j) && cur == dp[(i - 4) * stride + (j - 4)] + 2 {
            // Exact parity with `कार्य` <-> `कायर्` (2 `RephR` edits instead of 4 diagonal `Sub`s).
            ops.push(EditOp::Sub(AksharaErrorKind::RephR));
            ops.push(EditOp::Sub(AksharaErrorKind::RephR));
            i -= 4;
            j -= 4;
        } else if i >= 2
            && j >= 2
            && a[i - 1] == b[j - 2]
            && a[i - 2] == b[j - 1]
            && cur == dp[(i - 2) * stride + (j - 2)] + 1
        {
            let ra = is_ra_halant_context(a, i - 1) || is_ra_halant_context(a, i - 2);
            let rb = is_ra_halant_context(b, j - 1) || is_ra_halant_context(b, j - 2);
            let kind = classify_edit_pair(a[i - 2], a[i - 1], ra, rb);
            ops.push(EditOp::Transpose(kind));
            i -= 2;
            j -= 2;
        } else if ws_mismatch && a[i - 1].is_whitespace() && cur == dp[(i - 1) * stride + j] + 1 {
            // Avoid swallowing adjacent Latin/Digit substitutions via `Sub(ws, non_ws)`.
            ops.push(EditOp::Del {
                ch: a[i - 1],
                kind: AksharaErrorKind::WhitespaceSplit,
                reph_anchor: None,
            });
            i -= 1;
        } else if ws_mismatch && b[j - 1].is_whitespace() && cur == dp[i * stride + (j - 1)] + 1 {
            ops.push(EditOp::Ins {
                ch: b[j - 1],
                kind: AksharaErrorKind::WhitespaceSplit,
                reph_anchor: None,
            });
            j -= 1;
        } else if i > 0 && j > 0 && cur == dp[(i - 1) * stride + (j - 1)] + 1 {
            let ra = is_ra_halant_context(a, i - 1);
            let rb = is_ra_halant_context(b, j - 1);
            let kind = classify_edit_pair(a[i - 1], b[j - 1], ra, rb);
            ops.push(EditOp::Sub(kind));
            i -= 1;
            j -= 1;
        } else if i > 0 && cur == dp[(i - 1) * stride + j] + 1 {
            let ch = a[i - 1];
            let kind = classify_single_char(
                ch,
                is_ra_halant_context(a, i - 1),
                has_devanagari_near(b, j, 8),
            );
            ops.push(EditOp::Del {
                ch,
                kind,
                reph_anchor: reph_del_anchor(a, b, i - 1, j),
            });
            i -= 1;
        } else if j > 0 {
            let ch = b[j - 1];
            let kind = classify_single_char(
                ch,
                is_ra_halant_context(b, j - 1),
                has_devanagari_near(a, i, 8),
            );
            ops.push(EditOp::Ins {
                ch,
                kind,
                reph_anchor: reph_ins_anchor(a, b, i, j - 1),
            });
            j -= 1;
        } else {
            break;
        }
    }

    // Reclassify exact Devanagari reph migration (e.g. `कार्य` <-> `कायर्`, `कर्ज़ा` <-> `कज़र्`):
    // OSA keeps the 2-char `['र', '्']` pair matched and emits Del(c) + Ins(c) on opposite sides
    // of the SAME matched `(reph_a, reph_b)` coordinate pair (drift-invariant, zero false positives).
    let mut reph_reclass = vec![false; ops.len()];
    for (idx_d, op_d) in ops.iter().enumerate() {
        let EditOp::Del {
            ch: dc,
            reph_anchor: Some((side_d, ra_d, rb_d)),
            ..
        } = *op_d
        else {
            continue;
        };
        if !is_devanagari_letter(dc) && dc != '\u{093C}' {
            continue;
        }
        for (idx_i, op_i) in ops.iter().enumerate() {
            if reph_reclass[idx_i] {
                continue;
            }
            let EditOp::Ins {
                ch: ic,
                reph_anchor: Some((side_i, ra_i, rb_i)),
                ..
            } = *op_i
            else {
                continue;
            };
            if dc == ic && side_d != side_i && ra_d == ra_i && rb_d == rb_i {
                reph_reclass[idx_d] = true;
                reph_reclass[idx_i] = true;
                break;
            }
        }
    }

    for (idx, op) in ops.into_iter().enumerate() {
        match op {
            EditOp::Transpose(kind) => tax.record(kind, true),
            EditOp::Sub(kind) => tax.record(kind, false),
            EditOp::Del { kind, .. } | EditOp::Ins { kind, .. } => {
                let effective = if reph_reclass[idx] {
                    AksharaErrorKind::RephR
                } else {
                    kind
                };
                tax.record(effective, false);
            }
        }
    }

    tax.recompute_dominant();
    tax
}
