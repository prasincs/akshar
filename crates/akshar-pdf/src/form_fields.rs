//! Conservative suggestions for writable regions in flat PDF forms.
//!
//! Suggestions are geometry hints, never answers. Scans, unusual page transforms, nested
//! graphics and ambiguous decoration remain available for manual placement in the editor.
use crate::{FillRect, extract_document_from_bytes, inspect_form_pages};
use akshar_transcode::transcode_span_no_lint;
use akshar_types::BBox;
use anyhow::{Context, Result};
use lopdf::content::Content;
use lopdf::{Document, Object, ObjectId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Dimensions of the displayed page, after crop and rotation, in PDF points.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfFormPage {
    pub page_number: usize,
    pub width_pt: f32,
    pub height_pt: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldSource {
    PrintedBlank,
    RuledLine,
    EmptyRectangle,
    TableCell,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuggestedField {
    pub id: String,
    pub page_number: usize,
    pub rect: FillRect,
    pub label: String,
    pub confidence: f32,
    pub source: FieldSource,
    pub multiline: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormInspection {
    pub pages: Vec<PdfFormPage>,
    pub fields: Vec<SuggestedField>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct Label {
    rect: FillRect,
    text: String,
}

/// Suggest labelled blank text regions without modifying or persisting the PDF.
///
/// AcroForm widgets are deliberately excluded: flattening an answer underneath a widget's
/// existing appearance can hide it. The fill API also rejects overlaps with widgets.
pub fn inspect_form_fields(source: &[u8]) -> Result<FormInspection> {
    let pages = inspect_form_pages(source)?;
    let doc = Document::load_mem(source).context("unable to inspect PDF form")?;
    let mut warnings = Vec::new();
    let extracted = match extract_document_from_bytes(source, None) {
        Ok(extracted) => Some(extracted),
        Err(_) => {
            warnings.push("Text could not be read reliably. Add missing fields manually.".into());
            None
        }
    };
    let mut fields = Vec::new();
    for (number, page_id) in doc.get_pages() {
        let Some(page) = pages.iter().find(|p| p.page_number == number as usize) else {
            continue;
        };
        let extracted_page = extracted
            .as_ref()
            .and_then(|e| e.pages.iter().find(|p| p.page_number == page.page_number));
        let mut labels: Vec<Label> = extracted_page
            .map(|p| {
                p.blocks
                    .iter()
                    .map(|b| Label {
                        rect: page_rect(b.bbox, page),
                        text: b.transcoded_text.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Keep each PDF text span's geometry for blank runs. Grouped lines can contain
        // a wide positioning gap between the label and dots, which is not a glyph advance.
        let raw_spans: Vec<Label> = extracted_page
            .map(|p| {
                p.raw_spans
                    .iter()
                    .map(|span| Label {
                        rect: page_rect(span.bbox, page),
                        text: transcode_span_no_lint(
                            &span.raw_text,
                            &span.raw_font_name,
                            (!span.font_fingerprint.is_empty())
                                .then_some(span.font_fingerprint.as_str()),
                            None,
                        )
                        .0,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let spans: Vec<Label> = extracted_page
            .map(|p| {
                p.raw_spans
                    .iter()
                    .map(|span| {
                        let cleaned_raw = collapse_kerning_spaces(&span.raw_text, &span.raw_font_name);
                        Label {
                            rect: page_rect(span.bbox, page),
                            text: transcode_span_no_lint(
                                &cleaned_raw,
                                &span.raw_font_name,
                                (!span.font_fingerprint.is_empty())
                                    .then_some(span.font_fingerprint.as_str()),
                                None,
                            )
                            .0,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        labels.extend(spans.iter().cloned());
        // Use raw_spans for exact dot-offset geometry, and clean `spans` for human-readable labels.
        let mut candidates = printed_blanks(&raw_spans, &spans, &labels, page);
        candidates.extend(colon_trailing_blanks(&spans, &labels, page));
        candidates.extend(borderless_numbered_tables(&spans, &labels, page));
        if plain_page_geometry(&doc, page_id, page) {
            match doc.get_page_content(page_id).and_then(|bytes| Content::decode(&bytes)) {
                Ok(content) => candidates.extend(vector_blanks(&content, &labels, page)),
                Err(_) => warnings.push(format!(
                    "Page {}: drawing commands could not be inspected; add missing fields manually.",
                    page.page_number
                )),
            }
        } else {
            warnings.push(format!(
                "Page {}: automatic line and box detection was skipped for cropped, rotated or scaled geometry; manual placement is available.",
                page.page_number
            ));
        }
        if has_widgets(&doc, page_id) {
            warnings.push(format!(
                "Page {} contains interactive form widgets. They are excluded from suggestions; this editor fills flat PDFs and does not replace widget appearances.",
                page.page_number
            ));
        }
        candidates.retain(|f| rect_on_page(f.rect, page));
        candidates.sort_by(|a, b| {
            a.rect
                .y
                .total_cmp(&b.rect.y)
                .then(a.rect.x.total_cmp(&b.rect.x))
        });
        let mut unique: Vec<SuggestedField> = Vec::new();
        for candidate in candidates {
            if !unique
                .iter()
                .any(|other| overlap_fraction(other.rect, candidate.rect) > 0.45)
            {
                unique.push(candidate);
            }
        }
        disambiguate_duplicate_labels(&mut unique);
        for (index, field) in unique.iter_mut().enumerate() {
            field.id = format!("page-{}-field-{}", page.page_number, index + 1);
        }
        fields.extend(unique);
    }
    if fields.is_empty() {
        warnings.push("No confident blank fields were found. Click Add text to place answers manually, including on scanned PDFs.".into());
    }
    Ok(FormInspection {
        pages,
        fields,
        warnings,
    })
}

const TRAILING_UNIT_WORDS: &[&str] = &["साल", "महिना", "गते", "वडा", "district", "province"];

/// Relative glyph width weight for estimating sub-span positions in PDF text runs.
/// Weights Devanagari/Preeti label glyphs heavier than narrow dots/spaces so blank
/// boxes align with the actual leader instead of overlapping the label tail.
fn char_weight(c: char) -> f32 {
    if matches!(
        c,
        '\u{0901}' | '\u{0902}' | '\u{093C}' | '\u{0941}'..='\u{0948}' | '\u{094D}' | '\u{200C}' | '\u{200D}'
    ) {
        0.0
    } else if c.is_whitespace() || matches!(c, '.' | ',' | ':' | ';' | '!' | '\'' | '"' | '`' | '‘' | '’') {
        0.35
    } else if matches!(c, '=' | '-' | '_' | '–' | '—') {
        0.50
    } else if c.is_ascii() {
        0.72
    } else {
        1.0
    }
}

fn is_trailing_unit_token(token: &str) -> bool {
    let raw = token.trim();
    if raw.is_empty() || raw.ends_with([':', 'ः', '?', '？', '-', '–', '—']) {
        return false;
    }
    let stripped = raw.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '_' | '.' | '·' | '…' | ',' | ';' | '(' | ')' | '/')
    });
    if stripped.is_empty() {
        return false;
    }
    let lower = stripped.to_lowercase();
    TRAILING_UNIT_WORDS.iter().any(|&u| lower == u)
}

fn is_trailing_unit_label(text: &str) -> bool {
    let mut parts = text.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    parts.next().is_none() && is_trailing_unit_token(first)
}

/// If a label segment starts with a bare trailing-unit word belonging to the *previous*
/// blank (e.g. `"साल   ठेगाना:"`), drop that leading unit word so it does not leak forward.
fn strip_leading_unit_word(text: &str) -> &str {
    let trimmed = text.trim();
    let mut split = trimmed.splitn(2, char::is_whitespace);
    let Some(first) = split.next() else {
        return trimmed;
    };
    if is_trailing_unit_token(first)
        && let Some(rest) = split.next()
    {
        return rest.trim();
    }
    trimmed
}

fn trailing_unit_after_blank(
    after_in_span: &str,
    rect: FillRect,
    all_labels: &[Label],
) -> Option<String> {
    let after = after_in_span.trim_start();
    if !after.is_empty() {
        let token_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '_' | '.' | '·' | '…'))
            .unwrap_or(after.len());
        let token = &after[..token_end];
        let rest = after[token_end..].trim_start();
        let followed_by_colon = rest.starts_with([':', 'ः'])
            || rest.starts_with(":-")
            || rest.starts_with(":–")
            || rest.starts_with("ः-")
            || rest.starts_with("ः–");
        if !followed_by_colon && is_trailing_unit_token(token) {
            return Some(clean_label(
                token.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '/')),
            ));
        }
    }
    let mid_y = rect.y + rect.height * 0.5;
    all_labels
        .iter()
        .filter(|other| {
            let o_mid_y = other.rect.y + other.rect.height * 0.5;
            (o_mid_y - mid_y).abs() <= 10.0
                && other.rect.x >= rect.x + rect.width - 4.0
                && other.rect.x <= rect.x + rect.width + 28.0
                && is_trailing_unit_label(&other.text)
        })
        .min_by(|a, b| a.rect.x.total_cmp(&b.rect.x))
        .map(|other| clean_label(&other.text))
}

fn disambiguate_duplicate_labels(fields: &mut [SuggestedField]) {
    let normalize = |label: &str| {
        label
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for field in fields.iter() {
        *counts.entry(normalize(&field.label)).or_insert(0) += 1;
    }
    let mut used: HashSet<String> = fields.iter().map(|f| normalize(&f.label)).collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for field in fields.iter_mut() {
        let key = normalize(&field.label);
        if counts.get(&key).copied().unwrap_or(0) < 2 {
            continue;
        }
        let next = seen.entry(key).or_insert(0);
        *next += 1;
        if *next == 1 {
            continue;
        }
        let mut suffix = *next;
        loop {
            let candidate = format!("{} ({suffix})", field.label);
            let norm_cand = normalize(&candidate);
            if used.insert(norm_cand) {
                field.label = candidate;
                break;
            }
            suffix += 1;
        }
    }
}

fn printed_blanks(
    geom_spans: &[Label],
    label_spans: &[Label],
    labels: &[Label],
    page: &PdfFormPage,
) -> Vec<SuggestedField> {
    let mut fields = Vec::new();
    for (idx, label) in geom_spans.iter().enumerate() {
        let chars: Vec<char> = label.text.chars().collect();
        let total_weight: f32 = chars.iter().copied().map(char_weight).sum();
        let mut index = 0;
        let mut prev_blank_end = 0usize;
        let mut is_first_blank = true;
        while index < chars.len() {
            let marker = chars[index];
            if !matches!(marker, '_' | '-' | '.' | '·' | '…') {
                index += 1;
                continue;
            }
            let start = index;
            let mut end = index;
            let mut marker_count = 0usize;
            while index < chars.len() {
                if chars[index] == marker {
                    marker_count += 1;
                    index += 1;
                    end = index;
                } else if chars[index].is_whitespace() {
                    // Bridge whitespace inside spaced dotted/dashed/underscore leader runs
                    // (common in Preeti PDFs like `. . . . .`, `_ _ _`, or `........ ........`).
                    let mut look = index;
                    while look < chars.len() && chars[look].is_whitespace() {
                        look += 1;
                    }
                    if look < chars.len() && chars[look] == marker {
                        index = look;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            let minimum = match marker {
                '_' | '-' => 3,
                _ => 4,
            };
            if marker_count < minimum || chars.is_empty() {
                continue;
            }
            let raw_segment: String = chars[prev_blank_end..start].iter().collect();
            let after_in_span: String = chars[end..].iter().collect();
            let was_first_blank = is_first_blank;
            prev_blank_end = end;
            is_first_blank = false;

            let start_weight: f32 = chars[..start].iter().copied().map(char_weight).sum();
            let end_weight: f32 = chars[..end].iter().copied().map(char_weight).sum();
            let width = if total_weight > 0.0 {
                label.rect.width * (end_weight - start_weight) / total_weight
            } else {
                label.rect.width * (end - start) as f32 / chars.len() as f32
            };
            if width < 18.0 || label.rect.height > 40.0 {
                continue;
            }
            let x_offset = if total_weight > 0.0 {
                label.rect.width * start_weight / total_weight
            } else {
                label.rect.width * start as f32 / chars.len() as f32
            };
            let rect = FillRect {
                x: label.rect.x + x_offset,
                y: (label.rect.y - 6.0).max(0.0),
                width,
                height: (label.rect.height + 3.0).clamp(18.0, 32.0),
            };
            let stripped_segment = strip_leading_unit_word(&raw_segment);
            let clean_prefix = if was_first_blank {
                label_spans
                    .get(idx)
                    .map(|s| {
                        s.text
                            .split(['_', '.', '·', '…'])
                            .next()
                            .unwrap_or("")
                    })
                    .unwrap_or(stripped_segment)
            } else {
                stripped_segment
            };
            let leading = if !is_trailing_unit_label(clean_prefix) && meaningful_label(clean_prefix)
            {
                Some(clean_label(clean_prefix))
            } else if !is_trailing_unit_label(stripped_segment)
                && meaningful_label(stripped_segment)
            {
                Some(clean_label(stripped_segment))
            } else {
                None
            };
            let unit = trailing_unit_after_blank(&after_in_span, rect, labels);
            let leading = leading.or_else(|| {
                if !was_first_blank || unit.is_none() {
                    return None;
                }
                let mid_y = rect.y + rect.height * 0.5;
                let has_prev_unit = labels.iter().any(|other| {
                    let o_mid_y = other.rect.y + other.rect.height * 0.5;
                    (o_mid_y - mid_y).abs() <= 10.0
                        && other.rect.x + other.rect.width <= rect.x + 2.0
                        && rect.x - (other.rect.x + other.rect.width) <= 60.0
                        && is_trailing_unit_label(&other.text)
                });
                if has_prev_unit {
                    return None;
                }
                nearby_label(rect, labels)
            });
            let name = match (leading, unit) {
                (Some(lead), Some(u)) => {
                    if lead.to_lowercase().contains(&u.to_lowercase()) {
                        lead
                    } else {
                        format!("{lead} ({u})")
                    }
                }
                (None, Some(u)) => u,
                (Some(lead), None) => lead,
                (None, None) => nearby_label(rect, labels).unwrap_or_default(),
            };
            if !meaningful_label(&name) || manual_only(&name) || label_below_blank(rect, labels) {
                continue;
            }
            fields.push(suggestion(
                page,
                rect,
                name,
                FieldSource::PrintedBlank,
                0.72,
            ));
        }
    }
    fields
}

/// Detect explicit mid-line `:-`, `:–`, `ः-`, or `ः–` followed by a blank whitespace gap
/// and another label/unit inside a single PDF text span.
fn midline_colon_dash_blanks(
    span: &Label,
    all_labels: &[Label],
    page: &PdfFormPage,
) -> Vec<SuggestedField> {
    if span.rect.height > 28.0 {
        return Vec::new();
    }
    let chars: Vec<char> = span.text.chars().collect();
    let total_weight: f32 = chars.iter().copied().map(char_weight).sum();
    if total_weight <= 0.0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i + 1 < chars.len() {
        let is_colon_dash = matches!(chars[i], ':' | 'ः') && matches!(chars[i + 1], '-' | '–');
        if !is_colon_dash {
            i += 1;
            continue;
        }
        let colon_pos = i;
        let gap_start = i + 2;
        let mut gap_end = gap_start;
        let mut has_tab = false;
        while gap_end < chars.len() && chars[gap_end].is_whitespace() {
            if chars[gap_end] == '\t' {
                has_tab = true;
            }
            gap_end += 1;
        }
        let ws_count = gap_end - gap_start;
        // Skip trailing `:-` (handled by `colon_trailing_blanks`), tight inline tokens,
        // and leader runs like `:- ......` (handled by `printed_blanks`).
        let is_leader_next = gap_end < chars.len()
            && matches!(chars[gap_end], '.' | '_' | '·' | '…' | '-' | '–' | '—');
        if gap_end >= chars.len() || (!has_tab && ws_count < 2) || is_leader_next {
            i = gap_start;
            continue;
        }
        let raw_label: String = chars[seg_start..colon_pos].iter().collect();
        let trimmed_label = raw_label
            .rsplit("...")
            .next()
            .and_then(|s| s.rsplit(". . .").next())
            .and_then(|s| s.rsplit("___").next())
            .unwrap_or(&raw_label);
        let name = clean_label(strip_leading_unit_word(trimmed_label));
        seg_start = gap_end;
        i = gap_end;
        if !meaningful_label(&name) || manual_only(&name) || name.contains(['।', '॥']) {
            continue;
        }
        let x_start_w: f32 = chars[..gap_start].iter().copied().map(char_weight).sum();
        let x_end_w: f32 = chars[..gap_end].iter().copied().map(char_weight).sum();
        let x = span.rect.x + span.rect.width * x_start_w / total_weight + 2.0;
        let x_end = span.rect.x + span.rect.width * x_end_w / total_weight - 4.0;
        let width = x_end - x;
        if width < 30.0 {
            continue;
        }
        let rect = FillRect {
            x,
            y: (span.rect.y - 2.0).max(0.0),
            width,
            height: (span.rect.height + 2.0).clamp(16.0, 22.0),
        };
        if label_below_blank(rect, all_labels) {
            continue;
        }
        out.push(suggestion(page, rect, name, FieldSource::RuledLine, 0.65));
    }
    out
}

/// Detect form labels ending in `:`, `:-`, `:–`, or `ः` (including when the trailing
/// `–`/`-` sits in the immediately adjacent span) that have clear empty space to the right,
/// as well as explicit mid-line `:-` / `:–` / `ः-` / `ः–` blank gaps inside a single span.
fn colon_trailing_blanks(
    spans: &[Label],
    all_labels: &[Label],
    page: &PdfFormPage,
) -> Vec<SuggestedField> {
    let mut out = Vec::new();
    let right_margin = (page.width_pt - 40.0).max(200.0);
    for span in spans {
        out.extend(midline_colon_dash_blanks(span, all_labels, page));
        let text = span.text.trim();
        // If a grouped line contains a dotted/underscore leader or an earlier `:-` blank gap
        // (e.g. "बाबुको नामः–........ ना.प्र.प. जारी मिति :–" or "नाम :-     थर :-"),
        // inspect only the trailing label segment after the last leader/gap.
        let trailing_text = text
            .rsplit("...")
            .next()
            .and_then(|s| s.rsplit(". . .").next())
            .and_then(|s| s.rsplit("___").next())
            .and_then(|s| s.rsplit("  ").next())
            .unwrap_or(text)
            .trim();
        let has_inline_dash = trailing_text.ends_with(":-")
            || trailing_text.ends_with(":–")
            || trailing_text.ends_with("ः-")
            || trailing_text.ends_with("ः–")
            || trailing_text.ends_with("–");
        let mid_y = span.rect.y + span.rect.height * 0.5;
        let has_adjacent_dash = (trailing_text.ends_with(':') || trailing_text.ends_with('ः'))
            && spans.iter().any(|other| {
                matches!(other.text.trim(), "–" | "-" | "—")
                    && (other.rect.y + other.rect.height * 0.5 - mid_y).abs() <= 8.0
                    && other.rect.x >= span.rect.x + span.rect.width - 4.0
                    && other.rect.x <= span.rect.x + span.rect.width + 18.0
            });
        // Require either a colon+dash (`:-` / `:–`) or Nepali visarga `ः` so plain
        // English `Label:` inside clipped/table cells is not falsely turned into a blank.
        let ends_with_form_colon = has_inline_dash || has_adjacent_dash || trailing_text.ends_with('ः');
        if !ends_with_form_colon || (trailing_text.contains('.') && trailing_text.matches('.').count() >= 5) {
            continue;
        }
        // Only handle pure labels ending in colon (or colon + dash), not prose or standalone dashes.
        if trailing_text == "–" || trailing_text == "-" || trailing_text == ":" || span.rect.height > 28.0 {
            continue;
        }
        let name = clean_label(
            trailing_text
                .trim_end_matches(['-', '–', '—', ':', 'ः', ' '])
                .trim(),
        );
        if !meaningful_label(&name) || manual_only(&name) || name.contains(['।', '॥']) {
            continue;
        }
        let mut x = span.rect.x + span.rect.width + 4.0;
        // Advance past a standalone `–`/`-` dash span sitting immediately after the colon.
        for other in spans {
            let ot = other.text.trim();
            if matches!(ot, "–" | "-" | "—")
                && (other.rect.y + other.rect.height * 0.5 - mid_y).abs() <= 8.0
                && other.rect.x >= span.rect.x + span.rect.width - 4.0
                && other.rect.x <= span.rect.x + span.rect.width + 18.0
            {
                x = (other.rect.x + other.rect.width + 6.0).max(x);
            }
        }
        // Find the nearest non-dash span to the right on the same baseline.
        let mut max_x = right_margin;
        for other in all_labels {
            let ot = other.text.trim();
            if ot.is_empty() || matches!(ot, "–" | "-" | "—") {
                continue;
            }
            let o_mid_y = other.rect.y + other.rect.height * 0.5;
            if (o_mid_y - mid_y).abs() <= 8.0 && other.rect.x > x + 2.0 {
                max_x = max_x.min(other.rect.x - 8.0);
            }
        }
        let width = (max_x - x).min(right_margin - x);
        let min_width = if has_inline_dash || has_adjacent_dash {
            36.0
        } else {
            60.0
        };
        if width < min_width {
            continue;
        }
        let rect = FillRect {
            x,
            y: (span.rect.y - 2.0).max(0.0),
            width,
            height: (span.rect.height + 2.0).clamp(16.0, 22.0),
        };
        if label_below_blank(rect, all_labels) {
            continue;
        }
        out.push(suggestion(page, rect, name, FieldSource::RuledLine, 0.66));
    }
    out
}

/// Collapse spurious single-glyph kerning spaces emitted by Word/pdf-extract inside
/// legacy Nepali TTF spans (e.g. `"g fd"` -> `"gfd"`, `"p d ]/"` -> `"pd]/"`) while
/// preserving double-space word boundaries and leaving Unicode/Latin spans untouched.
///
/// Short tokens alone do not prove kerning: `"/ d"` is the two words `र म`. A span is only
/// collapsed when some token starts with a sign that attaches to the preceding consonant and so
/// cannot begin a word; the space before such a token can only be an artifact.
pub(crate) fn collapse_kerning_spaces(raw: &str, font_name: &str) -> String {
    let lower = font_name.to_ascii_lowercase();
    let is_legacy_nepali = lower.contains("preeti")
        || lower.contains("kantipur")
        || lower.contains("himali")
        || lower.contains("sagarmatha")
        || lower.contains("kanchan")
        || lower.contains("pcs");
    if !is_legacy_nepali || !raw.contains(' ') {
        return raw.to_owned();
    }
    // Preserve runs of dotted/dashed leaders verbatim (space-separated `= = =` handled later).
    let tokens: Vec<&str> = raw.split(' ').collect();
    let non_empty: Vec<&&str> = tokens.iter().filter(|t| !t.is_empty()).collect();
    if non_empty.len() < 2 {
        return raw.to_owned();
    }
    let short_count = non_empty.iter().filter(|t| t.chars().count() <= 2).count();
    if short_count * 2 < non_empty.len() {
        return raw.to_owned();
    }
    if !non_empty.iter().any(|t| starts_with_dependent_sign(t)) {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut prev_was_empty = false;
    let mut prev_was_leader = false;
    for tok in tokens {
        if tok.is_empty() {
            if !prev_was_empty && !out.is_empty() {
                out.push(' ');
            }
            prev_was_empty = true;
            prev_was_leader = false;
        } else {
            let is_leader = tok.chars().all(|c| matches!(c, '=' | '_' | '.' | '-'));
            // Retain word boundary after Preeti vowel-sign/punctuation word endings
            // (`]` = `ो`/`े`, `M` = `:`, `=` = `.`, `L` = `ी`, `df` = `मा`, `}` = `ै`).
            let prev_ends_word = out.ends_with([']', 'M', '=', 'L', '}', ',']);
            let starts_matra = tok
                .chars()
                .next()
                .is_some_and(|c| matches!(c, 'f' | ']' | '\'' | '"' | '}' | '{' | '|' | 'M' | '='));
            if !out.is_empty()
                && !prev_was_empty
                && (is_leader || prev_was_leader || (prev_ends_word && !starts_matra))
            {
                out.push(' ');
            }
            out.push_str(tok);
            prev_was_empty = false;
            prev_was_leader = is_leader;
        }
    }
    out
}

/// True when `token` starts with a Preeti-family glyph that attaches to the preceding consonant:
/// the vowel signs `f ] ' " } [ L` (`ा े ु ू ै ृ ी`), `+ F` (`ं ँ`), the halant `\`, reph `{`
/// and the rakar `|`. The pre-base `l` (`ि`) is excluded because it is typed before its
/// consonant and therefore does start words.
fn starts_with_dependent_sign(token: &str) -> bool {
    token.chars().next().is_some_and(|c| {
        matches!(
            c,
            'f' | ']' | '\'' | '"' | '}' | '[' | 'L' | '+' | 'F' | '\\' | '{' | '|'
        )
    })
}

#[inline]
fn is_row_marker(text: &str) -> bool {
    let trimmed = text.trim();
    let stripped = trimmed
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| trimmed.strip_suffix(')'))
        .or_else(|| trimmed.strip_suffix('.'));
    let Some(num) = stripped else {
        return false;
    };
    let len = num.chars().count();
    (1..=2).contains(&len)
        && num
            .chars()
            .all(|c| c.is_ascii_digit() || ('\u{0966}'..='\u{096F}').contains(&c))
}

/// Detect:
/// 1. Borderless tables with a header row of >=2 column labels followed by >=2
///    vertically aligned numbered row markers (`१)`, `२)`, `1)`, `2.`, etc.).
/// 2. Standalone blank numbered list rows (`(१)`, `(२)`, `(३)` / `१)`, `२)`, `३)`)
///    whose area to the right is clear of text — emitting one full-width field per row.
fn borderless_numbered_tables(
    spans: &[Label],
    all_labels: &[Label],
    page: &PdfFormPage,
) -> Vec<SuggestedField> {
    let mut markers: Vec<&Label> = all_labels
        .iter()
        .filter(|s| is_row_marker(&s.text) && s.rect.width <= 36.0 && s.rect.height <= 28.0)
        .collect();
    if markers.len() < 2 {
        return Vec::new();
    }
    markers.sort_by(|a, b| a.rect.y.total_cmp(&b.rect.y).then(a.rect.x.total_cmp(&b.rect.x)));
    // Deduplicate identical markers (from blocks + spans overlapping at the same position).
    let mut dedup_markers: Vec<&Label> = Vec::with_capacity(markers.len());
    for m in markers {
        let dup = dedup_markers
            .last()
            .is_some_and(|prev| (prev.rect.x - m.rect.x).abs() <= 6.0 && (prev.rect.y - m.rect.y).abs() <= 6.0);
        if !dup {
            dedup_markers.push(m);
        }
    }
    let markers = dedup_markers;
    if markers.len() < 2 {
        return Vec::new();
    }

    let mut used = vec![false; markers.len()];
    let mut out = Vec::new();

    for start_idx in 0..markers.len() {
        if used[start_idx] {
            continue;
        }
        let anchor = markers[start_idx];
        let mut run = vec![anchor];
        used[start_idx] = true;
        let mut last_y = anchor.rect.y;
        for (j, &cand) in markers.iter().enumerate().skip(start_idx + 1) {
            if used[j] {
                continue;
            }
            let dx = (cand.rect.x - anchor.rect.x).abs();
            let dy = cand.rect.y - last_y;
            if dx <= 12.0 && (12.0..=48.0).contains(&dy) {
                run.push(cand);
                used[j] = true;
                last_y = cand.rect.y;
            }
        }
        if run.len() < 2 {
            continue;
        }

        // Find a header row just above the first marker (0 < gap <= 38 pt) with >=2 columns.
        let first_y = run[0].rect.y;
        let mut header_candidates: Vec<&Label> = spans
            .iter()
            .filter(|s| {
                let gap = first_y - s.rect.y;
                let text = s.text.trim();
                gap > 6.0
                    && gap <= 38.0
                    && s.rect.x >= anchor.rect.x - 16.0
                    && s.rect.width <= 165.0
                    && !text.contains(['।', '॥'])
                    && !text.ends_with([':', 'ः'])
                    && meaningful_label(&clean_label(text))
                    && !is_row_marker(text)
            })
            .collect();
        header_candidates.sort_by(|a, b| a.rect.y.total_cmp(&b.rect.y));
        // Pick the bottom-most baseline group (closest to row 1) with >=2 spans.
        let mut chosen_headers: Vec<&Label> = Vec::new();
        for &h in header_candidates.iter().rev() {
            let group: Vec<&Label> = header_candidates
                .iter()
                .copied()
                .filter(|c| (c.rect.y - h.rect.y).abs() <= 6.0)
                .collect();
            if group.len() >= 2 {
                chosen_headers = group;
                break;
            }
        }
        let avg_dy = (run.last().unwrap().rect.y - run[0].rect.y) / ((run.len() - 1) as f32);
        let cell_h = (avg_dy - 4.0).clamp(14.0, 22.0);
        let right_edge = (page.width_pt - 40.0).max(anchor.rect.x + 200.0);

        if chosen_headers.len() < 2 {
            // Standalone numbered blank rows (e.g. `(१)`, `(२)`, `(३)`) with clear space to the right.
            for row in &run {
                let row_tag = row.text.trim().trim_matches(['(', ')', '.']);
                let x = row.rect.x + row.rect.width + 6.0;
                let cell_y = (row.rect.y - 2.0).max(0.0);
                let width = right_edge - x;
                if width < 80.0 || cell_y + cell_h > page.height_pt {
                    continue;
                }
                let rect = FillRect {
                    x,
                    y: cell_y,
                    width,
                    height: cell_h,
                };
                let occupied = spans.iter().any(|s| {
                    let s_r = s.rect;
                    let s_mid_y = s_r.y + s_r.height * 0.5;
                    s_r.x < rect.x + rect.width - 2.0
                        && s_r.x + s_r.width > rect.x + 2.0
                        && s_mid_y >= rect.y
                        && s_mid_y <= rect.y + rect.height
                });
                if occupied {
                    continue;
                }
                out.push(suggestion(
                    page,
                    rect,
                    format!("बुँदा ({row_tag})"),
                    FieldSource::TableCell,
                    0.68,
                ));
            }
            continue;
        }
        chosen_headers.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));

        for row in &run {
            let row_tag = row.text.trim().trim_matches(['(', ')', '.']);
            let cell_y = (row.rect.y - 2.0).max(0.0);
            for (col_idx, col) in chosen_headers.iter().enumerate() {
                let x = if col_idx == 0 {
                    (row.rect.x + row.rect.width + 4.0).max(col.rect.x)
                } else {
                    col.rect.x
                };
                let max_x = chosen_headers
                    .get(col_idx + 1)
                    .map(|next| next.rect.x - 6.0)
                    .unwrap_or(right_edge);
                let width = (max_x - x).min(right_edge - x);
                if width < 24.0 || cell_y + cell_h > page.height_pt {
                    continue;
                }
                let rect = FillRect {
                    x,
                    y: cell_y,
                    width,
                    height: cell_h,
                };
                // Skip only if a text span's vertical midpoint sits inside this cell region
                // (avoids taller header boxes falsely blocking Row 1).
                let occupied = spans.iter().any(|s| {
                    let s_r = s.rect;
                    let s_mid_y = s_r.y + s_r.height * 0.5;
                    s_r.x < rect.x + rect.width - 2.0
                        && s_r.x + s_r.width > rect.x + 2.0
                        && s_mid_y >= rect.y
                        && s_mid_y <= rect.y + rect.height
                });
                if occupied {
                    continue;
                }
                let col_name = clean_label(&col.text);
                let label = format!("{col_name} ({row_tag})");
                out.push(suggestion(page, rect, label, FieldSource::TableCell, 0.70));
            }
        }
    }

    out
}

#[derive(Debug, Clone, Copy)]
enum PathPart {
    Line((f32, f32), (f32, f32)),
    Rect(FillRect),
}

/// A thin, axis-aligned rule in displayed page points. Word and similar producers
/// often fill narrow rectangles instead of stroking table borders.
#[derive(Debug, Clone, Copy)]
struct Rule {
    position: f32,
    start: f32,
    end: f32,
}

const RULE_TOLERANCE: f32 = 1.0;
const MAX_RULES: usize = 2048;
const MAX_CELLS: usize = 512;
const MAX_CELL_RULE_CHECKS: usize = 250_000;

fn vector_blanks(content: &Content, labels: &[Label], page: &PdfFormPage) -> Vec<SuggestedField> {
    let mut fields = Vec::new();
    let mut matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut line_width = 1.0;
    let mut clipped = false;
    let mut stack = Vec::new();
    let mut path = Vec::new();
    let mut point = None;
    let mut start = None;
    let mut horizontal = Vec::new();
    let mut vertical = Vec::new();
    for op in &content.operations {
        match op.operator.as_str() {
            "q" => stack.push((matrix, line_width, clipped)),
            "Q" => {
                if let Some((saved_matrix, saved_width, saved_clip)) = stack.pop() {
                    matrix = saved_matrix;
                    line_width = saved_width;
                    clipped = saved_clip;
                }
            }
            "cm" if op.operands.len() == 6 => {
                if let Some(values) = numbers(&op.operands) {
                    matrix = compose(matrix, values.try_into().expect("six matrix operands"));
                }
            }
            "w" => {
                if let Some(width) = op.operands.first().and_then(number) {
                    line_width = width;
                }
            }
            "m" if op.operands.len() == 2 => {
                point = numbers(&op.operands).map(|p| transform(matrix, p[0], p[1]));
                start = point;
            }
            "h" => {
                if let (Some(previous), Some(first)) = (point, start) {
                    path.push(PathPart::Line(previous, first));
                    point = Some(first);
                }
            }
            "l" if op.operands.len() == 2 => {
                if let Some(values) = numbers(&op.operands) {
                    let next = transform(matrix, values[0], values[1]);
                    if let Some(previous) = point {
                        path.push(PathPart::Line(previous, next));
                    }
                    point = Some(next);
                }
            }
            "re" if op.operands.len() == 4
                && matrix[1].abs() < 0.001
                && matrix[2].abs() < 0.001 =>
            {
                if let Some(v) = numbers(&op.operands) {
                    let a = transform(matrix, v[0], v[1]);
                    let b = transform(matrix, v[0] + v[2], v[1] + v[3]);
                    path.push(PathPart::Rect(FillRect {
                        x: a.0.min(b.0),
                        y: page.height_pt - a.1.max(b.1),
                        width: (b.0 - a.0).abs(),
                        height: (b.1 - a.1).abs(),
                    }));
                }
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                let stroked = matches!(op.operator.as_str(), "S" | "s" | "B" | "B*" | "b" | "b*");
                if matches!(op.operator.as_str(), "s" | "b" | "b*")
                    && let (Some(previous), Some(first)) = (point, start)
                {
                    path.push(PathPart::Line(previous, first));
                }
                let thin_stroke = line_width.abs() * matrix[0].abs().max(matrix[3].abs()) <= 2.5;
                if !clipped {
                    collect_rules(
                        &path,
                        stroked && thin_stroke,
                        !matches!(op.operator.as_str(), "S" | "s"),
                        page,
                        &mut horizontal,
                        &mut vertical,
                    );
                }
                if !clipped && stroked && thin_stroke {
                    for part in &path {
                        let (rect, source) = match *part {
                            PathPart::Line(a, b) if (a.1 - b.1).abs() < 0.5 => (
                                FillRect {
                                    x: a.0.min(b.0),
                                    y: page.height_pt - a.1 - 19.0,
                                    width: (a.0 - b.0).abs(),
                                    height: 18.0,
                                },
                                FieldSource::RuledLine,
                            ),
                            PathPart::Rect(r)
                                if r.height >= 18.0
                                    && r.height <= 96.0
                                    && r.width >= r.height * 1.5 =>
                            {
                                (
                                    FillRect {
                                        x: r.x + 3.0,
                                        y: r.y + 3.0,
                                        width: r.width - 6.0,
                                        height: r.height - 6.0,
                                    },
                                    FieldSource::EmptyRectangle,
                                )
                            }
                            _ => continue,
                        };
                        if rect.width < 45.0 || rect.width > page.width_pt * 0.85 {
                            continue;
                        }
                        let Some(label) = nearby_label(rect, labels) else {
                            continue;
                        };
                        if manual_only(&label)
                            || labels
                                .iter()
                                .any(|l| overlap_area(inset(rect, 2.0), l.rect) > 4.0)
                        {
                            continue;
                        }
                        fields.push(suggestion(page, rect, label, source, 0.83));
                    }
                }
                path.clear();
                point = None;
                start = None;
            }
            "W" | "W*" => {
                // The visible extent of a clipped rule may differ from its path geometry.
                clipped = true;
                path.clear();
                point = None;
                start = None;
            }
            "n" | "c" | "v" | "y" => {
                path.clear();
                point = None;
                start = None;
            }
            _ => {}
        }
    }
    // Bounded work keeps complex diagrams from turning cell reconstruction into
    // an unbounded browser operation. The editor still permits manual placement.
    if horizontal.len() < MAX_RULES && vertical.len() < MAX_RULES {
        let cells = ruled_cells(merge_rules(horizontal), merge_rules(vertical), page);
        fields.extend(table_blanks(&cells, labels, page));
    }
    fields
}

fn collect_rules(
    path: &[PathPart],
    stroked: bool,
    filled: bool,
    page: &PdfFormPage,
    horizontal: &mut Vec<Rule>,
    vertical: &mut Vec<Rule>,
) {
    let mut line = |a: (f32, f32), b: (f32, f32)| {
        if horizontal.len() >= MAX_RULES || vertical.len() >= MAX_RULES {
            return;
        }
        if (a.1 - b.1).abs() <= 0.5 && (a.0 - b.0).abs() >= 12.0 {
            horizontal.push(Rule {
                position: (a.1 + b.1) * 0.5,
                start: a.0.min(b.0),
                end: a.0.max(b.0),
            });
        } else if (a.0 - b.0).abs() <= 0.5 && (a.1 - b.1).abs() >= 12.0 {
            vertical.push(Rule {
                position: (a.0 + b.0) * 0.5,
                start: a.1.min(b.1),
                end: a.1.max(b.1),
            });
        }
    };
    for part in path {
        match *part {
            PathPart::Line(a, b) if stroked => {
                line((a.0, page.height_pt - a.1), (b.0, page.height_pt - b.1));
            }
            PathPart::Rect(r) if (filled || stroked) && r.height <= 2.5 && r.width >= 12.0 => {
                line(
                    (r.x, r.y + r.height * 0.5),
                    (r.x + r.width, r.y + r.height * 0.5),
                );
            }
            PathPart::Rect(r) if (filled || stroked) && r.width <= 2.5 && r.height >= 12.0 => {
                line(
                    (r.x + r.width * 0.5, r.y),
                    (r.x + r.width * 0.5, r.y + r.height),
                );
            }
            PathPart::Rect(r) if stroked => {
                line((r.x, r.y), (r.x + r.width, r.y));
                line((r.x, r.y + r.height), (r.x + r.width, r.y + r.height));
                line((r.x, r.y), (r.x, r.y + r.height));
                line((r.x + r.width, r.y), (r.x + r.width, r.y + r.height));
            }
            _ => {}
        }
    }
}

fn merge_rules(mut rules: Vec<Rule>) -> Vec<Rule> {
    rules.retain(|r| [r.position, r.start, r.end].iter().all(|v| v.is_finite()));
    rules.sort_by(|a, b| {
        a.position
            .total_cmp(&b.position)
            .then(a.start.total_cmp(&b.start))
    });
    let mut merged: Vec<Rule> = Vec::new();
    for rule in rules {
        if let Some(previous) = merged.last_mut()
            && (previous.position - rule.position).abs() <= RULE_TOLERANCE
            && rule.start <= previous.end + RULE_TOLERANCE
        {
            previous.start = previous.start.min(rule.start);
            previous.end = previous.end.max(rule.end);
        } else {
            merged.push(rule);
        }
    }
    merged
}

fn rule_covers(rule: Rule, start: f32, end: f32) -> bool {
    rule.start <= start + RULE_TOLERANCE && rule.end >= end - RULE_TOLERANCE
}

fn ruled_cells(horizontal: Vec<Rule>, vertical: Vec<Rule>, page: &PdfFormPage) -> Vec<FillRect> {
    let mut cells = Vec::new();
    let mut checks_remaining = MAX_CELL_RULE_CHECKS;
    for top in &horizontal {
        let sides: Vec<Rule> = vertical
            .iter()
            .copied()
            .filter(|v| {
                v.position >= top.start - RULE_TOLERANCE
                    && v.position <= top.end + RULE_TOLERANCE
                    && rule_covers(*v, top.position, top.position + 12.0)
            })
            .collect();
        for pair in sides.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            let mut bottom = None;
            for h in &horizontal {
                if checks_remaining == 0 {
                    return cells;
                }
                checks_remaining -= 1;
                if h.position >= top.position + 12.0
                    && h.position <= top.position + 120.0
                    && rule_covers(*h, left.position, right.position)
                    && rule_covers(left, top.position, h.position)
                    && rule_covers(right, top.position, h.position)
                {
                    bottom = Some(h);
                    break;
                }
            }
            let Some(bottom) = bottom else {
                continue;
            };
            let rect = FillRect {
                x: left.position,
                y: top.position,
                width: right.position - left.position,
                height: bottom.position - top.position,
            };
            if rect.width >= 45.0
                && rect.width >= rect.height * 1.5
                && rect.width <= page.width_pt * 0.85
            {
                cells.push(rect);
                if cells.len() == MAX_CELLS {
                    return cells;
                }
            }
        }
    }
    cells
}

#[derive(Debug)]
struct Cell<'a> {
    rect: FillRect,
    text: Vec<&'a Label>,
}

fn table_blanks(cells: &[FillRect], labels: &[Label], page: &PdfFormPage) -> Vec<SuggestedField> {
    let cells: Vec<Cell<'_>> = cells
        .iter()
        .map(|rect| {
            let mut text: Vec<&Label> = labels
                .iter()
                .filter(|label| {
                    !label.text.trim().is_empty()
                        && overlap_area(*rect, label.rect) > 1.0
                        && label.rect.x >= rect.x - 1.0
                        && label.rect.x + label.rect.width <= rect.x + rect.width + 1.0
                        && label.rect.y + label.rect.height * 0.5 >= rect.y
                        && label.rect.y + label.rect.height * 0.5 <= rect.y + rect.height
                })
                .collect();
            // Prefer a grouped line over its constituent raw spans without expanding a
            // label into a neighbouring cell. Printed answers remain occupied text.
            text.sort_by(|a, b| b.rect.width.total_cmp(&a.rect.width));
            let mut unique: Vec<&Label> = Vec::new();
            for label in text {
                if !unique
                    .iter()
                    .any(|other| contains_rect(other.rect, label.rect, 1.5))
                {
                    unique.push(label);
                }
            }
            unique.sort_by(|a, b| {
                a.rect
                    .y
                    .total_cmp(&b.rect.y)
                    .then(a.rect.x.total_cmp(&b.rect.x))
            });
            Cell {
                rect: *rect,
                text: unique,
            }
        })
        .collect();
    let mut fields = Vec::new();
    for cell in &cells {
        let left = cells.iter().find(|other| {
            same_row(cell.rect, other.rect)
                && (other.rect.x + other.rect.width - cell.rect.x).abs() <= 2.0
        });
        if let Some(label) = inline_cell_label(cell) {
            let explicit = label.text.trim_end().ends_with([':', 'ः', '?', '？']);
            let known = generic_label(&label.text);
            let row_has_label = cells.iter().any(|other| {
                (other.rect.x - cell.rect.x).abs() > 2.0
                    && same_row(other.rect, cell.rect)
                    && inline_cell_label(other)
                        .is_some_and(|l| l.text.trim_end().ends_with([':', 'ः']))
            });
            let isolated_row = !cells.iter().any(|other| {
                (other.rect.y - cell.rect.y).abs() > 2.0
                    && (other.rect.x - cell.rect.x).abs() <= 2.0
                    && (other.rect.width - cell.rect.width).abs() <= 2.0
            });
            // Unpunctuated labels can follow a clear two-column label grid. This
            // handles short labels with imperfect source text mappings without
            // treating arbitrary populated value columns as writable whitespace.
            let contextual = left.is_some_and(|left| {
                inline_cell_label(left).is_some_and(|l| l.text.trim_end().ends_with([':', 'ः']))
            }) && cells.iter().any(|above| {
                (above.rect.x - cell.rect.x).abs() <= 2.0
                    && (above.rect.width - cell.rect.width).abs() <= 2.0
                    && (above.rect.y + above.rect.height - cell.rect.y).abs() <= 2.0
                    && inline_cell_label(above).is_some_and(|l| generic_label(&l.text))
            });
            // A short header such as "Name" above occupied/empty rows is not
            // itself an answer. An inline form label needs a clearer row pattern.
            if explicit || (known && (row_has_label || isolated_row)) || contextual {
                let right = cell.rect.x + cell.rect.width - 2.0;
                let x = label.rect.x + label.rect.width + 6.0;
                let rect = FillRect {
                    x,
                    y: cell.rect.y + 0.75,
                    width: right - x,
                    height: cell.rect.height - 1.5,
                };
                if rect.width >= 45.0 && rect.width >= cell.rect.width * 0.4 {
                    fields.push(suggestion(
                        page,
                        rect,
                        clean_label(&label.text),
                        FieldSource::TableCell,
                        if explicit { 0.88 } else { 0.74 },
                    ));
                }
            }
            continue;
        }
        if !cell.text.is_empty() {
            continue;
        }
        let above = cells
            .iter()
            .filter(|other| {
                (other.rect.x - cell.rect.x).abs() <= 2.0
                    && (other.rect.width - cell.rect.width).abs() <= 2.0
                    && other.rect.y + other.rect.height <= cell.rect.y + 1.0
                    && cell.rect.y - other.rect.y < 150.0
                    && other.text.len() == 1
            })
            .min_by(|a, b| a.rect.y.total_cmp(&b.rect.y));
        let row_label = left.and_then(|c| (c.text.len() == 1).then(|| c.text[0]));
        let column_label = above.map(|c| c.text[0]);
        if left.is_none() && !column_label.is_some_and(|l| generic_label(&l.text)) {
            continue;
        }
        let Some(label) = column_label.or(row_label) else {
            continue;
        };
        if !meaningful_label(&label.text)
            || manual_only(&label.text)
            || row_label.is_some_and(|l| manual_only(&l.text))
            || labels.iter().any(|l| {
                !l.text.trim().is_empty() && overlap_area(inset(cell.rect, 1.0), l.rect) > 1.0
            })
        {
            continue;
        }
        let pad_y = if cell.rect.height < 22.0 { 0.75 } else { 3.0 };
        let rect = FillRect {
            x: cell.rect.x + 3.0,
            y: cell.rect.y + pad_y,
            width: cell.rect.width - 6.0,
            height: cell.rect.height - 2.0 * pad_y,
        };
        fields.push(suggestion(
            page,
            rect,
            clean_label(&label.text),
            FieldSource::TableCell,
            0.70,
        ));
    }
    fields
}

fn same_row(a: FillRect, b: FillRect) -> bool {
    (a.y - b.y).abs() <= 2.0 && (a.height - b.height).abs() <= 2.0
}

fn contains_rect(outer: FillRect, inner: FillRect, tolerance: f32) -> bool {
    inner.x >= outer.x - tolerance
        && inner.y >= outer.y - tolerance
        && inner.x + inner.width <= outer.x + outer.width + tolerance
        && inner.y + inner.height <= outer.y + outer.height + tolerance
}

fn inline_cell_label<'a>(cell: &'a Cell<'a>) -> Option<&'a Label> {
    if cell.text.len() != 1 || cell.rect.height > 36.0 {
        return None;
    }
    let label = cell.text[0];
    let text = label.text.trim();
    if label.rect.x - cell.rect.x > 12.0
        || !meaningful_label(text)
        || manual_only(text)
        || text.chars().any(|c| c.is_numeric())
        || text.split_whitespace().count() > 4
        || text.len() > 120
        || text
            .trim_end_matches([':', 'ः', '?', '？'])
            .contains([':', 'ः', '?', '？'])
        || text.ends_with(['.', '।'])
    {
        return None;
    }
    Some(label)
}

/// Common short, unpunctuated labels. These are generic form vocabulary, never
/// a mapping to a particular document's fields, coordinates or answers.
fn generic_label(text: &str) -> bool {
    let text = clean_label(text).to_lowercase();
    let common = [
        "name",
        "address",
        "city",
        "state",
        "country",
        "date",
        "email",
        "e-mail",
        "phone",
        "telephone",
        "department",
        "ministry",
        "office",
        "position",
        "post",
        "title",
        "reason",
        "description",
        "notes",
        "comments",
        "duration",
        "quantity",
        "amount",
        "from",
        "to",
        "नाम",
        "ठेगाना",
        "पद",
        "दर्जा",
        "शाखा",
        "विभाग",
        "मन्त्रालय",
        "कार्यालय",
        "कारण",
        "विवरण",
        "मिति",
        "फोन",
        "ईमेल",
        "अवधि",
    ];
    text.split('/').any(|part| common.contains(&part.trim()))
}

fn label_below_blank(rect: FillRect, labels: &[Label]) -> bool {
    // A leader may be split into separate Tj/TJ spans. Use the grouped blank
    // line for caption exclusion, while preserving each span's precise geometry
    // when it really is a writable field.
    let rect = labels
        .iter()
        .filter(|label| {
            label
                .text
                .chars()
                .any(|c| matches!(c, '_' | '.' | '·' | '…'))
                && label
                    .text
                    .chars()
                    .all(|c| c.is_whitespace() || matches!(c, '_' | '.' | '·' | '…' | '\u{fffd}'))
                && overlap_area(rect, label.rect) > 1.0
        })
        .fold(rect, |line, label| {
            let x = line.x.min(label.rect.x);
            FillRect {
                x,
                width: (line.x + line.width).max(label.rect.x + label.rect.width) - x,
                ..line
            }
        });
    labels.iter().any(|label| {
        let overlap_x =
            (rect.x + rect.width).min(label.rect.x + label.rect.width) - rect.x.max(label.rect.x);
        meaningful_label(&label.text)
            && !label.text.chars().any(|c| matches!(c, '_' | '·' | '…'))
            && !label.text.contains("...")
            && label.rect.y >= rect.y + rect.height - 3.0
            && label.rect.y <= rect.y + rect.height + 14.0
            && overlap_x >= rect.width.min(label.rect.width) * 0.45
    })
}

fn page_rect(bbox: BBox, page: &PdfFormPage) -> FillRect {
    // Share the normalized top-left BBox convention used by selection/redaction.
    let bbox = BBox::clamped(bbox.x0, bbox.y0, bbox.x1, bbox.y1);
    FillRect {
        x: bbox.x0 * page.width_pt,
        y: bbox.y0 * page.height_pt,
        width: (bbox.x1 - bbox.x0) * page.width_pt,
        height: (bbox.y1 - bbox.y0) * page.height_pt,
    }
}

fn suggestion(
    page: &PdfFormPage,
    rect: FillRect,
    label: String,
    source: FieldSource,
    confidence: f32,
) -> SuggestedField {
    SuggestedField {
        id: String::new(),
        page_number: page.page_number,
        rect,
        label,
        confidence,
        source,
        multiline: rect.height > 36.0,
    }
}

fn nearby_label(rect: FillRect, labels: &[Label]) -> Option<String> {
    labels
        .iter()
        .filter_map(|label| {
            if !meaningful_label(&label.text) {
                return None;
            }
            // Do not shift a bare trailing unit word (e.g. `साल`, `महिना`, `गते`) that
            // belongs to a preceding blank onto the next blank to its right.
            if is_trailing_unit_label(&label.text) {
                let l_mid_y = label.rect.y + label.rect.height * 0.5;
                let follows_blank = labels.iter().any(|other| {
                    let o_mid_y = other.rect.y + other.rect.height * 0.5;
                    let is_leader = other
                        .text
                        .chars()
                        .any(|c| matches!(c, '_' | '.' | '·' | '…'));
                    is_leader
                        && (o_mid_y - l_mid_y).abs() <= 10.0
                        && other.rect.x + other.rect.width <= label.rect.x + 6.0
                        && label.rect.x - (other.rect.x + other.rect.width) <= 28.0
                });
                if follows_blank {
                    return None;
                }
            }
            let right = label.rect.x + label.rect.width;
            let bottom = label.rect.y + label.rect.height;
            let row_distance = ((label.rect.y + label.rect.height * 0.5) - (rect.y + 10.0)).abs();
            let score = if right <= rect.x + 2.0 && rect.x - right <= 160.0 && row_distance <= 18.0
            {
                rect.x - right + row_distance * 2.0
            } else if bottom <= rect.y + 2.0
                && rect.y - bottom <= 24.0
                && (label.rect.x - rect.x).abs() <= 30.0
            {
                25.0 + rect.y - bottom + (label.rect.x - rect.x).abs()
            } else {
                return None;
            };
            Some((score, clean_label(&label.text)))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, label)| label)
}

fn clean_label(text: &str) -> String {
    text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '_' | '.' | '·' | '…'))
        .trim_end_matches([':', 'ः', '?', '？'])
        .trim()
        .to_string()
}

fn meaningful_label(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    (2..=70).contains(&letters)
}

fn manual_only(label: &str) -> bool {
    let lower = label.to_lowercase();
    [
        "signature",
        "signed",
        "thumb",
        "fingerprint",
        "photo",
        "seal",
        "stamp",
        "checkbox",
        "choice",
        "check box",
        "tick",
        "initials",
        "हस्ताक्षर",
        "दस्तखत",
        "औंठा",
        "औँठा",
        "फोटो",
        "तस्बिर",
        "तस्वीर",
        "छाप",
        "चिन्ह",
        "चिह्न",
        "चिन्त्ह",
    ]
    .iter()
    .any(|term| lower.contains(term))
}

fn inset(r: FillRect, n: f32) -> FillRect {
    FillRect {
        x: r.x + n,
        y: r.y + n,
        width: (r.width - 2.0 * n).max(0.0),
        height: (r.height - 2.0 * n).max(0.0),
    }
}

fn overlap_area(a: FillRect, b: FillRect) -> f32 {
    ((a.x + a.width).min(b.x + b.width) - a.x.max(b.x)).max(0.0)
        * ((a.y + a.height).min(b.y + b.height) - a.y.max(b.y)).max(0.0)
}

fn overlap_fraction(a: FillRect, b: FillRect) -> f32 {
    overlap_area(a, b) / (a.width * a.height).min(b.width * b.height).max(1.0)
}

fn rect_on_page(r: FillRect, p: &PdfFormPage) -> bool {
    [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite())
        && r.x >= 0.0
        && r.y >= 0.0
        && r.width >= 30.0
        && r.height >= 12.0
        && r.x + r.width <= p.width_pt
        && r.y + r.height <= p.height_pt
}

fn number(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(v) => Some(*v as f32),
        Object::Real(v) => Some(*v),
        _ => None,
    }
}

fn numbers(objects: &[Object]) -> Option<Vec<f32>> {
    objects.iter().map(number).collect()
}

fn transform(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn compose(a: [f32; 6], b: [f32; 6]) -> [f32; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn inherited<'a>(doc: &'a Document, mut page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut visited = HashSet::new();
    while visited.len() < 64 && visited.insert(page) {
        let dict = doc.get_dictionary(page).ok()?;
        if let Ok(value) = dict.get(key) {
            return Some(value);
        }
        page = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    match object {
        Object::Reference(id) => doc.get_object(*id).ok(),
        _ => Some(object),
    }
}

fn plain_page_geometry(doc: &Document, id: ObjectId, page: &PdfFormPage) -> bool {
    let rect = |key: &[u8]| {
        inherited(doc, id, key)
            .and_then(|o| resolve(doc, o))
            .and_then(|o| o.as_array().ok())
            .and_then(|a| numbers(a))
    };
    let Some(media) = rect(b"MediaBox") else {
        return false;
    };
    let crop = rect(b"CropBox").unwrap_or_else(|| media.clone());
    let rotation = inherited(doc, id, b"Rotate")
        .and_then(|o| resolve(doc, o))
        .and_then(number)
        .unwrap_or(0.0);
    let unit = inherited(doc, id, b"UserUnit")
        .and_then(|o| resolve(doc, o))
        .and_then(number)
        .unwrap_or(1.0);
    media.len() == 4
        && crop == media
        && media[0].abs() < 0.01
        && media[1].abs() < 0.01
        && (media[2] - page.width_pt).abs() < 0.01
        && (media[3] - page.height_pt).abs() < 0.01
        && rotation.rem_euclid(360.0).abs() < 0.01
        && (unit - 1.0).abs() < 0.01
}

fn has_widgets(doc: &Document, id: ObjectId) -> bool {
    let Ok(page) = doc.get_dictionary(id) else {
        return false;
    };
    let Some(annotations) = page
        .get(b"Annots")
        .ok()
        .and_then(|o| resolve(doc, o))
        .and_then(|o| o.as_array().ok())
    else {
        return false;
    };
    annotations.iter().any(|a| {
        resolve(doc, a)
            .and_then(|o| o.as_dict().ok())
            .and_then(|d| d.get(b"Subtype").ok())
            .and_then(|o| o.as_name().ok())
            == Some(b"Widget")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Dictionary, Stream, dictionary};

    fn synthetic_pdf(streams: &[&str]) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
            "Encoding" => "WinAnsiEncoding",
        });
        let mut kids = Vec::new();
        for stream in streams {
            let contents =
                doc.add_object(Stream::new(Dictionary::new(), stream.as_bytes().to_vec()));
            let page = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {"Font" => dictionary! {"F1" => font}},
                "Contents" => contents,
            });
            kids.push(Object::Reference(page));
        }
        doc.objects.insert(
            pages_id,
            dictionary! {
                "Type" => "Pages", "Kids" => kids.clone(), "Count" => kids.len() as i64,
            }
            .into(),
        );
        let root = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
        doc.trailer.set("Root", root);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn identifies_printed_blanks_without_treating_prose_ellipsis_as_a_field() {
        let bytes = synthetic_pdf(&[
            "BT /F1 12 Tf 50 700 Td (Name: ____________________) Tj ET\n\
             BT /F1 12 Tf 50 650 Td (A sentence... continues normally.) Tj ET",
        ]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 1, "{:#?}", result.fields);
        assert_eq!(result.fields[0].label, "Name");
        assert_eq!(result.fields[0].source, FieldSource::PrintedBlank);
        assert!(result.fields[0].rect.x > 75.0);
    }

    #[test]
    fn a_positioning_gap_between_label_and_dots_is_not_treated_as_text_width() {
        let bytes = synthetic_pdf(&["BT /F1 12 Tf 50 700 Td (City:) Tj ET\n\
             BT /F1 12 Tf 140 700 Td (........................................) Tj ET"]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 1, "{:#?}", result.fields);
        assert_eq!(result.fields[0].label, "City");
        assert!((result.fields[0].rect.x - 140.0).abs() < 0.01);
    }

    #[test]
    fn detects_empty_rules_and_boxes_but_leaves_manual_marks_and_decoration_alone() {
        let bytes = synthetic_pdf(&["BT /F1 12 Tf 50 700 Td (Name:) Tj ET\n\
             140 697 m 500 697 l S\n\
             BT /F1 12 Tf 50 620 Td (Notes:) Tj ET\n\
             140 560 360 70 re S\n\
             BT /F1 12 Tf 50 480 Td (Signature:) Tj ET\n\
             140 477 m 500 477 l S\n\
             BT /F1 12 Tf 450 430 Td (Photo) Tj ET\n\
             450 335 80 80 re S\n\
             35 35 542 720 re S\n\
             140 300 12 12 re S\n\
             BT /F1 12 Tf 50 320 Td (Choice:) Tj ET\n\
             140 260 70 70 re S"]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 2, "{:#?}", result.fields);
        assert_eq!(result.fields[0].label, "Name");
        assert_eq!(result.fields[1].label, "Notes");
        assert!(result.fields[1].multiline);
    }

    #[test]
    fn blank_or_scanned_page_does_not_produce_invented_fields() {
        let bytes = synthetic_pdf(&["0.95 g 0 0 612 792 re f"]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert!(result.fields.is_empty());
        assert!(result.warnings.iter().any(|w| w.contains("manual")));
    }

    #[test]
    fn field_ids_are_stable_and_distinct_across_pages() {
        let stream = "BT /F1 12 Tf 50 700 Td (City: ____________________) Tj ET";
        let bytes = synthetic_pdf(&[stream, stream]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.pages.len(), 2);
        assert_eq!(result.fields.len(), 2);
        assert_eq!(result.fields[0].id, "page-1-field-1");
        assert_eq!(result.fields[1].id, "page-2-field-1");
        assert_eq!(result, inspect_form_fields(&bytes).unwrap());
    }

    #[test]
    fn vector_detection_handles_saved_translated_graphics_state() {
        let bytes = synthetic_pdf(&["BT /F1 12 Tf 50 700 Td (Name:) Tj ET\n\
             q 1 0 0 1 140 697 cm 0 0 m 360 0 l S Q"]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 1, "{:#?}", result.fields);
        assert!((result.fields[0].rect.x - 140.0).abs() < 0.01);
        assert!((result.fields[0].rect.y - 76.0).abs() < 0.01);
    }

    #[test]
    fn clipped_rules_are_not_suggested_and_restoring_state_resumes_detection() {
        let bytes = synthetic_pdf(&["BT /F1 12 Tf 50 700 Td (Name:) Tj ET\n\
             q 0 0 10 10 re W n 140 697 m 500 697 l S Q\n\
             BT /F1 12 Tf 50 650 Td (City:) Tj ET\n\
             140 647 m 500 647 l S"]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 1, "{:#?}", result.fields);
        assert_eq!(result.fields[0].label, "City");
    }

    #[test]
    fn rotated_vector_pages_are_skipped_with_an_explanation() {
        let bytes = synthetic_pdf(&["BT /F1 12 Tf 50 700 Td (Name:) Tj ET 140 697 m 500 697 l S"]);
        let mut doc = Document::load_mem(&bytes).unwrap();
        let page_id = doc.get_pages()[&1];
        doc.get_dictionary_mut(page_id).unwrap().set("Rotate", 90);
        let mut rotated = Vec::new();
        doc.save_to(&mut rotated).unwrap();
        let result = inspect_form_fields(&rotated).unwrap();
        assert!(result.fields.is_empty());
        assert!(result.warnings.iter().any(|w| w.contains("rotated")));
    }

    #[test]
    fn interactive_widgets_are_reported_but_not_suggested() {
        let bytes = synthetic_pdf(&[""]);
        let mut doc = Document::load_mem(&bytes).unwrap();
        let page_id = doc.get_pages()[&1];
        let widget = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "Rect" => vec![140.into(), 680.into(), 500.into(), 705.into()],
            "T" => Object::string_literal("Example field"),
        });
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(widget)]);
        let mut source = Vec::new();
        doc.save_to(&mut source).unwrap();
        let result = inspect_form_fields(&source).unwrap();
        assert!(result.fields.is_empty());
        assert!(result.warnings.iter().any(|w| w.contains("widgets")));
    }

    fn filled_grid(xs: &[f32], ys: &[f32]) -> String {
        let mut stream = String::new();
        for &y in ys {
            stream.push_str(&format!(
                "{} {} {} 0.5 re f\n",
                xs[0],
                792.0 - y,
                xs[xs.len() - 1] - xs[0]
            ));
        }
        for &x in xs {
            stream.push_str(&format!(
                "{x} {} 0.5 {} re f\n",
                792.0 - ys[ys.len() - 1],
                ys[ys.len() - 1] - ys[0]
            ));
        }
        stream
    }

    #[test]
    fn reconstructs_compact_label_cells_from_filled_table_rules() {
        let mut stream = filled_grid(&[40.0, 290.0, 540.0], &[60.0, 75.0, 90.0]);
        stream.push_str(
            "BT /F1 9 Tf 48 721 Td (Name:) Tj ET\n\
            BT /F1 9 Tf 298 721 Td (Department) Tj ET\n\
            BT /F1 9 Tf 48 706 Td (Role:) Tj ET\n\
            BT /F1 9 Tf 298 706 Td (Unit) Tj ET",
        );
        let result = inspect_form_fields(&synthetic_pdf(&[&stream])).unwrap();
        assert_eq!(result.fields.len(), 4, "{:#?}", result.fields);
        for (field, label) in result
            .fields
            .iter()
            .zip(["Name", "Department", "Role", "Unit"])
        {
            assert_eq!(field.label, label);
            assert_eq!(field.source, FieldSource::TableCell);
            assert!(field.rect.height >= 12.0 && field.rect.height < 15.0);
            assert!(field.rect.width > 150.0);
        }
        assert!(result.fields[0].rect.x > 75.0);
        assert!(result.fields[1].rect.x > 350.0);
        assert!(result.fields[2].rect.y >= 75.0);
    }

    #[test]
    fn table_suggestions_exclude_filled_values_and_manual_columns() {
        let mut stream = filled_grid(&[40.0, 180.0, 320.0, 460.0], &[60.0, 84.0, 108.0, 132.0]);
        stream.push_str(
            "BT /F1 10 Tf 48 716 Td (Topic) Tj ET\n\
            BT /F1 10 Tf 188 716 Td (Reply) Tj ET\n\
            BT /F1 10 Tf 328 716 Td (Signature) Tj ET\n\
            BT /F1 10 Tf 48 692 Td (First item) Tj ET\n\
            BT /F1 10 Tf 48 668 Td (Second item) Tj ET\n\
            BT /F1 10 Tf 188 668 Td (Already answered) Tj ET",
        );
        let result = inspect_form_fields(&synthetic_pdf(&[&stream])).unwrap();
        assert_eq!(result.fields.len(), 1, "{:#?}", result.fields);
        let field = &result.fields[0];
        assert_eq!(field.label, "Reply");
        assert!(field.rect.x > 180.0 && field.rect.x + field.rect.width < 320.0);
        assert!(field.rect.y > 84.0 && field.rect.y + field.rect.height < 108.0);
    }

    #[test]
    fn occupied_label_value_cells_are_not_treated_as_unused_right_space() {
        let mut stream = filled_grid(&[40.0, 290.0, 540.0], &[60.0, 84.0, 108.0]);
        stream.push_str(
            "BT /F1 10 Tf 48 716 Td (Name: Demo Applicant) Tj ET\n\
            BT /F1 10 Tf 298 716 Td (City: Example City) Tj ET\n\
            BT /F1 10 Tf 48 692 Td (Name:) Tj ET\n\
            BT /F1 10 Tf 150 692 Td (Demo Applicant) Tj ET\n\
            BT /F1 10 Tf 298 692 Td (London) Tj ET",
        );
        let result = inspect_form_fields(&synthetic_pdf(&[&stream])).unwrap();
        assert!(result.fields.is_empty(), "{:#?}", result.fields);
    }

    #[test]
    fn accepts_closed_line_cells_under_a_saved_transform() {
        let bytes = synthetic_pdf(&["BT /F1 10 Tf 58 712 Td (City:) Tj ET\n\
            q 1 0 0 1 50 690 cm\n\
            0 0 m 240 0 l 240 32 l 0 32 l h S Q"]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 1, "{:#?}", result.fields);
        assert_eq!(result.fields[0].source, FieldSource::TableCell);
        assert!(result.fields[0].rect.x >= 90.0);
        assert!(result.fields[0].rect.y > 62.0);
        assert!(result.fields[0].rect.x + result.fields[0].rect.width < 290.0);
    }

    #[test]
    fn labels_below_a_blank_do_not_turn_signature_lines_into_answer_fields() {
        let bytes = synthetic_pdf(&[
            "BT /F1 12 Tf 50 700 Td (Name: ____________________) Tj ET\n\
            BT /F1 12 Tf 50 650 Td (Reviewed) Tj ET\n\
            BT /F1 12 Tf 140 630 Td (................................) Tj ET\n\
            BT /F1 12 Tf 150 614 Td (Approved by) Tj ET",
        ]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 1, "{:#?}", result.fields);
        assert_eq!(result.fields[0].label, "Name");
    }

    #[test]
    fn table_headers_and_populated_rows_are_kept_out_of_suggested_regions() {
        let mut stream = filled_grid(&[40.0, 270.0, 500.0], &[60.0, 84.0, 108.0, 132.0]);
        stream.push_str(
            "BT /F1 10 Tf 48 716 Td (Name) Tj ET\n\
            BT /F1 10 Tf 278 716 Td (City) Tj ET\n\
            BT /F1 10 Tf 48 692 Td (Demo Applicant) Tj ET\n\
            BT /F1 10 Tf 278 692 Td (Example City) Tj ET",
        );
        let result = inspect_form_fields(&synthetic_pdf(&[&stream])).unwrap();
        assert_eq!(result.fields.len(), 2, "{:#?}", result.fields);
        assert_eq!(result.fields[0].label, "Name");
        assert_eq!(result.fields[1].label, "City");
        assert!(
            result
                .fields
                .iter()
                .all(|field| field.rect.y > 108.0 && field.rect.y + field.rect.height < 132.0)
        );
    }

    #[test]
    fn a_caption_below_fragmented_dots_excludes_the_whole_manual_line() {
        let bytes = synthetic_pdf(&["BT /F1 10 Tf 95 706 Td (Review) Tj ET\n\
            BT /F1 10 Tf 95 690 Td (............) Tj ET\n\
            BT /F1 10 Tf 167 690 Td (............) Tj ET\n\
            BT /F1 10 Tf 132 675 Td (Approver) Tj ET"]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert!(result.fields.is_empty(), "{:#?}", result.fields);
    }

    #[test]
    fn a_following_form_row_is_not_mistaken_for_a_signature_caption() {
        let bytes = synthetic_pdf(&[
            "BT /F1 10 Tf 50 700 Td (First item power: ________) Tj ET\n\
            BT /F1 10 Tf 50 679 Td (Other item power: ________) Tj ET\n\
            BT /F1 10 Tf 50 658 Td (Third item power: ________) Tj ET",
        ]);
        let result = inspect_form_fields(&bytes).unwrap();
        assert_eq!(result.fields.len(), 3, "{:#?}", result.fields);
        assert!(
            result
                .fields
                .iter()
                .all(|f| f.source == FieldSource::PrintedBlank)
        );
    }

    #[test]
    fn bridges_spaced_dotted_leader_runs_into_one_field() {
        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let spans = vec![
            Label {
                rect: FillRect {
                    x: 50.0,
                    y: 100.0,
                    width: 240.0,
                    height: 14.0,
                },
                text: "Address: . . . . . . . . . . . . . . .".to_owned(),
            },
            Label {
                rect: FillRect {
                    x: 50.0,
                    y: 140.0,
                    width: 240.0,
                    height: 14.0,
                },
                text: "Name: ........ ........ ........ ..".to_owned(),
            },
        ];
        let found = printed_blanks(&spans, &spans, &spans, &page);
        assert_eq!(found.len(), 2, "{found:#?}");
        assert_eq!(found[0].label, "Address");
        assert!(found[0].rect.width > 120.0, "got width {}", found[0].rect.width);
        assert_eq!(found[1].label, "Name");
        assert!(found[1].rect.width > 150.0, "got width {}", found[1].rect.width);
    }

    #[test]
    fn detects_borderless_numbered_table_as_individual_cells() {
        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let span = |x: f32, y: f32, w: f32, h: f32, text: &str| Label {
            rect: FillRect {
                x,
                y,
                width: w,
                height: h,
            },
            text: text.to_owned(),
        };
        let spans = vec![
            span(50.0, 430.0, 40.0, 14.0, "Name"),
            span(250.0, 430.0, 35.0, 14.0, "Age"),
            span(320.0, 430.0, 55.0, 14.0, "Address"),
            span(50.0, 456.0, 16.0, 14.0, "१)"),
            span(50.0, 478.0, 16.0, 14.0, "२)"),
            span(50.0, 500.0, 16.0, 14.0, "३)"),
        ];
        let cells = borderless_numbered_tables(&spans, &spans, &page);
        assert_eq!(cells.len(), 9, "{cells:#?}");
        assert_eq!(cells[0].label, "Name (१)");
        assert_eq!(cells[1].label, "Age (१)");
        assert_eq!(cells[2].label, "Address (१)");
        assert_eq!(cells[8].label, "Address (३)");
        assert!(cells.iter().all(|c| c.source == FieldSource::TableCell));
    }

    #[test]
    fn short_words_without_a_dependent_sign_keep_their_spaces() {
        // Real word boundaries between short words: `र म`, `पट्ट ङ`, `क ख ग`.
        for raw in ["/ d", "k\u{a7} \u{aa}", "s v u"] {
            assert_eq!(collapse_kerning_spaces(raw, "ABCDEF+Preeti"), raw);
        }
        // A token that starts with a dependent sign proves the span is kerning-split.
        assert_eq!(collapse_kerning_spaces("s d f", "Preeti"), "sdf");
        assert_eq!(collapse_kerning_spaces("s { d", "Preeti"), "s{d");
        // The pre-base `l` (ि) starts words, so it is not evidence.
        assert_eq!(collapse_kerning_spaces("/ lg", "Preeti"), "/ lg");
    }

    #[test]
    fn collapses_preeti_kerning_spaces_and_detects_standalone_numbered_rows() {
        assert_eq!(collapse_kerning_spaces("g fd", "BCDFEE+Preeti"), "gfd");
        assert_eq!(collapse_kerning_spaces("p d ]/", "Preeti"), "pd]/");
        assert_eq!(collapse_kerning_spaces("afa 's f ] g fd M", "Preeti"), "afa'sf] gfdM");
        assert_eq!(collapse_kerning_spaces("Hello world", "Helvetica"), "Hello world");

        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let span = |x: f32, y: f32, w: f32, h: f32, text: &str| Label {
            rect: FillRect {
                x,
                y,
                width: w,
                height: h,
            },
            text: text.to_owned(),
        };
        let spans = vec![
            span(50.0, 190.0, 18.0, 14.0, "(१)"),
            span(50.0, 206.0, 18.0, 14.0, "(२)"),
            span(50.0, 222.0, 18.0, 14.0, "(३)"),
        ];
        let rows = borderless_numbered_tables(&spans, &spans, &page);
        assert_eq!(rows.len(), 3, "{rows:#?}");
        assert_eq!(rows[0].label, "बुँदा (१)");
        assert_eq!(rows[1].label, "बुँदा (२)");
        assert_eq!(rows[2].label, "बुँदा (३)");
        assert!(rows[0].rect.width > 450.0);
    }

    #[test]
    fn detects_trailing_colon_dash_after_dotted_leader_and_shifts_dot_box_right() {
        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let geom = vec![Label {
            rect: FillRect {
                x: 60.0,
                y: 268.0,
                width: 370.0,
                height: 14.0,
            },
            text: "हालमा मेरो बसोबास भएको ठाउँः .................... मेरो ना.प्र.नं. :–".into(),
        }];
        let printed = printed_blanks(&geom, &geom, &geom, &page);
        assert_eq!(printed.len(), 1);
        assert!(
            printed[0].rect.x > 190.0,
            "expected weighted dot-box start past label tail, got {}",
            printed[0].rect.x
        );
        let trailing = colon_trailing_blanks(&geom, &geom, &page);
        assert_eq!(trailing.len(), 1);
        assert!(
            trailing[0].label.contains("ना.प्र.नं"),
            "expected trailing label 'ना.प्र.नं', got {:?}",
            trailing[0].label
        );
    }

    #[test]
    fn detects_midline_colon_dash_blanks_without_false_positives_on_prose() {
        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let span = |x: f32, y: f32, w: f32, h: f32, text: &str| Label {
            rect: FillRect {
                x,
                y,
                width: w,
                height: h,
            },
            text: text.to_owned(),
        };
        let spans = vec![
            // Two mid-line blanks plus a trailing blank in one span
            span(
                40.0,
                120.0,
                460.0,
                14.0,
                "नाम :-                थर :-                उमेर :-",
            ),
            // Prose with danda and tight inline :- must not produce false blanks
            span(
                40.0,
                160.0,
                460.0,
                14.0,
                "यो नियम:-१ अनुसार लागू हुनेछ।",
            ),
            // Leader after :- is handled by printed_blanks, not midline_colon_dash_blanks
            span(
                40.0,
                200.0,
                360.0,
                14.0,
                "जिल्ला :- ........ ठेगानाः–",
            ),
        ];
        let found = colon_trailing_blanks(&spans, &spans, &page);
        let labels: Vec<&str> = found.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(labels, vec!["नाम", "थर", "उमेर", "ठेगाना"], "{found:#?}");
        assert!(found[0].rect.x < found[1].rect.x);
        assert!(found[1].rect.x < found[2].rect.x);
    }

    #[test]
    fn avoids_shifting_nepali_trailing_unit_labels_across_blanks() {
        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let span = |x: f32, y: f32, w: f32, h: f32, text: &str| Label {
            rect: FillRect {
                x,
                y,
                width: w,
                height: h,
            },
            text: text.to_owned(),
        };

        // Single-span date pattern
        let single = vec![span(
            40.0,
            100.0,
            460.0,
            14.0,
            "जन्म मिति: .......... साल .......... महिना .......... गते",
        )];
        let single_found = printed_blanks(&single, &single, &single, &page);
        let single_labels: Vec<&str> = single_found.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(
            single_labels,
            vec!["जन्म मिति (साल)", "महिना", "गते"],
            "{single_found:#?}"
        );

        // Separate-span date pattern
        let separate = vec![
            span(40.0, 140.0, 60.0, 14.0, "जन्म मिति:"),
            span(108.0, 140.0, 65.0, 14.0, ".........."),
            span(180.0, 140.0, 26.0, 14.0, "साल"),
            span(212.0, 140.0, 65.0, 14.0, ".........."),
            span(282.0, 140.0, 36.0, 14.0, "महिना"),
            span(324.0, 140.0, 65.0, 14.0, ".........."),
            span(395.0, 140.0, 26.0, 14.0, "गते"),
        ];
        let sep_found = printed_blanks(&separate, &separate, &separate, &page);
        let sep_labels: Vec<&str> = sep_found.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(
            sep_labels,
            vec!["जन्म मिति (साल)", "महिना", "गते"],
            "{sep_found:#?}"
        );

        // Latin trailing units (District / Province)
        let latin = vec![span(
            40.0,
            180.0,
            400.0,
            14.0,
            "............ District ............ Province",
        )];
        let latin_found = printed_blanks(&latin, &latin, &latin, &page);
        let latin_labels: Vec<&str> = latin_found.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(latin_labels, vec!["District", "Province"], "{latin_found:#?}");
    }

    #[test]
    fn disambiguates_duplicate_labels_on_the_same_page() {
        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let rect = |y: f32| FillRect {
            x: 100.0,
            y,
            width: 120.0,
            height: 18.0,
        };
        let mut fields = vec![
            suggestion(&page, rect(100.0), "थर".into(), FieldSource::PrintedBlank, 0.72),
            suggestion(&page, rect(130.0), "मिति".into(), FieldSource::PrintedBlank, 0.72),
            suggestion(&page, rect(160.0), "थर".into(), FieldSource::PrintedBlank, 0.72),
            suggestion(&page, rect(190.0), "थर (2)".into(), FieldSource::PrintedBlank, 0.72),
            suggestion(&page, rect(220.0), "थर".into(), FieldSource::PrintedBlank, 0.72),
            suggestion(&page, rect(250.0), "नाम".into(), FieldSource::PrintedBlank, 0.72),
        ];
        disambiguate_duplicate_labels(&mut fields);
        let labels: Vec<&str> = fields.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["थर", "मिति", "थर (3)", "थर (2)", "थर (4)", "नाम"],
            "{fields:#?}"
        );
    }

    #[test]
    fn recognizes_pure_and_spaced_underscore_runs_as_blanks() {
        let page = PdfFormPage {
            page_number: 1,
            width_pt: 595.0,
            height_pt: 842.0,
        };
        let span = |x: f32, y: f32, w: f32, h: f32, text: &str| Label {
            rect: FillRect {
                x,
                y,
                width: w,
                height: h,
            },
            text: text.to_owned(),
        };
        let spans = vec![
            span(40.0, 100.0, 60.0, 14.0, "Name:"),
            span(110.0, 100.0, 80.0, 14.0, "_ _ _ _ _"),
            span(40.0, 140.0, 320.0, 14.0, "First: _______   Last: _ _ _ _"),
        ];
        let found = printed_blanks(&spans, &spans, &spans, &page);
        let labels: Vec<&str> = found.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(labels, vec!["Name", "First", "Last"], "{found:#?}");
        assert!(found[0].rect.width >= 30.0);
        assert!(found[1].rect.width >= 30.0);
        assert!(found[2].rect.width >= 30.0);
    }
}
