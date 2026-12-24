use crate::a11y;
use crate::api;
use crate::share_state;
use akshar_types::{BBox, BlockDto, CmapHealth, FontAuditEntry, PageDetail};
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::collections::HashSet;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

pub const GITHUB_ISSUES_NEW_BASE: &str = "https://github.com/prasincs/akshar/issues/new";
pub const GITHUB_ISSUE_TEMPLATE: &str = "rendering-bug.yml";
pub const GITHUB_ISSUE_LABELS: &str = "bug,rendering-report";
pub const MAX_GITHUB_URL_LEN: usize = 6500;
pub const SCREENSHOT_PASTE_HINT: &str = "<!-- Press Cmd+V (macOS) or Ctrl+V (Windows/Linux) here to paste the redacted PNG already copied to your clipboard, or drag-and-drop the downloaded PNG. If this is a PDF-specific artifact, attaching a redacted or public-domain sample PDF is strongly encouraged (never attach private/unredacted PDFs). -->";

pub const ISSUE_CATEGORIES: &[&str] = &[
    "Word Spacing / Joined Words",
    "Mixed-Data Table / Multi-Column Layout",
    "Broken CMap / Kalimati / Unmapped Glyphs",
    "Legacy Font Transcoding (Preeti/Kantipur/Himali/PCS)",
    "Bold / Alignment / PDF Export Fidelity",
    "Other Rendering Issue",
];

/// Normalized redaction rectangle in page space (`0.0..=1.0`, top-left origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RedactionRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl RedactionRect {
    pub fn clamped(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self {
            x0: x0.min(x1).clamp(0.0, 1.0),
            y0: y0.min(y1).clamp(0.0, 1.0),
            x1: x0.max(x1).clamp(0.0, 1.0),
            y1: y0.max(y1).clamp(0.0, 1.0),
        }
    }

    pub fn width(self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    pub fn is_non_trivial(self) -> bool {
        self.width() >= 0.004 && self.height() >= 0.004
    }
}

/// Pure-Rust inputs used to format diagnostics, Markdown reports, and pre-filled GitHub URLs.
/// Explicit state machine for loading the page screenshot onto the redaction canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasImageState {
    WaitingForUrl,
    Loading,
    Ready { width: u32, height: u32 },
    Failed(String),
}

impl CanvasImageState {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }
}

/// Explicit state machine for an active pointer drag on the redaction canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DragState {
    Idle,
    Dragging {
        pointer_id: i32,
        start: (f32, f32),
        current: (f32, f32),
    },
}

impl DragState {
    pub fn active_rect(&self) -> Option<RedactionRect> {
        match *self {
            Self::Idle => None,
            Self::Dragging { start, current, .. } => {
                Some(RedactionRect::clamped(start.0, start.1, current.0, current.1))
            }
        }
    }

    /// Commit an active drag only when the matching pointer completes via `pointerup`.
    pub fn commit(&mut self, pointer_id: i32, end_pt: Option<(f32, f32)>) -> Option<RedactionRect> {
        match *self {
            Self::Dragging {
                pointer_id: active_id,
                start,
                current,
            } if active_id == pointer_id => {
                let end = end_pt.unwrap_or(current);
                *self = Self::Idle;
                let rect = RedactionRect::clamped(start.0, start.1, end.0, end.1);
                rect.is_non_trivial().then_some(rect)
            }
            _ => None,
        }
    }

    /// Discard an active drag without creating a redaction box (used on `pointercancel` / `lostpointercapture`).
    pub fn cancel(&mut self, pointer_id: i32) {
        if let Self::Dragging {
            pointer_id: active_id,
            ..
        } = *self
            && active_id == pointer_id
        {
            *self = Self::Idle;
        }
    }
}

/// Enforce the hard privacy invariant: never emit extracted/edited block text when both
/// text-inclusion toggles are off or when no blocks are selected, regardless of manual edits.
pub fn resolve_scrubbed_blocks_text(
    selected_blocks: &[BlockDto],
    include_unicode_text: bool,
    include_raw_text: bool,
    manual_text: Option<&str>,
) -> Option<String> {
    if (!include_unicode_text && !include_raw_text) || selected_blocks.is_empty() {
        return None;
    }
    match manual_text {
        Some(custom) => Some(custom.to_string()),
        None => Some(build_blocks_preview_text(
            selected_blocks,
            include_unicode_text,
            include_raw_text,
        )),
    }
}

#[derive(Debug, Clone)]
pub struct IssueReportInput {
    pub category: String,
    pub title: String,
    pub summary: String,
    pub page_number: usize,
    pub extraction_mode: String,
    pub runtime_mode: String,
    pub app_version: String,
    pub font_audit: Vec<FontAuditEntry>,
    pub selected_blocks: Vec<BlockDto>,
    pub include_font_diagnostics: bool,
    pub include_unicode_text: bool,
    pub include_raw_text: bool,
    pub scrubbed_blocks_text: Option<String>,
    pub redaction_count: usize,
    pub cropped_to_selection: bool,
    pub source_url: Option<String>,
}

/// Map CSS pointer coordinates (`client`) over a displayed `<canvas>`
/// to normalized `[0.0, 1.0]` intrinsic canvas coordinates.
pub fn map_client_coords_to_normalized(
    client: (f64, f64),
    rect_origin: (f64, f64),
    css_size: (f64, f64),
    nat_size: (u32, u32),
) -> Option<(f32, f32)> {
    let (client_x, client_y) = client;
    let (rect_left, rect_top) = rect_origin;
    let (css_w, css_h) = css_size;
    let (nat_w, nat_h) = nat_size;
    if css_w <= 0.0 || css_h <= 0.0 || nat_w == 0 || nat_h == 0 {
        return None;
    }
    let nat_wf = f64::from(nat_w);
    let nat_hf = f64::from(nat_h);
    let scale_x = nat_wf / css_w;
    let scale_y = nat_hf / css_h;
    let px_x = (client_x - rect_left) * scale_x;
    let px_y = (client_y - rect_top) * scale_y;
    let nx = (px_x / nat_wf).clamp(0.0, 1.0) as f32;
    let ny = (px_y / nat_hf).clamp(0.0, 1.0) as f32;
    Some((nx, ny))
}

/// Compute up to 4 non-overlapping blackout rectangles covering everything outside
/// the union bounding box of `selected_bboxes` (expanded by `margin`).
pub fn compute_redact_outside_rects(selected_bboxes: &[BBox], margin: f32) -> Vec<RedactionRect> {
    if selected_bboxes.is_empty() {
        return Vec::new();
    }
    let m = margin.clamp(0.0, 0.25);
    let mut min_x = 1.0f32;
    let mut min_y = 1.0f32;
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    for b in selected_bboxes {
        let clamped = BBox::clamped(b.x0, b.y0, b.x1, b.y1);
        min_x = min_x.min(clamped.x0);
        min_y = min_y.min(clamped.y0);
        max_x = max_x.max(clamped.x1);
        max_y = max_y.max(clamped.y1);
    }

    let keep_x0 = (min_x - m).clamp(0.0, 1.0);
    let keep_y0 = (min_y - m).clamp(0.0, 1.0);
    let keep_x1 = (max_x + m).clamp(0.0, 1.0);
    let keep_y1 = (max_y + m).clamp(0.0, 1.0);

    const EPS: f32 = 1e-4;
    let mut rects = Vec::with_capacity(4);
    if keep_y0 > EPS {
        rects.push(RedactionRect::clamped(0.0, 0.0, 1.0, keep_y0));
    }
    if keep_y1 < 1.0 - EPS {
        rects.push(RedactionRect::clamped(0.0, keep_y1, 1.0, 1.0));
    }
    if keep_x0 > EPS && keep_y1 > keep_y0 + EPS {
        rects.push(RedactionRect::clamped(0.0, keep_y0, keep_x0, keep_y1));
    }
    if keep_x1 < 1.0 - EPS && keep_y1 > keep_y0 + EPS {
        rects.push(RedactionRect::clamped(keep_x1, keep_y0, 1.0, keep_y1));
    }
    rects
}

/// Compute the padded union rectangle around `selected_bboxes` for cropped PNG export.
pub fn compute_crop_rect(selected_bboxes: &[BBox], padding: f32) -> Option<RedactionRect> {
    if selected_bboxes.is_empty() {
        return None;
    }
    let p = padding.clamp(0.0, 0.25);
    let mut min_x = 1.0f32;
    let mut min_y = 1.0f32;
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    for b in selected_bboxes {
        let clamped = BBox::clamped(b.x0, b.y0, b.x1, b.y1);
        min_x = min_x.min(clamped.x0);
        min_y = min_y.min(clamped.y0);
        max_x = max_x.max(clamped.x1);
        max_y = max_y.max(clamped.y1);
    }
    Some(RedactionRect::clamped(
        min_x - p,
        min_y - p,
        max_x + p,
        max_y + p,
    ))
}

#[inline]
fn is_ascii_or_devanagari_digit(c: char) -> bool {
    c.is_ascii_digit() || ('०'..='९').contains(&c)
}

#[inline]
fn is_number_connector(c: char) -> bool {
    matches!(c, '/' | '-' | '.' | ',' | ':' | '–' | '—')
}

/// Replace digit runs (both ASCII `0-9` and Devanagari `०-९`), including joined date,
/// phone, ID, and currency digit sequences, with `[REDACTED]`.
pub fn mask_numbers_and_dates(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < len {
        if is_ascii_or_devanagari_digit(chars[i]) {
            let mut j = i + 1;
            while j < len {
                if is_ascii_or_devanagari_digit(chars[j]) {
                    j += 1;
                } else if j + 1 < len
                    && is_number_connector(chars[j])
                    && is_ascii_or_devanagari_digit(chars[j + 1])
                {
                    j += 2;
                } else {
                    break;
                }
            }
            out.push_str("[REDACTED]");
            i = j;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }

    out
}

/// Build the default user-editable scrubbed text preview for the selected blocks.
pub fn build_blocks_preview_text(
    blocks: &[BlockDto],
    include_unicode_text: bool,
    include_raw_text: bool,
) -> String {
    if blocks.is_empty() || (!include_unicode_text && !include_raw_text) {
        return String::new();
    }

    let mut sections = Vec::with_capacity(blocks.len());
    for b in blocks {
        let mut lines = Vec::new();
        let bold_tag = if b.style.bold { ", bold" } else { "" };
        lines.push(format!(
            "[Block #{} | font: {} | conf: {:.2} | {:.1}pt {}{}]",
            b.block_order + 1,
            b.font_name,
            b.confidence_score,
            b.style.font_size_pt,
            b.style.align.as_str(),
            bold_tag
        ));
        if include_unicode_text {
            lines.push(format!("Unicode: {}", b.current_unicode_text));
        }
        if include_raw_text {
            lines.push(format!("Raw PDF span: {}", b.raw_text));
        }
        sections.push(lines.join("\n"));
    }

    sections.join("\n\n")
}

fn cmap_health_label(health: CmapHealth) -> &'static str {
    match health {
        CmapHealth::Ok => "ok",
        CmapHealth::MissingToUnicodeRepaired => "missing_to_unicode_repaired",
        CmapHealth::PartialToUnicodeRepaired => "partial_to_unicode_repaired",
        CmapHealth::UnresolvedCids => "unresolved_cids",
    }
}

/// Format structured diagnostics for the GitHub issue `diagnostics` field.
pub fn format_diagnostics(input: &IssueReportInput) -> String {
    let mut parts = Vec::new();

    if let Some(raw_url) = input.source_url.as_deref()
        && let Ok(valid_url) = share_state::validate_public_pdf_url(raw_url)
    {
        let repro_url = share_state::build_share_url(
            share_state::PUBLIC_PLAYGROUND_BASE_URL,
            &valid_url,
            Some(input.page_number),
            None,
        );
        parts.push(format!(
            "- **Public PDF URL:** {valid_url}\n- **1-Click Repro Link (akshar Wasm):** [Open Page {} in akshar]({repro_url})",
            input.page_number
        ));
    }

    parts.push(format!(
        "- **Runtime:** {}\n- **Version:** {}\n- **Page:** {}\n- **Extraction mode:** {}\n- **Selected blocks:** {}\n- **Screenshot:** {} ({} redaction box(es) applied)",
        input.runtime_mode,
        input.app_version,
        input.page_number,
        input.extraction_mode,
        input.selected_blocks.len(),
        if input.cropped_to_selection && !input.selected_blocks.is_empty() {
            "Cropped to selected area"
        } else {
            "Full page"
        },
        input.redaction_count,
    ));

    if input.include_font_diagnostics {
        let mut font_lines = Vec::new();
        font_lines.push("### Font & CMap Audit".to_string());
        if input.font_audit.is_empty() {
            font_lines.push("- (No font audit entries on this page)".to_string());
        } else {
            for f in &input.font_audit {
                let short_fp: String = f.font_fingerprint.chars().take(12).collect();
                font_lines.push(format!(
                    "- `{}` -> `{}` (tier: `{:?}`, spans: {}, cmap: `{}`, recovered_cids: {}, unresolved_cids: {}, fp: `{}`)",
                    f.raw_font_name,
                    f.resolved_font.as_str(),
                    f.tier,
                    f.span_count,
                    cmap_health_label(f.cmap_health),
                    f.recovered_cid_count,
                    f.unresolved_cid_count,
                    if short_fp.is_empty() { "none" } else { short_fp.as_str() },
                ));
            }
        }
        parts.push(font_lines.join("\n"));
    }

    let blocks_body = resolve_scrubbed_blocks_text(
        &input.selected_blocks,
        input.include_unicode_text,
        input.include_raw_text,
        input.scrubbed_blocks_text.as_deref(),
    )
    .map(|s| s.trim().to_string())
    .unwrap_or_default();

    if !blocks_body.is_empty() {
        parts.push(format!(
            "### Selected Blocks (Redacted)\n```text\n{blocks_body}\n```"
        ));
    } else if !input.selected_blocks.is_empty() {
        let meta_only: Vec<String> = input
            .selected_blocks
            .iter()
            .map(|b| {
                format!(
                    "- Block #{} (font: `{}`, conf: {:.2}, bbox: [{:.3}, {:.3}, {:.3}, {:.3}])",
                    b.block_order + 1,
                    b.font_name,
                    b.confidence_score,
                    b.bbox.x0,
                    b.bbox.y0,
                    b.bbox.x1,
                    b.bbox.y1,
                )
            })
            .collect();
        parts.push(format!(
            "### Selected Blocks (Text Excluded)\n{}",
            meta_only.join("\n")
        ));
    }

    parts.join("\n\n")
}

/// Format a standalone Markdown report suitable for manual copy-and-paste.
pub fn format_markdown_report(input: &IssueReportInput) -> String {
    let title = resolved_issue_title(&input.title, &input.category);
    let summary = if input.summary.trim().is_empty() {
        "(Describe observed rendering issue and expected Devanagari output)".to_string()
    } else {
        input.summary.trim().to_string()
    };
    let diagnostics = format_diagnostics(input);

    format!(
        "# {title}\n\n**Category:** {}\n\n## What Rendered Incorrectly & Expected Output\n{summary}\n\n## Redacted Diagnostics\n{diagnostics}\n\n## Redacted Screenshot\n{SCREENSHOT_PASTE_HINT}\n",
        input.category
    )
}

fn resolved_issue_title(raw_title: &str, category: &str) -> String {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        format!("[Rendering]: {category}")
    } else if trimmed.starts_with("[Rendering]") {
        trimmed.to_string()
    } else {
        format!("[Rendering]: {trimmed}")
    }
}

/// RFC 3986 percent-encoding (pure Rust, identical on native host & wasm32).
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() + input.len() / 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

#[inline]
fn percent_encoded_char_len(c: char) -> usize {
    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
        1
    } else {
        c.len_utf8() * 3
    }
}

/// Truncate `input` on whole UTF-8 `char` boundaries so that
/// `percent_encode(&result).len() <= max_encoded_len`.
pub fn truncate_for_percent_encoded_budget(
    input: &str,
    max_encoded_len: usize,
    suffix: &str,
) -> String {
    let full_len: usize = input.chars().map(percent_encoded_char_len).sum();
    if full_len <= max_encoded_len {
        return input.to_string();
    }

    let suffix_len: usize = suffix.chars().map(percent_encoded_char_len).sum();
    if max_encoded_len <= suffix_len {
        let mut out = String::new();
        let mut used = 0usize;
        for c in suffix.chars() {
            let clen = percent_encoded_char_len(c);
            if used + clen > max_encoded_len {
                break;
            }
            out.push(c);
            used += clen;
        }
        return out;
    }

    let body_budget = max_encoded_len - suffix_len;
    let mut out = String::new();
    let mut used = 0usize;
    for c in input.chars() {
        let clen = percent_encoded_char_len(c);
        if used + clen > body_budget {
            break;
        }
        out.push(c);
        used += clen;
    }
    out.push_str(suffix);
    out
}

/// Build a pre-filled GitHub Issue Form URL safely capped at `<= 6500` ASCII characters
/// without ever splitting a UTF-8 Devanagari codepoint.
pub fn build_github_issue_url(input: &IssueReportInput) -> String {
    let title_raw = resolved_issue_title(&input.title, &input.category);
    let title_capped = truncate_for_percent_encoded_budget(&title_raw, 300, "...");
    let summary_capped = truncate_for_percent_encoded_budget(
        input.summary.trim(),
        1800,
        "\n\n[Truncated — paste full notes in GitHub]",
    );

    let enc_template = percent_encode(GITHUB_ISSUE_TEMPLATE);
    let enc_labels = percent_encode(GITHUB_ISSUE_LABELS);
    let enc_title = percent_encode(&title_capped);
    let enc_category = percent_encode(&input.category);
    let enc_summary = percent_encode(&summary_capped);
    let enc_screenshot = percent_encode(SCREENSHOT_PASTE_HINT);

    let prefix = format!(
        "{GITHUB_ISSUES_NEW_BASE}?template={enc_template}&labels={enc_labels}&title={enc_title}&category={enc_category}&summary={enc_summary}&screenshot={enc_screenshot}&diagnostics="
    );

    let remaining = MAX_GITHUB_URL_LEN.saturating_sub(prefix.len());
    let diagnostics_raw = format_diagnostics(input);
    let diagnostics_capped = truncate_for_percent_encoded_budget(
        &diagnostics_raw,
        remaining,
        "\n\n[Truncated to fit GitHub URL limit — use Copy Markdown Report for full output]",
    );
    let enc_diagnostics = percent_encode(&diagnostics_capped);

    format!("{prefix}{enc_diagnostics}")
}

fn draw_preview_canvas(
    canvas: &web_sys::HtmlCanvasElement,
    img: &web_sys::HtmlImageElement,
    selected_bboxes: &[BBox],
    redaction_steps: &[Vec<RedactionRect>],
    active_drag: Option<RedactionRect>,
    crop_to_selection: bool,
) {
    let nat_w = img.natural_width();
    let nat_h = img.natural_height();
    if nat_w == 0 || nat_h == 0 {
        return;
    }
    if canvas.width() != nat_w {
        canvas.set_width(nat_w);
    }
    if canvas.height() != nat_h {
        canvas.set_height(nat_h);
    }
    let Ok(Some(ctx_obj)) = canvas.get_context("2d") else {
        return;
    };
    let Ok(ctx) = ctx_obj.dyn_into::<web_sys::CanvasRenderingContext2d>() else {
        return;
    };

    let wf = f64::from(nat_w);
    let hf = f64::from(nat_h);
    ctx.clear_rect(0.0, 0.0, wf, hf);
    let _ = ctx.draw_image_with_html_image_element_and_dw_and_dh(img, 0.0, 0.0, wf, hf);

    // Subtle blue outlines for selected blocks (preview only — never burned into export PNG)
    let stroke_w = (wf * 0.0025).clamp(2.0, 5.0);
    ctx.save();
    ctx.set_fill_style_str("rgba(37, 99, 235, 0.09)");
    ctx.set_stroke_style_str("rgba(37, 99, 235, 0.85)");
    ctx.set_line_width(stroke_w);
    for b in selected_bboxes {
        let clamped = BBox::clamped(b.x0, b.y0, b.x1, b.y1);
        let x = f64::from(clamped.x0) * wf;
        let y = f64::from(clamped.y0) * hf;
        let w = f64::from(clamped.x1 - clamped.x0) * wf;
        let h = f64::from(clamped.y1 - clamped.y0) * hf;
        ctx.fill_rect(x, y, w, h);
        ctx.stroke_rect(x, y, w, h);
    }
    ctx.restore();

    // Optional dashed emerald crop preview frame (preview only — never burned into export PNG)
    if crop_to_selection && let Some(crop) = compute_crop_rect(selected_bboxes, 0.025) {
        ctx.save();
        ctx.set_stroke_style_str("#059669");
        ctx.set_line_width((wf * 0.003).clamp(2.0, 6.0));
        let dash = js_sys::Array::of2(&JsValue::from_f64(10.0), &JsValue::from_f64(6.0));
        let _ = ctx.set_line_dash(&dash);
        ctx.stroke_rect(
            f64::from(crop.x0) * wf,
            f64::from(crop.y0) * hf,
            f64::from(crop.width()) * wf,
            f64::from(crop.height()) * hf,
        );
        ctx.restore();
    }

    // Solid opaque black redaction rectangles
    ctx.save();
    ctx.set_fill_style_str("#000000");
    for step in redaction_steps {
        for r in step {
            ctx.fill_rect(
                f64::from(r.x0) * wf,
                f64::from(r.y0) * hf,
                f64::from(r.width()) * wf,
                f64::from(r.height()) * hf,
            );
        }
    }
    ctx.restore();

    // Live drag preview rectangle
    if let Some(drag) = active_drag {
        let x = f64::from(drag.x0) * wf;
        let y = f64::from(drag.y0) * hf;
        let w = f64::from(drag.width()) * wf;
        let h = f64::from(drag.height()) * hf;
        ctx.save();
        ctx.set_fill_style_str("rgba(0, 0, 0, 0.72)");
        ctx.fill_rect(x, y, w, h);
        ctx.set_stroke_style_str("#ef4444");
        ctx.set_line_width((wf * 0.0025).clamp(2.0, 5.0));
        let dash = js_sys::Array::of2(&JsValue::from_f64(6.0), &JsValue::from_f64(4.0));
        let _ = ctx.set_line_dash(&dash);
        ctx.stroke_rect(x, y, w, h);
        ctx.restore();
    }
}

async fn canvas_to_png_blob(canvas: &web_sys::HtmlCanvasElement) -> Result<web_sys::Blob, String> {
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        let reject_cb = reject.clone();
        let cb = Closure::once_into_js(move |blob_val: JsValue| {
            if blob_val.is_null() || blob_val.is_undefined() {
                let _ = reject_cb.call1(
                    &JsValue::NULL,
                    &JsValue::from_str("Browser returned empty PNG blob"),
                );
            } else {
                let _ = resolve.call1(&JsValue::NULL, &blob_val);
            }
        });
        if let Err(err) = canvas.to_blob_with_type(cb.unchecked_ref(), "image/png") {
            let _ = reject.call1(&JsValue::NULL, &err);
        }
    });

    let val = wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(|e| format!("PNG export failed: {e:?}"))?;
    val.dyn_into::<web_sys::Blob>()
        .map_err(|_| "PNG export did not produce a Blob".to_string())
}

/// Render an offscreen PNG containing ONLY the PDF page image and solid opaque `#000000`
/// burned-in redactions (never selection guide borders or crop dashed outlines).
async fn render_redacted_export_png(
    img: &web_sys::HtmlImageElement,
    selected_bboxes: &[BBox],
    redaction_steps: &[Vec<RedactionRect>],
    crop_to_selection: bool,
) -> Result<web_sys::Blob, String> {
    let nat_w = img.natural_width();
    let nat_h = img.natural_height();
    if nat_w == 0 || nat_h == 0 {
        return Err("Page image is not loaded yet.".to_string());
    }
    let doc = web_sys::window()
        .and_then(|w| w.document())
        .ok_or_else(|| "Browser document unavailable.".to_string())?;
    let offscreen: web_sys::HtmlCanvasElement = doc
        .create_element("canvas")
        .map_err(|e| format!("Failed to create offscreen canvas: {e:?}"))?
        .dyn_into()
        .map_err(|_| "Offscreen element is not a canvas.".to_string())?;

    let wf = f64::from(nat_w);
    let hf = f64::from(nat_h);

    let (sx, sy, sw, sh) = if crop_to_selection
        && let Some(crop) = compute_crop_rect(selected_bboxes, 0.025)
    {
        let x0 = (f64::from(crop.x0) * wf).floor().clamp(0.0, wf - 1.0);
        let y0 = (f64::from(crop.y0) * hf).floor().clamp(0.0, hf - 1.0);
        let x1 = (f64::from(crop.x1) * wf).ceil().clamp(x0 + 1.0, wf);
        let y1 = (f64::from(crop.y1) * hf).ceil().clamp(y0 + 1.0, hf);
        (x0, y0, x1 - x0, y1 - y0)
    } else {
        (0.0, 0.0, wf, hf)
    };

    offscreen.set_width((sw as u32).max(1));
    offscreen.set_height((sh as u32).max(1));

    let ctx: web_sys::CanvasRenderingContext2d = offscreen
        .get_context("2d")
        .map_err(|e| format!("Canvas 2D context error: {e:?}"))?
        .ok_or_else(|| "Canvas 2D context unavailable.".to_string())?
        .dyn_into()
        .map_err(|_| "Unexpected 2D context type.".to_string())?;

    ctx.draw_image_with_html_image_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
        img, sx, sy, sw, sh, 0.0, 0.0, sw, sh,
    )
    .map_err(|e| format!("Canvas draw failed: {e:?}"))?;

    // Burn opaque black redactions permanently into output pixels
    ctx.set_fill_style_str("#000000");
    for step in redaction_steps {
        for r in step {
            let rx0 = f64::from(r.x0) * wf;
            let ry0 = f64::from(r.y0) * hf;
            let rx1 = f64::from(r.x1) * wf;
            let ry1 = f64::from(r.y1) * hf;

            let ix0 = rx0.max(sx);
            let iy0 = ry0.max(sy);
            let ix1 = rx1.min(sx + sw);
            let iy1 = ry1.min(sy + sh);
            if ix1 > ix0 && iy1 > iy0 {
                ctx.fill_rect(ix0 - sx, iy0 - sy, ix1 - ix0, iy1 - iy0);
            }
        }
    }

    canvas_to_png_blob(&offscreen).await
}

/// Safely attempt `navigator.clipboard.write([new ClipboardItem({ "image/png": blob })])`
/// via `js_sys::Reflect` so it compiles without unstable web-sys cfg and never panics.
async fn try_copy_png_blob_to_clipboard(blob: &web_sys::Blob) -> bool {
    let Some(win) = web_sys::window() else {
        return false;
    };
    let nav = win.navigator();
    let Ok(clip) = js_sys::Reflect::get(&nav, &JsValue::from_str("clipboard")) else {
        return false;
    };
    if clip.is_undefined() || clip.is_null() {
        return false;
    }
    let Ok(write_val) = js_sys::Reflect::get(&clip, &JsValue::from_str("write")) else {
        return false;
    };
    let Ok(write_fn) = write_val.dyn_into::<js_sys::Function>() else {
        return false;
    };
    let Ok(ctor_val) = js_sys::Reflect::get(&win, &JsValue::from_str("ClipboardItem")) else {
        return false;
    };
    let Ok(ctor) = ctor_val.dyn_into::<js_sys::Function>() else {
        return false;
    };

    let bag = js_sys::Object::new();
    if js_sys::Reflect::set(&bag, &JsValue::from_str("image/png"), blob.as_ref()).is_err() {
        return false;
    }
    let ctor_args = js_sys::Array::of1(&bag);
    let Ok(item) = js_sys::Reflect::construct(&ctor, &ctor_args) else {
        return false;
    };
    let items = js_sys::Array::of1(&item);
    let Ok(promise_val) = write_fn.call1(&clip, &items) else {
        return false;
    };
    let Ok(promise) = promise_val.dyn_into::<js_sys::Promise>() else {
        return false;
    };
    wasm_bindgen_futures::JsFuture::from(promise).await.is_ok()
}

fn trigger_blob_download(blob: &web_sys::Blob, filename: &str) -> Result<(), String> {
    let win = web_sys::window().ok_or_else(|| "Browser window unavailable.".to_string())?;
    let doc = win
        .document()
        .ok_or_else(|| "Browser document unavailable.".to_string())?;
    let url = web_sys::Url::create_object_url_with_blob(blob)
        .map_err(|e| format!("Failed to create Blob URL: {e:?}"))?;
    let anchor: web_sys::HtmlAnchorElement = doc
        .create_element("a")
        .map_err(|e| format!("Failed to create download link: {e:?}"))?
        .dyn_into()
        .map_err(|_| "Unexpected anchor element.".to_string())?;
    anchor.set_href(&url);
    anchor.set_download(filename);
    let _ = anchor.set_attribute("style", "display: none;");
    if let Some(body) = doc.body() {
        let _ = body.append_child(&anchor);
        anchor.click();
        let _ = body.remove_child(&anchor);
    } else {
        anchor.click();
    }
    let _ = web_sys::Url::revoke_object_url(&url);
    Ok(())
}

#[component]
pub fn IssueReportModal(
    page_detail: PageDetail,
    page_image_url: String,
    initial_block_id: Option<String>,
    initial_source_url: Option<String>,
    app_version: String,
    toast: RwSignal<Option<String>>,
    on_close: Callback<()>,
) -> impl IntoView {
    let page_num = page_detail.page.page_number;
    let extraction_mode_sv = StoredValue::new(page_detail.page.extraction_mode.clone());
    let font_audit_sv = StoredValue::new(page_detail.page.font_audit.clone());
    let blocks_sv = StoredValue::new(page_detail.blocks.clone());
    let app_version_sv = StoredValue::new(app_version);

    let initial_selected: HashSet<String> = match initial_block_id {
        Some(ref bid) if page_detail.blocks.iter().any(|b| &b.id == bid) => {
            let mut s = HashSet::new();
            s.insert(bid.clone());
            s
        }
        _ => HashSet::new(),
    };

    let category = RwSignal::new(ISSUE_CATEGORIES[0].to_string());
    let title = RwSignal::new(String::new());
    let summary = RwSignal::new(String::new());
    let source_url_input = RwSignal::new(initial_source_url.unwrap_or_default());
    let selected_ids = RwSignal::new(initial_selected);

    let include_font_diagnostics = RwSignal::new(true);
    let include_unicode_text = RwSignal::new(true);
    let include_raw_text = RwSignal::new(false);

    let initial_preview = {
        let init_sel = selected_ids.get_untracked();
        let chosen: Vec<BlockDto> = page_detail
            .blocks
            .iter()
            .filter(|b| init_sel.contains(&b.id))
            .cloned()
            .collect();
        build_blocks_preview_text(&chosen, true, false)
    };
    let scrubbed_text = RwSignal::new(initial_preview);
    let text_manually_edited = RwSignal::new(false);

    let redaction_steps = RwSignal::new(Vec::<Vec<RedactionRect>>::new());
    let crop_to_selection = RwSignal::new(false);
    let consent_checked = RwSignal::new(false);
    let submitting = RwSignal::new(false);
    let action_status = RwSignal::new(Option::<(String, Option<String>)>::None);

    // Canvas & image loading state (explicit enums prevent contradictory states)
    let modal_ref = NodeRef::<leptos::html::Div>::new();
    let prev_focus = StoredValue::new_local(a11y::capture_active_element());
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let canvas_state = RwSignal::new(CanvasImageState::WaitingForUrl);
    let is_mounted = RwSignal::new(true);
    let loaded_img = StoredValue::new_local(Option::<web_sys::HtmlImageElement>::None);
    let img_closures = StoredValue::new_local(
        Option::<(Closure<dyn FnMut()>, Closure<dyn FnMut()>)>::None,
    );

    // Auto-focus dialog container on mount
    Effect::new(move |_| {
        if let Some(el) = modal_ref.get() {
            let _ = el.focus();
        }
    });

    let drag_state = RwSignal::new(DragState::Idle);

    // Load page image once when modal mounts
    {
        let src_url = page_image_url.clone();
        Effect::new(move |_| {
            if src_url.trim().is_empty() {
                canvas_state.set(CanvasImageState::Failed(
                    "Page image is still loading. Close and retry once the PDF preview appears."
                        .to_string(),
                ));
                return;
            }
            let Ok(img) = web_sys::HtmlImageElement::new() else {
                canvas_state.set(CanvasImageState::Failed(
                    "Browser Image constructor unavailable.".to_string(),
                ));
                return;
            };
            canvas_state.set(CanvasImageState::Loading);
            img.set_cross_origin(Some("anonymous"));

            let img_for_load = img.clone();
            let on_load = Closure::<dyn FnMut()>::new(move || {
                if !is_mounted.try_get_untracked().unwrap_or(false) {
                    return;
                }
                canvas_state.set(CanvasImageState::Ready {
                    width: img_for_load.natural_width(),
                    height: img_for_load.natural_height(),
                });
            });
            let on_err = Closure::<dyn FnMut()>::new(move || {
                if !is_mounted.try_get_untracked().unwrap_or(false) {
                    return;
                }
                canvas_state.set(CanvasImageState::Failed(
                    "Could not load page image onto redaction canvas.".to_string(),
                ));
            });
            img.set_onload(Some(on_load.as_ref().unchecked_ref()));
            img.set_onerror(Some(on_err.as_ref().unchecked_ref()));
            img.set_src(&src_url);

            loaded_img.set_value(Some(img));
            img_closures.set_value(Some((on_load, on_err)));
        });
    }

    on_cleanup(move || {
        is_mounted.set(false);
        if let Some(img) = loaded_img.get_value() {
            img.set_onload(None);
            img.set_onerror(None);
        }
        loaded_img.set_value(None);
        img_closures.set_value(None);
        let prev = prev_focus.get_value();
        prev_focus.set_value(None);
        a11y::restore_focus(prev);
    });

    let selected_blocks_memo = Memo::new(move |_| {
        let sel = selected_ids.get();
        blocks_sv.with_value(|all| {
            all.iter()
                .filter(|b| sel.contains(&b.id))
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    let selected_bboxes_memo = Memo::new(move |_| {
        selected_blocks_memo
            .get()
            .into_iter()
            .map(|b| b.bbox)
            .collect::<Vec<_>>()
    });

    // Keep scrubbed text box synchronized with block selection & include toggles unless manually edited
    let sync_scrubbed_from_selection = move || {
        let chosen = selected_blocks_memo.get_untracked();
        let txt = build_blocks_preview_text(
            &chosen,
            include_unicode_text.get_untracked(),
            include_raw_text.get_untracked(),
        );
        scrubbed_text.set(txt);
        text_manually_edited.set(false);
    };

    Effect::new(move |_| {
        let chosen = selected_blocks_memo.get();
        let inc_uni = include_unicode_text.get();
        let inc_raw = include_raw_text.get();
        if (!inc_uni && !inc_raw) || chosen.is_empty() {
            scrubbed_text.set(String::new());
            text_manually_edited.set(false);
        } else if !text_manually_edited.get_untracked() {
            scrubbed_text.set(build_blocks_preview_text(&chosen, inc_uni, inc_raw));
        }
    });

    // Redraw preview canvas whenever image, selections, redactions, drag, or crop toggle change
    Effect::new(move |_| {
        let ready = canvas_state.get().is_ready();
        let bboxes = selected_bboxes_memo.get();
        let steps = redaction_steps.get();
        let crop = crop_to_selection.get();
        let active_drag = drag_state.get().active_rect();
        if !ready {
            return;
        }
        if let Some(canvas) = canvas_ref.get()
            && let Some(img) = loaded_img.get_value()
        {
            draw_preview_canvas(&canvas, &img, &bboxes, &steps, active_drag, crop);
        }
    });

    let total_redaction_boxes = Memo::new(move |_| {
        redaction_steps
            .get()
            .iter()
            .map(Vec::len)
            .sum::<usize>()
    });

    let build_report_input = move || -> IssueReportInput {
        let selected_blocks = selected_blocks_memo.get_untracked();
        let runtime_mode = if api::IS_STATIC_WASM {
            "Static Browser Wasm (Zero-Backend)".to_string()
        } else {
            "Local Native Server (akshar serve)".to_string()
        };
        let inc_uni = include_unicode_text.get_untracked();
        let inc_raw = include_raw_text.get_untracked();
        let scrubbed_blocks_text = resolve_scrubbed_blocks_text(
            &selected_blocks,
            inc_uni,
            inc_raw,
            Some(scrubbed_text.get_untracked().as_str()),
        );
        IssueReportInput {
            category: category.get_untracked(),
            title: title.get_untracked(),
            summary: summary.get_untracked(),
            page_number: page_num,
            extraction_mode: extraction_mode_sv.get_value(),
            runtime_mode,
            app_version: app_version_sv.get_value(),
            font_audit: font_audit_sv.get_value(),
            selected_blocks,
            include_font_diagnostics: include_font_diagnostics.get_untracked(),
            include_unicode_text: inc_uni,
            include_raw_text: inc_raw,
            scrubbed_blocks_text,
            redaction_count: total_redaction_boxes.get_untracked(),
            cropped_to_selection: crop_to_selection.get_untracked(),
            source_url: {
                let raw = source_url_input.get_untracked();
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            },
        }
    };

    let on_pointer_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 || !canvas_state.get_untracked().is_ready() {
            return;
        }
        let Some(canvas) = canvas_ref.get() else {
            return;
        };
        let rect = canvas.get_bounding_client_rect();
        if let Some(pt) = map_client_coords_to_normalized(
            (f64::from(ev.client_x()), f64::from(ev.client_y())),
            (rect.left(), rect.top()),
            (rect.width(), rect.height()),
            (canvas.width(), canvas.height()),
        ) {
            ev.prevent_default();
            let pid = ev.pointer_id();
            let _ = canvas.set_pointer_capture(pid);
            drag_state.set(DragState::Dragging {
                pointer_id: pid,
                start: pt,
                current: pt,
            });
        }
    };

    let on_pointer_move = move |ev: web_sys::PointerEvent| {
        let DragState::Dragging {
            pointer_id, start, ..
        } = drag_state.get_untracked()
        else {
            return;
        };
        if ev.pointer_id() != pointer_id {
            return;
        }
        let Some(canvas) = canvas_ref.get() else {
            return;
        };
        let rect = canvas.get_bounding_client_rect();
        if let Some(pt) = map_client_coords_to_normalized(
            (f64::from(ev.client_x()), f64::from(ev.client_y())),
            (rect.left(), rect.top()),
            (rect.width(), rect.height()),
            (canvas.width(), canvas.height()),
        ) {
            ev.prevent_default();
            drag_state.set(DragState::Dragging {
                pointer_id,
                start,
                current: pt,
            });
        }
    };

    let finish_drag = move |ev: web_sys::PointerEvent| {
        let pid = ev.pointer_id();
        let end_pt = canvas_ref.get().and_then(|canvas| {
            let _ = canvas.release_pointer_capture(pid);
            let rect = canvas.get_bounding_client_rect();
            map_client_coords_to_normalized(
                (f64::from(ev.client_x()), f64::from(ev.client_y())),
                (rect.left(), rect.top()),
                (rect.width(), rect.height()),
                (canvas.width(), canvas.height()),
            )
        });
        let mut drawn = None;
        drag_state.update(|state| {
            drawn = state.commit(pid, end_pt);
        });
        if let Some(rect) = drawn {
            redaction_steps.update(|steps| steps.push(vec![rect]));
        }
    };

    let cancel_drag = move |ev: web_sys::PointerEvent| {
        let pid = ev.pointer_id();
        if let Some(canvas) = canvas_ref.get() {
            let _ = canvas.release_pointer_capture(pid);
        }
        drag_state.update(|state| {
            state.cancel(pid);
        });
    };

    let download_redacted_png_action = move |_| {
        if !canvas_state.get_untracked().is_ready() {
            toast.set(Some("Page image is not ready yet.".to_string()));
            return;
        }
        let Some(img) = loaded_img.get_value() else {
            toast.set(Some("Page image is not ready yet.".to_string()));
            return;
        };
        let bboxes = selected_bboxes_memo.get_untracked();
        let steps = redaction_steps.get_untracked();
        let crop = crop_to_selection.get_untracked();
        submitting.set(true);
        spawn_local(async move {
            let res = render_redacted_export_png(&img, &bboxes, &steps, crop).await;
            if !is_mounted.try_get_untracked().unwrap_or(false) {
                return;
            }
            match res {
                Ok(blob) => {
                    let fname = format!("akshar-redacted-issue-p{page_num}.png");
                    match trigger_blob_download(&blob, &fname) {
                        Ok(()) => {
                            let msg = format!("Downloaded redacted screenshot: {fname}");
                            action_status.set(Some((msg.clone(), None)));
                            toast.set(Some(msg));
                        }
                        Err(e) => toast.set(Some(e)),
                    }
                }
                Err(e) => toast.set(Some(e)),
            }
            submitting.set(false);
        });
    };

    let copy_markdown_action = move |_| {
        let report_input = build_report_input();
        let md = format_markdown_report(&report_input);
        api::copy_to_clipboard(&md);
        let msg = "Copied redacted Markdown report to clipboard.".to_string();
        action_status.set(Some((msg.clone(), None)));
        toast.set(Some(msg));
    };

    let primary_submit_action = move |_| {
        if !consent_checked.get_untracked() || !canvas_state.get_untracked().is_ready() {
            return;
        }
        let report_input = build_report_input();
        let github_url = build_github_issue_url(&report_input);
        let maybe_img = loaded_img.get_value();
        let bboxes = selected_bboxes_memo.get_untracked();
        let steps = redaction_steps.get_untracked();
        let crop = crop_to_selection.get_untracked();

        submitting.set(true);
        spawn_local(async move {
            let png_note = if let Some(img) = maybe_img {
                match render_redacted_export_png(&img, &bboxes, &steps, crop).await {
                    Ok(blob) => {
                        if try_copy_png_blob_to_clipboard(&blob).await {
                            "Redacted PNG copied to clipboard — press Cmd+V / Ctrl+V in the GitHub Screenshot box.".to_string()
                        } else {
                            let fname = format!("akshar-redacted-issue-p{page_num}.png");
                            match trigger_blob_download(&blob, &fname) {
                                Ok(()) => format!(
                                    "Clipboard image copy is unavailable in this browser — downloaded {fname} instead. Drag-and-drop it into the GitHub Screenshot box."
                                ),
                                Err(e) => format!("Could not copy or download PNG ({e})."),
                            }
                        }
                    }
                    Err(e) => format!("Skipped PNG export ({e})."),
                }
            } else {
                "Opened pre-filled GitHub issue (page screenshot was not loaded).".to_string()
            };

            let opened_ok = web_sys::window()
                .and_then(|w| {
                    w.open_with_url_and_target_and_features(
                        &github_url,
                        "_blank",
                        "noopener,noreferrer",
                    )
                    .ok()
                })
                .flatten()
                .is_some();

            if !is_mounted.try_get_untracked().unwrap_or(false) {
                return;
            }
            let full_msg = if opened_ok {
                format!("{png_note} Pre-filled GitHub issue opened in a new tab.")
            } else {
                format!("{png_note} Popup blocked? Click the link below to open the pre-filled GitHub issue.")
            };

            action_status.set(Some((full_msg.clone(), Some(github_url))));
            toast.set(Some(png_note));
            submitting.set(false);
        });
    };

    let block_count = page_detail.blocks.len();

    view! {
        <div
            class="modal-backdrop"
            data-testid="issue-report-modal-backdrop"
            on:click=move |_| on_close.run(())
        >
            <div
                node_ref=modal_ref
                class="modal-card issue-modal-card"
                role="dialog"
                aria-modal="true"
                aria-labelledby="issue-report-modal-title"
                tabindex="-1"
                data-testid="issue-report-modal"
                on:click=move |ev: web_sys::MouseEvent| ev.stop_propagation()
                on:keydown=move |ev: web_sys::KeyboardEvent| {
                    if ev.key() == "Escape" {
                        ev.prevent_default();
                        on_close.run(());
                    } else if let Some(el) = modal_ref.get() {
                        a11y::trap_dialog_tab_key(&ev, &el);
                    }
                }
            >
                <div class="issue-modal-header">
                    <div>
                        <h2 id="issue-report-modal-title" style="margin: 0; font-size: 1.15rem;">
                            {format!("Report Rendering Issue — Page {page_num}")}
                        </h2>
                        <div style="font-size: 0.78rem; color: var(--ink-muted);">
                            "100% local redaction in your browser. Nothing is uploaded until you click Submit on GitHub."
                        </div>
                    </div>
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="close-issue-report-btn"
                        aria-label="Close report rendering issue dialog"
                        on:click=move |_| on_close.run(())
                    >
                        <span aria-hidden="true">"✕"</span>
                    </button>
                </div>

                <div class="issue-modal-grid">
                    // LEFT COLUMN: Interactive Canvas2D Visual Redaction Workspace
                    <div class="issue-canvas-col">
                        <div class="issue-section-head">
                            <h3 class="issue-section-title" style="margin: 0;">"1. Screenshot Preview & Visual Redaction"</h3>
                            <span class="badge" role="status" aria-live="polite" data-testid="issue-redaction-count">
                                {move || format!("{} blackout box(es)", total_redaction_boxes.get())}
                            </span>
                        </div>

                        <div class="issue-redact-toolbar" data-testid="issue-redact-toolbar">
                            <button
                                type="button"
                                class="btn btn-sm btn-primary"
                                data-testid="redact-outside-btn"
                                title="Cover everything outside the selected blocks with solid black rectangles"
                                disabled=move || selected_bboxes_memo.get().is_empty()
                                on:click=move |_| {
                                    let bboxes = selected_bboxes_memo.get_untracked();
                                    let rects = compute_redact_outside_rects(&bboxes, 0.015);
                                    if !rects.is_empty() {
                                        redaction_steps.update(|steps| steps.push(rects));
                                    }
                                }
                            >
                                <span aria-hidden="true">"⬛ "</span>"Redact Outside Selected Blocks"
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="undo-redaction-btn"
                                disabled=move || redaction_steps.get().is_empty()
                                on:click=move |_| {
                                    redaction_steps.update(|steps| {
                                        steps.pop();
                                    });
                                }
                            >
                                <span aria-hidden="true">"↩ "</span>"Undo Redaction"
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="clear-redactions-btn"
                                disabled=move || redaction_steps.get().is_empty()
                                on:click=move |_| redaction_steps.set(Vec::new())
                            >
                                "Clear Redactions"
                            </button>
                            <label class="issue-inline-check" title="Export only the bounding region around selected blocks (+ padding) with burned-in redactions">
                                <input
                                    type="checkbox"
                                    data-testid="crop-to-selection-checkbox"
                                    prop:checked=move || crop_to_selection.get()
                                    on:change=move |ev| {
                                        if let Some(target) = ev.target()
                                            && let Ok(inp) = target.dyn_into::<web_sys::HtmlInputElement>()
                                        {
                                            crop_to_selection.set(inp.checked());
                                        }
                                    }
                                />
                                <span>"Crop to Selected Area"</span>
                            </label>
                        </div>

                        <div class="issue-canvas-hint">
                            "Click and drag directly on the page image below to draw permanent solid-black redaction boxes. Blue outlines indicate selected blocks (preview only; not burned into PNG)."
                        </div>

                        <div class="issue-canvas-stage" data-testid="issue-canvas-stage">
                            <Show when=move || canvas_state.get().error_message().is_some()>
                                <div class="issue-canvas-empty" role="alert">
                                    {move || canvas_state.get().error_message().unwrap_or_default().to_string()}
                                </div>
                            </Show>
                            <Show when=move || matches!(canvas_state.get(), CanvasImageState::WaitingForUrl | CanvasImageState::Loading)>
                                <div class="issue-canvas-empty" role="status" aria-live="polite">"Loading page preview for redaction..."</div>
                            </Show>
                            <canvas
                                node_ref=canvas_ref
                                class="issue-redact-canvas"
                                role="img"
                                aria-label=format!("Page {page_num} preview canvas for drawing redaction blackout boxes")
                                data-testid="issue-redact-canvas"
                                style=move || if canvas_state.get().is_ready() { "display: block;" } else { "display: none;" }
                                on:pointerdown=on_pointer_down
                                on:pointermove=on_pointer_move
                                on:pointerup=finish_drag
                                on:pointercancel=cancel_drag
                                on:lostpointercapture=cancel_drag
                            />
                        </div>
                    </div>

                    // RIGHT COLUMN: Category, Notes, Block Picker & Text Scrubber
                    <div class="issue-form-col">
                        <div class="issue-section-head">
                            <h3 class="issue-section-title" style="margin: 0;">"2. Issue Details & Redacted Text"</h3>
                        </div>

                        <div class="issue-field">
                            <label class="issue-label" for="issue-category-select">"Issue Category"</label>
                            <select
                                id="issue-category-select"
                                class="select"
                                data-testid="issue-category-select"
                                prop:value=move || category.get()
                                on:change=move |ev| category.set(api::event_target_value(&ev))
                            >
                                {ISSUE_CATEGORIES
                                    .iter()
                                    .map(|&cat| {
                                        view! { <option value=cat>{cat}</option> }
                                    })
                                    .collect_view()}
                            </select>
                        </div>

                        <div class="issue-field">
                            <label class="issue-label" for="issue-title-input">"Short Title"</label>
                            <input
                                id="issue-title-input"
                                type="text"
                                class="input"
                                data-testid="issue-title-input"
                                placeholder="e.g., Words joined together in Preeti body paragraph"
                                prop:value=move || title.get()
                                on:input=move |ev| title.set(api::event_target_value(&ev))
                            />
                        </div>

                        <div class="issue-field">
                            <div class="row" style="justify-content: space-between; margin-bottom: 0.2rem;">
                                <label class="issue-label" for="issue-source-url-input" style="margin: 0;">
                                    "Public PDF URL (optional — adds 1-click CyberChef Repro Link)"
                                </label>
                                {move || {
                                    let val = source_url_input.get();
                                    if val.trim().is_empty() {
                                        ().into_any()
                                    } else if share_state::validate_public_pdf_url(&val).is_ok() {
                                        view! { <span class="badge badge-gold">"✓ Repro Link Ready"</span> }.into_any()
                                    } else {
                                        view! { <span class="badge badge-red">"Invalid http(s) URL"</span> }.into_any()
                                    }
                                }}
                            </div>
                            <input
                                type="url"
                                class="input mono"
                                style="font-size: 0.82rem;"
                                id="issue-source-url-input"
                                    data-testid="issue-source-url-input"
                                placeholder="https://www.moljpa.gov.np/public/uploads/...pdf (only for public PDFs)"
                                prop:value=move || source_url_input.get()
                                on:input=move |ev| source_url_input.set(api::event_target_value(&ev))
                            />
                        </div>

                        <div class="issue-field">
                            <label class="issue-label" for="issue-summary-textarea">"What Rendered Incorrectly & Expected Output"</label>
                            <textarea
                                id="issue-summary-textarea"
                                class="textarea"
                                style="min-height: 74px;"
                                data-testid="issue-summary-textarea"
                                placeholder="Describe what looks wrong and what the expected Devanagari text or layout should be..."
                                prop:value=move || summary.get()
                                on:input=move |ev| summary.set(api::event_target_value(&ev))
                            />
                        </div>

                        // Block selector checklist
                        <div class="issue-field">
                            <div class="row" style="justify-content: space-between; margin-bottom: 0.3rem;">
                                <span id="issue-blocks-label" class="issue-label" style="margin: 0;">
                                    {move || format!("Blocks on Page {page_num} ({}/{block_count} selected)", selected_ids.get().len())}
                                </span>
                                <div class="row" style="gap: 0.3rem;">
                                    <button
                                        type="button"
                                        class="btn btn-sm"
                                        data-testid="issue-select-all-blocks-btn"
                                        on:click=move |_| {
                                            let all: HashSet<String> = blocks_sv.with_value(|bs| {
                                                bs.iter().map(|b| b.id.clone()).collect()
                                            });
                                            selected_ids.set(all);
                                        }
                                    >
                                        "Select All"
                                    </button>
                                    <button
                                        type="button"
                                        class="btn btn-sm"
                                        data-testid="issue-clear-blocks-btn"
                                        on:click=move |_| selected_ids.set(HashSet::new())
                                    >
                                        "Clear"
                                    </button>
                                </div>
                            </div>

                            <div class="issue-block-list" role="group" aria-labelledby="issue-blocks-label" data-testid="issue-block-list">
                                {blocks_sv.with_value(|all| {
                                    if all.is_empty() {
                                        view! {
                                            <div style="padding: 0.5rem; font-size: 0.8rem; color: var(--ink-muted);">
                                                "No extracted text blocks on this page."
                                            </div>
                                        }.into_any()
                                    } else {
                                        all.iter()
                                            .map(|b| {
                                                let bid = b.id.clone();
                                                let bid_check = bid.clone();
                                                let bid_toggle = bid.clone();
                                                let preview: String = b
                                                    .current_unicode_text
                                                    .chars()
                                                    .take(72)
                                                    .collect();
                                                let order = b.block_order + 1;
                                                let font_lbl = b.font_name.clone();
                                                view! {
                                                    <label class="issue-block-row">
                                                        <input
                                                            type="checkbox"
                                                            prop:checked=move || selected_ids.with(|s| s.contains(&bid_check))
                                                            on:change=move |ev| {
                                                                if let Some(target) = ev.target()
                                                                    && let Ok(inp) = target.dyn_into::<web_sys::HtmlInputElement>()
                                                                {
                                                                    let checked = inp.checked();
                                                                    selected_ids.update(|s| {
                                                                        if checked {
                                                                            s.insert(bid_toggle.clone());
                                                                        } else {
                                                                            s.remove(&bid_toggle);
                                                                        }
                                                                    });
                                                                }
                                                            }
                                                        />
                                                        <span class="mono issue-block-num">{format!("#{order}")}</span>
                                                        <span class="badge" style="font-size: 0.68rem;">{font_lbl}</span>
                                                        <span class="dev-text issue-block-snippet" lang="ne">{preview}</span>
                                                    </label>
                                                }
                                            })
                                            .collect_view()
                                            .into_any()
                                    }
                                })}
                            </div>
                        </div>

                        // Per-field privacy controls
                        <div class="issue-privacy-toggles" data-testid="issue-privacy-toggles">
                            <label class="issue-inline-check">
                                <input
                                    type="checkbox"
                                    data-testid="toggle-include-fonts"
                                    prop:checked=move || include_font_diagnostics.get()
                                    on:change=move |ev| {
                                        if let Some(target) = ev.target()
                                            && let Ok(inp) = target.dyn_into::<web_sys::HtmlInputElement>()
                                        {
                                            include_font_diagnostics.set(inp.checked());
                                        }
                                    }
                                />
                                <span>"Include font & CMap diagnostics"</span>
                            </label>
                            <label class="issue-inline-check">
                                <input
                                    type="checkbox"
                                    data-testid="toggle-include-unicode"
                                    prop:checked=move || include_unicode_text.get()
                                    on:change=move |ev| {
                                        if let Some(target) = ev.target()
                                            && let Ok(inp) = target.dyn_into::<web_sys::HtmlInputElement>()
                                        {
                                            include_unicode_text.set(inp.checked());
                                        }
                                    }
                                />
                                <span>"Include extracted Unicode text"</span>
                            </label>
                            <label class="issue-inline-check">
                                <input
                                    type="checkbox"
                                    data-testid="toggle-include-raw"
                                    prop:checked=move || include_raw_text.get()
                                    on:change=move |ev| {
                                        if let Some(target) = ev.target()
                                            && let Ok(inp) = target.dyn_into::<web_sys::HtmlInputElement>()
                                        {
                                            include_raw_text.set(inp.checked());
                                        }
                                    }
                                />
                                <span>"Include raw PDF span text (opt-in)"</span>
                            </label>
                        </div>

                        // Editable scrubbed text preview + 1-click Mask Numbers & Dates
                        <div class="issue-field">
                            <div class="row" style="justify-content: space-between; margin-bottom: 0.3rem;">
                                <label class="issue-label" for="issue-scrubbed-textarea" style="margin: 0;">
                                    "Scrubbed Selected Fields Preview (editable)"
                                </label>
                                <div class="row" style="gap: 0.3rem;">
                                    <button
                                        type="button"
                                        class="btn btn-sm"
                                        data-testid="mask-numbers-btn"
                                        title="Replace ASCII (0-9) and Devanagari (०-९) numbers, dates, IDs, and phone runs with [REDACTED]"
                                        on:click=move |_| {
                                            scrubbed_text.update(|txt| {
                                                *txt = mask_numbers_and_dates(txt);
                                            });
                                            text_manually_edited.set(true);
                                        }
                                    >
                                        <span aria-hidden="true">"🔒 "</span>"Mask Numbers & Dates"
                                    </button>
                                    <Show when=move || text_manually_edited.get()>
                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            data-testid="reset-scrubbed-text-btn"
                                            on:click=move |_| sync_scrubbed_from_selection()
                                        >
                                            <span aria-hidden="true">"↺ "</span>"Reset"
                                        </button>
                                    </Show>
                                </div>
                            </div>
                            <textarea
                                id="issue-scrubbed-textarea"
                                class="textarea mono"
                                style="min-height: 112px; font-size: 0.82rem;"
                                data-testid="issue-scrubbed-textarea"
                                placeholder="Select blocks above or redact any names, citizenship numbers, phone numbers, or amounts directly here..."
                                prop:value=move || scrubbed_text.get()
                                on:input=move |ev| {
                                    scrubbed_text.set(api::event_target_value(&ev));
                                    text_manually_edited.set(true);
                                }
                            />
                        </div>
                    </div>
                </div>

                // Prominent Public Disclaimer Callout & Mandatory Consent Checkbox
                <div class="issue-disclaimer" data-testid="issue-public-disclaimer">
                    <div class="issue-disclaimer-title">
                        <span aria-hidden="true">"⚠ "</span>"Public GitHub Issue & Privacy Notice"
                    </div>
                    <ul class="issue-disclaimer-list">
                        <li>
                            <strong>"Public visibility: "</strong>
                            "Submitting opens a public GitHub issue on "
                            <code>"github.com/prasincs/akshar"</code>
                            " visible to everyone. Please redact all personal names, citizenship/ID numbers, phone numbers, financial figures, and sensitive document details from both the text and screenshot above."
                        </li>
                        <li>
                            <strong>"Sample PDF & reproducibility policy: "</strong>
                            "For PDF-specific font, CMap, spacing, or layout artifacts, attaching a "
                            <strong>"redacted or public-domain sample PDF"</strong>
                            " on GitHub is strongly encouraged (never upload private/unredacted PDFs). "
                            <strong>"If you cannot attach a reproducible sample PDF, you must be ready to test and validate candidate fixes locally with your own document — otherwise the issue will be closed as unreproducible."</strong>
                        </li>
                        <li>
                            <strong>"Maintainer bandwidth: "</strong>
                            "The developer currently does not have bandwidth to track or respond to every issue individually, though clean redacted reports help prioritize future parser and font fixes."
                        </li>
                        <li>
                            <strong>"GitHub account & zero backend upload: "</strong>
                            "A GitHub account is required to submit the pre-filled form on GitHub. Everything stays 100% local in your browser until you click Submit on GitHub."
                        </li>
                    </ul>

                    <label class="issue-consent-row">
                        <input
                            type="checkbox"
                            data-testid="issue-consent-checkbox"
                            prop:checked=move || consent_checked.get()
                            on:change=move |ev| {
                                if let Some(target) = ev.target()
                                    && let Ok(inp) = target.dyn_into::<web_sys::HtmlInputElement>()
                                {
                                    consent_checked.set(inp.checked());
                                }
                            }
                        />
                        <span>
                            "I have redacted all private/sensitive information, understand this creates a public GitHub issue, and can either attach a public/redacted sample PDF or test candidate fixes locally (otherwise it will be closed as unreproducible)."
                        </span>
                    </label>
                </div>

                <Show when=move || action_status.get().is_some()>
                    {move || {
                        action_status.get().map(|(msg, maybe_url)| {
                            view! {
                                <div class="issue-status-banner" role="status" aria-live="polite" data-testid="issue-status-banner">
                                    <span>{msg}</span>
                                    {maybe_url.map(|url| view! {
                                        <a
                                            href=url
                                            target="_blank"
                                            rel="noopener noreferrer"
                                            class="btn btn-sm btn-primary"
                                            data-testid="issue-fallback-github-link"
                                        >
                                            "Open Pre-filled GitHub Issue ↗"
                                        </a>
                                    })}
                                </div>
                            }
                        })
                    }}
                </Show>

                // Submission & Export Action Bar
                <div class="issue-modal-footer">
                    <div class="row" style="gap: 0.45rem;">
                        <button
                            type="button"
                            class="btn btn-primary"
                            data-testid="issue-submit-github-btn"
                            disabled=move || !consent_checked.get() || !canvas_state.get().is_ready() || submitting.get()
                            on:click=primary_submit_action
                        >
                            {move || if submitting.get() {
                                "Preparing Redacted PNG..."
                            } else {
                                "Copy Redacted PNG & Open Pre-filled GitHub Issue ↗"
                            }}
                        </button>
                        <button
                            type="button"
                            class="btn"
                            data-testid="issue-download-png-btn"
                            disabled=move || !canvas_state.get().is_ready() || submitting.get()
                            on:click=download_redacted_png_action
                        >
                            "Download Redacted PNG"
                        </button>
                        <button
                            type="button"
                            class="btn"
                            data-testid="issue-copy-markdown-btn"
                            on:click=copy_markdown_action
                        >
                            "Copy Markdown Report"
                        </button>
                    </div>
                    <button
                        type="button"
                        class="btn"
                        on:click=move |_| on_close.run(())
                    >
                        "Close"
                    </button>
                </div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use akshar_types::{
        BlockStyle, FontResolutionTier, LegacyFont, TextAlign, VerificationState,
    };

    fn sample_block(order: usize, unicode: &str, raw: &str, bbox: BBox) -> BlockDto {
        BlockDto {
            id: format!("blk-{order}"),
            page_id: "page-1".to_string(),
            block_order: order,
            bbox,
            raw_text: raw.to_string(),
            font_name: "Preeti".to_string(),
            font_fingerprint: "abcdef1234567890".to_string(),
            transcoded_text: unicode.to_string(),
            vision_ocr_text: None,
            current_unicode_text: unicode.to_string(),
            english_text: None,
            confidence_score: 0.92,
            verification_state: VerificationState::Unverified,
            is_honeypot: false,
            style: BlockStyle {
                font_size_pt: 11.0,
                bold: true,
                italic: false,
                underline: false,
                align: TextAlign::Left,
                indent_pt: 0.0,
                line_spacing: 1.35,
            },
        }
    }

    fn sample_input() -> IssueReportInput {
        IssueReportInput {
            category: ISSUE_CATEGORIES[0].to_string(),
            title: "Joined words in Preeti clause".to_string(),
            summary: "Expected space between नेपाल and सरकार".to_string(),
            page_number: 2,
            extraction_mode: "native_text".to_string(),
            runtime_mode: "Static Browser Wasm (Zero-Backend)".to_string(),
            app_version: "0.1.0".to_string(),
            font_audit: vec![FontAuditEntry {
                raw_font_name: "ABCDEF+Preeti".to_string(),
                font_fingerprint: "1234567890abcdef".to_string(),
                resolved_font: LegacyFont::Preeti,
                tier: FontResolutionTier::FontNameMatch,
                span_count: 14,
                cmap_health: CmapHealth::PartialToUnicodeRepaired,
                recovered_cid_count: 3,
                unresolved_cid_count: 1,
            }],
            selected_blocks: vec![sample_block(
                0,
                "नेपालसरकार मिति २०८१/०४/१५",
                "g]kfn;/sf/ ldlt @)*!/)$,!%",
                BBox::clamped(0.1, 0.2, 0.8, 0.3),
            )],
            include_font_diagnostics: true,
            include_unicode_text: true,
            include_raw_text: false,
            scrubbed_blocks_text: None,
            redaction_count: 2,
            cropped_to_selection: true,
            source_url: None,
        }
    }

    fn percent_decode_utf8(encoded: &str) -> Result<String, String> {
        let bytes = encoded.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if i + 2 >= bytes.len() {
                    return Err("Dangling percent escape".to_string());
                }
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .map_err(|_| "Non-ASCII hex".to_string())?;
                let val = u8::from_str_radix(hex, 16)
                    .map_err(|_| format!("Invalid hex escape: %{hex}"))?;
                out.push(val);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).map_err(|e| format!("Invalid UTF-8 after decode: {e}"))
    }

    #[test]
    fn url_builder_contains_expected_template_labels_category_and_hint() {
        let input = sample_input();
        let url = build_github_issue_url(&input);

        assert!(url.starts_with("https://github.com/prasincs/akshar/issues/new?"));
        assert!(url.contains("template=rendering-bug.yml"));
        assert!(url.contains("labels=bug%2Crendering-report"));
        assert!(url.contains(&format!("category={}", percent_encode(ISSUE_CATEGORIES[0]))));
        assert!(url.contains(&format!(
            "screenshot={}",
            percent_encode(SCREENSHOT_PASTE_HINT)
        )));
        assert!(url.len() <= MAX_GITHUB_URL_LEN);

        // Verify raw PDF span text was NOT included since include_raw_text is false
        assert!(!url.contains(&percent_encode("g]kfn;/sf/")));
    }

    #[test]
    fn url_builder_caps_length_without_splitting_devanagari_utf8() {
        let mut input = sample_input();
        let giant_devanagari = "नेपालको संविधान बमोजिम कार्यालयको सम्झौता विवरण ".repeat(400);
        input.title = format!("शीर्षक {}", "अक्षर".repeat(80));
        input.summary = giant_devanagari.clone();
        input.scrubbed_blocks_text = Some(giant_devanagari);

        let url = build_github_issue_url(&input);
        assert!(
            url.len() <= MAX_GITHUB_URL_LEN,
            "URL length {} exceeded cap {}",
            url.len(),
            MAX_GITHUB_URL_LEN
        );
        assert!(url.is_ascii(), "Percent-encoded URL must be pure ASCII");

        // Every query parameter value must cleanly percent-decode back to valid UTF-8
        let query = url.split_once('?').expect("query string").1;
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').expect("key=val");
            let decoded = percent_decode_utf8(v)
                .unwrap_or_else(|err| panic!("Param `{k}` failed UTF-8 decode: {err}"));
            assert!(!decoded.contains('\u{FFFD}'));
        }
    }

    #[test]
    fn mask_numbers_and_dates_handles_ascii_and_devanagari_runs() {
        let input = "मिति २०८१/०४/१५ (2081-04-15) मा ना.प्र.नं. १२-०१-७५-०१२३४, फोन 9841-234567 र रू १,२५,०००.५०।";
        let scrubbed = mask_numbers_and_dates(input);
        assert_eq!(
            scrubbed,
            "मिति [REDACTED] ([REDACTED]) मा ना.प्र.नं. [REDACTED], फोन [REDACTED] र रू [REDACTED]।"
        );

        // Preserves trailing punctuation and non-digit text
        assert_eq!(
            mask_numbers_and_dates("Section 12. श्री राम बहादुर।"),
            "Section [REDACTED]. श्री राम बहादुर।"
        );
        assert_eq!(mask_numbers_and_dates("नेपाल सरकार"), "नेपाल सरकार");
    }

    #[test]
    fn redact_outside_selected_blocks_geometry_math() {
        // Empty selection -> no blackout rects
        assert!(compute_redact_outside_rects(&[], 0.015).is_empty());

        // Single centered block -> 4 non-overlapping exterior strips
        let center = [BBox::clamped(0.25, 0.30, 0.75, 0.50)];
        let rects = compute_redact_outside_rects(&center, 0.02);
        assert_eq!(rects.len(), 4);

        // Keep region should be [0.23, 0.28] .. [0.77, 0.52]
        let keep_x0 = 0.23f32;
        let keep_y0 = 0.28f32;
        let keep_x1 = 0.77f32;
        let keep_y1 = 0.52f32;

        // None of the blackout rects may overlap the kept interior
        for r in &rects {
            let overlaps_x = r.x0 < keep_x1 - 1e-4 && r.x1 > keep_x0 + 1e-4;
            let overlaps_y = r.y0 < keep_y1 - 1e-4 && r.y1 > keep_y0 + 1e-4;
            assert!(
                !(overlaps_x && overlaps_y),
                "Blackout rect {r:?} overlapped keep zone"
            );
        }

        // Total area of blackout rects + keep zone must equal 1.0 (full page coverage)
        let blackout_area: f32 = rects.iter().map(|r| r.width() * r.height()).sum();
        let keep_area = (keep_x1 - keep_x0) * (keep_y1 - keep_y0);
        assert!((blackout_area + keep_area - 1.0).abs() < 1e-4);

        // Top-left corner block -> only bottom and right strips (2 rects)
        let corner = [BBox::clamped(0.0, 0.0, 0.4, 0.3)];
        let corner_rects = compute_redact_outside_rects(&corner, 0.01);
        assert_eq!(corner_rects.len(), 2);

        // Full-page block -> 0 blackout rects
        let full = [BBox::clamped(0.0, 0.0, 1.0, 1.0)];
        assert!(compute_redact_outside_rects(&full, 0.01).is_empty());
    }

    #[test]
    fn crop_rect_and_pointer_coord_mapping() {
        let boxes = [
            BBox::clamped(0.2, 0.2, 0.4, 0.3),
            BBox::clamped(0.5, 0.4, 0.8, 0.6),
        ];
        let crop = compute_crop_rect(&boxes, 0.05).expect("crop rect");
        assert!((crop.x0 - 0.15).abs() < 1e-5);
        assert!((crop.y0 - 0.15).abs() < 1e-5);
        assert!((crop.x1 - 0.85).abs() < 1e-5);
        assert!((crop.y1 - 0.65).abs() < 1e-5);

        // Canvas displayed at 400x600 CSS px with 1200x1800 intrinsic px (3x scale)
        let (nx, ny) = map_client_coords_to_normalized(
            (300.0, 350.0),
            (100.0, 50.0),
            (400.0, 600.0),
            (1200, 1800),
        )
        .expect("mapped coords");
        assert!((nx - 0.5).abs() < 1e-5);
        assert!((ny - 0.5).abs() < 1e-5);

        // Clamped outside bounds
        let (cx, cy) = map_client_coords_to_normalized(
            (50.0, 999.0),
            (100.0, 50.0),
            (400.0, 600.0),
            (1200, 1800),
        )
        .expect("clamped coords");
        assert_eq!((cx, cy), (0.0, 1.0));
    }

    #[test]
    fn markdown_report_excludes_raw_text_by_default_and_includes_when_opted_in() {
        let mut input = sample_input();
        let md_default = format_markdown_report(&input);
        assert!(md_default.contains("# [Rendering]: Joined words in Preeti clause"));
        assert!(md_default.contains("ABCDEF+Preeti"));
        assert!(md_default.contains("partial_to_unicode_repaired"));
        assert!(md_default.contains("नेपालसरकार"));
        assert!(
            !md_default.contains("g]kfn;/sf/"),
            "Raw PDF span text must NOT appear unless opted in"
        );
        assert!(!md_default.contains("Raw PDF span:"));

        // Opt-in raw PDF span text
        input.include_raw_text = true;
        let md_with_raw = format_markdown_report(&input);
        assert!(md_with_raw.contains("Raw PDF span: g]kfn;/sf/ ldlt @)*!/)$,!%"));

        // Disable font diagnostics
        input.include_font_diagnostics = false;
        let md_no_fonts = format_markdown_report(&input);
        assert!(!md_no_fonts.contains("Font & CMap Audit"));
        assert!(!md_no_fonts.contains("ABCDEF+Preeti"));
    }

    #[test]
    fn includes_cyberchef_repro_link_when_public_source_url_is_present() {
        let mut input = sample_input();
        input.source_url = Some(
            "https://www.moljpa.gov.np/public/uploads/d869b9f2-3bca-429a-a795-478b4fc02d2c.pdf"
                .to_string(),
        );
        let diag = format_diagnostics(&input);
        let expected_repro = "https://nextdoorhacker.com/akshar/#pdf=https%3A%2F%2Fwww.moljpa.gov.np%2Fpublic%2Fuploads%2Fd869b9f2-3bca-429a-a795-478b4fc02d2c.pdf&page=2";
        assert!(
            diag.contains(expected_repro),
            "Expected CyberChef repro link in diagnostics, got:\n{diag}"
        );

        let gh_url = build_github_issue_url(&input);
        assert!(gh_url.contains(&percent_encode(expected_repro)));
        assert!(gh_url.len() <= MAX_GITHUB_URL_LEN);

        // Dangerous schemes must never be embedded as repro links
        input.source_url = Some("javascript:alert(1)".to_string());
        let diag_bad = format_diagnostics(&input);
        assert!(!diag_bad.contains("Repro Link"));
    }

    #[test]
    fn issue35_privacy_toggle_bypass_prevented_after_manual_edit_or_clear() {
        let mut input = sample_input();
        // Simulate user manually editing scrubbed text (or clicking Mask Numbers & Dates)
        input.scrubbed_blocks_text = Some("SENSITIVE_EDITED_SECRET 12345".to_string());
        // Now user unchecks BOTH text-inclusion toggles
        input.include_unicode_text = false;
        input.include_raw_text = false;
        assert_eq!(
            resolve_scrubbed_blocks_text(
                &input.selected_blocks,
                input.include_unicode_text,
                input.include_raw_text,
                input.scrubbed_blocks_text.as_deref(),
            ),
            None
        );
        let md = format_markdown_report(&input);
        let gh_url = build_github_issue_url(&input);
        assert!(!md.contains("SENSITIVE_EDITED_SECRET"));
        assert!(!gh_url.contains("SENSITIVE_EDITED_SECRET"));
        assert!(md.contains("Selected Blocks (Text Excluded)"));

        // Now keep toggles ON, but clear selected blocks
        input.include_unicode_text = true;
        input.selected_blocks.clear();
        assert_eq!(
            resolve_scrubbed_blocks_text(
                &input.selected_blocks,
                input.include_unicode_text,
                input.include_raw_text,
                input.scrubbed_blocks_text.as_deref(),
            ),
            None
        );
        let md_cleared = format_markdown_report(&input);
        let gh_url_cleared = build_github_issue_url(&input);
        assert!(!md_cleared.contains("SENSITIVE_EDITED_SECRET"));
        assert!(!gh_url_cleared.contains("SENSITIVE_EDITED_SECRET"));
    }

    #[test]
    fn issue35_drag_state_cancel_and_pointer_id_isolation() {
        let mut state = DragState::Dragging {
            pointer_id: 7,
            start: (0.1, 0.2),
            current: (0.6, 0.7),
        };
        // Mismatched pointer cannot commit or cancel active drag
        assert!(state.commit(99, Some((0.9, 0.9))).is_none());
        assert!(matches!(state, DragState::Dragging { pointer_id: 7, .. }));
        state.cancel(99);
        assert!(matches!(state, DragState::Dragging { pointer_id: 7, .. }));

        // Cancel (pointercancel / lostpointercapture) discards drag without emitting a box
        state.cancel(7);
        assert_eq!(state, DragState::Idle);
        assert!(state.active_rect().is_none());

        // Matching pointerup commits a valid non-trivial redaction box
        state = DragState::Dragging {
            pointer_id: 3,
            start: (0.1, 0.2),
            current: (0.2, 0.3),
        };
        let rect = state.commit(3, Some((0.5, 0.6))).expect("commit drag");
        assert_eq!(state, DragState::Idle);
        assert!((rect.x0 - 0.1).abs() < 1e-5 && (rect.x1 - 0.5).abs() < 1e-5);
    }
}
