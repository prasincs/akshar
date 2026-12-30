use crate::kalimati_cmap::{
    PRE_I_MARK, REPH_MARK, Type0CmapRepair, finalize_decoded_cid_text_with_options,
    push_with_devanagari_digits, ttf_ascii_digits_are_devanagari,
};
use akshar_transcode::{
    compute_font_fingerprint, contains_devanagari, is_devanagari, lint_unicode_confidence,
    resolve_font, strip_subset_prefix, transcode_span_no_lint,
};
use akshar_types::{
    BBox, BlockStyle, BsDateMention, CmapHealth, ConfidenceReport, FontAuditEntry,
    FontResolutionTier, LegacyFont, extract_bs_dates,
};
use anyhow::{Context, Result};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};
use pdf_extract::{MediaBox, OutputDev, OutputError, Transform};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// Raw text span extracted from a PDF page before block grouping.
#[derive(Debug, Clone)]
pub struct RawSpan {
    pub page_number: usize,
    pub bbox: BBox,
    pub raw_font_name: String,
    pub font_fingerprint: String,
    pub font_size: f32,
    pub raw_text: String,
    pub is_faux_bold: bool,
}

/// Logical block (line or grouped span) with normalized page coordinates and transcoded UTF-8.
#[derive(Debug, Clone)]
pub struct ExtractedBlock {
    pub block_order: usize,
    pub bbox: BBox,
    pub raw_text: String,
    pub font_name: String,
    pub font_fingerprint: String,
    pub resolved_font: LegacyFont,
    pub resolution_tier: FontResolutionTier,
    pub transcoded_text: String,
    pub confidence: ConfidenceReport,
    pub style: BlockStyle,
}

/// Extracted page containing logical blocks and a per-font audit summary.
#[derive(Debug, Clone)]
pub struct ExtractedPage {
    pub page_number: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub extraction_mode: String,
    pub font_audit: Vec<FontAuditEntry>,
    pub raw_spans: Vec<RawSpan>,
    pub blocks: Vec<ExtractedBlock>,
}

/// Full extracted document result.
#[derive(Debug, Clone)]
pub struct ExtractedDocument {
    pub page_count: usize,
    pub pages: Vec<ExtractedPage>,
    pub bs_dates: Vec<BsDateMention>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimpleBaseEncoding {
    WinAnsi,
    MacRoman,
    Standard,
}

/// Compact 2-level paged CID -> Unicode lookup table (`[u16; 256]` directory + 1 KiB active pages
/// indexing into a single packed UTF-8 arena `String`).
/// Eliminates SipHash overhead and per-glyph heap `String` allocations on Type0 CID fonts:
/// - `entry == 0` => unmapped
/// - `bit31 == 0` => single Unicode scalar (`char::from_u32(entry - 1)`)
/// - `bit31 == 1` => slice `(off = entry & 0x007F_FFFF, len = (entry >> 23) & 0xFF)` in `arena`
#[derive(Debug, Clone)]
struct PagedCidTable {
    dir: Box<[u16; 256]>,
    pages: Vec<[u32; 256]>,
    arena: Box<str>,
}

impl PagedCidTable {
    const EMPTY_PAGE: u16 = u16::MAX;

    fn from_map(map: &HashMap<u16, String>) -> Option<Self> {
        if map.is_empty() {
            return None;
        }
        let mut dir = Box::new([Self::EMPTY_PAGE; 256]);
        let mut pages: Vec<[u32; 256]> = Vec::new();
        let mut arena = String::new();
        for (&cid, s) in map {
            if s.is_empty() {
                continue;
            }
            let encoded = {
                let mut chars = s.chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    // Encode single scalar directly (`+1` keeps `0` reserved for unmapped).
                    (ch as u32) + 1
                } else {
                    let off = arena.len();
                    let len = s.len();
                    if off >= (1 << 23) || len > 0xFF {
                        return None;
                    }
                    arena.push_str(s);
                    0x8000_0000 | ((len as u32) << 23) | (off as u32)
                }
            };
            let hi = (cid >> 8) as usize;
            let lo = (cid & 0xFF) as usize;
            let page_idx = if dir[hi] == Self::EMPTY_PAGE {
                if pages.len() >= Self::EMPTY_PAGE as usize {
                    return None;
                }
                let idx = pages.len() as u16;
                pages.push([0u32; 256]);
                dir[hi] = idx;
                idx as usize
            } else {
                dir[hi] as usize
            };
            pages[page_idx][lo] = encoded;
        }
        Some(Self {
            dir,
            pages,
            arena: arena.into_boxed_str(),
        })
    }

    #[inline]
    fn push_decoded(&self, cid: u16, out: &mut String) -> bool {
        let page_idx = self.dir[(cid >> 8) as usize];
        if page_idx == Self::EMPTY_PAGE {
            return false;
        }
        let entry = self.pages[page_idx as usize][(cid & 0xFF) as usize];
        if entry == 0 {
            return false;
        }
        if (entry & 0x8000_0000) == 0 {
            if let Some(ch) = char::from_u32(entry - 1) {
                out.push(ch);
                return true;
            }
            return false;
        }
        let len = ((entry >> 23) & 0xFF) as usize;
        let off = (entry & 0x007F_FFFF) as usize;
        if let Some(slice) = self.arena.get(off..off + len) {
            out.push_str(slice);
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone)]
struct PdfFontMeta {
    raw_base_font: String,
    fingerprint: String,
    is_type0_cid: bool,
    is_type3: bool,
    /// Horizontal glyph-space to text-space width scale (`0.001` for standard 1/1000-em fonts;
    /// `FontMatrix[0]` magnitude for Type3 fonts, e.g. `1/2048` or `1/1000`).
    width_scale: f32,
    base_encoding: SimpleBaseEncoding,
    encoding_differences: HashMap<u8, String>,
    has_to_unicode: bool,
    to_unicode_map: HashMap<u16, String>,
    /// Fast flat 2-level lookup table built once per font for Type0 CID `/ToUnicode` runs.
    cid_lut: Option<PagedCidTable>,
    /// True when reliable PDF width metrics (`/W`+`/DW` for Type0, `/Widths`+`/FirstChar`
    /// for simple fonts) were parsed from the font dictionary.
    has_width_metrics: bool,
    /// Simple font `/FirstChar` and `/Widths` (1/1000 text-space units).
    first_char: Option<u8>,
    simple_widths: Vec<f32>,
    missing_width: f32,
    /// Type0 CIDFont `/W` per-CID widths, large ranges, and `/DW` default width (1/1000 units).
    cid_widths: HashMap<u16, f32>,
    cid_width_ranges: Vec<(u16, u16, f32)>,
    cid_default_width: f32,
    /// Width of the space character (`U+0020`) in 1/1000 text-space units, if known.
    space_width_1000: Option<f32>,
    /// True when a Simple TrueType Devanagari font (e.g. `ABCDEE+Kalimati`) visually draws
    /// Devanagari numerals `०–९` at ASCII `0–9` codepoints.
    ascii_digits_are_devanagari: bool,
    cmap_repair: Option<Type0CmapRepair>,
}

impl PdfFontMeta {
    fn cid_width(&self, cid: u16) -> f32 {
        if let Some(&w) = self.cid_widths.get(&cid) {
            return w;
        }
        for &(start, end, w) in &self.cid_width_ranges {
            if cid >= start && cid <= end {
                return w;
            }
        }
        self.cid_default_width
    }

    fn simple_width(&self, b: u8) -> Option<f32> {
        let fc = self.first_char?;
        if b >= fc {
            let idx = (b - fc) as usize;
            if let Some(&w) = self.simple_widths.get(idx) {
                return Some(w);
            }
        }
        if self.missing_width > 0.0 {
            Some(self.missing_width)
        } else {
            None
        }
    }

    /// Compute exact horizontal advance (in unscaled text-space units) for a PDF string using
    /// font glyph widths (`/W`+`/DW` or `/Widths`), returning `None` if reliable metrics are
    /// unavailable so callers fall back to character-count heuristics.
    fn string_advance_text_space(
        &self,
        bytes: &[u8],
        font_size: f32,
        char_spacing: f32,
        word_spacing: f32,
        horiz_scale: f32,
    ) -> Option<f32> {
        if !self.has_width_metrics || bytes.is_empty() {
            return None;
        }
        if self.is_type0_cid {
            if !bytes.len().is_multiple_of(2) {
                return None;
            }
            let mut total = 0.0f32;
            for chunk in bytes.as_chunks::<2>().0 {
                let cid = u16::from_be_bytes([chunk[0], chunk[1]]);
                let w = self.cid_width(cid);
                total += (w / 1000.0 * font_size + char_spacing) * horiz_scale;
            }
            Some(total)
        } else {
            let mut total = 0.0f32;
            for &b in bytes {
                let w = self.simple_width(b)?;
                // Guard against negative widths and malformed all-zero `/Widths` arrays on legacy
                // non-ToUnicode Nepali PDFs, while allowing legitimate 0-width combining marks in
                // Type3 and `/ToUnicode` fonts (e.g. Chromium/Skia Kohinoor Type3 Devanagari).
                if w < 0.0 || (b != b' ' && w == 0.0 && !self.is_type3 && !self.has_to_unicode) {
                    return None;
                }
                let tw = if b == b' ' { word_spacing } else { 0.0 };
                total += (w * self.width_scale * font_size + char_spacing + tw) * horiz_scale;
            }
            Some(total)
        }
    }

    /// Negative `TJ` kerning adjustment threshold (in 1/1000 text-space units) below which
    /// a horizontal gap denotes a word space.
    fn tj_space_threshold(&self) -> f32 {
        match self.space_width_1000 {
            Some(sw) if sw > 0.0 => -(sw * 0.60).clamp(140.0, 220.0),
            // Typst/LaTeX Type0 CID fonts omit space glyphs and can shrink justified word spaces
            // to ~167-200 units (`Source Sans 3` natural space is ~200), so use -165.0 instead of
            // -200.0 while relying on `tj_split_blocked` to protect intra-cluster adjustments.
            _ if self.is_type0_cid && self.has_to_unicode => -165.0,
            _ => -160.0,
        }
    }

    /// Minimum horizontal gap (in page points) between two adjacent exact-width spans that
    /// indicates a word space.
    fn geometric_space_gap_pt(&self, eff_fs: f32) -> f32 {
        match self.space_width_1000 {
            Some(sw) if sw > 0.0 => {
                (sw / 1000.0 * eff_fs * 0.70).clamp(eff_fs * 0.16, eff_fs * 0.35)
            }
            _ => eff_fs * 0.20,
        }
    }
}

/// Internal horizontal-extent precision metadata paired with each extracted `RawSpan`.
#[derive(Debug, Clone, Copy, Default)]
struct SpanGapHint {
    /// True when `bbox.x1` came from real PDF glyph widths (`/W`+`/DW` or `/Widths`).
    exact_width: bool,
    /// Minimum horizontal gap (in page points) denoting a word break when `exact_width` is true.
    space_gap_pt: f32,
    /// True when the span's text came from ISO 32000-1 `/ActualText` (always Unicode, never
    /// legacy font-encoded bytes like Preeti/Kantipur).
    is_actual_text: bool,
    /// True when rendered with ISO 32000-1 invisible text rendering mode (`3 Tr` or `7 Tr`).
    is_invisible: bool,
    /// True when the span's font required Type0 CMap recovery/repair.
    cmap_repaired: bool,
}

#[inline]
fn is_faux_bold_tr(tr: i64) -> bool {
    matches!(tr, 2 | 6)
}

#[inline]
fn is_invisible_tr(tr: i64) -> bool {
    matches!(tr, 3 | 7)
}

#[derive(Debug, Clone)]
struct ActualTextEntry {
    text: String,
    emitted: bool,
    span_idx: Option<usize>,
}

/// Visual position of a standalone whitespace `Tj`/`TJ`/`ActualText` operator so explicit word
/// spaces survive `BT`/`ET` font-switch boundaries on the same visual line without bleeding onto
/// new lines or across column gutters.
#[derive(Debug, Clone, Copy)]
struct PendingSpace {
    bbox: BBox,
    eff_fs: f32,
    same_bt: bool,
}

/// Custom `pdf_extract::OutputDev` capturing positioned character/word spans with full
/// `adobe-cmap-parser` / CIDFont `ToUnicode` decoding.
pub struct SpanCollectorDev {
    pub page_spans: HashMap<usize, Vec<CollectorSpan>>,
    current_page: usize,
    page_width: f64,
    page_height: f64,
    page_llx: f64,
    page_lly: f64,
    buf: String,
    buf_min_x: f64,
    buf_max_x: f64,
    buf_y: f64,
    buf_font_size: f64,
}

#[derive(Debug, Clone)]
pub struct CollectorSpan {
    pub bbox: BBox,
    pub font_size: f32,
    pub text: String,
}

impl Default for SpanCollectorDev {
    fn default() -> Self {
        Self::new()
    }
}

impl SpanCollectorDev {
    pub fn new() -> Self {
        Self {
            page_spans: HashMap::new(),
            current_page: 0,
            page_width: 612.0,
            page_height: 792.0,
            page_llx: 0.0,
            page_lly: 0.0,
            buf: String::new(),
            buf_min_x: f64::MAX,
            buf_max_x: f64::MIN,
            buf_y: 0.0,
            buf_font_size: 12.0,
        }
    }

    fn flush(&mut self) {
        let trimmed = self.buf.trim();
        if !trimmed.is_empty() && self.page_width > 0.0 && self.page_height > 0.0 {
            let x0 = ((self.buf_min_x - self.page_llx) / self.page_width) as f32;
            let x1 = ((self.buf_max_x - self.page_llx) / self.page_width) as f32;
            let fs = self.buf_font_size.max(6.0);
            // PDF origin is bottom-left; normalize to top-left 0..=1
            let y_top_pt = self.page_height - (self.buf_y - self.page_lly) - fs * 0.85;
            let y_bot_pt = self.page_height - (self.buf_y - self.page_lly) + fs * 0.25;
            let y0 = (y_top_pt / self.page_height) as f32;
            let y1 = (y_bot_pt / self.page_height) as f32;
            let bbox = BBox::clamped(x0, y0, x1.max(x0 + 0.01), y1.max(y0 + 0.01));
            self.page_spans
                .entry(self.current_page)
                .or_default()
                .push(CollectorSpan {
                    bbox,
                    font_size: fs as f32,
                    text: trimmed.to_string(),
                });
        }
        self.buf.clear();
        self.buf_min_x = f64::MAX;
        self.buf_max_x = f64::MIN;
    }
}

impl OutputDev for SpanCollectorDev {
    fn begin_page(
        &mut self,
        page_num: u32,
        media_box: &MediaBox,
        _art_box: Option<(f64, f64, f64, f64)>,
    ) -> std::result::Result<(), OutputError> {
        self.current_page = page_num as usize;
        self.page_llx = media_box.llx;
        self.page_lly = media_box.lly;
        self.page_width = (media_box.urx - media_box.llx).abs().max(1.0);
        self.page_height = (media_box.ury - media_box.lly).abs().max(1.0);
        self.buf.clear();
        self.buf_min_x = f64::MAX;
        self.buf_max_x = f64::MIN;
        Ok(())
    }

    fn end_page(&mut self) -> std::result::Result<(), OutputError> {
        self.flush();
        Ok(())
    }

    fn output_character(
        &mut self,
        trm: &Transform,
        width: f64,
        _spacing: f64,
        font_size: f64,
        ch: &str,
    ) -> std::result::Result<(), OutputError> {
        let x = trm.m31;
        let y = trm.m32;
        let scale_y = (trm.m21 * trm.m21 + trm.m22 * trm.m22).sqrt().max(0.01);
        let eff_fs = (font_size * scale_y).abs().max(1.0);
        let char_w = (width * eff_fs).abs().max(eff_fs * 0.35);

        if !self.buf.is_empty() && (y - self.buf_y).abs() > eff_fs * 0.55 {
            self.flush();
        }
        if self.buf.is_empty() {
            self.buf_y = y;
            self.buf_font_size = eff_fs;
        }
        self.buf_min_x = self.buf_min_x.min(x);
        self.buf_max_x = self.buf_max_x.max(x + char_w);
        self.buf.push_str(ch);
        Ok(())
    }

    fn begin_word(&mut self) -> std::result::Result<(), OutputError> {
        Ok(())
    }

    fn end_word(&mut self) -> std::result::Result<(), OutputError> {
        if !self.buf.is_empty() && !self.buf.ends_with(' ') {
            self.buf.push(' ');
        }
        Ok(())
    }

    fn end_line(&mut self) -> std::result::Result<(), OutputError> {
        self.flush();
        Ok(())
    }
}

/// Extract all pages, spans, logical blocks, font audit, and BS dates from raw PDF bytes.
pub fn extract_document_from_bytes(
    pdf_bytes: &[u8],
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> Result<ExtractedDocument> {
    let doc = Document::load_mem(pdf_bytes).context("failed to parse PDF with lopdf")?;

    // Lazily run pdf-extract's OutputDev only for pages that actually need CIDFont/Type0
    // ToUnicode CMap fallback or have no lopdf spans. Avoiding eager execution keeps legacy
    // Nepali PDFs with malformed `/Widths` arrays from panicking (critical on wasm32 panic=abort).
    let mut collector: Option<SpanCollectorDev> = None;

    let page_map = doc.get_pages(); // BTreeMap<u32, ObjectId>, 1-based page numbers
    let mut pages = Vec::with_capacity(page_map.len());
    let mut all_unicode = String::new();
    // Document-wide font parse cache keyed by indirect PDF `/Font` ObjectId so multi-page PDFs
    // inflate `/ToUnicode`, fingerprint, and invert OpenType GSUB tables at most once per font.
    let mut font_cache: HashMap<ObjectId, Arc<PdfFontMeta>> = HashMap::new();

    for (&page_num_u32, &page_id) in &page_map {
        let page_number = page_num_u32 as usize;
        let page_geom = page_visual_box_and_rotation(&doc, page_id);
        let width_pt = page_geom.vis_width;
        let height_pt = page_geom.vis_height;
        let page_resources = collect_page_resources(&doc, page_id, &mut font_cache);

        // Extract exact per-font spans from lopdf content streams (including nested Form XObjects)
        let mut cmap_stats: HashMap<(String, String), (usize, usize)> = HashMap::new();
        let mut all_page_fonts: Vec<Arc<PdfFontMeta>> =
            page_resources.fonts.values().cloned().collect();
        let lopdf_entries = extract_lopdf_page_spans(
            &doc,
            page_id,
            page_number,
            &page_geom,
            &page_resources,
            &mut font_cache,
            &mut all_page_fonts,
            &mut cmap_stats,
        );

        // Decide whether to use lopdf spans directly or fall back to pdf-extract collector spans
        // (for Type0/CIDFont PDFs with exotic CMaps, e.g. named /UseCMap streams).
        let any_cid_to_unicode = all_page_fonts
            .iter()
            .any(|f| f.is_type0_cid && f.has_to_unicode);
        let any_cid_repaired = cmap_stats.values().any(|&(rec, _)| rec > 0);
        let any_cid_unresolved = cmap_stats.values().any(|&(_, unres)| unres > 0);
        let (lopdf_healthy_chars, lopdf_fffd_chars, lopdf_dev_chars) =
            spans_text_quality(lopdf_entries.iter().map(|(s, _)| s.raw_text.as_str()));
        let lopdf_total_chars = lopdf_healthy_chars + lopdf_fffd_chars;
        let lopdf_mostly_unresolved =
            lopdf_total_chars > 0 && lopdf_fffd_chars * 2 >= lopdf_total_chars;
        let lopdf_has_healthy_unicode = lopdf_dev_chars > 0 && !lopdf_mostly_unresolved;

        #[cfg(target_arch = "wasm32")]
        let needs_collector = !all_page_fonts.is_empty()
            && any_cid_to_unicode
            && (lopdf_entries.is_empty()
                || lopdf_mostly_unresolved
                || (!lopdf_has_healthy_unicode && !any_cid_repaired && !any_cid_unresolved));
        #[cfg(not(target_arch = "wasm32"))]
        let needs_collector = !all_page_fonts.is_empty()
            && (lopdf_entries.is_empty()
                || (any_cid_to_unicode
                    && (lopdf_mostly_unresolved
                        || (!lopdf_has_healthy_unicode
                            && !any_cid_repaired
                            && !any_cid_unresolved))));
        let collector_spans = if needs_collector {
            let c = collector.get_or_insert_with(|| {
                let mut dev = SpanCollectorDev::new();
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = pdf_extract::output_doc(&doc, &mut dev);
                }));
                dev
            });
            c.page_spans.get(&page_number)
        } else {
            None
        };

        let collector_better_than_unresolved = if lopdf_mostly_unresolved {
            collector_spans.is_some_and(|cs| {
                let (c_healthy, c_fffd, _) =
                    spans_text_quality(cs.iter().map(|s| s.text.as_str()));
                c_healthy > lopdf_healthy_chars && c_fffd < lopdf_fffd_chars
            })
        } else {
            false
        };

        let mut used_collector = false;
        let mut span_entries: Vec<(RawSpan, SpanGapHint)> =
            if !lopdf_mostly_unresolved
                && (lopdf_has_healthy_unicode || any_cid_repaired || any_cid_unresolved)
            {
                lopdf_entries
            } else if collector_better_than_unresolved
                || (!lopdf_mostly_unresolved
                    && any_cid_to_unicode
                    && collector_spans.is_some_and(|cs| {
                        cs.iter()
                            .any(|s| contains_devanagari(&s.text) || !s.text.trim().is_empty())
                    }))
            {
                used_collector = true;
                // Pair pdf-extract's decoded Unicode spans with the page's primary font metadata
                let primary_font = all_page_fonts
                    .iter()
                    .find(|f| f.is_type0_cid)
                    .or_else(|| all_page_fonts.first());
                let (fname, ffp) = primary_font
                    .map(|f| (f.raw_base_font.clone(), f.fingerprint.clone()))
                    .unwrap_or_else(|| ("Unicode".to_string(), String::new()));

                collector_spans
                    .unwrap()
                    .iter()
                    .map(|cs| {
                        (
                            RawSpan {
                                page_number,
                                bbox: remap_collector_bbox(cs.bbox, &page_geom),
                                raw_font_name: fname.clone(),
                                font_fingerprint: ffp.clone(),
                                font_size: cs.font_size,
                                raw_text: cs.text.clone(),
                                is_faux_bold: false,
                            },
                            SpanGapHint::default(),
                        )
                    })
                    .collect()
            } else if !lopdf_entries.is_empty() {
                lopdf_entries
            } else if let Some(cs) = collector_spans {
                used_collector = true;
                let primary_font = all_page_fonts.first();
                let (fname, ffp) = primary_font
                    .map(|f| (f.raw_base_font.clone(), f.fingerprint.clone()))
                    .unwrap_or_else(|| ("Unknown".to_string(), String::new()));
                cs.iter()
                    .map(|s| {
                        (
                            RawSpan {
                                page_number,
                                bbox: remap_collector_bbox(s.bbox, &page_geom),
                                raw_font_name: fname.clone(),
                                font_fingerprint: ffp.clone(),
                                font_size: s.font_size,
                                raw_text: s.text.clone(),
                                is_faux_bold: false,
                            },
                            SpanGapHint::default(),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };

        deduplicate_overprint_spans(&mut span_entries, width_pt, height_pt);

        let raw_spans: Vec<RawSpan> = span_entries
            .iter()
            .map(|(s, _)| {
                let mut clean = s.clone();
                if clean.raw_text.contains(PRE_I_MARK) || clean.raw_text.contains(REPH_MARK) {
                    clean.raw_text =
                        finalize_decoded_cid_text_with_options(&clean.raw_text, true, false);
                }
                clean
            })
            .collect();

        let extraction_mode = if raw_spans.is_empty() {
            "scanned_image".to_string()
        } else if !used_collector && (any_cid_repaired || any_cid_unresolved) {
            "unicode_cmap_repaired".to_string()
        } else if any_cid_to_unicode {
            "unicode_cmap".to_string()
        } else {
            "native_spans".to_string()
        };

        // Map (raw_base_font, fingerprint) -> CmapHealth for font_audit telemetry
        let font_repair_meta: HashMap<(String, String), &Type0CmapRepair> = all_page_fonts
            .iter()
            .filter_map(|f| {
                f.cmap_repair
                    .as_ref()
                    .map(|r| ((f.raw_base_font.clone(), f.fingerprint.clone()), r))
            })
            .collect();

        // Transcode spans and build font audit
        let mut audit_map: HashMap<(String, String), FontAuditEntry> = HashMap::new();
        let mut transcoded_spans: Vec<(RawSpan, String, LegacyFont, FontResolutionTier, SpanGapHint)> =
            Vec::with_capacity(span_entries.len());

        for (span, hint) in &span_entries {
            let (unicode, res) = if hint.is_actual_text {
                let is_dev = contains_devanagari(&span.raw_text);
                let res = akshar_transcode::FontResolution {
                    font: if is_dev {
                        LegacyFont::Unicode
                    } else {
                        LegacyFont::Latin
                    },
                    tier: if is_dev {
                        FontResolutionTier::AlreadyUnicode
                    } else {
                        FontResolutionTier::PreservedLatin
                    },
                };
                (span.raw_text.clone(), res)
            } else {
                let transcoded_input =
                    crate::form_fields::collapse_kerning_spaces(&span.raw_text, &span.raw_font_name);
                transcode_span_no_lint(
                    &transcoded_input,
                    &span.raw_font_name,
                    if span.font_fingerprint.is_empty() {
                        None
                    } else {
                        Some(span.font_fingerprint.as_str())
                    },
                    extra_fingerprints,
                )
            };

            let key = (span.raw_font_name.clone(), span.font_fingerprint.clone());
            let (recovered_cid_count, unresolved_cid_count) =
                cmap_stats.get(&key).copied().unwrap_or((0, 0));
            let cmap_health = font_repair_meta
                .get(&key)
                .map(|r| r.classify_health(recovered_cid_count, unresolved_cid_count))
                .unwrap_or(CmapHealth::Ok);
            audit_map
                .entry(key)
                .and_modify(|e| e.span_count += 1)
                .or_insert_with(|| FontAuditEntry {
                    raw_font_name: span.raw_font_name.clone(),
                    font_fingerprint: span.font_fingerprint.clone(),
                    resolved_font: res.font,
                    tier: res.tier,
                    span_count: 1,
                    cmap_health,
                    recovered_cid_count,
                    unresolved_cid_count,
                });

            let mut span_hint = *hint;
            if recovered_cid_count > 0
                || unresolved_cid_count > 0
                || cmap_health != CmapHealth::Ok
            {
                span_hint.cmap_repaired = true;
            }
            transcoded_spans.push((span.clone(), unicode, res.font, res.tier, span_hint));
        }

        let blocks = group_spans_into_blocks(&transcoded_spans, width_pt, height_pt);
        for idx in reading_order_block_indices(&blocks) {
            all_unicode.push_str(&blocks[idx].transcoded_text);
            all_unicode.push('\n');
        }

        let mut font_audit: Vec<FontAuditEntry> = audit_map.into_values().collect();
        font_audit.sort_by(|a, b| {
            b.span_count
                .cmp(&a.span_count)
                .then_with(|| a.raw_font_name.cmp(&b.raw_font_name))
                .then_with(|| a.font_fingerprint.cmp(&b.font_fingerprint))
        });

        pages.push(ExtractedPage {
            page_number,
            width_pt,
            height_pt,
            extraction_mode,
            font_audit,
            raw_spans,
            blocks,
        });
    }

    let bs_dates = extract_bs_dates(&all_unicode);
    Ok(ExtractedDocument {
        page_count: pages.len(),
        pages,
        bs_dates,
    })
}

/// Count `(healthy_non_ws_chars, fffd_chars, indic_unicode_chars)` across span texts.
///
/// Counts Devanagari (`U+0900..=U+097F`, plus internal `PRE_I_MARK`/`REPH_MARK`) and Kannada
/// (`U+0C80..=U+0CFF`) so healthy Type0/CID Unicode PDFs stay on the exact `lopdf` path instead
/// of falling back to `pdf-extract`'s space-splitting `SpanCollectorDev`.
fn spans_text_quality<'a>(texts: impl Iterator<Item = &'a str>) -> (usize, usize, usize) {
    let mut healthy = 0usize;
    let mut fffd = 0usize;
    let mut indic_unicode = 0usize;
    for t in texts {
        for ch in t.chars() {
            if ch.is_whitespace() {
                continue;
            }
            if ch == '\u{FFFD}' || ch == '\u{0000}' {
                fffd += 1;
            } else {
                healthy += 1;
                if ('\u{0900}'..='\u{097F}').contains(&ch)
                    || ('\u{0C80}'..='\u{0CFF}').contains(&ch)
                    || ch == PRE_I_MARK
                    || ch == REPH_MARK
                {
                    indic_unicode += 1;
                }
            }
        }
    }
    (healthy, fffd, indic_unicode)
}

/// Deduplicate overprint faux-bold duplicate draws (`|dx| < 1.5pt` AND `|dy| < 1.5pt` with
/// identical trimmed text on the same visual line) while marking `is_faux_bold = true` on the
/// surviving span so double-struck bold text is never duplicated.
fn deduplicate_overprint_spans(
    entries: &mut Vec<(RawSpan, SpanGapHint)>,
    page_width: f32,
    page_height: f32,
) {
    if entries.len() < 2 {
        return;
    }

    let mut kept: Vec<(RawSpan, SpanGapHint)> = Vec::with_capacity(entries.len());
    // Spatial bucket by y0 (2pt buckets) so duplicate checks stay O(N) on large pages.
    let mut y_buckets: HashMap<i32, Vec<usize>> = HashMap::new();

    for (span, hint) in entries.drain(..) {
        let trimmed = span.raw_text.trim();
        let yb = ((span.bbox.y0 * page_height) / 2.0).floor() as i32;
        let mut matched_idx: Option<usize> = None;

        if !trimmed.is_empty() {
            let multi_char = trimmed.chars().count() > 1;
            'search: for bucket_key in (yb - 1)..=(yb + 1) {
                if let Some(indices) = y_buckets.get(&bucket_key) {
                    for &k_idx in indices {
                        let existing = &kept[k_idx].0;
                        if existing.raw_text.trim() != trimmed {
                            continue;
                        }
                        let dy_pt = (span.bbox.y0 - existing.bbox.y0).abs() * page_height;
                        if dy_pt >= 1.5 {
                            continue;
                        }
                        let fs_diff = (span.font_size - existing.font_size).abs();
                        let max_fs = span.font_size.max(existing.font_size);
                        if fs_diff > max_fs * 0.25 + 0.5 {
                            continue;
                        }
                        let existing_w_pt =
                            (existing.bbox.x1 - existing.bbox.x0).abs() * page_width;
                        let max_dx = if multi_char {
                            1.5
                        } else {
                            // For single-character spans, avoid falsely colliding adjacent
                            // narrow glyphs (like `".."` at small sizes) that do not overlap.
                            1.5f32.min((existing_w_pt * 0.5).max(0.6))
                        };
                        let dx_pt = (span.bbox.x0 - existing.bbox.x0).abs() * page_width;
                        if dx_pt < max_dx {
                            matched_idx = Some(k_idx);
                            break 'search;
                        }
                    }
                }
            }
        }

        if let Some(k_idx) = matched_idx {
            let (ref mut surviving, ref mut surviving_hint) = kept[k_idx];
            if surviving_hint.is_invisible == hint.is_invisible {
                surviving.is_faux_bold = true;
            }
            if surviving_hint.is_invisible && !hint.is_invisible {
                surviving_hint.is_invisible = false;
            }
            surviving.bbox.x0 = surviving.bbox.x0.min(span.bbox.x0);
            surviving.bbox.y0 = surviving.bbox.y0.min(span.bbox.y0);
            surviving.bbox.x1 = surviving.bbox.x1.max(span.bbox.x1);
            surviving.bbox.y1 = surviving.bbox.y1.max(span.bbox.y1);
            if !surviving_hint.exact_width && hint.exact_width {
                let was_invisible = surviving_hint.is_invisible;
                *surviving_hint = hint;
                surviving_hint.is_invisible = was_invisible;
            }
        } else {
            let new_idx = kept.len();
            kept.push((span, hint));
            y_buckets.entry(yb).or_default().push(new_idx);
        }
    }

    // Drop invisible (`3 Tr`/`7 Tr`) OCR overlay spans ONLY when they overlap a visible span on
    // the same page (hybrid vector+OCR PDFs), preserving pure scanned+OCR PDFs whose only text
    // layer uses `3 Tr`.
    let has_visible = kept.iter().any(|(_, h)| !h.is_invisible);
    let has_invisible = kept.iter().any(|(_, h)| h.is_invisible);
    if has_visible && has_invisible {
        let visible_boxes: Vec<BBox> = kept
            .iter()
            .filter(|(_, h)| !h.is_invisible)
            .map(|(s, _)| s.bbox)
            .collect();
        kept.retain(|(s, h)| {
            if !h.is_invisible {
                return true;
            }
            let b = s.bbox;
            let b_area = ((b.x1 - b.x0).max(0.0) * (b.y1 - b.y0).max(0.0)).max(1e-9);
            !visible_boxes.iter().any(|v| {
                let ix0 = b.x0.max(v.x0);
                let iy0 = b.y0.max(v.y0);
                let ix1 = b.x1.min(v.x1);
                let iy1 = b.y1.min(v.y1);
                if ix1 <= ix0 || iy1 <= iy0 {
                    return false;
                }
                let inter = (ix1 - ix0) * (iy1 - iy0);
                inter / b_area >= 0.35
            })
        });
    }

    *entries = kept;
}

/// Returns `true` when `text` consists purely of Devanagari post-base combining marks /
/// dependent vowel signs / virama / bindus / visarga / visual repha (`REPH_MARK`) that attach
/// to the immediately preceding base span in content-stream order.
///
/// Explicitly excludes visual pre-base short-i (`PRE_I_MARK` / `U+093F`), which precedes its
/// host consonant visually and must stay at its own `x0` before its host consonant.
fn is_devanagari_post_combining_char(c: char) -> bool {
    matches!(
        c,
        '\u{0901}'..='\u{0903}'
            | '\u{093A}'..='\u{093E}'
            | '\u{0940}'..='\u{094F}'
            | '\u{0951}'..='\u{0957}'
            | '\u{0962}'..='\u{0963}'
            | REPH_MARK
    )
}

fn is_attaching_closing_punct(c: char) -> bool {
    matches!(
        c,
        ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '।' | '॥'
    )
}

fn is_devanagari_post_combining_mark_only(text: &str) -> bool {
    if text.starts_with(char::is_whitespace) {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.chars().all(is_devanagari_post_combining_char)
}

fn is_script_boundary(prev_text: &str, next_text: &str) -> bool {
    let Some(prev_ch) = prev_text.trim_end().chars().next_back() else {
        return false;
    };
    let Some(next_ch) = next_text.trim_start().chars().next() else {
        return false;
    };
    let prev_dev = is_devanagari(prev_ch) || prev_ch == PRE_I_MARK || prev_ch == REPH_MARK;
    let next_dev = is_devanagari(next_ch) || next_ch == PRE_I_MARK || next_ch == REPH_MARK;
    (prev_dev && next_ch.is_ascii_alphanumeric()) || (prev_ch.is_ascii_alphanumeric() && next_dev)
}

/// Returns `true` when `prev_text` ends in an unattached visual pre-base short-i (`U+093F`)
/// (at start of span or preceded by whitespace), which must never split from its host consonant.
fn ends_with_unattached_pre_i(prev_text: &str) -> bool {
    let mut chars = prev_text.chars().rev();
    match (chars.next(), chars.next()) {
        (Some(PRE_I_MARK), _) => true,
        (Some('\u{093F}'), None) => true,
        (Some('\u{093F}'), Some(before)) => before.is_whitespace(),
        _ => false,
    }
}

/// Blocks synthetic intra-cluster spaces in **already-Unicode** spans.
/// Visible halant (`\u{094D}`) ends many real Nepali words (`विद्युत्`, `संसद्`, `श्रीमान्`, `छन्`),
/// so callers pass `allow_halant_break = true` across real word gaps (wide `gap_pt` or large
/// negative `TJ` adjustment).
fn blocks_synthetic_space(prev_text: &str, next_text: &str, allow_halant_break: bool) -> bool {
    let prev_last = prev_text.chars().next_back();
    let next_first = next_text.trim_start().chars().next();
    let blocked_after_prev = if allow_halant_break {
        matches!(prev_last, Some('\u{200C}' | '\u{200D}')) || ends_with_unattached_pre_i(prev_text)
    } else {
        matches!(prev_last, Some('\u{094D}' | '\u{200C}' | '\u{200D}'))
            || ends_with_unattached_pre_i(prev_text)
    };
    blocked_after_prev
        || next_first
            .is_some_and(|c| is_devanagari_post_combining_char(c) || is_attaching_closing_punct(c))
}

/// For raw `TJ` arrays inside `extract_content_stream_spans` (before `transcode_span` runs),
/// never treat ASCII punctuation (`;`, `:`, `?`, `!`, `)`) as attaching closing punctuation on
/// legacy Nepali fonts where those bytes encode consonants/digits (`स`, `स्`, `रु`, `१`, `०`).
fn blocks_tj_split(
    prev_decoded: &str,
    next_decoded: &str,
    adj_f: f32,
    fmeta: Option<&PdfFontMeta>,
) -> bool {
    let is_legacy_font = fmeta.is_some_and(|f| {
        !f.has_to_unicode
            && !f.is_type0_cid
            && resolve_font(&f.raw_base_font, Some(&f.fingerprint), prev_decoded, None)
                .font
                .is_legacy_nepali()
    });
    if is_legacy_font {
        return false;
    }
    let has_dev = contains_devanagari(prev_decoded)
        || contains_devanagari(next_decoded)
        || prev_decoded.contains(PRE_I_MARK)
        || prev_decoded.contains(REPH_MARK);
    let next_first = next_decoded.trim_start().chars().next();
    // Allow real word spaces after visible halant (`विद्युत् प्राधिकरण`, `संसद् Secretariat`,
    // `छन् र`) when the TJ offset is clearly word-sized. Require a stricter threshold (`<= -280`)
    // between two Devanagari spans so narrow half-form GPOS kerning (`विष्` + `णु` at `-240`)
    // does not split words.
    let next_is_dev = next_first.is_some_and(|c| {
        is_devanagari(c) || c == PRE_I_MARK || c == REPH_MARK
    });
    let allow_halant_break = if next_is_dev {
        adj_f <= -280.0
    } else {
        adj_f <= -220.0
    };
    if has_dev {
        blocks_synthetic_space(prev_decoded, next_decoded, allow_halant_break)
    } else {
        // Pure Latin/ToUnicode: only protect genuine closing punctuation.
        next_first.is_some_and(is_attaching_closing_punct)
    }
}

/// Merge standalone Devanagari post-base combining-mark spans (e.g. MS Word GPOS-positioned `े`,
/// `ै`, `ु`, `ू`, `ृ`, `्`, `ं`, `ँ`, `ः`, `REPH_MARK`) into their immediately preceding span
/// in **content-stream order** BEFORE line X-sorting.
///
/// Word emits GPOS-positioned marks right after their base consonant at an `x0` slightly to the
/// right of the following consonant's `x0` (then steps backward via negative `TD`), so naive
/// X-sorting scrambles `नेपाल` -> `नपाले`, `बनेको` -> `बनकेो`, `हुनेछन्` -> `हनुछेन्`.
fn attach_devanagari_combining_mark_spans(
    spans: &[(RawSpan, String, LegacyFont, FontResolutionTier, SpanGapHint)],
    page_width: f32,
    page_height: f32,
) -> Vec<(RawSpan, String, LegacyFont, FontResolutionTier, SpanGapHint)> {
    let mut merged: Vec<(RawSpan, String, LegacyFont, FontResolutionTier, SpanGapHint)> =
        Vec::with_capacity(spans.len());

    for entry in spans {
        let (sp, uni, _font, _tier, _hint) = entry;
        if is_devanagari_post_combining_mark_only(uni)
            && let Some((prev_sp, prev_uni, _prev_font, _prev_tier, _prev_hint)) = merged.last_mut()
            && !prev_sp.raw_text.ends_with(char::is_whitespace)
            && !prev_uni.ends_with(char::is_whitespace)
            && prev_uni
                .chars()
                .last()
                .is_some_and(|c| is_devanagari(c) || c == PRE_I_MARK || c == REPH_MARK)
        {
            let eff_fs = prev_sp.font_size.max(sp.font_size).max(6.0);
            let y_tol = ((eff_fs * 0.55) / page_height.max(1.0)).clamp(0.006, 0.014);
            let same_line = (sp.bbox.y0 - prev_sp.bbox.y0).abs() < y_tol;
            let x_tol_left = (eff_fs * 0.25) / page_width.max(1.0);
            let x_tol_right = (eff_fs * 0.5) / page_width.max(1.0);
            let horiz_close = sp.bbox.x0 >= prev_sp.bbox.x0 - x_tol_left
                && sp.bbox.x0 <= prev_sp.bbox.x1 + x_tol_right;

            if same_line && horiz_close {
                prev_sp.raw_text.push_str(sp.raw_text.trim());
                prev_uni.push_str(uni.trim());
                prev_sp.bbox.y0 = prev_sp.bbox.y0.min(sp.bbox.y0);
                prev_sp.bbox.y1 = prev_sp.bbox.y1.max(sp.bbox.y1);
                // Only advance `x1` for spacing marks with genuine positive width (e.g. `ा`, `ी`, `ो`).
                // Zero-width GPOS marks (`े`, `ु`, `्`, `ं`, `REPH_MARK`) sit slightly past the base
                // advance and must not eat into a trailing word space gap.
                if (sp.bbox.x1 - sp.bbox.x0) * page_width > 0.5 {
                    prev_sp.bbox.x1 = prev_sp.bbox.x1.max(sp.bbox.x1);
                }
                continue;
            }
        }
        merged.push(entry.clone());
    }

    merged
}

/// Group spans sitting on the same visual line into logical blocks while preserving
/// exact normalized `[x0, y0, x1, y1]` bounds and per-span transcoded output.
fn group_spans_into_blocks(
    spans: &[(RawSpan, String, LegacyFont, FontResolutionTier, SpanGapHint)],
    page_width: f32,
    page_height: f32,
) -> Vec<ExtractedBlock> {
    if spans.is_empty() {
        return Vec::new();
    }

    // Attach standalone Devanagari combining-mark spans to their preceding base span in
    // content-stream order BEFORE sorting lines by x0.
    let attached = attach_devanagari_combining_mark_spans(spans, page_width, page_height);
    let spans = attached.as_slice();

    // Strict total-order sort by y0 first (avoids non-transitive comparator panics),
    // then cluster into horizontal lines and sort each line left-to-right by x0.
    let mut y_sorted: Vec<usize> = (0..spans.len()).collect();
    y_sorted.sort_by(|&a, &b| {
        let ba = spans[a].0.bbox;
        let bb = spans[b].0.bbox;
        ba.y0.total_cmp(&bb.y0).then_with(|| ba.x0.total_cmp(&bb.x0))
    });

    let mut line_buckets: Vec<(f32, f32, Vec<usize>)> = Vec::new();
    for idx in y_sorted {
        let sp = &spans[idx].0;
        let y0 = sp.bbox.y0;
        if let Some((anchor_y, anchor_fs, bucket)) = line_buckets.last_mut() {
            let eff_fs = sp.font_size.max(*anchor_fs).max(6.0);
            let y_tol = ((eff_fs * 0.55) / page_height.max(1.0)).clamp(0.006, 0.014);
            if (y0 - *anchor_y).abs() < y_tol {
                *anchor_fs = (*anchor_fs).max(sp.font_size);
                bucket.push(idx);
                continue;
            }
        }
        line_buckets.push((y0, sp.font_size, vec![idx]));
    }

    for (_, _, bucket) in &mut line_buckets {
        bucket.sort_by(|&a, &b| spans[a].0.bbox.x0.total_cmp(&spans[b].0.bbox.x0));
    }

    // Detect cross-row column stops (both left-aligned x0 and right-aligned numeric x1) so
    // multi-column layouts (Rajpatra/NKP) and mixed-data financial tables split cleanly even
    // when fonts omit explicit `/Widths` metrics.
    let mut non_first_x0_by_line: Vec<Vec<f32>> = Vec::with_capacity(line_buckets.len());
    let mut non_first_x1_by_line: Vec<Vec<f32>> = Vec::with_capacity(line_buckets.len());
    for (_, _, bucket) in &line_buckets {
        let mut xs0 = Vec::new();
        let mut xs1 = Vec::new();
        for &idx in bucket.iter().skip(1) {
            xs0.push(spans[idx].0.bbox.x0 * page_width);
            xs1.push(spans[idx].0.bbox.x1 * page_width);
        }
        non_first_x0_by_line.push(xs0);
        non_first_x1_by_line.push(xs1);
    }

    let is_aligned_column_stop = |line_idx: usize, x0_pt: f32, x1_pt: f32| -> bool {
        for other_line in 0..non_first_x0_by_line.len() {
            if other_line == line_idx {
                continue;
            }
            if non_first_x0_by_line[other_line]
                .iter()
                .any(|&ox0| (ox0 - x0_pt).abs() <= 10.0)
                || non_first_x1_by_line[other_line]
                    .iter()
                    .any(|&ox1| (ox1 - x1_pt).abs() <= 10.0)
            {
                return true;
            }
        }
        false
    };

    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (line_idx, (_anchor_y, _anchor_fs, bucket)) in line_buckets.into_iter().enumerate() {
        // Count wide gaps within this row to identify single-row multi-column tables (3+ columns).
        let mut wide_gaps_on_row = 0usize;
        let mut row_max_x1: Option<f32> = None;
        for (pos, &idx) in bucket.iter().enumerate() {
            let sp = &spans[idx].0;
            if pos > 0
                && let Some(prev_max_x1) = row_max_x1
            {
                let prev_sp = &spans[bucket[pos - 1]].0;
                let eff_fs = prev_sp.font_size.max(sp.font_size).max(6.0);
                let gap_pt = (sp.bbox.x0 - prev_max_x1) * page_width;
                if gap_pt >= (2.5 * eff_fs).clamp(18.0, 36.0) {
                    wide_gaps_on_row += 1;
                }
            }
            row_max_x1 = Some(row_max_x1.map_or(sp.bbox.x1, |mx| mx.max(sp.bbox.x1)));
        }
        let is_multi_cell_row = wide_gaps_on_row >= 2;

        let mut cur_group_max_x1: f32 = 0.0;
        let mut cur_line_started = false;
        for idx in bucket {
            let sp = &spans[idx].0;
            let bbox = sp.bbox;
            if cur_line_started && let Some(last_group) = groups.last_mut() {
                let prev_idx = *last_group.last().unwrap();
                let prev = &spans[prev_idx].0;
                let prev_hint = spans[prev_idx].4;
                let eff_fs = prev.font_size.max(sp.font_size).max(6.0);
                let horiz_gap_pt = (bbox.x0 - cur_group_max_x1) * page_width;
                let col_break_pt = if prev_hint.exact_width
                    || is_multi_cell_row
                    || is_aligned_column_stop(line_idx, bbox.x0 * page_width, bbox.x1 * page_width)
                {
                    (3.0 * eff_fs).clamp(22.0, 48.0)
                } else {
                    // Isolated 2-span line without font `/Widths` metrics: allow extra slack for
                    // fallback width underestimation while still splitting wide column gutters.
                    (5.5 * eff_fs).clamp(60.0, 96.0)
                };
                if horiz_gap_pt < col_break_pt {
                    last_group.push(idx);
                    cur_group_max_x1 = cur_group_max_x1.max(bbox.x1);
                    continue;
                }
            }
            groups.push(vec![idx]);
            cur_group_max_x1 = bbox.x1;
            cur_line_started = true;
        }
    }

    let mut blocks = Vec::with_capacity(groups.len());
    let mut block_faux_bold: Vec<bool> = Vec::with_capacity(groups.len());
    let page_uses_faux_bold = spans.iter().any(|s| s.0.is_faux_bold);

    for (order, group) in groups.into_iter().enumerate() {
        let mut x0 = f32::MAX;
        let mut y0 = f32::MAX;
        let mut x1 = f32::MIN;
        let mut y1 = f32::MIN;
        let mut raw_text = String::new();
        let mut transcoded_text = String::new();
        let mut bold_chars = 0usize;
        let mut total_chars = 0usize;

        // Pick the primary (longest or legacy Nepali) font metadata for the block
        let primary_idx = group
            .iter()
            .copied()
            .max_by_key(|&i| {
                let bonus = if spans[i].2.is_legacy_nepali() { 1000 } else { 0 };
                bonus + spans[i].0.raw_text.len()
            })
            .unwrap();

        let mut prev_x1: Option<f32> = None;
        for (pos, &i) in group.iter().enumerate() {
            let (ref sp, ref uni, _, _, _) = spans[i];
            x0 = x0.min(sp.bbox.x0);
            y0 = y0.min(sp.bbox.y0);
            x1 = x1.max(sp.bbox.x1);
            y1 = y1.max(sp.bbox.y1);
            let n = sp.raw_text.trim().chars().count();
            total_chars += n;
            if sp.is_faux_bold {
                bold_chars += n;
            }

            if pos > 0 {
                let prev_idx = group[pos - 1];
                let prev_sp = &spans[prev_idx].0;
                let prev_hint = spans[prev_idx].4;
                let gap = prev_x1.map(|px1| sp.bbox.x0 - px1).unwrap_or(0.0);
                let gap_pt = gap * page_width;
                let eff_fs = prev_sp.font_size.max(sp.font_size).max(6.0);
                let prev_uni = spans[prev_idx].1.as_str();
                // Allow real word spaces after visible halant (`संसद् Secretariat`, `विद्युत् प्राधिकरण`)
                // whenever there is a genuine visual gap (> 0.14 em); keep tight contacts fused.
                let allow_halant_break = gap_pt > (eff_fs * 0.14).max(1.2);
                let split_blocked = blocks_synthetic_space(prev_uni, uni, allow_halant_break);
                let geometric_space = if split_blocked {
                    false
                } else if prev_hint.exact_width && prev_hint.space_gap_pt > 0.0 {
                    gap_pt > prev_hint.space_gap_pt
                } else {
                    // Fallback when font `/Widths` are unavailable: avoid splitting wide Latin
                    // capitals (`W`/`M`) while still detecting real spaces (~0.28 em).
                    gap_pt > (eff_fs * 0.28).max(2.4)
                };
                // Gate font-switch and script-boundary spacing on a positive visual gap and never
                // insert a fake space before attaching punctuation, combining marks, or across
                // Type3 buckets of the same font family.
                let font_switch_space = if prev_sp.raw_font_name != sp.raw_font_name
                    && !split_blocked
                {
                    let same_family = strip_subset_prefix(&prev_sp.raw_font_name)
                        == strip_subset_prefix(&sp.raw_font_name);
                    !same_family && gap_pt > (eff_fs * 0.12).max(1.0)
                } else {
                    false
                };
                let script_switch_space = !split_blocked
                    && is_script_boundary(prev_uni, uni)
                    && gap_pt > (eff_fs * 0.06).max(0.5);
                let needs_space = geometric_space || font_switch_space || script_switch_space;
                if needs_space
                    && !raw_text.ends_with(char::is_whitespace)
                    && !sp.raw_text.starts_with(char::is_whitespace)
                {
                    raw_text.push(' ');
                }
                if needs_space
                    && !transcoded_text.ends_with(char::is_whitespace)
                    && !uni.starts_with(char::is_whitespace)
                {
                    transcoded_text.push(' ');
                }
            }
            let raw_piece = if raw_text.ends_with(char::is_whitespace) {
                sp.raw_text.trim_start_matches(char::is_whitespace)
            } else {
                sp.raw_text.as_str()
            };
            let uni_piece = if transcoded_text.ends_with(char::is_whitespace) {
                uni.trim_start_matches(char::is_whitespace)
            } else {
                uni.as_str()
            };
            raw_text.push_str(raw_piece);
            transcoded_text.push_str(uni_piece);
            prev_x1 = Some(prev_x1.map_or(sp.bbox.x1, |px| px.max(sp.bbox.x1)));
        }

        let any_repaired = group.iter().any(|&i| spans[i].4.cmap_repaired);
        let any_unicode_span = group.iter().any(|&i| spans[i].2 == LegacyFont::Unicode);
        let needs_dev_finalize = transcoded_text.contains(PRE_I_MARK)
            || transcoded_text.contains(REPH_MARK)
            || (any_unicode_span && contains_devanagari(&transcoded_text));
        if needs_dev_finalize {
            transcoded_text =
                finalize_decoded_cid_text_with_options(&transcoded_text, true, any_repaired);
        }
        if raw_text.contains(PRE_I_MARK) || raw_text.contains(REPH_MARK) {
            raw_text = finalize_decoded_cid_text_with_options(&raw_text, true, any_repaired);
        }

        let primary = &spans[primary_idx];
        let confidence = lint_unicode_confidence(&transcoded_text);
        block_faux_bold.push(total_chars > 0 && bold_chars * 2 >= total_chars);

        blocks.push(ExtractedBlock {
            block_order: order,
            bbox: BBox::clamped(x0, y0, x1, y1),
            raw_text: raw_text.trim().to_string(),
            font_name: primary.0.raw_font_name.clone(),
            font_fingerprint: primary.0.font_fingerprint.clone(),
            resolved_font: primary.2,
            resolution_tier: primary.3,
            transcoded_text: transcoded_text.trim().to_string(),
            confidence,
            style: BlockStyle::default(),
        });
    }

    // Compute page median box height & left margin to infer exact initial formatting per block
    let mut heights: Vec<f32> = blocks
        .iter()
        .map(|b| (b.bbox.y1 - b.bbox.y0).abs() * page_height)
        .filter(|&h| h > 4.0)
        .collect();
    heights.sort_by(|a, b| a.total_cmp(b));
    let median_h = if heights.is_empty() {
        16.0
    } else {
        heights[heights.len() / 2]
    };
    let mut left_xs: Vec<f32> = blocks
        .iter()
        .map(|b| b.bbox.x0)
        .filter(|&x| x < 0.25)
        .collect();
    left_xs.sort_by(|a, b| a.total_cmp(b));
    let page_left_x0 = left_xs.first().copied().unwrap_or(0.08);

    for (blk, is_tr_bold) in blocks.iter_mut().zip(block_faux_bold) {
        let mut st = BlockStyle::infer_from_geometry(
            blk.bbox,
            page_width,
            page_height,
            &blk.font_name,
            &blk.transcoded_text,
            median_h,
            page_left_x0,
        );
        if page_uses_faux_bold {
            // Trust the PDF's explicit `2 Tr` fill+stroke bold state over geometric guesses!
            let lower_font = blk.font_name.to_ascii_lowercase();
            let font_named_bold = lower_font.contains("bold")
                || lower_font.contains("black")
                || lower_font.contains("heavy");
            st.bold = is_tr_bold || font_named_bold;
        } else if is_tr_bold {
            st.bold = true;
        }
        blk.style = st;
    }

    // Page-level left-margin coherence pass: if a block guessed `Center`, check if its `x0`
    // aligns with any `Left` block on the same page (e.g., indented list items or short final
    // lines of wrapped paragraphs). If so, keep it `Left` at its exact original indent!
    let left_margin_stops: Vec<f32> = blocks
        .iter()
        .filter(|b| b.style.align == akshar_types::TextAlign::Left)
        .map(|b| b.bbox.x0)
        .collect();
    for blk in &mut blocks {
        if blk.style.align == akshar_types::TextAlign::Center {
            let shares_left_stop = left_margin_stops
                .iter()
                .any(|&lx| (lx - blk.bbox.x0).abs() < 0.022);
            if shares_left_stop {
                blk.style.align = akshar_types::TextAlign::Left;
                let raw_indent =
                    ((blk.bbox.x0 - page_left_x0).max(0.0) * page_width.max(100.0)).min(300.0);
                blk.style.indent_pt = if raw_indent < 5.0 {
                    0.0
                } else {
                    (raw_indent / 2.0).round() * 2.0
                };
            }
        }
    }

    blocks
}

/// Compute column-major reading order indices for `all_unicode` while keeping `page.blocks`
/// in visual row-major order. Contiguous bands of 2-column prose rows sharing a clean vertical
/// gutter (`0.35..=0.65`) emit left column top-to-bottom then right column top-to-bottom;
/// headers, footers, and 3+-column tables stay strictly in original order.
fn reading_order_block_indices(blocks: &[ExtractedBlock]) -> Vec<usize> {
    if blocks.len() < 4 {
        return (0..blocks.len()).collect();
    }

    // Group consecutive blocks into visual rows by `y0` proximity.
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for (idx, b) in blocks.iter().enumerate() {
        if let Some(last_row) = rows.last_mut() {
            let anchor_y = blocks[last_row[0]].bbox.y0;
            if (b.bbox.y0 - anchor_y).abs() < 0.015 {
                last_row.push(idx);
                continue;
            }
        }
        rows.push(vec![idx]);
    }

    let mut order = Vec::with_capacity(blocks.len());
    let mut r = 0usize;
    while r < rows.len() {
        if rows[r].len() != 2 {
            order.extend_from_slice(&rows[r]);
            r += 1;
            continue;
        }
        // Scan contiguous 2-block rows sharing a clean center vertical gutter.
        let mut band_end = r;
        let mut max_left_x1 = 0.0f32;
        let mut min_right_x0 = 1.0f32;
        let mut left_char_sum = 0usize;
        while band_end < rows.len() && rows[band_end].len() == 2 {
            let li = rows[band_end][0];
            let ri = rows[band_end][1];
            let lb = blocks[li].bbox;
            let rb = blocks[ri].bbox;
            let next_max_l = max_left_x1.max(lb.x1);
            let next_min_r = min_right_x0.min(rb.x0);
            if next_max_l >= next_min_r - 0.02 || next_max_l > 0.65 || next_min_r < 0.35 {
                break;
            }
            max_left_x1 = next_max_l;
            min_right_x0 = next_min_r;
            left_char_sum += blocks[li].transcoded_text.chars().count();
            band_end += 1;
        }
        let band_rows = band_end - r;
        let avg_left_chars = left_char_sum.checked_div(band_rows).unwrap_or(0);
        if band_rows >= 2 && avg_left_chars >= 12 {
            for row in &rows[r..band_end] {
                order.push(row[0]);
            }
            for row in &rows[r..band_end] {
                order.push(row[1]);
            }
            r = band_end;
        } else {
            order.extend_from_slice(&rows[r]);
            r += 1;
        }
    }
    order
}

#[derive(Debug, Clone, Copy)]
struct PageGeometry {
    crop_llx: f32,
    crop_lly: f32,
    base_width: f32,
    base_height: f32,
    media_llx: f32,
    media_lly: f32,
    media_width: f32,
    media_height: f32,
    rotate: u16,
    vis_width: f32,
    vis_height: f32,
}

impl PageGeometry {
    /// Map a PDF user-space point `(x_user, y_user)` into top-left Y-down visual coordinates
    /// `[0..vis_width, 0..vis_height]` matching `hayro`'s `initial_transform(true)`.
    fn user_to_visual(&self, x_user: f32, y_user: f32) -> (f32, f32) {
        let u = x_user - self.crop_llx;
        let v = y_user - self.crop_lly;
        match self.rotate {
            90 => (v, u),
            180 => (self.base_width - u, v),
            270 => (self.base_height - v, self.base_width - u),
            _ => (u, self.base_height - v),
        }
    }

    fn user_to_norm(&self, x_user: f32, y_user: f32) -> (f32, f32) {
        let (vx, vy) = self.user_to_visual(x_user, y_user);
        (vx / self.vis_width, vy / self.vis_height)
    }

    /// Project a text-space rectangle `[tx0..tx1, ty0..ty1]` through `combined = mul_matrix(tm, ctm)`
    /// into clamped top-left `[0..=1, 0..=1]` visual page coordinates.
    fn text_rect_to_bbox(
        &self,
        combined: [f32; 6],
        tx0: f32,
        ty0: f32,
        tx1: f32,
        ty1: f32,
    ) -> BBox {
        let corners = [(tx0, ty0), (tx1, ty0), (tx0, ty1), (tx1, ty1)];
        let mut nx0 = f32::MAX;
        let mut ny0 = f32::MAX;
        let mut nx1 = f32::MIN;
        let mut ny1 = f32::MIN;
        for (tx, ty) in corners {
            let ux = tx * combined[0] + ty * combined[2] + combined[4];
            let uy = tx * combined[1] + ty * combined[3] + combined[5];
            let (nx, ny) = self.user_to_norm(ux, uy);
            nx0 = nx0.min(nx);
            ny0 = ny0.min(ny);
            nx1 = nx1.max(nx);
            ny1 = ny1.max(ny);
        }
        BBox::clamped(nx0, ny0, nx1, ny1)
    }
}

fn remap_collector_bbox(bbox: BBox, geom: &PageGeometry) -> BBox {
    if geom.rotate == 0
        && (geom.crop_llx - geom.media_llx).abs() < 1e-3
        && (geom.crop_lly - geom.media_lly).abs() < 1e-3
        && (geom.base_width - geom.media_width).abs() < 1e-3
        && (geom.base_height - geom.media_height).abs() < 1e-3
    {
        return bbox;
    }
    let ux0 = geom.media_llx + bbox.x0 * geom.media_width;
    let ux1 = geom.media_llx + bbox.x1 * geom.media_width;
    let uy_top = geom.media_lly + (1.0 - bbox.y0) * geom.media_height;
    let uy_bot = geom.media_lly + (1.0 - bbox.y1) * geom.media_height;
    let corners = [(ux0, uy_bot), (ux1, uy_bot), (ux0, uy_top), (ux1, uy_top)];
    let mut nx0 = f32::MAX;
    let mut ny0 = f32::MAX;
    let mut nx1 = f32::MIN;
    let mut ny1 = f32::MIN;
    for (ux, uy) in corners {
        let (nx, ny) = geom.user_to_norm(ux, uy);
        nx0 = nx0.min(nx);
        ny0 = ny0.min(ny);
        nx1 = nx1.max(nx);
        ny1 = ny1.max(ny);
    }
    BBox::clamped(nx0, ny0, nx1, ny1)
}

/// Resolve inheritable `/MediaBox`, `/CropBox` (intersected with `/MediaBox`), and `/Rotate`
/// (`0 | 90 | 180 | 270`, normalized modulo 360) by walking the `/Pages` `/Parent` chain.
fn page_visual_box_and_rotation(doc: &Document, page_id: ObjectId) -> PageGeometry {
    let mut media_box: Option<(f32, f32, f32, f32)> = None;
    let mut crop_box: Option<(f32, f32, f32, f32)> = None;
    let mut rotate_opt: Option<u16> = None;

    let mut current_id = Some(page_id);
    let mut visited: HashSet<ObjectId> = HashSet::new();
    while let Some(id) = current_id {
        if !visited.insert(id) || visited.len() > 64 {
            break;
        }
        if let Ok(Object::Dictionary(dict)) = doc.get_object(id) {
            if media_box.is_none() {
                media_box = extract_rect_corners(doc, dict, b"MediaBox");
            }
            if crop_box.is_none() {
                crop_box = extract_rect_corners(doc, dict, b"CropBox");
            }
            if rotate_opt.is_none()
                && let Some(raw_rot) = dict
                    .get(b"Rotate")
                    .ok()
                    .and_then(|o| deref_obj(doc, o))
                    .and_then(|o| match o {
                        Object::Integer(i) => Some(*i),
                        Object::Real(f) => Some(*f as i64),
                        _ => None,
                    })
            {
                let norm = match raw_rot.rem_euclid(360) {
                    90 => 90,
                    180 => 180,
                    270 => 270,
                    _ => 0,
                };
                rotate_opt = Some(norm);
            }
            if media_box.is_some() && crop_box.is_some() && rotate_opt.is_some() {
                break;
            }
            current_id = dict
                .get(b"Parent")
                .ok()
                .and_then(|o| o.as_reference().ok());
        } else {
            break;
        }
    }

    let (m_llx, m_lly, m_urx, m_ury) = media_box.unwrap_or((0.0, 0.0, 612.0, 792.0));
    let media_width = (m_urx - m_llx).abs().max(1.0);
    let media_height = (m_ury - m_lly).abs().max(1.0);

    let (c_llx, c_lly, c_urx, c_ury) = if let Some((cx0, cy0, cx1, cy1)) = crop_box {
        let ix0 = cx0.max(m_llx);
        let iy0 = cy0.max(m_lly);
        let ix1 = cx1.min(m_urx);
        let iy1 = cy1.min(m_ury);
        if ix1 - ix0 > 1e-3 && iy1 - iy0 > 1e-3 {
            (ix0, iy0, ix1, iy1)
        } else {
            (m_llx, m_lly, m_urx, m_ury)
        }
    } else {
        (m_llx, m_lly, m_urx, m_ury)
    };

    let base_width = (c_urx - c_llx).abs().max(1.0);
    let base_height = (c_ury - c_lly).abs().max(1.0);
    let rotate = rotate_opt.unwrap_or(0);
    let (vis_width, vis_height) = if rotate == 90 || rotate == 270 {
        (base_height, base_width)
    } else {
        (base_width, base_height)
    };

    PageGeometry {
        crop_llx: c_llx,
        crop_lly: c_lly,
        base_width,
        base_height,
        media_llx: m_llx,
        media_lly: m_lly,
        media_width,
        media_height,
        rotate,
        vis_width,
        vis_height,
    }
}

fn extract_rect_corners(
    doc: &Document,
    dict: &Dictionary,
    key: &[u8],
) -> Option<(f32, f32, f32, f32)> {
    let obj = dict.get(key).ok()?;
    let arr = deref_obj(doc, obj)?.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    let x0 = deref_obj(doc, &arr[0]).and_then(obj_as_f32)?;
    let y0 = deref_obj(doc, &arr[1]).and_then(obj_as_f32)?;
    let x1 = deref_obj(doc, &arr[2]).and_then(obj_as_f32)?;
    let y1 = deref_obj(doc, &arr[3]).and_then(obj_as_f32)?;
    Some((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)))
}

#[derive(Debug, Clone)]
struct ResourceScope<'a> {
    fonts: BTreeMap<String, Arc<PdfFontMeta>>,
    xobjects: HashMap<String, &'a Object>,
    properties: HashMap<Vec<u8>, &'a Dictionary>,
}

impl<'a> ResourceScope<'a> {
    fn new() -> Self {
        Self {
            fonts: BTreeMap::new(),
            xobjects: HashMap::new(),
            properties: HashMap::new(),
        }
    }
}

/// Collect inheritable `/Resources` (`/Font` and `/XObject`) by walking the `/Pages` `/Parent`
/// chain so ancestor resources are inherited and child page entries override parent entries.
fn collect_page_resources<'a>(
    doc: &'a Document,
    page_id: ObjectId,
    font_cache: &mut HashMap<ObjectId, Arc<PdfFontMeta>>,
) -> ResourceScope<'a> {
    let mut resource_dicts: Vec<&'a Dictionary> = Vec::new();
    let mut current_id = Some(page_id);
    let mut visited: HashSet<ObjectId> = HashSet::new();

    while let Some(id) = current_id {
        if !visited.insert(id) || visited.len() > 64 {
            break;
        }
        let Ok(Object::Dictionary(dict)) = doc.get_object(id) else {
            break;
        };
        if let Some(res_dict) = dict
            .get(b"Resources")
            .ok()
            .and_then(|o| deref_obj(doc, o))
            .and_then(|o| o.as_dict().ok())
        {
            resource_dicts.push(res_dict);
        }
        current_id = dict
            .get(b"Parent")
            .ok()
            .and_then(|o| o.as_reference().ok());
    }

    let mut scope = ResourceScope::new();
    // Apply from root ancestor down to the page so child entries override parent entries.
    for res_dict in resource_dicts.into_iter().rev() {
        merge_resources_dict(doc, res_dict, &mut scope, font_cache);
    }
    scope
}

fn merge_resources_dict<'a>(
    doc: &'a Document,
    res_dict: &'a Dictionary,
    scope: &mut ResourceScope<'a>,
    font_cache: &mut HashMap<ObjectId, Arc<PdfFontMeta>>,
) {
    if let Some(prop_dict) = res_dict
        .get(b"Properties")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_dict().ok())
    {
        for (name_bytes, val) in prop_dict.iter() {
            if let Some(dict) = deref_obj(doc, val).and_then(|o| o.as_dict().ok()) {
                scope.properties.insert(name_bytes.clone(), dict);
            }
        }
    }

    if let Some(xobj_dict) = res_dict
        .get(b"XObject")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_dict().ok())
    {
        for (name_bytes, val) in xobj_dict.iter() {
            let resource_name = String::from_utf8_lossy(name_bytes).to_string();
            scope.xobjects.insert(resource_name, val);
        }
    }

    let Some(font_dict) = res_dict
        .get(b"Font")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_dict().ok())
    else {
        return;
    };

    for (name_bytes, val) in font_dict.iter() {
        let resource_name = String::from_utf8_lossy(name_bytes).to_string();
        if let Ok(obj_id) = val.as_reference()
            && let Some(cached) = font_cache.get(&obj_id)
        {
            scope.fonts.insert(resource_name, Arc::clone(cached));
            continue;
        }
        let Some(fobj) = deref_obj(doc, val) else {
            continue;
        };
        let Ok(fdict) = fobj.as_dict() else {
            continue;
        };
        let meta = Arc::new(parse_font_meta(doc, &resource_name, fdict));
        if let Ok(obj_id) = val.as_reference() {
            font_cache.insert(obj_id, Arc::clone(&meta));
        }
        scope.fonts.insert(resource_name, meta);
    }
}

fn parse_font_meta(doc: &Document, resource_name: &str, fdict: &Dictionary) -> PdfFontMeta {
    let subtype = fdict
        .get(b"Subtype")
        .ok()
        .and_then(|o| o.as_name().ok())
        .map(|n| String::from_utf8_lossy(n).to_string())
        .unwrap_or_else(|| "Unknown".to_string());

    let font_descriptor = fdict
        .get(b"FontDescriptor")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_dict().ok());

    let base_font = fdict
        .get(b"BaseFont")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_name().ok())
        .map(|n| String::from_utf8_lossy(n).to_string())
        .or_else(|| {
            // PDF Type3 fonts omit `/BaseFont`; Chrome/Skia stores the real family name in
            // `/FontDescriptor /FontName` (shared across 255-glyph Type3 buckets).
            font_descriptor
                .and_then(|d| d.get(b"FontName").ok())
                .and_then(|o| deref_obj(doc, o))
                .and_then(|o| o.as_name().ok())
                .map(|n| String::from_utf8_lossy(n).to_string())
        })
        .unwrap_or_else(|| resource_name.to_string());

    let first_char = fdict.get(b"FirstChar").ok().and_then(|o| o.as_i64().ok());
    let last_char = fdict.get(b"LastChar").ok().and_then(|o| o.as_i64().ok());

    let widths_obj = fdict
        .get(b"Widths")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_array().ok());

    let widths: Vec<i64> = widths_obj
        .map(|arr| {
            arr.iter()
                .filter_map(|v| match v {
                    Object::Integer(i) => Some(*i),
                    Object::Real(f) => Some(*f as i64),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let simple_widths: Vec<f32> = widths_obj
        .map(|arr| arr.iter().filter_map(obj_as_f32).collect())
        .unwrap_or_default();

    let missing_width = fdict
        .get(b"FontDescriptor")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_dict().ok())
        .and_then(|d| d.get(b"MissingWidth").ok())
        .and_then(|o| deref_obj(doc, o))
        .and_then(obj_as_f32)
        .unwrap_or(0.0);

    let has_to_unicode = fdict.has(b"ToUnicode");
    let to_unicode_bytes = fdict
        .get(b"ToUnicode")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_stream().ok())
        .map(|s| s.decompressed_content().unwrap_or_else(|_| s.content.clone()));

    let to_unicode_sig = to_unicode_bytes.as_ref().map(|bytes| {
        let sample = &bytes[..bytes.len().min(256)];
        String::from_utf8_lossy(sample).to_string()
    });
    let to_unicode_map = to_unicode_bytes
        .as_deref()
        .map(parse_to_unicode_cmap)
        .unwrap_or_default();

    let clean_name = strip_subset_prefix(&base_font);
    let fingerprint = compute_font_fingerprint(
        &subtype,
        clean_name,
        first_char,
        last_char,
        &widths,
        to_unicode_sig.as_deref(),
    );

    let (base_encoding, encoding_differences) = parse_simple_font_encoding(doc, fdict);

    let is_type0_cid = subtype.eq_ignore_ascii_case("Type0");
    let cid_metrics = if is_type0_cid {
        parse_type0_cid_widths(doc, fdict)
    } else {
        CidWidthMetrics::default()
    };
    let cmap_repair = if is_type0_cid {
        let mut repair = Type0CmapRepair::from_type0_dict(doc, fdict, &base_font, has_to_unicode);
        repair.detect_poisoned_to_unicode(&to_unicode_map);
        Some(repair)
    } else {
        None
    };

    let ascii_digits_are_devanagari = if is_type0_cid {
        cmap_repair
            .as_ref()
            .is_some_and(|r| r.ascii_digits_are_devanagari)
    } else if crate::kalimati_cmap::is_devanagari_unicode_font_name(&base_font) {
        fdict
            .get(b"FontDescriptor")
            .ok()
            .and_then(|o| deref_obj(doc, o))
            .and_then(|o| o.as_dict().ok())
            .and_then(|fd| fd.get(b"FontFile2").ok())
            .and_then(|o| deref_obj(doc, o))
            .and_then(|o| o.as_stream().ok())
            .map(|s| s.decompressed_content().unwrap_or_else(|_| s.content.clone()))
            .is_some_and(|bytes| ttf_ascii_digits_are_devanagari(&bytes))
    } else {
        false
    };

    let is_type3 = subtype.eq_ignore_ascii_case("Type3");
    let width_scale = if is_type3 {
        fdict
            .get(b"FontMatrix")
            .ok()
            .and_then(|o| deref_obj(doc, o))
            .and_then(|o| o.as_array().ok())
            .filter(|arr| arr.len() >= 2)
            .and_then(|arr| {
                let a = deref_obj(doc, &arr[0]).and_then(obj_as_f32)?;
                let b = deref_obj(doc, &arr[1]).and_then(obj_as_f32)?;
                let scale = a.hypot(b);
                (scale > 0.0 && scale.is_finite()).then_some(scale)
            })
            .unwrap_or(0.001)
    } else {
        0.001
    };

    let first_char_u8 = first_char.and_then(|fc| u8::try_from(fc).ok());
    let has_simple_metrics = !is_type0_cid
        && first_char_u8.is_some()
        && !simple_widths.is_empty()
        && simple_widths.iter().any(|&w| w > 0.0);
    let has_width_metrics = if is_type0_cid {
        cid_metrics.has_metrics
    } else {
        has_simple_metrics
    };

    let cid_lut = if is_type0_cid {
        PagedCidTable::from_map(&to_unicode_map)
    } else {
        None
    };

    let mut meta = PdfFontMeta {
        raw_base_font: base_font,
        fingerprint,
        is_type0_cid,
        is_type3,
        width_scale,
        base_encoding,
        encoding_differences,
        has_to_unicode,
        to_unicode_map,
        cid_lut,
        has_width_metrics,
        first_char: first_char_u8,
        simple_widths,
        missing_width,
        cid_widths: cid_metrics.widths,
        cid_width_ranges: cid_metrics.ranges,
        cid_default_width: cid_metrics.default_width,
        space_width_1000: None,
        ascii_digits_are_devanagari,
        cmap_repair,
    };
    if meta.has_width_metrics {
        meta.space_width_1000 = if meta.is_type0_cid {
            let prefer_ttf = meta
                .cmap_repair
                .as_ref()
                .is_some_and(|r| r.prefer_ttf_over_to_unicode);
            if prefer_ttf
                && let Some(space_cid) = meta.cmap_repair.as_ref().and_then(|r| r.space_cid())
            {
                let w = meta.cid_width(space_cid);
                (w > 0.0).then_some(w)
            } else {
                // Deterministically prefer U+0020 over U+00A0 (lowest CID breaks ties) so
                // HashMap iteration order never affects `space_width_1000` across runs.
                let mut best_space: Option<(u16, f32)> = None;
                let mut best_nbsp: Option<(u16, f32)> = None;
                for (&cid, s) in &meta.to_unicode_map {
                    if s == " " {
                        let w = meta.cid_width(cid);
                        if w > 0.0 && best_space.is_none_or(|(bc, _)| cid < bc) {
                            best_space = Some((cid, w));
                        }
                    } else if s == "\u{00A0}" {
                        let w = meta.cid_width(cid);
                        if w > 0.0 && best_nbsp.is_none_or(|(bc, _)| cid < bc) {
                            best_nbsp = Some((cid, w));
                        }
                    }
                }
                best_space.or(best_nbsp).map(|(_, w)| w)
            }
        } else {
            let space_code = meta
                .to_unicode_map
                .iter()
                .find_map(|(&code, s)| (s == " ").then(|| u8::try_from(code).ok()).flatten())
                .or_else(|| {
                    meta.encoding_differences
                        .iter()
                        .find_map(|(&code, s)| (s == " ").then_some(code))
                })
                .unwrap_or(b' ');
            meta.simple_width(space_code)
                .filter(|&w| w > 0.0)
                .map(|w| w * meta.width_scale * 1000.0)
        };
    }

    meta
}

fn parse_simple_font_encoding(
    doc: &Document,
    fdict: &Dictionary,
) -> (SimpleBaseEncoding, HashMap<u8, String>) {
    let mut base = SimpleBaseEncoding::WinAnsi;
    let mut differences = HashMap::new();

    let Some(enc_obj) = fdict.get(b"Encoding").ok().and_then(|o| deref_obj(doc, o)) else {
        return (base, differences);
    };

    match enc_obj {
        Object::Name(n) => {
            base = match n.as_slice() {
                b"MacRomanEncoding" => SimpleBaseEncoding::MacRoman,
                b"StandardEncoding" => SimpleBaseEncoding::Standard,
                _ => SimpleBaseEncoding::WinAnsi,
            };
        }
        Object::Dictionary(d) => {
            if let Some(base_name) = d
                .get(b"BaseEncoding")
                .ok()
                .and_then(|o| deref_obj(doc, o))
                .and_then(|o| o.as_name().ok())
            {
                base = match base_name {
                    b"MacRomanEncoding" => SimpleBaseEncoding::MacRoman,
                    b"StandardEncoding" => SimpleBaseEncoding::Standard,
                    _ => SimpleBaseEncoding::WinAnsi,
                };
            }
            if let Some(diff_arr) = d
                .get(b"Differences")
                .ok()
                .and_then(|o| deref_obj(doc, o))
                .and_then(|o| o.as_array().ok())
            {
                let mut cur_code: Option<u8> = None;
                for item in diff_arr {
                    let Some(val) = deref_obj(doc, item) else {
                        continue;
                    };
                    match val {
                        Object::Integer(n) => {
                            cur_code = u8::try_from(*n).ok();
                        }
                        Object::Name(glyph_bytes) => {
                            if let Some(code) = cur_code {
                                let glyph_name = String::from_utf8_lossy(glyph_bytes);
                                if let Some(decoded) = adobe_glyph_name_to_str(&glyph_name) {
                                    differences.insert(code, decoded);
                                }
                                cur_code = code.checked_add(1);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }

    (base, differences)
}

#[derive(Debug, Clone)]
struct CidWidthMetrics {
    widths: HashMap<u16, f32>,
    ranges: Vec<(u16, u16, f32)>,
    default_width: f32,
    has_metrics: bool,
}

impl Default for CidWidthMetrics {
    fn default() -> Self {
        Self {
            widths: HashMap::new(),
            ranges: Vec::new(),
            default_width: 1000.0,
            has_metrics: false,
        }
    }
}

/// Parse `/DW` and `/W` glyph width metrics from a Type0 font's `/DescendantFonts` CIDFont.
fn parse_type0_cid_widths(doc: &Document, type0_dict: &Dictionary) -> CidWidthMetrics {
    let mut metrics = CidWidthMetrics::default();

    let Some(cid_dict) = type0_dict
        .get(b"DescendantFonts")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_array().ok())
        .and_then(|arr| arr.first())
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_dict().ok())
    else {
        return metrics;
    };

    let dw_opt = cid_dict
        .get(b"DW")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(obj_as_f32);
    metrics.default_width = dw_opt.unwrap_or(1000.0);

    let mut has_w = false;
    if let Some(w_arr) = cid_dict
        .get(b"W")
        .ok()
        .and_then(|o| deref_obj(doc, o))
        .and_then(|o| o.as_array().ok())
    {
        let mut i = 0usize;
        while i < w_arr.len() {
            let Some(c_start) = deref_obj(doc, &w_arr[i]).and_then(obj_as_u16) else {
                i += 1;
                continue;
            };
            match w_arr.get(i + 1).and_then(|o| deref_obj(doc, o)) {
                Some(Object::Array(widths_list)) => {
                    for (offset, w_obj) in widths_list.iter().enumerate() {
                        if let (Some(cid), Some(w)) = (
                            u16::try_from(offset).ok().and_then(|off| c_start.checked_add(off)),
                            deref_obj(doc, w_obj).and_then(obj_as_f32),
                        ) {
                            metrics.widths.insert(cid, w);
                            has_w = true;
                        }
                    }
                    i += 2;
                }
                Some(next_obj) => {
                    if let (Some(c_end), Some(w)) = (
                        obj_as_u16(next_obj),
                        w_arr
                            .get(i + 2)
                            .and_then(|o| deref_obj(doc, o))
                            .and_then(obj_as_f32),
                    ) {
                        if c_start <= c_end {
                            if c_end - c_start <= 1024 {
                                for cid in c_start..=c_end {
                                    metrics.widths.insert(cid, w);
                                }
                            } else {
                                metrics.ranges.push((c_start, c_end, w));
                            }
                            has_w = true;
                        }
                        i += 3;
                    } else {
                        i += 1;
                    }
                }
                None => break,
            }
        }
    }

    metrics.has_metrics = has_w || dw_opt.is_some();
    metrics
}

const MAX_XOBJECT_DEPTH: usize = 8;

#[derive(Debug, Clone)]
struct StreamGraphicsState {
    ctm: [f32; 6],
    cur_tr: i64,
    char_spacing: f32,
    word_spacing: f32,
    horiz_scale: f32,
    cur_font_key: String,
    cur_font_size: f32,
    leading: f32,
}

impl Default for StreamGraphicsState {
    fn default() -> Self {
        Self {
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            cur_tr: 0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horiz_scale: 1.0,
            cur_font_key: String::new(),
            cur_font_size: 12.0,
            leading: 14.0,
        }
    }
}

fn prune_emitted_actual_text(stack: &mut Vec<Option<ActualTextEntry>>) {
    while matches!(stack.last(), Some(Some(e)) if e.emitted) {
        stack.pop();
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_lopdf_page_spans<'a>(
    doc: &'a Document,
    page_id: ObjectId,
    page_number: usize,
    page_geom: &PageGeometry,
    page_resources: &ResourceScope<'a>,
    font_cache: &mut HashMap<ObjectId, Arc<PdfFontMeta>>,
    all_page_fonts: &mut Vec<Arc<PdfFontMeta>>,
    cmap_stats: &mut HashMap<(String, String), (usize, usize)>,
) -> Vec<(RawSpan, SpanGapHint)> {
    let Ok(content_bytes) = doc.get_page_content(page_id) else {
        return Vec::new();
    };
    let mut spans: Vec<(RawSpan, SpanGapHint)> = Vec::new();
    let initial_gs = StreamGraphicsState::default();
    let mut visited_xobjects = Vec::new();
    let mut actual_text_stack = Vec::new();
    extract_content_stream_spans(
        doc,
        &content_bytes,
        page_number,
        page_geom,
        page_resources,
        font_cache,
        initial_gs,
        0,
        &mut visited_xobjects,
        &mut actual_text_stack,
        all_page_fonts,
        cmap_stats,
        &mut spans,
    );
    spans
}

#[allow(clippy::too_many_arguments)]
fn extract_content_stream_spans<'a>(
    doc: &'a Document,
    content_bytes: &[u8],
    page_number: usize,
    page_geom: &PageGeometry,
    scope: &ResourceScope<'a>,
    font_cache: &mut HashMap<ObjectId, Arc<PdfFontMeta>>,
    mut gs: StreamGraphicsState,
    depth: usize,
    visited_xobjects: &mut Vec<ObjectId>,
    actual_text_stack: &mut Vec<Option<ActualTextEntry>>,
    all_page_fonts: &mut Vec<Arc<PdfFontMeta>>,
    cmap_stats: &mut HashMap<(String, String), (usize, usize)>,
    spans: &mut Vec<(RawSpan, SpanGapHint)>,
) {
    let Ok(content) = Content::decode(content_bytes) else {
        return;
    };

    // Text matrix [a, b, c, d, tx, ty]
    let mut tm = [1.0f32, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut line_tm = tm;
    let mut gs_stack: Vec<StreamGraphicsState> = Vec::new();
    // Tracks standalone whitespace `Tj`/`TJ` operators (e.g. Chromium/Skia `<0003> Tj`, including
    // separate `BT..ET` Type3 space runs in mixed Latin+Devanagari font stacks) so explicit word
    // spaces are preserved onto the next non-empty span on the same visual line.
    let mut pending_space: Option<PendingSpace> = None;
    let mut line_has_span = false;

    for op in &content.operations {
        match op.operator.as_str() {
            "BDC" => {
                let prop_dict = op.operands.get(1).and_then(|o| match o {
                    Object::Dictionary(d) => Some(d),
                    Object::Name(name) => scope.properties.get(name.as_slice()).copied(),
                    _ => None,
                });
                let actual = prop_dict.and_then(|d| {
                    d.get(b"ActualText")
                        .ok()
                        .and_then(|v| deref_obj(doc, v))
                        .and_then(|v| v.as_str().ok())
                        .map(|bytes| ActualTextEntry {
                            text: decode_pdf_string_bytes(bytes),
                            emitted: false,
                            span_idx: None,
                        })
                });
                actual_text_stack.push(actual);
            }
            "BMC" => {
                actual_text_stack.push(None);
            }
            "EMC" => {
                if let Some(Some(entry)) = actual_text_stack.pop()
                    && !entry.emitted
                    && !entry.text.trim().is_empty()
                {
                    let text = apply_pending_space(
                        entry.text,
                        &mut pending_space,
                        spans,
                        page_geom,
                        tm,
                        gs.ctm,
                        gs.cur_font_size,
                    );
                    let (idx, advance) = push_span(
                        spans,
                        page_number,
                        page_geom,
                        tm,
                        gs.ctm,
                        gs.cur_font_size,
                        &gs.cur_font_key,
                        &scope.fonts,
                        text,
                        is_faux_bold_tr(gs.cur_tr),
                        None,
                    );
                    spans[idx].1.is_actual_text = true;
                    spans[idx].1.is_invisible = is_invisible_tr(gs.cur_tr);
                    line_has_span = true;
                    advance_tm(&mut tm, advance);
                }
            }
            "q" => gs_stack.push(gs.clone()),
            "Q" => {
                if let Some(prev) = gs_stack.pop() {
                    gs = prev;
                }
            }
            "Tr" => {
                if let Some(Object::Integer(mode)) = op.operands.first() {
                    gs.cur_tr = *mode;
                }
            }
            "Tc" => {
                if let Some(tc) = op.operands.first().and_then(obj_as_f32) {
                    gs.char_spacing = tc;
                }
            }
            "Tw" => {
                if let Some(tw) = op.operands.first().and_then(obj_as_f32) {
                    gs.word_spacing = tw;
                }
            }
            "Tz" => {
                if let Some(tz) = op.operands.first().and_then(obj_as_f32)
                    && tz.abs() >= 1.0
                {
                    gs.horiz_scale = tz / 100.0;
                }
            }
            "cm" => {
                if op.operands.len() == 6
                    && let Some(m) = parse_matrix(&op.operands)
                {
                    gs.ctm = mul_matrix(m, gs.ctm);
                }
            }
            "Do" => {
                if depth >= MAX_XOBJECT_DEPTH {
                    continue;
                }
                let Some(xobj_name) = op
                    .operands
                    .first()
                    .and_then(|o| o.as_name().ok())
                    .map(|n| String::from_utf8_lossy(n).to_string())
                else {
                    continue;
                };
                let Some(&xobj_ref) = scope.xobjects.get(&xobj_name) else {
                    continue;
                };
                let xobj_id = xobj_ref.as_reference().ok();
                if let Some(id) = xobj_id
                    && visited_xobjects.contains(&id)
                {
                    continue;
                }
                let Some(Object::Stream(stream)) = deref_obj(doc, xobj_ref) else {
                    continue;
                };
                let is_form = stream
                    .dict
                    .get(b"Subtype")
                    .ok()
                    .and_then(|o| deref_obj(doc, o))
                    .and_then(|o| o.as_name().ok())
                    .is_some_and(|s| s == b"Form");
                if !is_form {
                    continue;
                }

                let form_matrix = stream
                    .dict
                    .get(b"Matrix")
                    .ok()
                    .and_then(|o| deref_obj(doc, o))
                    .and_then(|o| o.as_array().ok())
                    .filter(|arr| arr.len() >= 6)
                    .and_then(|arr| parse_matrix(&arr[..6]))
                    .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

                let mut child_gs = gs.clone();
                child_gs.ctm = mul_matrix(form_matrix, gs.ctm);

                let form_bytes = stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone());

                if let Some(id) = xobj_id {
                    visited_xobjects.push(id);
                }
                let saved_actual_len = actual_text_stack.len();

                if let Some(form_res_dict) = stream
                    .dict
                    .get(b"Resources")
                    .ok()
                    .and_then(|o| deref_obj(doc, o))
                    .and_then(|o| o.as_dict().ok())
                {
                    let mut child_scope = scope.clone();
                    let mut local_only = ResourceScope::new();
                    merge_resources_dict(doc, form_res_dict, &mut local_only, font_cache);
                    for (k, v) in local_only.fonts {
                        all_page_fonts.push(Arc::clone(&v));
                        child_scope.fonts.insert(k, v);
                    }
                    for (k, v) in local_only.xobjects {
                        child_scope.xobjects.insert(k, v);
                    }
                    for (k, v) in local_only.properties {
                        child_scope.properties.insert(k, v);
                    }
                    extract_content_stream_spans(
                        doc,
                        &form_bytes,
                        page_number,
                        page_geom,
                        &child_scope,
                        font_cache,
                        child_gs,
                        depth + 1,
                        visited_xobjects,
                        actual_text_stack,
                        all_page_fonts,
                        cmap_stats,
                        spans,
                    );
                } else {
                    extract_content_stream_spans(
                        doc,
                        &form_bytes,
                        page_number,
                        page_geom,
                        scope,
                        font_cache,
                        child_gs,
                        depth + 1,
                        visited_xobjects,
                        actual_text_stack,
                        all_page_fonts,
                        cmap_stats,
                        spans,
                    );
                }
                actual_text_stack.truncate(saved_actual_len);
                if xobj_id.is_some() {
                    visited_xobjects.pop();
                }
            }
            "BT" => {
                tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                line_tm = tm;
                if let Some(ps) = pending_space.as_mut() {
                    ps.same_bt = false;
                }
                line_has_span = false;
            }
            "ET" => {
                if let Some(ps) = pending_space.as_mut() {
                    ps.same_bt = false;
                }
                line_has_span = false;
                prune_emitted_actual_text(actual_text_stack);
            }
            "Tf" => {
                if op.operands.len() >= 2 {
                    if let Ok(name) = op.operands[0].as_name() {
                        gs.cur_font_key = String::from_utf8_lossy(name).to_string();
                    }
                    if let Some(sz) = obj_as_f32(&op.operands[1]) {
                        gs.cur_font_size = sz.abs().max(1.0);
                    }
                }
            }
            "TL" => {
                if let Some(l) = op.operands.first().and_then(obj_as_f32) {
                    gs.leading = l;
                }
            }
            "Tm" => {
                if op.operands.len() == 6
                    && let Some(m) = parse_matrix(&op.operands)
                {
                    let old_lx = tm[0].hypot(tm[1]).max(1e-4);
                    let old_ly = tm[2].hypot(tm[3]).max(1e-4);
                    let new_lx = m[0].hypot(m[1]).max(1e-4);
                    let dx_u = m[4] - tm[4];
                    let dy_u = m[5] - tm[5];
                    let along = (dx_u * tm[0] + dy_u * tm[1]) / (old_lx * old_lx);
                    let perp = (dx_u * tm[2] + dy_u * tm[3]) / (old_ly * old_ly);
                    let orientation_changed =
                        (m[0] / new_lx - tm[0] / old_lx).abs() > 0.05
                            || (m[1] / new_lx - tm[1] / old_lx).abs() > 0.05;
                    let vertical_move = orientation_changed || perp.abs() > 0.5;
                    let backward_jump = along < -gs.cur_font_size * 0.5;
                    if (vertical_move || backward_jump)
                        && pending_space.is_some_and(|ps| ps.same_bt)
                    {
                        pending_space = None;
                    }
                    if vertical_move {
                        line_has_span = false;
                        prune_emitted_actual_text(actual_text_stack);
                    }
                    tm = m;
                    line_tm = m;
                }
            }
            "Td" | "TD" => {
                if op.operands.len() >= 2
                    && let (Some(tx), Some(ty)) =
                        (obj_as_f32(&op.operands[0]), obj_as_f32(&op.operands[1]))
                {
                    if op.operator == "TD" {
                        gs.leading = -ty;
                    }
                    let vertical_move = ty.abs() > 0.5;
                    let backward_jump = tx < -gs.cur_font_size * 0.5;
                    if (vertical_move || backward_jump)
                        && pending_space.is_some_and(|ps| ps.same_bt)
                    {
                        pending_space = None;
                    }
                    if vertical_move {
                        line_has_span = false;
                        prune_emitted_actual_text(actual_text_stack);
                    }
                    let t = [1.0, 0.0, 0.0, 1.0, tx, ty];
                    line_tm = mul_matrix(t, line_tm);
                    tm = line_tm;
                }
            }
            "T*" => {
                pending_space = None;
                line_has_span = false;
                prune_emitted_actual_text(actual_text_stack);
                let t = [1.0, 0.0, 0.0, 1.0, 0.0, -gs.leading];
                line_tm = mul_matrix(t, line_tm);
                tm = line_tm;
            }
            "Tj" | "'" | "\"" => {
                if op.operator == "\"" {
                    if let Some(aw) = op.operands.first().and_then(obj_as_f32) {
                        gs.word_spacing = aw;
                    }
                    if let Some(ac) = op.operands.get(1).and_then(obj_as_f32) {
                        gs.char_spacing = ac;
                    }
                }
                if op.operator == "'" || op.operator == "\"" {
                    pending_space = None;
                    line_has_span = false;
                    prune_emitted_actual_text(actual_text_stack);
                    let t = [1.0, 0.0, 0.0, 1.0, 0.0, -gs.leading];
                    line_tm = mul_matrix(t, line_tm);
                    tm = line_tm;
                }

                let str_idx = if op.operator == "\"" { 2 } else { 0 };
                let fmeta = scope.fonts.get(&gs.cur_font_key);
                let raw_bytes = match op.operands.get(str_idx) {
                    Some(Object::String(bytes, _)) => Some(bytes.as_slice()),
                    _ => None,
                };
                let exact_advance = raw_bytes.and_then(|bytes| {
                    fmeta.and_then(|f| {
                        f.string_advance_text_space(
                            bytes,
                            gs.cur_font_size,
                            gs.char_spacing,
                            gs.word_spacing,
                            gs.horiz_scale,
                        )
                    })
                });

                if let Some(entry) = actual_text_stack.iter_mut().rev().find_map(|x| x.as_mut()) {
                    if !entry.emitted {
                        entry.emitted = true;
                        if !entry.text.trim().is_empty() {
                            let text = apply_pending_space(
                                entry.text.clone(),
                                &mut pending_space,
                                spans,
                                page_geom,
                                tm,
                                gs.ctm,
                                gs.cur_font_size,
                            );
                            let (idx, advance) = push_span(
                                spans,
                                page_number,
                                page_geom,
                                tm,
                                gs.ctm,
                                gs.cur_font_size,
                                &gs.cur_font_key,
                                &scope.fonts,
                                text,
                                is_faux_bold_tr(gs.cur_tr),
                                exact_advance,
                            );
                            spans[idx].1.is_actual_text = true;
                            spans[idx].1.is_invisible = is_invisible_tr(gs.cur_tr);
                            entry.span_idx = Some(idx);
                            line_has_span = true;
                            advance_tm(&mut tm, advance);
                        } else if !entry.text.is_empty() {
                            let adv = exact_advance
                                .unwrap_or(gs.cur_font_size * 0.26 * gs.horiz_scale);
                            record_pending_space(
                                &mut pending_space,
                                line_has_span,
                                spans,
                                page_geom,
                                tm,
                                gs.ctm,
                                gs.cur_font_size,
                                adv,
                            );
                            advance_tm(&mut tm, adv);
                        } else if let Some(dx) = exact_advance {
                            // Empty `/ActualText ()` suppresses the glyph text (e.g. soft hyphen
                            // or artifact) while preserving horizontal `tm` advance.
                            advance_tm(&mut tm, dx);
                        }
                    } else {
                        // Subsequent glyph(s) belonging to the same /ActualText span: keep bbox
                        // and `tm` accurate so intra-word glyphs never leave artificial gaps.
                        if let Some(dx) = exact_advance {
                            if let Some(idx) = entry.span_idx {
                                extend_span_bbox(
                                    &mut spans[idx].0,
                                    page_geom,
                                    tm,
                                    gs.ctm,
                                    dx,
                                    gs.cur_font_size,
                                );
                            }
                            advance_tm(&mut tm, dx);
                        } else if let Some(idx) = entry.span_idx {
                            extend_span_bbox(
                                &mut spans[idx].0,
                                page_geom,
                                tm,
                                gs.ctm,
                                0.0,
                                gs.cur_font_size,
                            );
                        }
                    }
                    continue;
                }
                if let Some(bytes) = raw_bytes {
                    let mut recovered = 0usize;
                    let mut unresolved = 0usize;
                    let raw =
                        decode_with_font_tracked(bytes, fmeta.map(Arc::as_ref), &mut recovered, &mut unresolved);
                    if let Some(f) = fmeta
                        && (recovered > 0 || unresolved > 0)
                    {
                        let entry = cmap_stats
                            .entry((f.raw_base_font.clone(), f.fingerprint.clone()))
                            .or_insert((0, 0));
                        entry.0 += recovered;
                        entry.1 += unresolved;
                    }
                    if !raw.trim().is_empty() {
                        let text = apply_pending_space(
                            raw,
                            &mut pending_space,
                            spans,
                            page_geom,
                            tm,
                            gs.ctm,
                            gs.cur_font_size,
                        );
                        let (idx, advance) = push_span(
                            spans,
                            page_number,
                            page_geom,
                            tm,
                            gs.ctm,
                            gs.cur_font_size,
                            &gs.cur_font_key,
                            &scope.fonts,
                            text,
                            is_faux_bold_tr(gs.cur_tr),
                            exact_advance,
                        );
                        spans[idx].1.is_invisible = is_invisible_tr(gs.cur_tr);
                        line_has_span = true;
                        advance_tm(&mut tm, advance);
                    } else if !raw.is_empty() && raw.chars().any(char::is_whitespace) {
                        let adv =
                            exact_advance.unwrap_or(gs.cur_font_size * 0.26 * gs.horiz_scale);
                        record_pending_space(
                            &mut pending_space,
                            line_has_span,
                            spans,
                            page_geom,
                            tm,
                            gs.ctm,
                            gs.cur_font_size,
                            adv,
                        );
                        advance_tm(&mut tm, adv);
                    }
                }
            }
            "TJ" => {
                if let Some(Object::Array(items)) = op.operands.first() {
                    let fmeta = scope.fonts.get(&gs.cur_font_key).map(Arc::as_ref);
                    let tj_thresh = fmeta.map_or(-160.0, PdfFontMeta::tj_space_threshold);

                    // Compute leading numeric adjustments before the first string so `tm` sits
                    // at the true start of the first glyph, and compute exact total advance.
                    let mut leading_adj_text = 0.0f32;
                    let mut seen_string = false;
                    let mut body_exact_advance = Some(0.0f32);
                    let mut combined = String::new();
                    let mut recovered = 0usize;
                    let mut unresolved = 0usize;

                    let has_active_actual_text =
                        actual_text_stack.iter().any(|x| x.is_some());
                    let mut pending_tj_adj = 0.0f32;
                    for item in items {
                        match item {
                            Object::String(bytes, _) => {
                                seen_string = true;
                                if !has_active_actual_text {
                                    let piece = decode_with_font_tracked(
                                        bytes,
                                        fmeta,
                                        &mut recovered,
                                        &mut unresolved,
                                    );
                                    if !piece.is_empty() {
                                        if pending_tj_adj < tj_thresh
                                            && !combined.is_empty()
                                            && !combined.ends_with(char::is_whitespace)
                                            && !blocks_tj_split(
                                                &combined,
                                                &piece,
                                                pending_tj_adj,
                                                fmeta,
                                            )
                                        {
                                            combined.push(' ');
                                        }
                                        combined.push_str(&piece);
                                        pending_tj_adj = 0.0;
                                    }
                                }
                                if let Some(acc) = body_exact_advance.as_mut() {
                                    if let Some(adv) = fmeta.and_then(|f| {
                                        f.string_advance_text_space(
                                            bytes,
                                            gs.cur_font_size,
                                            gs.char_spacing,
                                            gs.word_spacing,
                                            gs.horiz_scale,
                                        )
                                    }) {
                                        *acc += adv;
                                    } else {
                                        body_exact_advance = None;
                                    }
                                }
                            }
                            Object::Integer(adj) => {
                                let adj_f = *adj as f32;
                                let delta = -adj_f / 1000.0 * gs.cur_font_size * gs.horiz_scale;
                                if !seen_string {
                                    leading_adj_text += delta;
                                } else {
                                    if let Some(acc) = body_exact_advance.as_mut() {
                                        *acc += delta;
                                    }
                                    // Accumulate consecutive TJ adjustments (e.g. -120 -120 = -240)
                                    // and evaluate once against the next decoded string (O(N)).
                                    pending_tj_adj += adj_f;
                                }
                            }
                            Object::Real(adj) => {
                                let adj_f = *adj;
                                let delta = -adj_f / 1000.0 * gs.cur_font_size * gs.horiz_scale;
                                if !seen_string {
                                    leading_adj_text += delta;
                                } else {
                                    if let Some(acc) = body_exact_advance.as_mut() {
                                        *acc += delta;
                                    }
                                    pending_tj_adj += adj_f;
                                }
                            }
                            _ => {}
                        }
                    }
                    if leading_adj_text.abs() > f32::EPSILON {
                        advance_tm(&mut tm, leading_adj_text);
                    }
                    let exact_advance = if seen_string {
                        body_exact_advance
                    } else {
                        Some(0.0)
                    };

                    if let Some(entry) = actual_text_stack.iter_mut().rev().find_map(|x| x.as_mut())
                    {
                        if !entry.emitted {
                            entry.emitted = true;
                            if !entry.text.trim().is_empty() {
                                let text = apply_pending_space(
                                    entry.text.clone(),
                                    &mut pending_space,
                                    spans,
                                    page_geom,
                                    tm,
                                    gs.ctm,
                                    gs.cur_font_size,
                                );
                                let (idx, advance) = push_span(
                                    spans,
                                    page_number,
                                    page_geom,
                                    tm,
                                    gs.ctm,
                                    gs.cur_font_size,
                                    &gs.cur_font_key,
                                    &scope.fonts,
                                    text,
                                    is_faux_bold_tr(gs.cur_tr),
                                    exact_advance,
                                );
                                spans[idx].1.is_actual_text = true;
                                spans[idx].1.is_invisible = is_invisible_tr(gs.cur_tr);
                                entry.span_idx = Some(idx);
                                line_has_span = true;
                                advance_tm(&mut tm, advance);
                            } else if !entry.text.is_empty() {
                                let adv = exact_advance
                                    .unwrap_or(gs.cur_font_size * 0.26 * gs.horiz_scale);
                                record_pending_space(
                                    &mut pending_space,
                                    line_has_span,
                                    spans,
                                    page_geom,
                                    tm,
                                    gs.ctm,
                                    gs.cur_font_size,
                                    adv,
                                );
                                advance_tm(&mut tm, adv);
                            } else if let Some(dx) = exact_advance {
                                advance_tm(&mut tm, dx);
                            }
                        } else if let Some(dx) = exact_advance {
                            if let Some(idx) = entry.span_idx {
                                extend_span_bbox(
                                    &mut spans[idx].0,
                                    page_geom,
                                    tm,
                                    gs.ctm,
                                    dx,
                                    gs.cur_font_size,
                                );
                            }
                            advance_tm(&mut tm, dx);
                        } else if let Some(idx) = entry.span_idx {
                            extend_span_bbox(
                                &mut spans[idx].0,
                                page_geom,
                                tm,
                                gs.ctm,
                                0.0,
                                gs.cur_font_size,
                            );
                        }
                        continue;
                    }

                    if let Some(f) = fmeta
                        && (recovered > 0 || unresolved > 0)
                    {
                        let entry = cmap_stats
                            .entry((f.raw_base_font.clone(), f.fingerprint.clone()))
                            .or_insert((0, 0));
                        entry.0 += recovered;
                        entry.1 += unresolved;
                    }
                    if !combined.trim().is_empty() {
                        let text = apply_pending_space(
                            combined,
                            &mut pending_space,
                            spans,
                            page_geom,
                            tm,
                            gs.ctm,
                            gs.cur_font_size,
                        );
                        let (idx, advance) = push_span(
                            spans,
                            page_number,
                            page_geom,
                            tm,
                            gs.ctm,
                            gs.cur_font_size,
                            &gs.cur_font_key,
                            &scope.fonts,
                            text,
                            is_faux_bold_tr(gs.cur_tr),
                            exact_advance,
                        );
                        spans[idx].1.is_invisible = is_invisible_tr(gs.cur_tr);
                        line_has_span = true;
                        advance_tm(&mut tm, advance);
                    } else if !combined.is_empty() && combined.chars().any(char::is_whitespace) {
                        let adv =
                            exact_advance.unwrap_or(gs.cur_font_size * 0.26 * gs.horiz_scale);
                        record_pending_space(
                            &mut pending_space,
                            line_has_span,
                            spans,
                            page_geom,
                            tm,
                            gs.ctm,
                            gs.cur_font_size,
                            adv,
                        );
                        advance_tm(&mut tm, adv);
                    } else if let Some(dx) = exact_advance
                        && dx.abs() > f32::EPSILON
                    {
                        advance_tm(&mut tm, dx);
                    }
                }
            }
            _ => {}
        }
    }
}

fn visual_bbox_and_fs(
    page_geom: &PageGeometry,
    tm: [f32; 6],
    ctm: [f32; 6],
    font_size: f32,
    adv_text: f32,
) -> (BBox, f32) {
    let combined = mul_matrix(tm, ctm);
    let scale_y = combined[2].hypot(combined[3]).max(0.01);
    let eff_fs = (font_size * scale_y).max(4.0);
    let asc_text = (eff_fs * 0.85) / scale_y;
    let desc_text = -(eff_fs * 0.25) / scale_y;
    let bbox = page_geom.text_rect_to_bbox(combined, 0.0, desc_text, adv_text.max(0.0), asc_text);
    (bbox, eff_fs)
}

#[allow(clippy::too_many_arguments)]
fn record_pending_space(
    pending_space: &mut Option<PendingSpace>,
    line_has_span: bool,
    spans: &[(RawSpan, SpanGapHint)],
    page_geom: &PageGeometry,
    tm: [f32; 6],
    ctm: [f32; 6],
    font_size: f32,
    adv_text: f32,
) {
    let Some((last_span, _)) = spans.last() else {
        return;
    };
    if last_span.raw_text.ends_with(char::is_whitespace) {
        return;
    }
    let (space_bbox, eff_fs) = visual_bbox_and_fs(page_geom, tm, ctm, font_size, adv_text);
    let same_visual_line = if line_has_span {
        true
    } else {
        let max_fs = eff_fs.max(last_span.font_size).max(6.0);
        let y_tol = ((max_fs * 0.55) / page_geom.vis_height.max(1.0)).clamp(0.006, 0.014);
        let x_tol = (max_fs * 0.5) / page_geom.vis_width.max(1.0);
        (space_bbox.y0 - last_span.bbox.y0).abs() < y_tol
            && space_bbox.x0 >= last_span.bbox.x0 - x_tol
    };
    if same_visual_line {
        *pending_space = Some(PendingSpace {
            bbox: space_bbox,
            eff_fs,
            same_bt: true,
        });
    }
}

fn apply_pending_space(
    mut text: String,
    pending_space: &mut Option<PendingSpace>,
    spans: &[(RawSpan, SpanGapHint)],
    page_geom: &PageGeometry,
    tm: [f32; 6],
    ctm: [f32; 6],
    font_size: f32,
) -> String {
    if let Some(ps) = pending_space.take() {
        let prev_ends_ws = spans
            .last()
            .is_some_and(|(s, _)| s.raw_text.ends_with(char::is_whitespace));
        if !prev_ends_ws && !text.starts_with(char::is_whitespace) {
            let (new_bbox, eff_fs) = visual_bbox_and_fs(page_geom, tm, ctm, font_size, 0.0);
            let max_fs = eff_fs.max(ps.eff_fs).max(6.0);
            let y_tol = ((max_fs * 0.55) / page_geom.vis_height.max(1.0)).clamp(0.006, 0.014);
            let x_tol = (max_fs * 0.5) / page_geom.vis_width.max(1.0);
            let gap_pt = (new_bbox.x0 - ps.bbox.x1) * page_geom.vis_width;
            let col_break_pt = (3.0 * max_fs).clamp(22.0, 48.0);
            let same_line_forward = (new_bbox.y0 - ps.bbox.y0).abs() < y_tol
                && new_bbox.x0 >= ps.bbox.x0 - x_tol
                && gap_pt < col_break_pt;
            if same_line_forward {
                text.insert(0, ' ');
            }
        }
    }
    text
}

fn advance_tm(tm: &mut [f32; 6], dx_text: f32) {
    *tm = mul_matrix([1.0, 0.0, 0.0, 1.0, dx_text, 0.0], *tm);
}

fn extend_span_bbox(
    span: &mut RawSpan,
    page_geom: &PageGeometry,
    tm: [f32; 6],
    ctm: [f32; 6],
    dx_text: f32,
    font_size: f32,
) {
    let combined = mul_matrix(tm, ctm);
    let scale_y = combined[2].hypot(combined[3]).max(0.01);
    let eff_fs = (font_size * scale_y).max(4.0);
    let asc_text = (eff_fs * 0.85) / scale_y;
    let desc_text = -(eff_fs * 0.25) / scale_y;
    let ext = page_geom.text_rect_to_bbox(combined, 0.0, desc_text, dx_text.max(0.0), asc_text);
    span.bbox.x0 = span.bbox.x0.min(ext.x0);
    span.bbox.y0 = span.bbox.y0.min(ext.y0);
    span.bbox.x1 = span.bbox.x1.max(ext.x1);
    span.bbox.y1 = span.bbox.y1.max(ext.y1);
}

#[allow(clippy::too_many_arguments)]
fn push_span(
    spans: &mut Vec<(RawSpan, SpanGapHint)>,
    page_number: usize,
    page_geom: &PageGeometry,
    tm: [f32; 6],
    ctm: [f32; 6],
    font_size: f32,
    font_key: &str,
    font_table: &BTreeMap<String, Arc<PdfFontMeta>>,
    raw_text: String,
    is_faux_bold: bool,
    exact_advance_text_space: Option<f32>,
) -> (usize, f32) {
    let combined = mul_matrix(tm, ctm);
    let scale_x = combined[0].hypot(combined[1]).max(0.01);
    let scale_y = combined[2].hypot(combined[3]).max(0.01);
    let eff_fs = (font_size * scale_y).max(4.0);

    let (advance_text, exact_width) = if let Some(adv_text) = exact_advance_text_space {
        (adv_text, true)
    } else {
        // Fallback estimate (~0.52 * font_size per glyph) when font widths are unavailable
        let approx_w = (raw_text.chars().count() as f32 * eff_fs * 0.52).max(eff_fs * 0.5);
        (approx_w / scale_x, false)
    };

    let asc_text = (eff_fs * 0.85) / scale_y;
    let desc_text = -(eff_fs * 0.25) / scale_y;
    let bbox = page_geom.text_rect_to_bbox(
        combined,
        0.0,
        desc_text,
        advance_text.max(0.0),
        asc_text,
    );

    let fmeta = font_table.get(font_key);
    let (raw_font_name, font_fingerprint) = fmeta
        .map(|m| (m.raw_base_font.clone(), m.fingerprint.clone()))
        .unwrap_or_else(|| (font_key.to_string(), String::new()));

    let hint = if exact_width {
        SpanGapHint {
            exact_width: true,
            space_gap_pt: fmeta
                .map(|m| m.geometric_space_gap_pt(eff_fs))
                .unwrap_or(eff_fs * 0.20),
            ..SpanGapHint::default()
        }
    } else {
        SpanGapHint::default()
    };

    let idx = spans.len();
    spans.push((
        RawSpan {
            page_number,
            bbox,
            raw_font_name,
            font_fingerprint,
            font_size: eff_fs,
            raw_text,
            is_faux_bold,
        },
        hint,
    ));

    (idx, advance_text)
}

/// Decode PDF string bytes using the font's `/ToUnicode` CMap when present (handling both
/// 2-byte Type0 CID glyph IDs with embedded-TTF fallback recovery and 1-byte simple font codes),
/// then `/Encoding /Differences`, falling back to MacRoman, StandardEncoding, or WinAnsi/CP1252.
fn decode_with_font_tracked(
    bytes: &[u8],
    font: Option<&PdfFontMeta>,
    recovered_out: &mut usize,
    unresolved_out: &mut usize,
) -> String {
    if let Some(f) = font {
        if f.is_type0_cid
            && bytes.len() >= 2
            && bytes.len().is_multiple_of(2)
            && let Some(ref repair) = f.cmap_repair
            && (!f.to_unicode_map.is_empty()
                || repair.has_ttf_fallback()
                || repair.is_devanagari_font)
        {
            let run = repair.decode_cid_bytes(bytes, &f.to_unicode_map);
            *recovered_out += run.recovered_cids;
            *unresolved_out += run.unresolved_cids;
            if !run.text.is_empty() {
                return run.text;
            }
        }
        if !f.to_unicode_map.is_empty() {
            if f.is_type0_cid && bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
                let mut out = String::with_capacity(bytes.len());
                if let Some(ref lut) = f.cid_lut {
                    for chunk in bytes.as_chunks::<2>().0 {
                        let code = u16::from_be_bytes([chunk[0], chunk[1]]);
                        lut.push_decoded(code, &mut out);
                    }
                } else {
                    for chunk in bytes.as_chunks::<2>().0 {
                        let code = u16::from_be_bytes([chunk[0], chunk[1]]);
                        if let Some(mapped) = f.to_unicode_map.get(&code) {
                            out.push_str(mapped);
                        }
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            } else {
                let mut out = String::new();
                let mut matched = false;
                for &b in bytes {
                    if let Some(mapped) = f.to_unicode_map.get(&(b as u16)) {
                        out.push_str(mapped);
                        matched = true;
                    } else if let Some(diff) = f.encoding_differences.get(&b) {
                        out.push_str(diff);
                        matched = true;
                    } else {
                        out.push(decode_simple_base_byte(b, f.base_encoding));
                    }
                }
                if matched {
                    return out;
                }
            }
        }
        let simple_decoded = if !f.encoding_differences.is_empty() {
            let mut out = String::with_capacity(bytes.len());
            for &b in bytes {
                if let Some(diff) = f.encoding_differences.get(&b) {
                    out.push_str(diff);
                } else {
                    out.push(decode_simple_base_byte(b, f.base_encoding));
                }
            }
            out
        } else {
            match f.base_encoding {
                SimpleBaseEncoding::MacRoman => decode_mac_roman_bytes(bytes),
                SimpleBaseEncoding::Standard => bytes
                    .iter()
                    .map(|&b| decode_standard_encoding_byte(b))
                    .collect(),
                SimpleBaseEncoding::WinAnsi => {
                    bytes.iter().map(|&b| decode_winansi_byte(b)).collect()
                }
            }
        };
        if f.ascii_digits_are_devanagari && simple_decoded.bytes().any(|b| b.is_ascii_digit()) {
            let mut remapped = String::with_capacity(simple_decoded.len() * 3);
            push_with_devanagari_digits(&mut remapped, &simple_decoded);
            return remapped;
        }
        return simple_decoded;
    }
    decode_pdf_string_bytes(bytes)
}

fn decode_simple_base_byte(b: u8, enc: SimpleBaseEncoding) -> char {
    match enc {
        SimpleBaseEncoding::MacRoman => decode_mac_roman_byte(b),
        SimpleBaseEncoding::Standard => decode_standard_encoding_byte(b),
        SimpleBaseEncoding::WinAnsi => decode_winansi_byte(b),
    }
}

/// Decode PDF MacRomanEncoding byte strings into Unicode (critical for macOS-authored Preeti PDFs
/// where 0xA4 = `§` (`ट्ट`), 0xD0 = `–`, 0xD6 = `÷` (`/`), 0xBB = `ª` (`ङ`), 0xC7 = `«` (`्र`),
/// 0xE8 = `Ë` (`ङ्ग`), 0xF6 = `ˆ` (`फ्`)).
fn decode_mac_roman_byte(b: u8) -> char {
    const MAC_ROMAN_HIGH: [char; 128] = [
        '\u{00C4}', '\u{00C5}', '\u{00C7}', '\u{00C9}', '\u{00D1}', '\u{00D6}', '\u{00DC}', '\u{00E1}',
        '\u{00E0}', '\u{00E2}', '\u{00E4}', '\u{00E3}', '\u{00E5}', '\u{00E7}', '\u{00E9}', '\u{00E8}',
        '\u{00EA}', '\u{00EB}', '\u{00ED}', '\u{00EC}', '\u{00EE}', '\u{00EF}', '\u{00F1}', '\u{00F3}',
        '\u{00F2}', '\u{00F4}', '\u{00F6}', '\u{00F5}', '\u{00FA}', '\u{00F9}', '\u{00FB}', '\u{00FC}',
        '\u{2020}', '\u{00B0}', '\u{00A2}', '\u{00A3}', '\u{00A7}', '\u{2022}', '\u{00B6}', '\u{00DF}',
        '\u{00AE}', '\u{00A9}', '\u{2122}', '\u{00B4}', '\u{00A8}', '\u{2260}', '\u{00C6}', '\u{00D8}',
        '\u{221E}', '\u{00B1}', '\u{2264}', '\u{2265}', '\u{00A5}', '\u{00B5}', '\u{2202}', '\u{2211}',
        '\u{220F}', '\u{03C0}', '\u{222B}', '\u{00AA}', '\u{00BA}', '\u{03A9}', '\u{00E6}', '\u{00F8}',
        '\u{00BF}', '\u{00A1}', '\u{00AC}', '\u{221A}', '\u{0192}', '\u{2248}', '\u{2206}', '\u{00AB}',
        '\u{00BB}', '\u{2026}', '\u{00A0}', '\u{00C0}', '\u{00C3}', '\u{00D5}', '\u{0152}', '\u{0153}',
        '\u{2013}', '\u{2014}', '\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}', '\u{00F7}', '\u{25CA}',
        '\u{00FF}', '\u{0178}', '\u{2044}', '\u{20AC}', '\u{2039}', '\u{203A}', '\u{FB01}', '\u{FB02}',
        '\u{2021}', '\u{00B7}', '\u{201A}', '\u{201E}', '\u{2030}', '\u{00C2}', '\u{00CA}', '\u{00C1}',
        '\u{00CB}', '\u{00C8}', '\u{00CD}', '\u{00CE}', '\u{00CF}', '\u{00CC}', '\u{00D3}', '\u{00D4}',
        '\u{F8FF}', '\u{00D2}', '\u{00DA}', '\u{00DB}', '\u{00D9}', '\u{0131}', '\u{02C6}', '\u{02DC}',
        '\u{00AF}', '\u{02D8}', '\u{02D9}', '\u{02DA}', '\u{00B8}', '\u{02DD}', '\u{02DB}', '\u{02C7}',
    ];
    if b < 0x80 {
        if b == b'\t' { ' ' } else { char::from(b) }
    } else {
        MAC_ROMAN_HIGH[(b - 0x80) as usize]
    }
}

fn decode_mac_roman_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        out.push(decode_mac_roman_byte(b));
    }
    out
}

fn decode_standard_encoding_byte(b: u8) -> char {
    match b {
        0xA1 => '\u{00A1}', // exclamdown
        0xA2 => '\u{00A2}', // cent
        0xA3 => '\u{00A3}', // sterling
        0xA4 => '\u{2044}', // fraction
        0xA5 => '\u{00A5}', // yen
        0xA6 => '\u{0192}', // florin
        0xA7 => '\u{00A7}', // section
        0xA8 => '\u{00A4}', // currency
        0xA9 => '\u{0027}', // quotesingle
        0xAA => '\u{201C}', // quotedblleft
        0xAB => '\u{00AB}', // guillemotleft
        0xAC => '\u{2039}', // guilsinglleft
        0xAD => '\u{203A}', // guilsinglright
        0xAE => '\u{FB01}', // fi
        0xAF => '\u{FB02}', // fl
        0xB1 => '\u{2013}', // endash
        0xB2 => '\u{2020}', // dagger
        0xB3 => '\u{2021}', // daggerdbl
        0xB4 => '\u{00B7}', // periodcentered
        0xB6 => '\u{00B6}', // paragraph
        0xB7 => '\u{2022}', // bullet
        0xB8 => '\u{201A}', // quotesinglbase
        0xB9 => '\u{201E}', // quotedblbase
        0xBA => '\u{201D}', // quotedblright
        0xBB => '\u{00BB}', // guillemotright
        0xBC => '\u{2026}', // ellipsis
        0xBD => '\u{2030}', // perthousand
        0xBF => '\u{00BF}', // questiondown
        0xC1 => '\u{0060}', // grave
        0xC2 => '\u{00B4}', // acute
        0xC3 => '\u{02C6}', // circumflex
        0xC4 => '\u{02DC}', // tilde
        0xC5 => '\u{00AF}', // macron
        0xC6 => '\u{02D8}', // breve
        0xC7 => '\u{02D9}', // dotaccent
        0xC8 => '\u{00A8}', // dieresis
        0xCA => '\u{02DA}', // ring
        0xCB => '\u{00B8}', // cedilla
        0xCD => '\u{02DD}', // hungarumlaut
        0xCE => '\u{02DB}', // ogonek
        0xCF => '\u{02C7}', // caron
        0xD0 => '\u{2014}', // emdash
        0xE1 => '\u{00C6}', // AE
        0xE3 => '\u{00AA}', // ordfeminine
        0xE8 => '\u{0141}', // Lslash
        0xE9 => '\u{00D8}', // Oslash
        0xEA => '\u{0152}', // OE
        0xEB => '\u{00BA}', // ordmasculine
        0xF1 => '\u{00E6}', // ae
        0xF5 => '\u{0131}', // dotlessi
        0xF8 => '\u{0142}', // lslash
        0xF9 => '\u{00F8}', // oslash
        0xFA => '\u{0153}', // oe
        0xFB => '\u{00DF}', // germandbls
        other => char::from(other),
    }
}

/// Resolve an Adobe Glyph List (AGL) / PDF `/Encoding /Differences` glyph name to Unicode text.
/// Supports standard Latin/WinAnsi/MacRoman/Standard/Preeti high-byte glyph names, `uniXXXX...`
/// multi-scalar sequences, `uXXXX[XX]`, and `.suffix` variants.
fn adobe_glyph_name_to_str(name: &str) -> Option<String> {
    if name.is_empty() || name == ".notdef" {
        return None;
    }
    if let Some(s) = lookup_agl_exact(name) {
        return Some(s.to_string());
    }
    // Strip optional glyph variant suffix (e.g. `section.alt`, `space.001`)
    let base = name.split('.').next().unwrap_or(name);
    if base != name
        && let Some(s) = lookup_agl_exact(base)
    {
        return Some(s.to_string());
    }
    // Adobe `uniXXXX` or multi-scalar `uniXXXXYYYY...`
    if let Some(hex) = base.strip_prefix("uni")
        && !hex.is_empty()
        && hex.len().is_multiple_of(4)
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return decode_utf16be_hex(hex);
    }
    // Adobe `uXXXX` / `uXXXXX` / `uXXXXXX`
    if let Some(hex) = base.strip_prefix('u')
        && (4..=6).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(cp) = u32::from_str_radix(hex, 16)
        && let Some(ch) = char::from_u32(cp)
    {
        return Some(ch.to_string());
    }
    None
}

fn lookup_agl_exact(name: &str) -> Option<&'static str> {
    // Single ASCII letter
    if name.len() == 1 {
        let b = name.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return Some(match b {
                b'A' => "A", b'B' => "B", b'C' => "C", b'D' => "D", b'E' => "E",
                b'F' => "F", b'G' => "G", b'H' => "H", b'I' => "I", b'J' => "J",
                b'K' => "K", b'L' => "L", b'M' => "M", b'N' => "N", b'O' => "O",
                b'P' => "P", b'Q' => "Q", b'R' => "R", b'S' => "S", b'T' => "T",
                b'U' => "U", b'V' => "V", b'W' => "W", b'X' => "X", b'Y' => "Y",
                b'Z' => "Z",
                b'a' => "a", b'b' => "b", b'c' => "c", b'd' => "d", b'e' => "e",
                b'f' => "f", b'g' => "g", b'h' => "h", b'i' => "i", b'j' => "j",
                b'k' => "k", b'l' => "l", b'm' => "m", b'n' => "n", b'o' => "o",
                b'p' => "p", b'q' => "q", b'r' => "r", b's' => "s", b't' => "t",
                b'u' => "u", b'v' => "v", b'w' => "w", b'x' => "x", b'y' => "y",
                b'z' => "z",
                _ => return None,
            });
        }
    }
    Some(match name {
        // ASCII punctuation & digits
        "space" | "nbspace" | "nonbreakingspace" => " ",
        "exclam" => "!",
        "quotedbl" => "\"",
        "numbersign" => "#",
        "dollar" => "$",
        "percent" => "%",
        "ampersand" => "&",
        "quotesingle" => "'",
        "parenleft" => "(",
        "parenright" => ")",
        "asterisk" => "*",
        "plus" => "+",
        "comma" => ",",
        "hyphen" | "sfthyphen" | "softhyphen" => "-",
        "period" => ".",
        "slash" => "/",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "colon" => ":",
        "semicolon" => ";",
        "less" => "<",
        "equal" => "=",
        "greater" => ">",
        "question" => "?",
        "at" => "@",
        "bracketleft" => "[",
        "backslash" => "\\",
        "bracketright" => "]",
        "asciicircum" => "^",
        "underscore" => "_",
        "grave" => "`",
        "braceleft" => "{",
        "bar" => "|",
        "braceright" => "}",
        "asciitilde" => "~",

        // WinAnsi / CP1252 / MacRoman / StandardEncoding / Preeti high-byte glyph names
        "Euro" => "\u{20AC}",
        "quotesinglbase" => "\u{201A}",
        "florin" => "\u{0192}",
        "quotedblbase" => "\u{201E}",
        "ellipsis" => "\u{2026}",
        "dagger" => "\u{2020}",
        "daggerdbl" => "\u{2021}",
        "circumflex" => "\u{02C6}",
        "perthousand" => "\u{2030}",
        "Scaron" => "\u{0160}",
        "guilsinglleft" => "\u{2039}",
        "OE" => "\u{0152}",
        "Zcaron" => "\u{017D}",
        "quoteleft" => "\u{2018}",
        "quoteright" => "\u{2019}",
        "quotedblleft" => "\u{201C}",
        "quotedblright" => "\u{201D}",
        "bullet" => "\u{2022}",
        "endash" => "\u{2013}",
        "emdash" => "\u{2014}",
        "tilde" => "\u{02DC}",
        "trademark" => "\u{2122}",
        "scaron" => "\u{0161}",
        "guilsinglright" => "\u{203A}",
        "oe" => "\u{0153}",
        "zcaron" => "\u{017E}",
        "Ydieresis" => "\u{0178}",
        "exclamdown" => "\u{00A1}",
        "cent" => "\u{00A2}",
        "sterling" => "\u{00A3}",
        "currency" => "\u{00A4}",
        "yen" => "\u{00A5}",
        "brokenbar" => "\u{00A6}",
        "section" => "\u{00A7}",
        "dieresis" => "\u{00A8}",
        "copyright" => "\u{00A9}",
        "ordfeminine" => "\u{00AA}",
        "guillemotleft" => "\u{00AB}",
        "logicalnot" => "\u{00AC}",
        "registered" => "\u{00AE}",
        "macron" => "\u{00AF}",
        "degree" => "\u{00B0}",
        "plusminus" => "\u{00B1}",
        "twosuperior" => "\u{00B2}",
        "threesuperior" => "\u{00B3}",
        "acute" => "\u{00B4}",
        "mu" | "mu1" => "\u{00B5}",
        "paragraph" => "\u{00B6}",
        "periodcentered" | "middot" => "\u{00B7}",
        "cedilla" => "\u{00B8}",
        "onesuperior" => "\u{00B9}",
        "ordmasculine" => "\u{00BA}",
        "guillemotright" => "\u{00BB}",
        "onequarter" => "\u{00BC}",
        "onehalf" => "\u{00BD}",
        "threequarters" => "\u{00BE}",
        "questiondown" => "\u{00BF}",
        "Agrave" => "\u{00C0}",
        "Aacute" => "\u{00C1}",
        "Acircumflex" => "\u{00C2}",
        "Atilde" => "\u{00C3}",
        "Adieresis" => "\u{00C4}",
        "Aring" => "\u{00C5}",
        "AE" => "\u{00C6}",
        "Ccedilla" => "\u{00C7}",
        "Egrave" => "\u{00C8}",
        "Eacute" => "\u{00C9}",
        "Ecircumflex" => "\u{00CA}",
        "Edieresis" => "\u{00CB}",
        "Igrave" => "\u{00CC}",
        "Iacute" => "\u{00CD}",
        "Icircumflex" => "\u{00CE}",
        "Idieresis" => "\u{00CF}",
        "Eth" => "\u{00D0}",
        "Ntilde" => "\u{00D1}",
        "Ograve" => "\u{00D2}",
        "Oacute" => "\u{00D3}",
        "Ocircumflex" => "\u{00D4}",
        "Otilde" => "\u{00D5}",
        "Odieresis" => "\u{00D6}",
        "multiply" => "\u{00D7}",
        "Oslash" => "\u{00D8}",
        "Ugrave" => "\u{00D9}",
        "Uacute" => "\u{00DA}",
        "Ucircumflex" => "\u{00DB}",
        "Udieresis" => "\u{00DC}",
        "Yacute" => "\u{00DD}",
        "Thorn" => "\u{00DE}",
        "germandbls" => "\u{00DF}",
        "agrave" => "\u{00E0}",
        "aacute" => "\u{00E1}",
        "acircumflex" => "\u{00E2}",
        "atilde" => "\u{00E3}",
        "adieresis" => "\u{00E4}",
        "aring" => "\u{00E5}",
        "ae" => "\u{00E6}",
        "ccedilla" => "\u{00E7}",
        "egrave" => "\u{00E8}",
        "eacute" => "\u{00E9}",
        "ecircumflex" => "\u{00EA}",
        "edieresis" => "\u{00EB}",
        "igrave" => "\u{00EC}",
        "iacute" => "\u{00ED}",
        "icircumflex" => "\u{00EE}",
        "idieresis" => "\u{00EF}",
        "eth" => "\u{00F0}",
        "ntilde" => "\u{00F1}",
        "ograve" => "\u{00F2}",
        "oacute" => "\u{00F3}",
        "ocircumflex" => "\u{00F4}",
        "otilde" => "\u{00F5}",
        "odieresis" => "\u{00F6}",
        "divide" => "\u{00F7}",
        "oslash" => "\u{00F8}",
        "ugrave" => "\u{00F9}",
        "uacute" => "\u{00FA}",
        "ucircumflex" => "\u{00FB}",
        "udieresis" => "\u{00FC}",
        "yacute" => "\u{00FD}",
        "thorn" => "\u{00FE}",
        "ydieresis" => "\u{00FF}",

        // Extra MacRoman / Standard / Math / Ligature AGL names
        "dotlessi" => "\u{0131}",
        "Lslash" => "\u{0141}",
        "lslash" => "\u{0142}",
        "breve" => "\u{02D8}",
        "dotaccent" => "\u{02D9}",
        "ring" => "\u{02DA}",
        "ogonek" => "\u{02DB}",
        "hungarumlaut" => "\u{02DD}",
        "caron" => "\u{02C7}",
        "minus" => "\u{2212}",
        "fraction" => "\u{2044}",
        "fi" => "fi",
        "fl" => "fl",
        "ff" => "ff",
        "ffi" => "ffi",
        "ffl" => "ffl",
        "Delta" => "\u{2206}",
        "Omega" => "\u{2126}",
        "pi" => "\u{03C0}",
        "partialdiff" => "\u{2202}",
        "product" => "\u{220F}",
        "summation" => "\u{2211}",
        "radical" => "\u{221A}",
        "infinity" => "\u{221E}",
        "integral" => "\u{222B}",
        "approxequal" => "\u{2248}",
        "notequal" => "\u{2260}",
        "lessequal" => "\u{2264}",
        "greaterequal" => "\u{2265}",
        "lozenge" => "\u{25CA}",
        "apple" => "\u{F8FF}",
        _ => return None,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum CmapToken {
    Hex(String),
    LBracket,
    RBracket,
    Word(String),
}

fn tokenize_cmap_stream(bytes: &[u8]) -> Vec<CmapToken> {
    let mut tokens = Vec::new();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // PostScript `%` comment to end of line
        if b == b'%' {
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        // Literal string `(...)` with nested parens and backslash escapes
        if b == b'(' {
            i += 1;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'(' => {
                        depth += 1;
                        i += 1;
                    }
                    b')' => {
                        depth -= 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            continue;
        }
        // Dictionary delimiters `<<` and `>>`
        if b == b'<' {
            if bytes.get(i + 1) == Some(&b'<') {
                i += 2;
                continue;
            }
            i += 1;
            let mut hex = String::new();
            while i < len && bytes[i] != b'>' {
                let c = bytes[i];
                if c.is_ascii_hexdigit() {
                    hex.push(char::from(c));
                }
                i += 1;
            }
            if i < len && bytes[i] == b'>' {
                i += 1;
            }
            if !hex.is_empty() {
                tokens.push(CmapToken::Hex(hex));
            }
            continue;
        }
        if b == b'>' {
            if bytes.get(i + 1) == Some(&b'>') {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if b == b'[' {
            tokens.push(CmapToken::LBracket);
            i += 1;
            continue;
        }
        if b == b']' {
            tokens.push(CmapToken::RBracket);
            i += 1;
            continue;
        }
        // Word / keyword / name
        let start = i;
        if b == b'/' {
            i += 1;
        }
        while i < len {
            let c = bytes[i];
            if c.is_ascii_whitespace()
                || matches!(c, b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'%' | b'/')
            {
                break;
            }
            i += 1;
        }
        if i > start {
            tokens.push(CmapToken::Word(
                String::from_utf8_lossy(&bytes[start..i]).to_string(),
            ));
        } else {
            i += 1;
        }
    }

    tokens
}

fn is_cmap_section_boundary(word: &str) -> bool {
    matches!(
        word,
        "beginbfchar"
            | "endbfchar"
            | "beginbfrange"
            | "endbfrange"
            | "beginnotdefchar"
            | "endnotdefchar"
            | "beginnotdefrange"
            | "endnotdefrange"
            | "begincodespacerange"
            | "endcodespacerange"
            | "endcmap"
    )
}

/// Token-stream parser for PDF `/ToUnicode` CMap `beginbfchar` and `beginbfrange` sections.
/// Supports multi-line `beginbfrange` `[ ... ]` destination arrays, multi-scalar UTF-16BE
/// ligatures (e.g. `<092A094D0930>` = `प्र`), and UTF-16BE surrogate pairs.
fn parse_to_unicode_cmap(bytes: &[u8]) -> HashMap<u16, String> {
    let tokens = tokenize_cmap_stream(bytes);
    let mut map = HashMap::new();
    let mut i = 0usize;

    while i < tokens.len() {
        match &tokens[i] {
            CmapToken::Word(w) if w == "beginbfchar" => {
                i += 1;
                while i < tokens.len() {
                    if let CmapToken::Word(w) = &tokens[i] {
                        if w == "endbfchar" {
                            i += 1;
                            break;
                        }
                        if is_cmap_section_boundary(w) {
                            break;
                        }
                    }
                    if let (Some(CmapToken::Hex(src)), Some(CmapToken::Hex(dst))) =
                        (tokens.get(i), tokens.get(i + 1))
                    {
                        if let (Ok(code), Some(uni)) =
                            (u16::from_str_radix(src, 16), decode_utf16be_hex(dst))
                        {
                            map.insert(code, uni);
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            CmapToken::Word(w) if w == "beginbfrange" => {
                i += 1;
                while i < tokens.len() {
                    if let CmapToken::Word(w) = &tokens[i] {
                        if w == "endbfrange" {
                            i += 1;
                            break;
                        }
                        if is_cmap_section_boundary(w) {
                            break;
                        }
                    }
                    let (Some(CmapToken::Hex(start_hex)), Some(CmapToken::Hex(end_hex))) =
                        (tokens.get(i), tokens.get(i + 1))
                    else {
                        i += 1;
                        continue;
                    };
                    let (Ok(start), Ok(end)) = (
                        u16::from_str_radix(start_hex, 16),
                        u16::from_str_radix(end_hex, 16),
                    ) else {
                        i += 2;
                        continue;
                    };
                    i += 2;
                    match tokens.get(i) {
                        Some(CmapToken::LBracket) => {
                            i += 1;
                            let mut offset = 0u16;
                            while i < tokens.len() {
                                match &tokens[i] {
                                    CmapToken::RBracket => {
                                        i += 1;
                                        break;
                                    }
                                    CmapToken::Word(w) if is_cmap_section_boundary(w) => {
                                        break;
                                    }
                                    CmapToken::Hex(dst) => {
                                        if let Some(code) = start.checked_add(offset)
                                            && code <= end
                                            && let Some(uni) = decode_utf16be_hex(dst)
                                        {
                                            map.insert(code, uni);
                                        }
                                        offset = offset.saturating_add(1);
                                        i += 1;
                                    }
                                    _ => {
                                        i += 1;
                                    }
                                }
                            }
                        }
                        Some(CmapToken::Hex(dst_hex)) => {
                            if start <= end
                                && let Some(base_units) = hex_to_utf16be_units(dst_hex)
                                && let Some(&last_base) = base_units.last()
                            {
                                let last_idx = base_units.len() - 1;
                                let mut units = base_units;
                                for code in start..=end {
                                    let delta = code - start;
                                    if let Some(val) = last_base.checked_add(delta) {
                                        units[last_idx] = val;
                                        map.insert(code, String::from_utf16_lossy(&units));
                                    }
                                }
                            }
                            i += 1;
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    map
}

fn hex_to_utf16be_units(hex_str: &str) -> Option<Vec<u16>> {
    if hex_str.is_empty() || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if hex_str.len().is_multiple_of(4) {
        let mut units = Vec::with_capacity(hex_str.len() / 4);
        for i in (0..hex_str.len()).step_by(4) {
            units.push(u16::from_str_radix(&hex_str[i..i + 4], 16).ok()?);
        }
        return Some(units);
    }
    if hex_str.len() <= 4 {
        return Some(vec![u16::from_str_radix(hex_str, 16).ok()?]);
    }
    // Odd/6-hex-digit scalar fallback
    let cp = u32::from_str_radix(hex_str, 16).ok()?;
    let ch = char::from_u32(cp)?;
    let mut buf = [0u16; 2];
    Some(ch.encode_utf16(&mut buf).to_vec())
}

fn decode_utf16be_hex(hex_str: &str) -> Option<String> {
    let units = hex_to_utf16be_units(hex_str)?;
    Some(String::from_utf16_lossy(&units))
}

fn decode_winansi_byte(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}', // „
        0x85 => '\u{2026}', // …
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}', // ˆ
        0x89 => '\u{2030}', // ‰
        0x8A => '\u{0160}',
        0x8B => '\u{2039}', // ‹
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}', // ‘
        0x92 => '\u{2019}', // ’
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}', // •
        0x96 => '\u{2013}', // –
        0x97 => '\u{2014}', // —
        0x98 => '\u{02DC}', // ˜
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}', // ›
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        other => char::from(other),
    }
}

/// Decode PDF literal/hex string bytes preserving WinAnsi/CP1252 characters used by
/// legacy Nepali fonts (`Preeti` uses CP1252 high bytes like `0x84` „, `0x85` …, `0x95` •,
/// `0xAA` ª, `0xAB` «, `0xB4` ´, `0xBF` ¿, `0xE5` å, `0xF7` ÷).
fn decode_pdf_string_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        // ISO 32000-2 §7.9.2.2: PDF 2.0 UTF-8 text string BOM
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }

    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        out.push(decode_winansi_byte(b));
    }
    out
}

fn deref_obj<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Object> {
    match obj {
        Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

fn obj_as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(f) => Some(*f),
        _ => None,
    }
}

fn obj_as_u16(obj: &Object) -> Option<u16> {
    match obj {
        Object::Integer(i) => u16::try_from(*i).ok(),
        _ => None,
    }
}

fn parse_matrix(ops: &[Object]) -> Option<[f32; 6]> {
    Some([
        obj_as_f32(&ops[0])?,
        obj_as_f32(&ops[1])?,
        obj_as_f32(&ops[2])?,
        obj_as_f32(&ops[3])?,
        obj_as_f32(&ops[4])?,
        obj_as_f32(&ops[5])?,
    ])
}

fn mul_matrix(a: [f32; 6], b: [f32; 6]) -> [f32; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::content::Operation;
    use lopdf::{Stream, dictionary};

    fn make_simple_pdf(ops: Vec<Operation>, extra_xobjects: Vec<(&[u8], Stream)>) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });

        let mut xobj_dict = Dictionary::new();
        let mut xobj_ids = Vec::new();
        for (name, stream) in extra_xobjects {
            let id = doc.add_object(stream);
            xobj_dict.set(name, id);
            xobj_ids.push(id);
        }

        let content_bytes = Content { operations: ops }.encode().unwrap();
        let content_id = doc.add_object(Stream::new(dictionary! {}, content_bytes));
        let resources = dictionary! {
            "Font" => dictionary! { "F1" => font_id },
            "XObject" => xobj_dict,
        };
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources,
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn issue39_unbalanced_bdc_does_not_swallow_subsequent_text() {
        let ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Integer(12)]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()]),
            Operation::new(
                "BDC",
                vec![
                    Object::Name(b"Span".to_vec()),
                    Object::Dictionary(dictionary! {
                        "ActualText" => Object::string_literal("First"),
                    }),
                ],
            ),
            Operation::new("Tj", vec![Object::string_literal("First")]),
            // Intentionally omit EMC before next line & next BT..ET block!
            Operation::new("Td", vec![0.into(), (-20).into()]),
            Operation::new("Tj", vec![Object::string_literal("Second")]),
            Operation::new("ET", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Integer(12)]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 660.into()]),
            Operation::new("Tj", vec![Object::string_literal("Third")]),
            Operation::new("ET", vec![]),
        ];
        let pdf_bytes = make_simple_pdf(ops, vec![]);
        let extracted = extract_document_from_bytes(&pdf_bytes, None).unwrap();
        let joined: String = extracted.pages[0]
            .blocks
            .iter()
            .map(|b| b.transcoded_text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("First"), "missing First in {joined:?}");
        assert!(joined.contains("Second"), "unbalanced BDC swallowed Second: {joined:?}");
        assert!(joined.contains("Third"), "unbalanced BDC swallowed Third: {joined:?}");
    }

    #[test]
    fn issue39_cyclic_do_xobject_stops_at_cycle_and_preserves_outer_actual_text() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });

        let x1_id = doc.new_object_id();
        let x1_ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Integer(12)]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 700.into()]),
            Operation::new("Tj", vec![Object::string_literal("LOOP")]),
            Operation::new("ET", vec![]),
            Operation::new("Do", vec![Object::Name(b"X1".to_vec())]),
        ];
        doc.objects.insert(
            x1_id,
            Object::Stream(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! {
                        "Font" => dictionary! { "F1" => font_id },
                        "XObject" => dictionary! { "X1" => x1_id },
                    },
                },
                Content { operations: x1_ops }.encode().unwrap(),
            )),
        );

        let x2_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font_id },
                },
            },
            Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Integer(12)]),
                    Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 640.into()]),
                    Operation::new("Tj", vec![Object::string_literal("raw")]),
                    Operation::new("ET", vec![]),
                ],
            }
            .encode()
            .unwrap(),
        ));

        let page_ops = vec![
            Operation::new("Do", vec![Object::Name(b"X1".to_vec())]),
            Operation::new(
                "BDC",
                vec![
                    Object::Name(b"Span".to_vec()),
                    Object::Dictionary(dictionary! {
                        "ActualText" => Object::string_literal("OUTER"),
                    }),
                ],
            ),
            Operation::new("Do", vec![Object::Name(b"X2".to_vec())]),
            Operation::new("EMC", vec![]),
        ];
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: page_ops }.encode().unwrap(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => dictionary! {
                    "X1" => x1_id,
                    "X2" => x2_id,
                },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut pdf_bytes = Vec::new();
        doc.save_to(&mut pdf_bytes).unwrap();

        let extracted = extract_document_from_bytes(&pdf_bytes, None).unwrap();
        let joined: String = extracted.pages[0]
            .blocks
            .iter()
            .map(|b| b.transcoded_text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(joined.matches("LOOP").count(), 1, "cyclic /Do duplicated LOOP: {joined:?}");
        assert_eq!(joined.matches("OUTER").count(), 1, "outer /ActualText lost or duplicated: {joined:?}");
        assert!(!joined.contains("raw"), "outer /ActualText should suppress raw child glyph text: {joined:?}");
    }

    #[test]
    fn issue39_cmap_missing_endbfchar_does_not_swallow_beginbfrange() {
        let cmap = br#"
/CIDInit /ProcSet findresource begin
1 begincodespacerange
<0001> <00FF>
endcodespacerange
1 beginbfchar
<0001> <0041>
1 beginbfrange
<0002> <0004> <0042>
endbfrange
endcmap
"#;
        let map = parse_to_unicode_cmap(cmap);
        assert_eq!(map.get(&0x0001).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0x0002).map(String::as_str), Some("B"));
        assert_eq!(map.get(&0x0003).map(String::as_str), Some("C"));
        assert_eq!(map.get(&0x0004).map(String::as_str), Some("D"));
    }

    #[test]
    fn decode_pdf_string_bytes_supports_utf8_utf16be_and_utf16le_boms() {
        // ISO 32000-2 §7.9.2.2 UTF-8 BOM
        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend_from_slice("नेपाल".as_bytes());
        assert_eq!(decode_pdf_string_bytes(&utf8), "नेपाल");

        // UTF-16BE BOM
        let mut utf16be = vec![0xFE, 0xFF];
        for cu in "नेपाल".encode_utf16() {
            utf16be.extend_from_slice(&cu.to_be_bytes());
        }
        assert_eq!(decode_pdf_string_bytes(&utf16be), "नेपाल");

        // UTF-16LE BOM
        let mut utf16le = vec![0xFF, 0xFE];
        for cu in "नेपाल".encode_utf16() {
            utf16le.extend_from_slice(&cu.to_le_bytes());
        }
        assert_eq!(decode_pdf_string_bytes(&utf16le), "नेपाल");
    }

    #[test]
    fn text_rendering_modes_handle_faux_bold_6tr_and_hybrid_3tr_overlay() {
        assert!(is_faux_bold_tr(2));
        assert!(is_faux_bold_tr(6));
        assert!(!is_faux_bold_tr(0));
        assert!(is_invisible_tr(3));
        assert!(is_invisible_tr(7));
        assert!(!is_invisible_tr(0));

        // Helper to build a minimal single-page PDF with Helvetica and arbitrary content stream.
        let build_pdf = |content: &[u8]| -> Vec<u8> {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let resources_id = doc.add_object(dictionary! {
                "Font" => dictionary! { "F1" => font_id },
            });
            let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => resources_id,
                "Contents" => content_id,
            });
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![page_id.into()],
                    "Count" => 1,
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            let mut out = Vec::new();
            doc.save_to(&mut out).expect("save synthetic PDF");
            out
        };

        // 1. Pure scanned+OCR style page (only `3 Tr`): MUST keep text intact.
        let ocr_only = build_pdf(b"BT /F1 12 Tf 3 Tr 72 700 Td (OCR_ONLY) Tj ET");
        let ext_ocr = extract_document_from_bytes(&ocr_only, None).expect("extract 3 Tr PDF");
        assert_eq!(ext_ocr.pages[0].blocks.len(), 1);
        assert_eq!(ext_ocr.pages[0].blocks[0].transcoded_text, "OCR_ONLY");

        // 2. Hybrid vector + overlapping `3 Tr` OCR layer: MUST drop duplicate invisible overlay
        //    and NOT falsely flag `is_faux_bold`.
        let hybrid = build_pdf(
            b"BT /F1 12 Tf 0 Tr 72 700 Td (VISIBLE) Tj ET\n\
              BT /F1 12 Tf 3 Tr 72 700 Td (VISIBLE_OCR) Tj ET",
        );
        let ext_hybrid = extract_document_from_bytes(&hybrid, None).expect("extract hybrid PDF");
        assert_eq!(ext_hybrid.pages[0].blocks.len(), 1);
        assert_eq!(ext_hybrid.pages[0].blocks[0].transcoded_text, "VISIBLE");

        // 3. `6 Tr` (fill+stroke+clip) counts as faux-bold.
        let bold6 = build_pdf(b"BT /F1 12 Tf 6 Tr 72 700 Td (BOLD6) Tj ET");
        let ext_bold6 = extract_document_from_bytes(&bold6, None).expect("extract 6 Tr PDF");
        assert_eq!(ext_bold6.pages[0].blocks.len(), 1);
        assert!(ext_bold6.pages[0].blocks[0].style.bold);
    }

    #[test]
    fn tj_halant_split_protects_narrow_devanagari_kerning() {
        // Devanagari-to-Devanagari narrow GPOS kerning (`-240`) after halant must stay joined
        assert!(blocks_tj_split("विष्", "णु", -240.0, None));
        // Real Devanagari word gap (`-350`) after visible halant must still split
        assert!(!blocks_tj_split("संसद्", "नेपाल", -350.0, None));
        // Devanagari-to-ASCII transition (`-220`) after visible halant still splits
        assert!(!blocks_tj_split("संसद्", "Secretariat", -220.0, None));
    }

    #[test]
    fn reading_order_block_indices_reorders_two_column_prose_only() {
        let mk = |order: usize, x0: f32, y0: f32, x1: f32, y1: f32, text: &str| ExtractedBlock {
            block_order: order,
            bbox: BBox::clamped(x0, y0, x1, y1),
            raw_text: text.to_string(),
            font_name: "Kalimati".to_string(),
            font_fingerprint: String::new(),
            resolved_font: LegacyFont::Unicode,
            resolution_tier: FontResolutionTier::AlreadyUnicode,
            transcoded_text: text.to_string(),
            confidence: ConfidenceReport::perfect(),
            style: BlockStyle::default(),
        };

        // Full-width header + 2 prose rows x 2 columns + full-width footer
        let prose = vec![
            mk(0, 0.1, 0.05, 0.9, 0.08, "शीर्षक नेपाल राजपत्र"),
            mk(1, 0.08, 0.15, 0.46, 0.18, "दफा एक पहिलो पंक्ति बायाँ"),
            mk(2, 0.54, 0.15, 0.92, 0.18, "दफा दुई पहिलो पंक्ति दायाँ"),
            mk(3, 0.08, 0.20, 0.46, 0.23, "दफा एक दोस्रो पंक्ति बायाँ"),
            mk(4, 0.54, 0.20, 0.92, 0.23, "दफा दुई दोस्रो पंक्ति दायाँ"),
            mk(5, 0.1, 0.90, 0.9, 0.93, "पृष्ठ १ समाप्त"),
        ];
        assert_eq!(reading_order_block_indices(&prose), vec![0, 1, 3, 2, 4, 5]);

        // Short 2-column key-value table stays row-major (`L1, R1, L2, R2`)
        let table = vec![
            mk(0, 0.08, 0.15, 0.40, 0.18, "कुल आय"),
            mk(1, 0.60, 0.15, 0.80, 0.18, "१०००"),
            mk(2, 0.08, 0.20, 0.40, 0.23, "कुल खर्च"),
            mk(3, 0.60, 0.20, 0.80, 0.23, "८००"),
        ];
        assert_eq!(reading_order_block_indices(&table), vec![0, 1, 2, 3]);
    }
}
