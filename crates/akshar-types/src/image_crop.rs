//! Pure-Rust, zero-dependency archival document crop detection shared between
//! native PDF ingestion (`akshar-pdf`) and browser Wasm interactive cropping (`akshar-web`).

use serde::{Deserialize, Serialize};

/// Normalized crop rectangle (`0.0..=1.0`, top-left origin).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
pub struct CropRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Default for CropRect {
    fn default() -> Self {
        Self::FULL
    }
}

impl CropRect {
    pub const FULL: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 1.0,
        y1: 1.0,
    };

    /// Clamp coordinates into `0.0..=1.0` and ensure a minimum positive box size.
    pub fn clamped(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let mut lx0 = x0.min(x1).clamp(0.0, 1.0);
        let mut ly0 = y0.min(y1).clamp(0.0, 1.0);
        let mut lx1 = x0.max(x1).clamp(0.0, 1.0);
        let mut ly1 = y0.max(y1).clamp(0.0, 1.0);
        if lx1 - lx0 < 0.02 {
            lx1 = (lx0 + 0.02).min(1.0);
            lx0 = (lx1 - 0.02).max(0.0);
        }
        if ly1 - ly0 < 0.02 {
            ly1 = (ly0 + 0.02).min(1.0);
            ly0 = (ly1 - 0.02).max(0.0);
        }
        Self {
            x0: lx0,
            y0: ly0,
            x1: lx1,
            y1: ly1,
        }
    }

    pub fn width(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    pub fn height(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    /// Convert to pixel coordinates `(x, y, width, height)` for an image of size `(img_w, img_h)`.
    pub fn to_pixels(&self, img_w: u32, img_h: u32) -> (u32, u32, u32, u32) {
        if img_w == 0 || img_h == 0 {
            return (0, 0, 0, 0);
        }
        let c = Self::clamped(self.x0, self.y0, self.x1, self.y1);
        let x0 = (c.x0 * img_w as f32).floor().clamp(0.0, img_w.saturating_sub(1) as f32) as u32;
        let y0 = (c.y0 * img_h as f32).floor().clamp(0.0, img_h.saturating_sub(1) as f32) as u32;
        let x1 = (c.x1 * img_w as f32).ceil().clamp((x0 + 1) as f32, img_w as f32) as u32;
        let y1 = (c.y1 * img_h as f32).ceil().clamp((y0 + 1) as f32, img_h as f32) as u32;
        (x0, y0, x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1))
    }

    pub fn is_full(&self) -> bool {
        self.x0 <= 0.005 && self.y0 <= 0.005 && self.x1 >= 0.995 && self.y1 >= 0.995
    }
}

/// Strategy for automatic parseable-area detection on uploaded scan photos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "../../../bindings/ts/generated/"))]
#[serde(rename_all = "snake_case")]
pub enum AutoCropMode {
    /// Detect the full physical paper sheet, excluding dark scanner mats, rulers, and color cards.
    Sheet,
    /// Crop tightly around dark ink/text inside the detected paper sheet (with small margin).
    TightText,
    /// Keep the full uploaded image without cropping.
    Full,
}

impl AutoCropMode {
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sheet" | "auto" => Some(Self::Sheet),
            "tight" | "tight_text" | "text" => Some(Self::TightText),
            "full" | "none" => Some(Self::Full),
            _ => None,
        }
    }
}

#[inline]
fn rgb_lum(r: f32, g: f32, b: f32) -> f32 {
    0.299 * r + 0.587 * g + 0.114 * b
}

#[inline]
fn rgb_cb_cr(r: f32, g: f32, b: f32) -> (f32, f32) {
    let cb = -0.1687 * r - 0.3313 * g + 0.5 * b;
    let cr = 0.5 * r - 0.4187 * g - 0.0813 * b;
    (cb, cr)
}

fn median_u8(mut vals: Vec<u8>) -> u8 {
    if vals.is_empty() {
        return 220;
    }
    let mid = vals.len() / 2;
    let (_, &mut m, _) = vals.select_nth_unstable(mid);
    m
}

/// Detect the largest contiguous paper sheet (and optionally the tight ink bounds inside it)
/// from raw 4-byte RGBA pixels (`len >= width * height * 4`).
///
/// Designed for archival flatbed scans containing:
/// - dark/neutral scanner mats,
/// - side rulers (often cool-white vs aged warm parchment), and
/// - calibration color cards (e.g. Kodak Q-60/IT8 targets) sitting right next to the sheet.
pub fn detect_document_crop_rgba(
    rgba: &[u8],
    width: usize,
    height: usize,
    mode: AutoCropMode,
) -> CropRect {
    let Some(expected_len) = width.checked_mul(height).and_then(|px| px.checked_mul(4)) else {
        return CropRect::FULL;
    };
    if mode == AutoCropMode::Full || width < 8 || height < 8 || rgba.len() < expected_len {
        return CropRect::FULL;
    }

    // Downsample to a compact grid (~160px on the longest side, preserving aspect ratio).
    let max_dim = 160usize;
    let (gw, gh) = if width >= height {
        let gh = ((height as f32 / width as f32) * max_dim as f32)
            .round()
            .clamp(24.0, max_dim as f32) as usize;
        (max_dim, gh)
    } else {
        let gw = ((width as f32 / height as f32) * max_dim as f32)
            .round()
            .clamp(24.0, max_dim as f32) as usize;
        (gw, max_dim)
    };

    let mut grid = vec![(0u8, 0u8, 0u8); gw * gh];
    for gy in 0..gh {
        let sy = (((gy as f32 + 0.5) * height as f32 / gh as f32) as usize).min(height - 1);
        for gx in 0..gw {
            let sx = (((gx as f32 + 0.5) * width as f32 / gw as f32) as usize).min(width - 1);
            let idx = (sy * width + sx) * 4;
            grid[gy * gw + gx] = (rgba[idx], rgba[idx + 1], rgba[idx + 2]);
        }
    }

    // Sample bright pixels in the core interior (15%..65%) to estimate paper RGB even when
    // rulers/calibration cards sit on the right or bottom borders.
    let mut core_r = Vec::new();
    let mut core_g = Vec::new();
    let mut core_b = Vec::new();
    let mut all_lum = Vec::with_capacity((gw / 2) * (gh / 2));

    let cy0 = (gh * 15) / 100;
    let cy1 = ((gh * 65) / 100).max(cy0 + 1);
    let cx0 = (gw * 15) / 100;
    let cx1 = ((gw * 65) / 100).max(cx0 + 1);
    for gy in cy0..cy1 {
        for gx in cx0..cx1 {
            let (r, g, b) = grid[gy * gw + gx];
            let lum = rgb_lum(r as f32, g as f32, b as f32);
            all_lum.push(lum as u8);
            if lum >= 135.0 {
                core_r.push(r);
                core_g.push(g);
                core_b.push(b);
            }
        }
    }
    // If the document is dark/low-exposure, fall back to all interior pixels.
    if core_r.len() < 16 {
        core_r.clear();
        core_g.clear();
        core_b.clear();
        for gy in cy0..cy1 {
            for gx in cx0..cx1 {
                let (r, g, b) = grid[gy * gw + gx];
                core_r.push(r);
                core_g.push(g);
                core_b.push(b);
            }
        }
    }

    let pr = median_u8(core_r) as f32;
    let pg = median_u8(core_g) as f32;
    let pb = median_u8(core_b) as f32;
    let plum = rgb_lum(pr, pg, pb);
    let (pcb, pcr) = rgb_cb_cr(pr, pg, pb);

    // Build chromaticity+luminance paper mask.
    let mut mask = vec![false; gw * gh];
    for i in 0..gw * gh {
        let (r, g, b) = grid[i];
        let rf = r as f32;
        let gf = g as f32;
        let bf = b as f32;
        let lum = rgb_lum(rf, gf, bf);
        let (cb, cr) = rgb_cb_cr(rf, gf, bf);
        let cdist = ((cb - pcb) * (cb - pcb) + (cr - pcr) * (cr - pcr)).sqrt();
        mask[i] = (lum - plum).abs() < 60.0 && cdist < 22.0;
    }

    let mut sheet = largest_eroded_component_bbox(&mask, gw, gh, 0.12);

    // Fallback: luminance-only mask for pure grayscale or uneven lighting scans.
    if sheet.is_none() {
        let lum_thresh = (plum - 55.0).max(median_u8(all_lum) as f32 - 55.0).max(70.0);
        for i in 0..gw * gh {
            let (r, g, b) = grid[i];
            mask[i] = rgb_lum(r as f32, g as f32, b as f32) >= lum_thresh;
        }
        sheet = largest_eroded_component_bbox(&mask, gw, gh, 0.12);
    }

    let (sx0, sy0, sx1, sy1) = sheet.unwrap_or((0.0, 0.0, 1.0, 1.0));
    let sheet_rect = if sx0 <= 0.02 && sy0 <= 0.02 && sx1 >= 0.98 && sy1 >= 0.98 {
        CropRect::FULL
    } else {
        CropRect::clamped(sx0, sy0, sx1, sy1)
    };

    if mode == AutoCropMode::Sheet {
        return sheet_rect;
    }

    // TightText: locate dark ink pixels strictly inside the detected sheet (inset slightly to
    // avoid dark scanner-mat border bleed along uneven paper edges).
    let gx0 = ((sheet_rect.x0 * gw as f32).floor() as usize + 3).min(gw - 1);
    let gx1 = ((sheet_rect.x1 * gw as f32).ceil() as usize).saturating_sub(3).max(gx0 + 1).min(gw);
    let gy0 = ((sheet_rect.y0 * gh as f32).floor() as usize + 3).min(gh - 1);
    let gy1 = ((sheet_rect.y1 * gh as f32).ceil() as usize).saturating_sub(3).max(gy0 + 1).min(gh);

    let mut ix0 = gw;
    let mut iy0 = gh;
    let mut ix1 = 0usize;
    let mut iy1 = 0usize;
    let mut ink_count = 0usize;
    for gy in gy0..gy1 {
        for gx in gx0..gx1 {
            let (r, g, b) = grid[gy * gw + gx];
            let lum = rgb_lum(r as f32, g as f32, b as f32);
            if plum - lum > 45.0 {
                ink_count += 1;
                if gx < ix0 {
                    ix0 = gx;
                }
                if gx + 1 > ix1 {
                    ix1 = gx + 1;
                }
                if gy < iy0 {
                    iy0 = gy;
                }
                if gy + 1 > iy1 {
                    iy1 = gy + 1;
                }
            }
        }
    }

    if ink_count < 8 || ix1 <= ix0 || iy1 <= iy0 {
        return sheet_rect;
    }

    let pad = 0.015;
    CropRect::clamped(
        (ix0 as f32 / gw as f32 - pad).max(sheet_rect.x0),
        (iy0 as f32 / gh as f32 - pad).max(sheet_rect.y0),
        (ix1 as f32 / gw as f32 + pad).min(sheet_rect.x1),
        (iy1 as f32 / gh as f32 + pad).min(sheet_rect.y1),
    )
}

/// Apply a 3×3 erosion (breaks thin 1-cell seams between the paper sheet and adjacent cards
/// or rulers), find the largest 4-connected component, and expand its bbox back by 1 cell.
fn largest_eroded_component_bbox(
    mask: &[bool],
    gw: usize,
    gh: usize,
    min_area_frac: f32,
) -> Option<(f32, f32, f32, f32)> {
    let mut eroded = vec![false; gw * gh];
    for y in 0..gh {
        let y_start = y.saturating_sub(1);
        let y_end = (y + 1).min(gh - 1);
        for x in 0..gw {
            let x_start = x.saturating_sub(1);
            let x_end = (x + 1).min(gw - 1);
            let mut ok = true;
            'nbr: for ny in y_start..=y_end {
                for nx in x_start..=x_end {
                    if !mask[ny * gw + nx] {
                        ok = false;
                        break 'nbr;
                    }
                }
            }
            eroded[y * gw + x] = ok;
        }
    }

    let mut seen = vec![false; gw * gh];
    let mut stack = Vec::new();
    let mut best_area = 0usize;
    let mut best_bbox: Option<(usize, usize, usize, usize)> = None;

    for sy in 0..gh {
        for sx in 0..gw {
            let start = sy * gw + sx;
            if !eroded[start] || seen[start] {
                continue;
            }
            seen[start] = true;
            stack.push((sx, sy));
            let mut area = 0usize;
            let mut min_x = sx;
            let mut max_x = sx;
            let mut min_y = sy;
            let mut max_y = sy;

            while let Some((cx, cy)) = stack.pop() {
                area += 1;
                if cx < min_x {
                    min_x = cx;
                }
                if cx > max_x {
                    max_x = cx;
                }
                if cy < min_y {
                    min_y = cy;
                }
                if cy > max_y {
                    max_y = cy;
                }
                if cx > 0 {
                    let n = cy * gw + (cx - 1);
                    if eroded[n] && !seen[n] {
                        seen[n] = true;
                        stack.push((cx - 1, cy));
                    }
                }
                if cx + 1 < gw {
                    let n = cy * gw + (cx + 1);
                    if eroded[n] && !seen[n] {
                        seen[n] = true;
                        stack.push((cx + 1, cy));
                    }
                }
                if cy > 0 {
                    let n = (cy - 1) * gw + cx;
                    if eroded[n] && !seen[n] {
                        seen[n] = true;
                        stack.push((cx, cy - 1));
                    }
                }
                if cy + 1 < gh {
                    let n = (cy + 1) * gw + cx;
                    if eroded[n] && !seen[n] {
                        seen[n] = true;
                        stack.push((cx, cy + 1));
                    }
                }
            }

            if area > best_area {
                best_area = area;
                best_bbox = Some((min_x, min_y, max_x, max_y));
            }
        }
    }

    let total = (gw * gh) as f32;
    if (best_area as f32) < total * min_area_frac {
        return None;
    }
    let (min_x, min_y, max_x, max_y) = best_bbox?;
    Some((
        min_x.saturating_sub(1) as f32 / gw as f32,
        min_y.saturating_sub(1) as f32 / gh as f32,
        (max_x + 2).min(gw) as f32 / gw as f32,
        (max_y + 2).min(gh) as f32 / gh as f32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a synthetic archival scan (400x400 RGBA):
    /// - dark flatbed mat (60, 62, 65)
    /// - warm aged parchment sheet covering x=0.02..0.80, y=0.02..0.78 with dark ink block inside
    /// - cool-white ruler on the right (x=0.84..0.98, y=0.02..0.75)
    /// - gray/color calibration card almost touching the bottom edge of the paper (y=0.79..0.98)
    fn make_synthetic_archival_scan() -> (Vec<u8>, usize, usize) {
        let (w, h) = (400usize, 400usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            let fy = y as f32 / h as f32;
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let (r, g, b) = if (0.02..0.80).contains(&fx) && (0.02..0.78).contains(&fy) {
                    // Ink block inside sheet
                    if (0.12..0.70).contains(&fx)
                        && (0.18..0.62).contains(&fy)
                        && (y / 8) % 2 == 0
                        && (x / 5) % 2 == 0
                    {
                        (45, 42, 38)
                    } else {
                        (228, 205, 162) // aged parchment
                    }
                } else if (0.84..0.98).contains(&fx) && (0.02..0.75).contains(&fy) {
                    (242, 249, 252) // cool-white ruler
                } else if (0.15..0.82).contains(&fx) && (0.785..0.98).contains(&fy) {
                    (172, 168, 174) // gray calibration target card nearly touching sheet
                } else {
                    (58, 62, 66) // dark scanner mat
                };
                let i = (y * w + x) * 4;
                rgba[i] = r;
                rgba[i + 1] = g;
                rgba[i + 2] = b;
                rgba[i + 3] = 255;
            }
        }
        (rgba, w, h)
    }

    #[test]
    fn detects_parchment_sheet_excluding_ruler_and_color_card() {
        let (rgba, w, h) = make_synthetic_archival_scan();
        let rect = detect_document_crop_rgba(&rgba, w, h, AutoCropMode::Sheet);
        assert!(rect.x0 <= 0.04, "x0={}", rect.x0);
        assert!(rect.y0 <= 0.04, "y0={}", rect.y0);
        assert!((0.77..=0.83).contains(&rect.x1), "should exclude ruler, x1={}", rect.x1);
        assert!((0.75..=0.81).contains(&rect.y1), "should exclude color card, y1={}", rect.y1);
    }

    #[test]
    fn tight_text_mode_crops_inside_sheet_around_ink() {
        let (rgba, w, h) = make_synthetic_archival_scan();
        let rect = detect_document_crop_rgba(&rgba, w, h, AutoCropMode::TightText);
        assert!((0.08..=0.14).contains(&rect.x0), "x0={}", rect.x0);
        assert!((0.14..=0.20).contains(&rect.y0), "y0={}", rect.y0);
        assert!((0.68..=0.74).contains(&rect.x1), "x1={}", rect.x1);
        assert!((0.60..=0.66).contains(&rect.y1), "y1={}", rect.y1);
    }

    #[test]
    fn full_mode_returns_entire_frame() {
        let (rgba, w, h) = make_synthetic_archival_scan();
        let rect = detect_document_crop_rgba(&rgba, w, h, AutoCropMode::Full);
        assert_eq!(rect, CropRect::FULL);
    }
}
