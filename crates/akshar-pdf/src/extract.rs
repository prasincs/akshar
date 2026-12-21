use crate::kalimati_cmap::{Type0CmapRepair, finalize_decoded_cid_text};
use akshar_transcode::{
    compute_font_fingerprint, contains_devanagari, lint_unicode_confidence, strip_subset_prefix,
    transcode_span,
};
use akshar_types::{
    BBox, BlockStyle, BsDateMention, CmapHealth, ConfidenceReport, FontAuditEntry,
    FontResolutionTier, LegacyFont, extract_bs_dates,
};
use anyhow::{Context, Result};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};
use pdf_extract::{MediaBox, OutputDev, OutputError, Transform};
use std::collections::HashMap;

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

#[derive(Debug, Clone)]
struct PdfFontMeta {
    raw_base_font: String,
    fingerprint: String,
    is_type0_cid: bool,
    is_mac_roman: bool,
    has_to_unicode: bool,
    to_unicode_map: HashMap<u16, String>,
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
                // Guard against malformed/zeroed `/Widths` arrays on legacy Nepali PDFs.
                if b != b' ' && w <= 0.0 {
                    return None;
                }
                let tw = if b == b' ' { word_spacing } else { 0.0 };
                total += (w / 1000.0 * font_size + char_spacing + tw) * horiz_scale;
            }
            Some(total)
        }
    }

    /// Negative `TJ` kerning adjustment threshold (in 1/1000 text-space units) below which
    /// a horizontal gap denotes a word space.
    fn tj_space_threshold(&self) -> f32 {
        match self.space_width_1000 {
            Some(sw) if sw > 0.0 => -(sw * 0.60).clamp(140.0, 220.0),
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
}

#[derive(Debug, Clone)]
struct ActualTextEntry {
    text: String,
    emitted: bool,
    span_idx: Option<usize>,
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

    for (&page_num_u32, &page_id) in &page_map {
        let page_number = page_num_u32 as usize;
        let (llx, lly, width_pt, height_pt) = page_media_box(&doc, page_id);
        let font_table = collect_page_fonts(&doc, page_id);

        // Extract exact per-font spans from lopdf content streams
        let mut cmap_stats: HashMap<(String, String), (usize, usize)> = HashMap::new();
        let lopdf_entries = extract_lopdf_page_spans(
            &doc,
            page_id,
            page_number,
            llx,
            lly,
            width_pt,
            height_pt,
            &font_table,
            &mut cmap_stats,
        );

        // Decide whether to use lopdf spans directly or merge with pdf-extract collector spans
        // (for Type0/CIDFont PDFs like krilla-exported Unicode Devanagari PDFs).
        let any_cid_to_unicode = font_table
            .values()
            .any(|f| f.is_type0_cid && f.has_to_unicode);
        let any_cid_repaired = cmap_stats.values().any(|&(rec, _)| rec > 0);
        let any_cid_unresolved = cmap_stats.values().any(|&(_, unres)| unres > 0);
        let lopdf_has_unicode = lopdf_entries
            .iter()
            .any(|(s, _)| contains_devanagari(&s.raw_text));
        let needs_collector = !lopdf_has_unicode
            && !any_cid_repaired
            && !any_cid_unresolved
            && (any_cid_to_unicode || lopdf_entries.is_empty());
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

        let span_entries: Vec<(RawSpan, SpanGapHint)> =
            if lopdf_has_unicode || any_cid_repaired || any_cid_unresolved {
                lopdf_entries
        } else if any_cid_to_unicode
            && collector_spans.is_some_and(|cs| {
                cs.iter().any(|s| contains_devanagari(&s.text) || !s.text.trim().is_empty())
            })
        {
            // Pair pdf-extract's decoded Unicode spans with the page's primary font metadata
            let primary_font = font_table
                .values()
                .find(|f| f.is_type0_cid)
                .or_else(|| font_table.values().next());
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
                            bbox: cs.bbox,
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
            let primary_font = font_table.values().next();
            let (fname, ffp) = primary_font
                .map(|f| (f.raw_base_font.clone(), f.fingerprint.clone()))
                .unwrap_or_else(|| ("Unknown".to_string(), String::new()));
            cs.iter()
                .map(|s| {
                    (
                        RawSpan {
                            page_number,
                            bbox: s.bbox,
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

        let raw_spans: Vec<RawSpan> = span_entries.iter().map(|(s, _)| s.clone()).collect();

        let extraction_mode = if raw_spans.is_empty() {
            "scanned_image".to_string()
        } else if any_cid_repaired || any_cid_unresolved {
            "unicode_cmap_repaired".to_string()
        } else if any_cid_to_unicode {
            "unicode_cmap".to_string()
        } else {
            "native_spans".to_string()
        };

        // Map (raw_base_font, fingerprint) -> CmapHealth for font_audit telemetry
        let font_repair_meta: HashMap<(String, String), &Type0CmapRepair> = font_table
            .values()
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
            let (unicode, res, _) = transcode_span(
                &span.raw_text,
                &span.raw_font_name,
                if span.font_fingerprint.is_empty() {
                    None
                } else {
                    Some(span.font_fingerprint.as_str())
                },
                extra_fingerprints,
            );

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

            transcoded_spans.push((span.clone(), unicode, res.font, res.tier, *hint));
        }

        let blocks = group_spans_into_blocks(&transcoded_spans, width_pt, height_pt);
        for b in &blocks {
            all_unicode.push_str(&b.transcoded_text);
            all_unicode.push('\n');
        }

        let mut font_audit: Vec<FontAuditEntry> = audit_map.into_values().collect();
        font_audit.sort_by_key(|a| std::cmp::Reverse(a.span_count));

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

    // Strict total-order sort by y0 first (avoids non-transitive comparator panics),
    // then cluster into horizontal lines and sort each line left-to-right by x0.
    let mut y_sorted: Vec<usize> = (0..spans.len()).collect();
    y_sorted.sort_by(|&a, &b| {
        let ba = spans[a].0.bbox;
        let bb = spans[b].0.bbox;
        ba.y0.total_cmp(&bb.y0).then_with(|| ba.x0.total_cmp(&bb.x0))
    });

    let mut line_buckets: Vec<(f32, Vec<usize>)> = Vec::new();
    for idx in y_sorted {
        let y0 = spans[idx].0.bbox.y0;
        if let Some((anchor_y, bucket)) = line_buckets.last_mut()
            && (y0 - *anchor_y).abs() < 0.014
        {
            bucket.push(idx);
            continue;
        }
        line_buckets.push((y0, vec![idx]));
    }

    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (_anchor_y, mut bucket) in line_buckets {
        bucket.sort_by(|&a, &b| spans[a].0.bbox.x0.total_cmp(&spans[b].0.bbox.x0));
        for idx in bucket {
            let bbox = spans[idx].0.bbox;
            if let Some(last_group) = groups.last_mut() {
                let prev = &spans[*last_group.last().unwrap()].0;
                let same_line = (bbox.y0 - prev.bbox.y0).abs() < 0.014;
                let horiz_gap = bbox.x0 - prev.bbox.x1;
                if same_line && horiz_gap < 0.25 {
                    last_group.push(idx);
                    continue;
                }
            }
            groups.push(vec![idx]);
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
                let geometric_space = if prev_hint.exact_width && prev_hint.space_gap_pt > 0.0 {
                    gap_pt > prev_hint.space_gap_pt
                } else {
                    gap > 0.015
                };
                let needs_space = geometric_space || prev_sp.raw_font_name != sp.raw_font_name;
                if needs_space && !raw_text.ends_with(' ') && !sp.raw_text.starts_with(' ') {
                    raw_text.push(' ');
                }
                if needs_space && !transcoded_text.ends_with(' ') && !uni.starts_with(' ') {
                    transcoded_text.push(' ');
                }
            }
            let raw_piece = if raw_text.ends_with(' ') {
                sp.raw_text.trim_start_matches(' ')
            } else {
                sp.raw_text.as_str()
            };
            let uni_piece = if transcoded_text.ends_with(' ') {
                uni.trim_start_matches(' ')
            } else {
                uni.as_str()
            };
            raw_text.push_str(raw_piece);
            transcoded_text.push_str(uni_piece);
            prev_x1 = Some(prev_x1.map_or(sp.bbox.x1, |px| px.max(sp.bbox.x1)));
        }

        let confidence = lint_unicode_confidence(&transcoded_text);
        let primary = &spans[primary_idx];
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

fn page_media_box(doc: &Document, page_id: ObjectId) -> (f32, f32, f32, f32) {
    let mut current_id = Some(page_id);
    while let Some(id) = current_id {
        if let Ok(Object::Dictionary(dict)) = doc.get_object(id) {
            if let Some(mb) = extract_rect_from_dict(doc, dict, b"MediaBox") {
                return mb;
            }
            current_id = dict
                .get(b"Parent")
                .ok()
                .and_then(|o| o.as_reference().ok());
        } else {
            break;
        }
    }
    (0.0, 0.0, 612.0, 792.0)
}

fn extract_rect_from_dict(
    doc: &Document,
    dict: &Dictionary,
    key: &[u8],
) -> Option<(f32, f32, f32, f32)> {
    let obj = dict.get(key).ok()?;
    let arr = deref_obj(doc, obj)?.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    let llx = obj_as_f32(&arr[0])?;
    let lly = obj_as_f32(&arr[1])?;
    let urx = obj_as_f32(&arr[2])?;
    let ury = obj_as_f32(&arr[3])?;
    Some((llx, lly, (urx - llx).abs().max(1.0), (ury - lly).abs().max(1.0)))
}

fn collect_page_fonts(doc: &Document, page_id: ObjectId) -> HashMap<String, PdfFontMeta> {
    let mut fonts = HashMap::new();
    let Ok(page_dict) = doc.get_dictionary(page_id) else {
        return fonts;
    };
    let Some(res_obj) = page_dict.get(b"Resources").ok().and_then(|o| deref_obj(doc, o)) else {
        return fonts;
    };
    let Ok(res_dict) = res_obj.as_dict() else {
        return fonts;
    };
    let Some(font_obj) = res_dict.get(b"Font").ok().and_then(|o| deref_obj(doc, o)) else {
        return fonts;
    };
    let Ok(font_dict) = font_obj.as_dict() else {
        return fonts;
    };

    for (name_bytes, val) in font_dict.iter() {
        let resource_name = String::from_utf8_lossy(name_bytes).to_string();
        let Some(fobj) = deref_obj(doc, val) else {
            continue;
        };
        let Ok(fdict) = fobj.as_dict() else {
            continue;
        };

        let subtype = fdict
            .get(b"Subtype")
            .ok()
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).to_string())
            .unwrap_or_else(|| "Unknown".to_string());

        let base_font = fdict
            .get(b"BaseFont")
            .ok()
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).to_string())
            .unwrap_or_else(|| resource_name.clone());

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

        let is_mac_roman = fdict
            .get(b"Encoding")
            .ok()
            .and_then(|o| deref_obj(doc, o))
            .map(|o| match o {
                Object::Name(n) => n.as_slice() == b"MacRomanEncoding",
                Object::Dictionary(d) => d
                    .get(b"BaseEncoding")
                    .ok()
                    .and_then(|b| b.as_name().ok())
                    .is_some_and(|n| n == b"MacRomanEncoding"),
                _ => false,
            })
            .unwrap_or(false);

        let is_type0_cid = subtype.eq_ignore_ascii_case("Type0");
        let cid_metrics = if is_type0_cid {
            parse_type0_cid_widths(doc, fdict)
        } else {
            CidWidthMetrics::default()
        };
        let cmap_repair = if is_type0_cid {
            Some(Type0CmapRepair::from_type0_dict(
                doc,
                fdict,
                &base_font,
                has_to_unicode,
            ))
        } else {
            None
        };

        let first_char_u8 = first_char.and_then(|fc| u8::try_from(fc).ok());
        let has_simple_metrics = !is_type0_cid
            && !subtype.eq_ignore_ascii_case("Type3")
            && first_char_u8.is_some()
            && !simple_widths.is_empty();
        let has_width_metrics = if is_type0_cid {
            cid_metrics.has_metrics
        } else {
            has_simple_metrics
        };

        let mut meta = PdfFontMeta {
            raw_base_font: base_font,
            fingerprint,
            is_type0_cid,
            is_mac_roman,
            has_to_unicode,
            to_unicode_map,
            has_width_metrics,
            first_char: first_char_u8,
            simple_widths,
            missing_width,
            cid_widths: cid_metrics.widths,
            cid_width_ranges: cid_metrics.ranges,
            cid_default_width: cid_metrics.default_width,
            space_width_1000: None,
            cmap_repair,
        };
        if meta.has_width_metrics {
            meta.space_width_1000 = if meta.is_type0_cid {
                meta.to_unicode_map
                    .iter()
                    .find_map(|(&cid, s)| {
                        if s == " " {
                            let w = meta.cid_width(cid);
                            (w > 0.0).then_some(w)
                        } else {
                            None
                        }
                    })
            } else {
                meta.simple_width(b' ').filter(|&w| w > 0.0)
            };
        }

        fonts.insert(resource_name, meta);
    }

    fonts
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

#[allow(clippy::too_many_arguments)]
fn extract_lopdf_page_spans(
    doc: &Document,
    page_id: ObjectId,
    page_number: usize,
    llx: f32,
    lly: f32,
    page_width: f32,
    page_height: f32,
    font_table: &HashMap<String, PdfFontMeta>,
    cmap_stats: &mut HashMap<(String, String), (usize, usize)>,
) -> Vec<(RawSpan, SpanGapHint)> {
    let Ok(content_bytes) = doc.get_page_content(page_id) else {
        return Vec::new();
    };
    let Ok(content) = Content::decode(&content_bytes) else {
        return Vec::new();
    };

    let mut spans: Vec<(RawSpan, SpanGapHint)> = Vec::new();
    let mut cur_font_key = String::new();
    let mut cur_font_size: f32 = 12.0;
    let mut leading: f32 = 14.0;
    let mut char_spacing: f32 = 0.0;
    let mut word_spacing: f32 = 0.0;
    let mut horiz_scale: f32 = 1.0;
    // Text matrix [a, b, c, d, tx, ty]
    let mut tm = [1.0f32, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut line_tm = tm;
    // Graphics CTM + text state stack
    let mut ctm = [1.0f32, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut cur_tr: i64 = 0;
    let mut gs_stack: Vec<([f32; 6], i64, f32, f32, f32)> = Vec::new();
    // Marked-content /ActualText stack (used by Chromium/Skia, krilla, & modern PDF writers)
    let mut actual_text_stack: Vec<Option<ActualTextEntry>> = Vec::new();
    // Tracks standalone whitespace `Tj`/`TJ` operators (e.g. Chromium/Skia `<0003> Tj`) so the
    // explicit word space is preserved onto the next non-empty span on the same line.
    let mut pending_space = false;
    let mut line_has_span = false;

    for op in &content.operations {
        match op.operator.as_str() {
            "BDC" => {
                let actual = op.operands.get(1).and_then(|o| match o {
                    Object::Dictionary(d) => d
                        .get(b"ActualText")
                        .ok()
                        .and_then(|v| deref_obj(doc, v))
                        .and_then(|v| v.as_str().ok())
                        .map(|bytes| ActualTextEntry {
                            text: decode_pdf_string_bytes(bytes),
                            emitted: false,
                            span_idx: None,
                        }),
                    _ => None,
                });
                actual_text_stack.push(actual);
            }
            "BMC" => {
                actual_text_stack.push(None);
            }
            "EMC" => {
                actual_text_stack.pop();
            }
            "q" => gs_stack.push((ctm, cur_tr, char_spacing, word_spacing, horiz_scale)),
            "Q" => {
                if let Some((prev_ctm, prev_tr, prev_tc, prev_tw, prev_tz)) = gs_stack.pop() {
                    ctm = prev_ctm;
                    cur_tr = prev_tr;
                    char_spacing = prev_tc;
                    word_spacing = prev_tw;
                    horiz_scale = prev_tz;
                }
            }
            "Tr" => {
                if let Some(Object::Integer(mode)) = op.operands.first() {
                    cur_tr = *mode;
                }
            }
            "Tc" => {
                if let Some(tc) = op.operands.first().and_then(obj_as_f32) {
                    char_spacing = tc;
                }
            }
            "Tw" => {
                if let Some(tw) = op.operands.first().and_then(obj_as_f32) {
                    word_spacing = tw;
                }
            }
            "Tz" => {
                if let Some(tz) = op.operands.first().and_then(obj_as_f32)
                    && tz.abs() >= 1.0
                {
                    horiz_scale = tz / 100.0;
                }
            }
            "cm" => {
                if op.operands.len() == 6
                    && let Some(m) = parse_matrix(&op.operands)
                {
                    ctm = mul_matrix(m, ctm);
                }
            }
            "BT" => {
                tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                line_tm = tm;
                pending_space = false;
                line_has_span = false;
            }
            "ET" => {
                pending_space = false;
                line_has_span = false;
            }
            "Tf" => {
                if op.operands.len() >= 2 {
                    if let Ok(name) = op.operands[0].as_name() {
                        cur_font_key = String::from_utf8_lossy(name).to_string();
                    }
                    if let Some(sz) = obj_as_f32(&op.operands[1]) {
                        cur_font_size = sz.abs().max(1.0);
                    }
                }
            }
            "TL" => {
                if let Some(l) = op.operands.first().and_then(obj_as_f32) {
                    leading = l;
                }
            }
            "Tm" => {
                if op.operands.len() == 6
                    && let Some(m) = parse_matrix(&op.operands)
                {
                    let vertical_move = (m[5] - tm[5]).abs() > 0.5;
                    let backward_jump = m[4] < tm[4] - cur_font_size * 0.5;
                    if vertical_move || backward_jump {
                        pending_space = false;
                    }
                    if vertical_move {
                        line_has_span = false;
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
                        leading = -ty;
                    }
                    let vertical_move = ty.abs() > 0.5;
                    let backward_jump = tx < -cur_font_size * 0.5;
                    if vertical_move || backward_jump {
                        pending_space = false;
                    }
                    if vertical_move {
                        line_has_span = false;
                    }
                    let t = [1.0, 0.0, 0.0, 1.0, tx, ty];
                    line_tm = mul_matrix(t, line_tm);
                    tm = line_tm;
                }
            }
            "T*" => {
                pending_space = false;
                line_has_span = false;
                let t = [1.0, 0.0, 0.0, 1.0, 0.0, -leading];
                line_tm = mul_matrix(t, line_tm);
                tm = line_tm;
            }
            "Tj" | "'" | "\"" => {
                if op.operator == "\"" {
                    if let Some(aw) = op.operands.first().and_then(obj_as_f32) {
                        word_spacing = aw;
                    }
                    if let Some(ac) = op.operands.get(1).and_then(obj_as_f32) {
                        char_spacing = ac;
                    }
                }
                if op.operator == "'" || op.operator == "\"" {
                    pending_space = false;
                    line_has_span = false;
                    let t = [1.0, 0.0, 0.0, 1.0, 0.0, -leading];
                    line_tm = mul_matrix(t, line_tm);
                    tm = line_tm;
                }

                let str_idx = if op.operator == "\"" { 2 } else { 0 };
                let fmeta = font_table.get(&cur_font_key);
                let raw_bytes = match op.operands.get(str_idx) {
                    Some(Object::String(bytes, _)) => Some(bytes.as_slice()),
                    _ => None,
                };
                let exact_advance = raw_bytes.and_then(|bytes| {
                    fmeta.and_then(|f| {
                        f.string_advance_text_space(
                            bytes,
                            cur_font_size,
                            char_spacing,
                            word_spacing,
                            horiz_scale,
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
                                &spans,
                            );
                            let (idx, advance) = push_span(
                                &mut spans,
                                page_number,
                                llx,
                                lly,
                                page_width,
                                page_height,
                                tm,
                                ctm,
                                cur_font_size,
                                &cur_font_key,
                                font_table,
                                text,
                                cur_tr == 2,
                                exact_advance,
                            );
                            entry.span_idx = Some(idx);
                            line_has_span = true;
                            advance_tm(&mut tm, advance);
                        } else if !entry.text.is_empty() {
                            if line_has_span
                                && !spans.last().is_some_and(|(s, _)| s.raw_text.ends_with(' '))
                            {
                                pending_space = true;
                            }
                            let adv = exact_advance
                                .unwrap_or(cur_font_size * 0.26 * horiz_scale);
                            advance_tm(&mut tm, adv);
                        }
                    } else {
                        // Subsequent glyph(s) belonging to the same /ActualText span: keep bbox.x1
                        // and `tm` accurate so intra-word glyphs never leave artificial gaps.
                        if let Some(dx) = exact_advance {
                            if let Some(idx) = entry.span_idx {
                                extend_span_x(
                                    &mut spans[idx].0,
                                    tm,
                                    ctm,
                                    dx,
                                    llx,
                                    page_width,
                                );
                            }
                            advance_tm(&mut tm, dx);
                        } else if let Some(idx) = entry.span_idx {
                            extend_span_x(&mut spans[idx].0, tm, ctm, 0.0, llx, page_width);
                        }
                    }
                    continue;
                }
                if let Some(bytes) = raw_bytes {
                    let mut recovered = 0usize;
                    let mut unresolved = 0usize;
                    let mut raw =
                        decode_with_font_tracked(bytes, fmeta, &mut recovered, &mut unresolved);
                    if let Some(f) = fmeta {
                        if recovered > 0 || unresolved > 0 {
                            let entry = cmap_stats
                                .entry((f.raw_base_font.clone(), f.fingerprint.clone()))
                                .or_insert((0, 0));
                            entry.0 += recovered;
                            entry.1 += unresolved;
                        }
                        if f.is_type0_cid {
                            let is_dev = f
                                .cmap_repair
                                .as_ref()
                                .is_some_and(|r| r.is_devanagari_font);
                            raw = finalize_decoded_cid_text(&raw, is_dev);
                        }
                    }
                    if !raw.trim().is_empty() {
                        let text = apply_pending_space(raw, &mut pending_space, &spans);
                        let (_idx, advance) = push_span(
                            &mut spans,
                            page_number,
                            llx,
                            lly,
                            page_width,
                            page_height,
                            tm,
                            ctm,
                            cur_font_size,
                            &cur_font_key,
                            font_table,
                            text,
                            cur_tr == 2,
                            exact_advance,
                        );
                        line_has_span = true;
                        advance_tm(&mut tm, advance);
                    } else if !raw.is_empty() && raw.chars().any(char::is_whitespace) {
                        if line_has_span
                            && !spans.last().is_some_and(|(s, _)| s.raw_text.ends_with(' '))
                        {
                            pending_space = true;
                        }
                        let adv =
                            exact_advance.unwrap_or(cur_font_size * 0.26 * horiz_scale);
                        advance_tm(&mut tm, adv);
                    }
                }
            }
            "TJ" => {
                if let Some(Object::Array(items)) = op.operands.first() {
                    let fmeta = font_table.get(&cur_font_key);
                    let tj_thresh = fmeta.map_or(-160.0, PdfFontMeta::tj_space_threshold);

                    // Compute leading numeric adjustments before the first string so `tm` sits
                    // at the true start of the first glyph, and compute exact total advance.
                    let mut leading_adj_text = 0.0f32;
                    let mut seen_string = false;
                    let mut body_exact_advance = Some(0.0f32);
                    let mut combined = String::new();
                    let mut recovered = 0usize;
                    let mut unresolved = 0usize;

                    for item in items {
                        match item {
                            Object::String(bytes, _) => {
                                seen_string = true;
                                combined.push_str(&decode_with_font_tracked(
                                    bytes,
                                    fmeta,
                                    &mut recovered,
                                    &mut unresolved,
                                ));
                                if let Some(acc) = body_exact_advance.as_mut() {
                                    if let Some(adv) = fmeta.and_then(|f| {
                                        f.string_advance_text_space(
                                            bytes,
                                            cur_font_size,
                                            char_spacing,
                                            word_spacing,
                                            horiz_scale,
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
                                let delta = -adj_f / 1000.0 * cur_font_size * horiz_scale;
                                if !seen_string {
                                    leading_adj_text += delta;
                                } else {
                                    if let Some(acc) = body_exact_advance.as_mut() {
                                        *acc += delta;
                                    }
                                    if adj_f < tj_thresh
                                        && !combined.is_empty()
                                        && !combined.ends_with(' ')
                                    {
                                        combined.push(' ');
                                    }
                                }
                            }
                            Object::Real(adj) => {
                                let adj_f = *adj;
                                let delta = -adj_f / 1000.0 * cur_font_size * horiz_scale;
                                if !seen_string {
                                    leading_adj_text += delta;
                                } else {
                                    if let Some(acc) = body_exact_advance.as_mut() {
                                        *acc += delta;
                                    }
                                    if adj_f < tj_thresh
                                        && !combined.is_empty()
                                        && !combined.ends_with(' ')
                                    {
                                        combined.push(' ');
                                    }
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
                                    &spans,
                                );
                                let (idx, advance) = push_span(
                                    &mut spans,
                                    page_number,
                                    llx,
                                    lly,
                                    page_width,
                                    page_height,
                                    tm,
                                    ctm,
                                    cur_font_size,
                                    &cur_font_key,
                                    font_table,
                                    text,
                                    cur_tr == 2,
                                    exact_advance,
                                );
                                entry.span_idx = Some(idx);
                                line_has_span = true;
                                advance_tm(&mut tm, advance);
                            } else if !entry.text.is_empty() {
                                if line_has_span
                                    && !spans
                                        .last()
                                        .is_some_and(|(s, _)| s.raw_text.ends_with(' '))
                                {
                                    pending_space = true;
                                }
                                let adv = exact_advance
                                    .unwrap_or(cur_font_size * 0.26 * horiz_scale);
                                advance_tm(&mut tm, adv);
                            }
                        } else if let Some(dx) = exact_advance {
                            if let Some(idx) = entry.span_idx {
                                extend_span_x(
                                    &mut spans[idx].0,
                                    tm,
                                    ctm,
                                    dx,
                                    llx,
                                    page_width,
                                );
                            }
                            advance_tm(&mut tm, dx);
                        } else if let Some(idx) = entry.span_idx {
                            extend_span_x(&mut spans[idx].0, tm, ctm, 0.0, llx, page_width);
                        }
                        continue;
                    }

                    if let Some(f) = fmeta {
                        if recovered > 0 || unresolved > 0 {
                            let entry = cmap_stats
                                .entry((f.raw_base_font.clone(), f.fingerprint.clone()))
                                .or_insert((0, 0));
                            entry.0 += recovered;
                            entry.1 += unresolved;
                        }
                        if f.is_type0_cid {
                            let is_dev = f
                                .cmap_repair
                                .as_ref()
                                .is_some_and(|r| r.is_devanagari_font);
                            combined = finalize_decoded_cid_text(&combined, is_dev);
                        }
                    }
                    if !combined.trim().is_empty() {
                        let text = apply_pending_space(combined, &mut pending_space, &spans);
                        let (_idx, advance) = push_span(
                            &mut spans,
                            page_number,
                            llx,
                            lly,
                            page_width,
                            page_height,
                            tm,
                            ctm,
                            cur_font_size,
                            &cur_font_key,
                            font_table,
                            text,
                            cur_tr == 2,
                            exact_advance,
                        );
                        line_has_span = true;
                        advance_tm(&mut tm, advance);
                    } else if !combined.is_empty() && combined.chars().any(char::is_whitespace) {
                        if line_has_span
                            && !spans.last().is_some_and(|(s, _)| s.raw_text.ends_with(' '))
                        {
                            pending_space = true;
                        }
                        let adv =
                            exact_advance.unwrap_or(cur_font_size * 0.26 * horiz_scale);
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

    spans
}

fn apply_pending_space(
    mut text: String,
    pending_space: &mut bool,
    spans: &[(RawSpan, SpanGapHint)],
) -> String {
    if *pending_space {
        *pending_space = false;
        let prev_ends_ws = spans.last().is_some_and(|(s, _)| s.raw_text.ends_with(' '));
        if !prev_ends_ws && !text.starts_with(' ') {
            text.insert(0, ' ');
        }
    }
    text
}

fn advance_tm(tm: &mut [f32; 6], dx_text: f32) {
    *tm = mul_matrix([1.0, 0.0, 0.0, 1.0, dx_text, 0.0], *tm);
}

fn extend_span_x(
    span: &mut RawSpan,
    tm: [f32; 6],
    ctm: [f32; 6],
    dx_text: f32,
    llx: f32,
    page_width: f32,
) {
    let combined = mul_matrix(tm, ctm);
    let x_pt = combined[4];
    let scale_x = combined[0].hypot(combined[1]);
    let w_pt = dx_text * scale_x;
    let nx0 = ((x_pt - llx) / page_width).clamp(0.0, 1.0);
    let nx1 = ((x_pt + w_pt - llx) / page_width).clamp(0.0, 1.0);
    span.bbox.x0 = span.bbox.x0.min(nx0.min(nx1));
    span.bbox.x1 = span.bbox.x1.max(nx0.max(nx1));
}

#[allow(clippy::too_many_arguments)]
fn push_span(
    spans: &mut Vec<(RawSpan, SpanGapHint)>,
    page_number: usize,
    llx: f32,
    lly: f32,
    page_width: f32,
    page_height: f32,
    tm: [f32; 6],
    ctm: [f32; 6],
    font_size: f32,
    font_key: &str,
    font_table: &HashMap<String, PdfFontMeta>,
    raw_text: String,
    is_faux_bold: bool,
    exact_advance_text_space: Option<f32>,
) -> (usize, f32) {
    let combined = mul_matrix(tm, ctm);
    let x_pt = combined[4];
    let y_pt = combined[5];
    let scale_x = combined[0].hypot(combined[1]).max(0.01);
    let eff_fs = (font_size * (combined[3].hypot(combined[2])).max(0.01)).max(4.0);

    let (w_pt, advance_text, exact_width) = if let Some(adv_text) = exact_advance_text_space {
        ((adv_text * scale_x).max(0.0), adv_text, true)
    } else {
        // Fallback estimate (~0.52 * font_size per glyph) when font widths are unavailable
        let approx_w = (raw_text.chars().count() as f32 * eff_fs * 0.52).max(eff_fs * 0.5);
        (approx_w, approx_w / scale_x, false)
    };

    let x0 = (x_pt - llx) / page_width;
    let x1 = (x_pt + w_pt - llx) / page_width;
    let y_top = page_height - (y_pt - lly) - eff_fs * 0.85;
    let y_bot = page_height - (y_pt - lly) + eff_fs * 0.25;
    let y0 = y_top / page_height;
    let y1 = y_bot / page_height;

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
        }
    } else {
        SpanGapHint::default()
    };

    let idx = spans.len();
    spans.push((
        RawSpan {
            page_number,
            bbox: BBox::clamped(x0, y0, x1, y1),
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
/// falling back to MacRoman or WinAnsi/CP1252.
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
                let mut out = String::new();
                for chunk in bytes.as_chunks::<2>().0 {
                    let code = u16::from_be_bytes([chunk[0], chunk[1]]);
                    if let Some(mapped) = f.to_unicode_map.get(&code) {
                        out.push_str(mapped);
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
                    } else {
                        out.push(char::from(b));
                    }
                }
                if matched {
                    return out;
                }
            }
        }
    }
    if font.is_some_and(|f| f.is_mac_roman) {
        return decode_mac_roman_bytes(bytes);
    }
    decode_pdf_string_bytes(bytes)
}

/// Decode PDF MacRomanEncoding byte strings into Unicode (critical for macOS-authored Preeti PDFs
/// where 0xA4 = `§` (`ट्ट`), 0xD0 = `–`, 0xD6 = `÷` (`/`), 0xBB = `ª` (`ङ`), 0xC7 = `«` (`्र`),
/// 0xE8 = `Ë` (`ङ्ग`), 0xF6 = `ˆ` (`फ्`)).
fn decode_mac_roman_bytes(bytes: &[u8]) -> String {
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
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(if b == b'\t' { ' ' } else { char::from(b) });
        } else {
            out.push(MAC_ROMAN_HIGH[(b - 0x80) as usize]);
        }
    }
    out
}

/// Lightweight parser for PDF `/ToUnicode` CMap `beginbfchar` and `beginbfrange` sections.
fn parse_to_unicode_cmap(bytes: &[u8]) -> HashMap<u16, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut map = HashMap::new();
    let mut in_bfchar = false;
    let mut in_bfrange = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.ends_with("beginbfchar") {
            in_bfchar = true;
            continue;
        }
        if line.starts_with("endbfchar") {
            in_bfchar = false;
            continue;
        }
        if line.ends_with("beginbfrange") {
            in_bfrange = true;
            continue;
        }
        if line.starts_with("endbfrange") {
            in_bfrange = false;
            continue;
        }

        if in_bfchar {
            let tokens = extract_hex_tokens(line);
            for pair in tokens.as_chunks::<2>().0 {
                if let (Ok(code), Some(uni)) =
                    (u16::from_str_radix(pair[0], 16), decode_utf16be_hex(pair[1]))
                {
                    map.insert(code, uni);
                }
            }
        } else if in_bfrange {
            let tokens = extract_hex_tokens(line);
            if tokens.len() >= 3
                && let (Ok(start), Ok(end)) = (
                    u16::from_str_radix(tokens[0], 16),
                    u16::from_str_radix(tokens[1], 16),
                )
            {
                if line.contains('[') {
                    for (offset, dst) in tokens[2..].iter().enumerate() {
                        let Some(code) = start.checked_add(offset as u16) else {
                            break;
                        };
                        if code > end {
                            break;
                        }
                        if let Some(uni) = decode_utf16be_hex(dst) {
                            map.insert(code, uni);
                        }
                    }
                } else if let Ok(base_cp) = u32::from_str_radix(tokens[2], 16) {
                    for code in start..=end {
                        let cp = base_cp + (code - start) as u32;
                        if let Some(ch) = char::from_u32(cp) {
                            map.insert(code, ch.to_string());
                        }
                    }
                }
            }
        }
    }

    map
}

fn extract_hex_tokens(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('<') {
        let after = &rest[open + 1..];
        if let Some(close) = after.find('>') {
            let tok = after[..close].trim();
            if !tok.is_empty() && tok.chars().all(|c| c.is_ascii_hexdigit()) {
                out.push(tok);
            }
            rest = &after[close + 1..];
        } else {
            break;
        }
    }
    out
}

fn decode_utf16be_hex(hex_str: &str) -> Option<String> {
    if !hex_str.len().is_multiple_of(4) {
        return u32::from_str_radix(hex_str, 16)
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string());
    }
    let mut units = Vec::with_capacity(hex_str.len() / 4);
    for i in (0..hex_str.len()).step_by(4) {
        units.push(u16::from_str_radix(&hex_str[i..i + 4], 16).ok()?);
    }
    Some(String::from_utf16_lossy(&units))
}

/// Decode PDF literal/hex string bytes preserving WinAnsi/CP1252 characters used by
/// legacy Nepali fonts (`Preeti` uses CP1252 high bytes like `0x84` „, `0x85` …, `0x95` •,
/// `0xAA` ª, `0xAB` «, `0xB4` ´, `0xBF` ¿, `0xE5` å, `0xF7` ÷).
fn decode_pdf_string_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }

    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        let ch = match b {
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
        };
        out.push(ch);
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
