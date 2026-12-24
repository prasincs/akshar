//! Zero-ground-truth hybrid routing gate (`#![forbid(unsafe_code)]`, Wasm-safe).
//!
//! Decides whether a PDF page can stay on the fast deterministic text-layer path
//! (`RouteTarget::FastTextLayer`) or should escalate either suspect zones
//! (`RouteTarget::FallbackOcrZone`) or the entire page (`RouteTarget::FallbackOcrPage`)
//! to OCR / Vision-LLM fallback.

#![forbid(unsafe_code)]

use akshar_types::BBox;
use serde::{Deserialize, Serialize};

/// Threshold policy controlling the zero-ground-truth hybrid routing gate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RoutingPolicy {
    /// Minimum acceptable deterministic transcoding confidence in `0.0..=1.0` (default `0.78`).
    ///
    /// Pages strictly below this value emit [`RoutingReason::LowTranscodeConfidence`].
    pub min_confidence: f32,
    /// Minimum acceptable render-to-render visual verification score in `0.0..=1.0` (default `0.62`).
    ///
    /// Matches `VisualVerifyConfig::default().pass_threshold`. Pages strictly below this value
    /// emit [`RoutingReason::VisualVerifyFail`].
    pub min_visual_score: f32,
    /// Maximum fraction of dark foreground ink pixels allowed outside extracted text `BBox`es
    /// (default `0.15`).
    ///
    /// Pages strictly above this value emit [`RoutingReason::UncoveredInkDensity`].
    pub max_uncovered_ink_ratio: f32,
    /// Maximum fraction of characters/spans with poisoned or unresolved `ToUnicode` CMap entries
    /// (default `0.05`).
    ///
    /// Pages strictly above this value emit [`RoutingReason::PoisonedCmap`].
    pub max_poisoned_cmap_ratio: f32,
}

impl Default for RoutingPolicy {
    fn default() -> Self {
        Self {
            min_confidence: 0.78,
            min_visual_score: 0.62,
            max_uncovered_ink_ratio: 0.15,
            max_poisoned_cmap_ratio: 0.05,
        }
    }
}

/// Reason explaining why a page received its routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingReason {
    /// All available zero-ground-truth checks passed cleanly.
    CleanTextLayer,
    /// Page lacks a usable text layer or extracted zero characters (blank or raster scan).
    EmptyOrScannedPage,
    /// Transcoder confidence dropped below [`RoutingPolicy::min_confidence`].
    LowTranscodeConfidence,
    /// Poisoned or unresolved `ToUnicode` CMap ratio exceeded [`RoutingPolicy::max_poisoned_cmap_ratio`].
    PoisonedCmap,
    /// Render-to-render visual verification dropped below [`RoutingPolicy::min_visual_score`].
    VisualVerifyFail,
    /// Significant raster ink fell outside extracted text bounding boxes.
    UncoveredInkDensity,
    /// Visual or structural word-gap analysis detected fused or missing word spaces.
    MissingSpacesSuspected,
}

impl RoutingReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CleanTextLayer => "clean_text_layer",
            Self::EmptyOrScannedPage => "empty_or_scanned_page",
            Self::LowTranscodeConfidence => "low_transcode_confidence",
            Self::PoisonedCmap => "poisoned_cmap",
            Self::VisualVerifyFail => "visual_verify_fail",
            Self::UncoveredInkDensity => "uncovered_ink_density",
            Self::MissingSpacesSuspected => "missing_spaces_suspected",
        }
    }
}

/// Routing destination selected for a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteTarget {
    /// Keep the fast deterministic text-layer extraction output.
    FastTextLayer,
    /// Run OCR / Vision fallback only on suspect zones/blocks.
    FallbackOcrZone,
    /// Run OCR / Vision fallback across the entire page.
    FallbackOcrPage,
}

impl RouteTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FastTextLayer => "fast_text_layer",
            Self::FallbackOcrZone => "fallback_ocr_zone",
            Self::FallbackOcrPage => "fallback_ocr_page",
        }
    }
}

/// Zero-ground-truth signals collected for a single PDF page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageRoutingInput {
    /// Whether the page contains a PDF text layer at all.
    pub has_text_layer: bool,
    /// Number of extracted non-empty characters on the page.
    pub text_char_count: usize,
    /// Mean/aggregate deterministic transcoding confidence in `0.0..=1.0`.
    pub transcode_confidence: f32,
    /// Fraction of spans/characters suspected to have poisoned `ToUnicode` CMap mappings (`0.0..=1.0`).
    pub poisoned_cmap_ratio: f32,
    /// Optional render-to-render visual verification score (`0.0..=1.0`).
    pub visual_score: Option<f32>,
    /// Optional fraction of dark ink pixels outside extracted text bounding boxes (`0.0..=1.0`).
    pub uncovered_ink_ratio: Option<f32>,
    /// True when word-gap analysis suspects fused or dropped spaces.
    pub missing_spaces_suspected: bool,
    /// Count of individual blocks/zones flagged as suspect (informational for zone fallback).
    pub flagged_zone_count: usize,
}

impl PageRoutingInput {
    /// Convenience constructor for a clean born-digital page with optional visual/ink signals.
    pub fn clean(text_char_count: usize) -> Self {
        Self {
            has_text_layer: text_char_count > 0,
            text_char_count,
            transcode_confidence: 1.0,
            poisoned_cmap_ratio: 0.0,
            visual_score: None,
            uncovered_ink_ratio: None,
            missing_spaces_suspected: false,
            flagged_zone_count: 0,
        }
    }
}

/// Output of [`decide_page_route`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingDecision {
    pub route: RouteTarget,
    pub reasons: Vec<RoutingReason>,
    /// Composite normalized routing risk score in `0.0..=1.0` (`0.0` = clean, `1.0` = definite OCR).
    pub risk_score: f32,
}

#[inline]
fn sanitize_unit_ratio(value: f32, nan_fallback: f32) -> f32 {
    if value.is_nan() {
        nan_fallback.clamp(0.0, 1.0)
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// Deterministic zero-ground-truth routing gate deciding fast text-layer vs. zone/page OCR fallback.
///
/// Evaluates all available signals independently so every triggered [`RoutingReason`] is returned
/// in a fixed deterministic order. Combines per-signal probabilities via noisy-OR
/// (`1.0 - prod(1.0 - p_i)`) to keep `risk_score` strictly inside `[0.0, 1.0]` and monotonic
/// in signal severity.
pub fn decide_page_route(input: &PageRoutingInput, policy: &RoutingPolicy) -> RoutingDecision {
    if !input.has_text_layer || input.text_char_count == 0 {
        return RoutingDecision {
            route: RouteTarget::FallbackOcrPage,
            reasons: vec![RoutingReason::EmptyOrScannedPage],
            risk_score: 1.0,
        };
    }

    let min_conf = sanitize_unit_ratio(policy.min_confidence, 0.78);
    let min_visual = sanitize_unit_ratio(policy.min_visual_score, 0.62);
    let max_uncovered = sanitize_unit_ratio(policy.max_uncovered_ink_ratio, 0.15);
    let max_poisoned = sanitize_unit_ratio(policy.max_poisoned_cmap_ratio, 0.05);

    let conf = sanitize_unit_ratio(input.transcode_confidence, 0.0);
    let poisoned = sanitize_unit_ratio(input.poisoned_cmap_ratio, 1.0);

    let mut reasons = Vec::new();
    let mut survival = 1.0f32;
    let mut severe_page_signal = false;

    if conf < min_conf {
        reasons.push(RoutingReason::LowTranscodeConfidence);
        let deficit = ((min_conf - conf) / min_conf.max(f32::EPSILON)).clamp(0.0, 1.0);
        let p = (0.45 + 0.45 * deficit).clamp(0.0, 1.0);
        survival *= 1.0 - p;
        if conf < 0.35 {
            severe_page_signal = true;
        }
    }

    if poisoned > max_poisoned {
        reasons.push(RoutingReason::PoisonedCmap);
        let excess = ((poisoned - max_poisoned) / (1.0 - max_poisoned).max(f32::EPSILON))
            .clamp(0.0, 1.0);
        let p = (0.50 + 0.45 * excess).clamp(0.0, 1.0);
        survival *= 1.0 - p;
        if poisoned >= 0.50 {
            severe_page_signal = true;
        }
    }

    if let Some(raw_visual) = input.visual_score {
        let visual = sanitize_unit_ratio(raw_visual, 0.0);
        if visual < min_visual {
            reasons.push(RoutingReason::VisualVerifyFail);
            let deficit = ((min_visual - visual) / min_visual.max(f32::EPSILON)).clamp(0.0, 1.0);
            let p = (0.45 + 0.45 * deficit).clamp(0.0, 1.0);
            survival *= 1.0 - p;
            if visual < 0.30 {
                severe_page_signal = true;
            }
        }
    }

    if let Some(raw_uncovered) = input.uncovered_ink_ratio {
        let uncovered = sanitize_unit_ratio(raw_uncovered, 1.0);
        if uncovered > max_uncovered {
            reasons.push(RoutingReason::UncoveredInkDensity);
            let excess = ((uncovered - max_uncovered) / (1.0 - max_uncovered).max(f32::EPSILON))
                .clamp(0.0, 1.0);
            let p = (0.45 + 0.45 * excess).clamp(0.0, 1.0);
            survival *= 1.0 - p;
            if uncovered >= 0.50 {
                severe_page_signal = true;
            }
        }
    }

    if input.missing_spaces_suspected {
        reasons.push(RoutingReason::MissingSpacesSuspected);
        survival *= 1.0 - 0.45;
    }

    if reasons.is_empty() {
        return RoutingDecision {
            route: RouteTarget::FastTextLayer,
            reasons: vec![RoutingReason::CleanTextLayer],
            risk_score: 0.0,
        };
    }

    let risk_score = (1.0 - survival).clamp(0.0, 1.0);
    let route = if severe_page_signal || risk_score >= 0.70 || reasons.len() >= 3 {
        RouteTarget::FallbackOcrPage
    } else {
        RouteTarget::FallbackOcrZone
    };

    RoutingDecision {
        route,
        reasons,
        risk_score,
    }
}

/// Compute the fraction of foreground ink pixels in `ink_mask` that lie outside all `text_bboxes`.
///
/// `ink_mask` is a row-major `width * height` byte slice where non-zero values represent dark
/// foreground ink and `0` represents background paper. Bounding boxes are normalized page-space
/// coordinates (`0.0..=1.0`, top-left origin).
///
/// Returns `0.0` for zero dimensions, overflowing sizes, empty masks, or masks with no ink pixels.
/// Handles short masks and non-finite/un-ordered bounding boxes without panicking.
pub fn compute_uncovered_ink_ratio(
    ink_mask: &[u8],
    width: usize,
    height: usize,
    text_bboxes: &[BBox],
) -> f32 {
    if width == 0 || height == 0 || ink_mask.is_empty() {
        return 0.0;
    }
    let Some(expected_len) = width.checked_mul(height) else {
        return 0.0;
    };
    let effective_len = ink_mask.len().min(expected_len);

    let wf = width as f32;
    let hf = height as f32;
    let mut rects: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(text_bboxes.len());
    for bbox in text_bboxes {
        if !(bbox.x0.is_finite()
            && bbox.y0.is_finite()
            && bbox.x1.is_finite()
            && bbox.y1.is_finite())
        {
            continue;
        }
        let clamped = BBox::clamped(bbox.x0, bbox.y0, bbox.x1, bbox.y1);
        let x0 = (clamped.x0 * wf).floor() as usize;
        let y0 = (clamped.y0 * hf).floor() as usize;
        let x1 = (clamped.x1 * wf).ceil().min(wf) as usize;
        let y1 = (clamped.y1 * hf).ceil().min(hf) as usize;
        if x1 > x0 && y1 > y0 {
            rects.push((x0, y0, x1, y1));
        }
    }

    let mut active_x_ranges: Vec<(usize, usize)> = Vec::with_capacity(rects.len());
    let mut total_ink = 0usize;
    let mut uncovered_ink = 0usize;

    for y in 0..height {
        let row_start = y * width;
        if row_start >= effective_len {
            break;
        }
        let row_end = (row_start + width).min(effective_len);
        let row = &ink_mask[row_start..row_end];

        active_x_ranges.clear();
        for &(x0, y0, x1, y1) in &rects {
            if y >= y0 && y < y1 {
                active_x_ranges.push((x0, x1));
            }
        }

        for (x, &px) in row.iter().enumerate() {
            if px == 0 {
                continue;
            }
            total_ink += 1;
            let covered = active_x_ranges
                .iter()
                .any(|&(x0, x1)| x >= x0 && x < x1);
            if !covered {
                uncovered_ink += 1;
            }
        }
    }

    if total_ink == 0 {
        0.0
    } else {
        (uncovered_ink as f32 / total_ink as f32).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_page_stays_on_fast_text_layer() {
        let policy = RoutingPolicy::default();
        let mut input = PageRoutingInput::clean(420);
        input.visual_score = Some(0.84);
        input.uncovered_ink_ratio = Some(0.04);

        let decision = decide_page_route(&input, &policy);
        assert_eq!(decision.route, RouteTarget::FastTextLayer);
        assert_eq!(decision.reasons, vec![RoutingReason::CleanTextLayer]);
        assert!((decision.risk_score - 0.0).abs() < 1e-6);
    }

    #[test]
    fn empty_or_scanned_page_routes_to_full_page_ocr() {
        let policy = RoutingPolicy::default();

        let no_layer = PageRoutingInput {
            has_text_layer: false,
            text_char_count: 100,
            ..PageRoutingInput::clean(100)
        };
        let d1 = decide_page_route(&no_layer, &policy);
        assert_eq!(d1.route, RouteTarget::FallbackOcrPage);
        assert_eq!(d1.reasons, vec![RoutingReason::EmptyOrScannedPage]);
        assert!((d1.risk_score - 1.0).abs() < 1e-6);

        let zero_chars = PageRoutingInput::clean(0);
        let d2 = decide_page_route(&zero_chars, &policy);
        assert_eq!(d2.route, RouteTarget::FallbackOcrPage);
        assert_eq!(d2.reasons, vec![RoutingReason::EmptyOrScannedPage]);
        assert!((d2.risk_score - 1.0).abs() < 1e-6);
    }

    #[test]
    fn individual_reasons_trigger_zone_fallback_when_mild() {
        let policy = RoutingPolicy::default();

        let low_conf = PageRoutingInput {
            transcode_confidence: 0.72,
            ..PageRoutingInput::clean(200)
        };
        let d_conf = decide_page_route(&low_conf, &policy);
        assert_eq!(d_conf.route, RouteTarget::FallbackOcrZone);
        assert_eq!(d_conf.reasons, vec![RoutingReason::LowTranscodeConfidence]);
        assert!(d_conf.risk_score > 0.0 && d_conf.risk_score < 0.70);

        let cmap = PageRoutingInput {
            poisoned_cmap_ratio: 0.12,
            ..PageRoutingInput::clean(200)
        };
        let d_cmap = decide_page_route(&cmap, &policy);
        assert_eq!(d_cmap.route, RouteTarget::FallbackOcrZone);
        assert_eq!(d_cmap.reasons, vec![RoutingReason::PoisonedCmap]);

        let vis = PageRoutingInput {
            visual_score: Some(0.55),
            ..PageRoutingInput::clean(200)
        };
        let d_vis = decide_page_route(&vis, &policy);
        assert_eq!(d_vis.route, RouteTarget::FallbackOcrZone);
        assert_eq!(d_vis.reasons, vec![RoutingReason::VisualVerifyFail]);

        let ink = PageRoutingInput {
            uncovered_ink_ratio: Some(0.22),
            ..PageRoutingInput::clean(200)
        };
        let d_ink = decide_page_route(&ink, &policy);
        assert_eq!(d_ink.route, RouteTarget::FallbackOcrZone);
        assert_eq!(d_ink.reasons, vec![RoutingReason::UncoveredInkDensity]);

        let spaces = PageRoutingInput {
            missing_spaces_suspected: true,
            ..PageRoutingInput::clean(200)
        };
        let d_spaces = decide_page_route(&spaces, &policy);
        assert_eq!(d_spaces.route, RouteTarget::FallbackOcrZone);
        assert_eq!(d_spaces.reasons, vec![RoutingReason::MissingSpacesSuspected]);
    }

    #[test]
    fn exact_policy_boundaries_stay_clean() {
        let policy = RoutingPolicy::default();
        let at_boundary = PageRoutingInput {
            has_text_layer: true,
            text_char_count: 150,
            transcode_confidence: policy.min_confidence,
            poisoned_cmap_ratio: policy.max_poisoned_cmap_ratio,
            visual_score: Some(policy.min_visual_score),
            uncovered_ink_ratio: Some(policy.max_uncovered_ink_ratio),
            missing_spaces_suspected: false,
            flagged_zone_count: 0,
        };
        let decision = decide_page_route(&at_boundary, &policy);
        assert_eq!(decision.route, RouteTarget::FastTextLayer);
        assert_eq!(decision.reasons, vec![RoutingReason::CleanTextLayer]);
        assert!((decision.risk_score - 0.0).abs() < 1e-6);
    }

    #[test]
    fn severe_or_compound_signals_escalate_to_page_ocr() {
        let policy = RoutingPolicy::default();

        let severe_cmap = PageRoutingInput {
            poisoned_cmap_ratio: 0.65,
            ..PageRoutingInput::clean(300)
        };
        let d_severe = decide_page_route(&severe_cmap, &policy);
        assert_eq!(d_severe.route, RouteTarget::FallbackOcrPage);
        assert_eq!(d_severe.reasons, vec![RoutingReason::PoisonedCmap]);
        assert!(d_severe.risk_score >= 0.70);

        let compound = PageRoutingInput {
            transcode_confidence: 0.70,
            visual_score: Some(0.55),
            missing_spaces_suspected: true,
            ..PageRoutingInput::clean(300)
        };
        let d_compound = decide_page_route(&compound, &policy);
        assert_eq!(d_compound.route, RouteTarget::FallbackOcrPage);
        assert_eq!(
            d_compound.reasons,
            vec![
                RoutingReason::LowTranscodeConfidence,
                RoutingReason::VisualVerifyFail,
                RoutingReason::MissingSpacesSuspected,
            ]
        );
        assert!(d_compound.risk_score > d_severe.risk_score.min(0.70));
    }

    #[test]
    fn nan_inputs_fail_safe_to_ocr() {
        let policy = RoutingPolicy::default();
        let input = PageRoutingInput {
            has_text_layer: true,
            text_char_count: 50,
            transcode_confidence: f32::NAN,
            poisoned_cmap_ratio: f32::NAN,
            visual_score: Some(f32::NAN),
            uncovered_ink_ratio: Some(f32::NAN),
            missing_spaces_suspected: false,
            flagged_zone_count: 0,
        };
        let decision = decide_page_route(&input, &policy);
        assert_eq!(decision.route, RouteTarget::FallbackOcrPage);
        assert!(decision.risk_score.is_finite() && decision.risk_score > 0.9);
        assert!(decision.reasons.contains(&RoutingReason::LowTranscodeConfidence));
        assert!(decision.reasons.contains(&RoutingReason::PoisonedCmap));
        assert!(decision.reasons.contains(&RoutingReason::VisualVerifyFail));
        assert!(decision.reasons.contains(&RoutingReason::UncoveredInkDensity));
    }

    #[test]
    fn uncovered_ink_ratio_handles_zero_dimensions_and_empty_ink() {
        assert!((compute_uncovered_ink_ratio(&[], 0, 10, &[]) - 0.0).abs() < 1e-6);
        assert!((compute_uncovered_ink_ratio(&[], 10, 0, &[]) - 0.0).abs() < 1e-6);
        assert!((compute_uncovered_ink_ratio(&[], 10, 10, &[]) - 0.0).abs() < 1e-6);
        let blank = vec![0u8; 100];
        assert!((compute_uncovered_ink_ratio(&blank, 10, 10, &[]) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn uncovered_ink_ratio_computes_exact_fractions() {
        // 10x10 grid with 4 dark pixels: (1,1), (2,2) inside top-left quadrant,
        // and (8,8), (9,9) outside.
        let mut mask = vec![0u8; 100];
        mask[10 + 1] = 255;
        mask[2 * 10 + 2] = 128;
        mask[8 * 10 + 8] = 255;
        mask[9 * 10 + 9] = 1;

        assert!((compute_uncovered_ink_ratio(&mask, 10, 10, &[]) - 1.0).abs() < 1e-6);

        let top_left = [BBox::clamped(0.0, 0.0, 0.5, 0.5)];
        assert!((compute_uncovered_ink_ratio(&mask, 10, 10, &top_left) - 0.5).abs() < 1e-6);

        let full = [BBox::clamped(0.0, 0.0, 1.0, 1.0)];
        assert!((compute_uncovered_ink_ratio(&mask, 10, 10, &full) - 0.0).abs() < 1e-6);

        // Non-finite bbox is safely ignored and short mask never panics.
        let bad_bbox = [BBox {
            x0: f32::NAN,
            y0: 0.0,
            x1: 1.0,
            y1: 1.0,
        }];
        assert!((compute_uncovered_ink_ratio(&mask[..50], 10, 10, &bad_bbox) - 1.0).abs() < 1e-6);
    }
}
