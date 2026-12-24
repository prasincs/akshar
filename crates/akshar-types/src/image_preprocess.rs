//! Optional zero-dependency pure-Rust CV preprocessing for archival Nepali scans
//! (gated behind the `image-preprocess` Cargo feature; compiled into GitHub Pages /
//! static Wasm builds without pulling in OpenCV/C++ or heavy crates).
//!
//! Includes:
//! - 4-corner document quadrilateral detection & projective perspective dewarp (`Quad`)
//! - Fine deskew angle estimation (projection-profile variance maximization) & bilinear rotation
//! - Fast integral-image Sauvola adaptive binarization for aged/unevenly lit parchment
//! - Chromatic stamp / seal suppression for cleaner OCR copies
//! - Horizontal projection-profile text line bounding box segmentation

use crate::image_crop::CropRect;
use serde::{Deserialize, Serialize};

/// Normalized 4-corner quadrilateral (`0.0..=1.0`, top-left origin) in clockwise order:
/// `tl -> tr -> br -> bl`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Quad {
    pub tl: (f32, f32),
    pub tr: (f32, f32),
    pub br: (f32, f32),
    pub bl: (f32, f32),
}

impl Quad {
    pub fn from_rect(r: CropRect) -> Self {
        Self {
            tl: (r.x0, r.y0),
            tr: (r.x1, r.y0),
            br: (r.x1, r.y1),
            bl: (r.x0, r.y1),
        }
    }

    pub fn bounding_rect(&self) -> CropRect {
        let xs = [self.tl.0, self.tr.0, self.br.0, self.bl.0];
        let ys = [self.tl.1, self.tr.1, self.br.1, self.bl.1];
        let min_x = xs.into_iter().fold(1.0f32, f32::min);
        let max_x = xs.into_iter().fold(0.0f32, f32::max);
        let min_y = ys.into_iter().fold(1.0f32, f32::min);
        let max_y = ys.into_iter().fold(0.0f32, f32::max);
        CropRect::clamped(min_x, min_y, max_x, max_y)
    }

    /// Suggested output pixel aspect ratio `(out_w, out_h)` preserving average edge lengths.
    pub fn output_size(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        let sw = src_w as f32;
        let sh = src_h as f32;
        let dist = |a: (f32, f32), b: (f32, f32)| -> f32 {
            ((a.0 - b.0) * sw).hypot((a.1 - b.1) * sh)
        };
        let top_w = dist(self.tl, self.tr);
        let bot_w = dist(self.bl, self.br);
        let left_h = dist(self.tl, self.bl);
        let right_h = dist(self.tr, self.br);
        let w = top_w.max(bot_w).round().max(1.0) as u32;
        let h = left_h.max(right_h).round().max(1.0) as u32;
        (w, h)
    }
}

/// Optional preprocessing steps applied before exporting an image scan into a single-page PDF.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PreprocessOptions {
    /// Automatically estimate and correct fine skew (`±12°`).
    pub auto_deskew: bool,
    /// Suppress high-chroma ink stamps (blue/purple/red seals) toward the paper background.
    pub suppress_stamps: bool,
    /// Apply Sauvola adaptive binarization for aged/stained parchment contrast cleanup.
    pub sauvola_enhance: bool,
}

#[inline]
fn rgb_lum(r: u8, g: u8, b: u8) -> f32 {
    0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32
}

#[inline]
fn rgb_cb_cr(r: f32, g: f32, b: f32) -> (f32, f32) {
    (
        -0.1687 * r - 0.3313 * g + 0.5 * b,
        0.5 * r - 0.4187 * g - 0.0813 * b,
    )
}

fn median_u8(mut vals: Vec<u8>) -> u8 {
    if vals.is_empty() {
        return 220;
    }
    let mid = vals.len() / 2;
    let (_, &mut m, _) = vals.select_nth_unstable(mid);
    m
}

fn estimate_paper_rgb(rgba: &[u8], width: usize, height: usize) -> (u8, u8, u8) {
    let step_x = (width / 48).max(1);
    let step_y = (height / 48).max(1);
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let y0 = (height * 15) / 100;
    let y1 = ((height * 65) / 100).max(y0 + 1).min(height);
    let x0 = (width * 15) / 100;
    let x1 = ((width * 65) / 100).max(x0 + 1).min(width);
    for y in (y0..y1).step_by(step_y) {
        for x in (x0..x1).step_by(step_x) {
            let i = (y * width + x) * 4;
            let (r, g, b) = (rgba[i], rgba[i + 1], rgba[i + 2]);
            if rgb_lum(r, g, b) >= 135.0 {
                rs.push(r);
                gs.push(g);
                bs.push(b);
            }
        }
    }
    if rs.len() < 12 {
        for y in (y0..y1).step_by(step_y) {
            for x in (x0..x1).step_by(step_x) {
                let i = (y * width + x) * 4;
                rs.push(rgba[i]);
                gs.push(rgba[i + 1]);
                bs.push(rgba[i + 2]);
            }
        }
    }
    (median_u8(rs), median_u8(gs), median_u8(bs))
}

/// Detect the 4-corner quadrilateral of the primary paper sheet in an RGBA image,
/// separating it from dark scanner mats, cool-white rulers, and touching color cards.
pub fn detect_document_quad_rgba(rgba: &[u8], width: usize, height: usize) -> Quad {
    if width < 8 || height < 8 || rgba.len() < width * height * 4 {
        return Quad::from_rect(CropRect::FULL);
    }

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

    let (pr, pg, pb) = estimate_paper_rgb(rgba, width, height);
    let plum = rgb_lum(pr, pg, pb);
    let (pcb, pcr) = rgb_cb_cr(pr as f32, pg as f32, pb as f32);

    let mut mask = vec![false; gw * gh];
    for gy in 0..gh {
        let sy = (((gy as f32 + 0.5) * height as f32 / gh as f32) as usize).min(height - 1);
        for gx in 0..gw {
            let sx = (((gx as f32 + 0.5) * width as f32 / gw as f32) as usize).min(width - 1);
            let i = (sy * width + sx) * 4;
            let (r, g, b) = (rgba[i] as f32, rgba[i + 1] as f32, rgba[i + 2] as f32);
            let lum = 0.299 * r + 0.587 * g + 0.114 * b;
            let (cb, cr) = rgb_cb_cr(r, g, b);
            let cdist = ((cb - pcb) * (cb - pcb) + (cr - pcr) * (cr - pcr)).sqrt();
            mask[gy * gw + gx] = (lum - plum).abs() < 60.0 && cdist < 22.0;
        }
    }

    // 3x3 erosion to break thin touching seams against adjacent calibration targets/rulers.
    let mut eroded = vec![false; gw * gh];
    for y in 0..gh {
        let ys = y.saturating_sub(1);
        let ye = (y + 1).min(gh - 1);
        for x in 0..gw {
            let xs = x.saturating_sub(1);
            let xe = (x + 1).min(gw - 1);
            let mut ok = true;
            'nbr: for ny in ys..=ye {
                for nx in xs..=xe {
                    if !mask[ny * gw + nx] {
                        ok = false;
                        break 'nbr;
                    }
                }
            }
            eroded[y * gw + x] = ok;
        }
    }

    // Largest 4-connected component -> extreme diagonal corners (`min/max x+y, x-y`).
    let mut seen = vec![false; gw * gh];
    let mut stack = Vec::new();
    let mut best_area = 0usize;
    type QuadCorners = ((usize, usize), (usize, usize), (usize, usize), (usize, usize));
    let mut best_corners: Option<QuadCorners> = None;

    for sy in 0..gh {
        for sx in 0..gw {
            let start = sy * gw + sx;
            if !eroded[start] || seen[start] {
                continue;
            }
            seen[start] = true;
            stack.push((sx, sy));
            let mut area = 0usize;
            let mut tl = (sx, sy);
            let mut tr = (sx, sy);
            let mut br = (sx, sy);
            let mut bl = (sx, sy);
            let mut min_sum = sx as i32 + sy as i32;
            let mut max_sum = min_sum;
            let mut max_diff = sx as i32 - sy as i32;
            let mut min_diff = max_diff;

            while let Some((cx, cy)) = stack.pop() {
                area += 1;
                let s = cx as i32 + cy as i32;
                let d = cx as i32 - cy as i32;
                if s < min_sum {
                    min_sum = s;
                    tl = (cx, cy);
                }
                if s > max_sum {
                    max_sum = s;
                    br = (cx, cy);
                }
                if d > max_diff {
                    max_diff = d;
                    tr = (cx, cy);
                }
                if d < min_diff {
                    min_diff = d;
                    bl = (cx, cy);
                }
                if cx > 0 {
                    let n = cy * gw + cx - 1;
                    if eroded[n] && !seen[n] {
                        seen[n] = true;
                        stack.push((cx - 1, cy));
                    }
                }
                if cx + 1 < gw {
                    let n = cy * gw + cx + 1;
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
                best_corners = Some((tl, tr, br, bl));
            }
        }
    }

    if (best_area as f32) < (gw * gh) as f32 * 0.12 {
        return Quad::from_rect(CropRect::FULL);
    }
    let Some((tl, tr, br, bl)) = best_corners else {
        return Quad::from_rect(CropRect::FULL);
    };

    let norm = |p: (usize, usize), dx: isize, dy: isize| -> (f32, f32) {
        let nx = (p.0 as isize + dx).clamp(0, gw as isize) as f32 / gw as f32;
        let ny = (p.1 as isize + dy).clamp(0, gh as isize) as f32 / gh as f32;
        (nx, ny)
    };
    Quad {
        tl: norm(tl, -1, -1),
        tr: norm(tr, 2, -1),
        br: norm(br, 2, 2),
        bl: norm(bl, -1, 2),
    }
}

/// Solve an 8×8 linear system `A x = b` via Gaussian elimination with partial pivoting.
fn solve_8x8(mut a: [[f64; 8]; 8], mut b: [f64; 8]) -> Option<[f64; 8]> {
    for col in 0..8 {
        let mut pivot = col;
        let mut best = a[col][col].abs();
        for (row, rvals) in a.iter().enumerate().skip(col + 1) {
            if rvals[col].abs() > best {
                best = rvals[col].abs();
                pivot = row;
            }
        }
        if best < 1e-12 {
            return None;
        }
        if pivot != col {
            a.swap(col, pivot);
            b.swap(col, pivot);
        }
        let diag = a[col][col];
        for row in (col + 1)..8 {
            let factor = a[row][col] / diag;
            for k in col..8 {
                a[row][k] -= factor * a[col][k];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0f64; 8];
    for row in (0..8).rev() {
        let mut sum = b[row];
        for col in (row + 1)..8 {
            sum -= a[row][col] * x[col];
        }
        x[row] = sum / a[row][row];
    }
    Some(x)
}

/// Compute projective homography mapping destination pixel `(x, y)` in `[0..dst_w, 0..dst_h]`
/// back to source pixel `(sx, sy)` inside `src_quad` (scaled to `(src_w, src_h)`).
pub fn compute_inverse_homography(
    src_quad: Quad,
    src_w: f64,
    src_h: f64,
    dst_w: f64,
    dst_h: f64,
) -> Option<[f64; 9]> {
    let dst = [(0.0, 0.0), (dst_w, 0.0), (dst_w, dst_h), (0.0, dst_h)];
    let src = [
        (src_quad.tl.0 as f64 * src_w, src_quad.tl.1 as f64 * src_h),
        (src_quad.tr.0 as f64 * src_w, src_quad.tr.1 as f64 * src_h),
        (src_quad.br.0 as f64 * src_w, src_quad.br.1 as f64 * src_h),
        (src_quad.bl.0 as f64 * src_w, src_quad.bl.1 as f64 * src_h),
    ];

    let mut a = [[0.0f64; 8]; 8];
    let mut b = [0.0f64; 8];
    for i in 0..4 {
        let (dx, dy) = dst[i];
        let (sx, sy) = src[i];
        let r0 = i * 2;
        let r1 = r0 + 1;
        a[r0] = [dx, dy, 1.0, 0.0, 0.0, 0.0, -dx * sx, -dy * sx];
        b[r0] = sx;
        a[r1] = [0.0, 0.0, 0.0, dx, dy, 1.0, -dx * sy, -dy * sy];
        b[r1] = sy;
    }
    let h = solve_8x8(a, b)?;
    Some([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1.0])
}

#[inline]
fn sample_bilinear_rgba(src: &[u8], w: usize, h: usize, sx: f64, sy: f64, fill: [u8; 4]) -> [u8; 4] {
    if sx < 0.0 || sy < 0.0 || sx >= (w - 1) as f64 || sy >= (h - 1) as f64 {
        return fill;
    }
    let x0 = sx.floor() as usize;
    let y0 = sy.floor() as usize;
    let fx = sx - x0 as f64;
    let fy = sy - y0 as f64;
    let i00 = (y0 * w + x0) * 4;
    let i10 = i00 + 4;
    let i01 = i00 + w * 4;
    let i11 = i01 + 4;
    let mut out = [255u8; 4];
    for c in 0..4 {
        let v0 = src[i00 + c] as f64 * (1.0 - fx) + src[i10 + c] as f64 * fx;
        let v1 = src[i01 + c] as f64 * (1.0 - fx) + src[i11 + c] as f64 * fx;
        out[c] = (v0 * (1.0 - fy) + v1 * fy).round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// Apply projective perspective dewarp mapping `quad` to a rectified `out_w × out_h` RGBA image.
pub fn warp_perspective_rgba(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    quad: Quad,
    out_w: usize,
    out_h: usize,
) -> Vec<u8> {
    if src_w < 2 || src_h < 2 || out_w == 0 || out_h == 0 || src.len() < src_w * src_h * 4 {
        return src.to_vec();
    }
    let (pr, pg, pb) = estimate_paper_rgb(src, src_w, src_h);
    let fill = [pr, pg, pb, 255];
    let Some(h) = compute_inverse_homography(quad, src_w as f64, src_h as f64, out_w as f64, out_h as f64) else {
        return src.to_vec();
    };
    let mut out = vec![0u8; out_w * out_h * 4];
    for y in 0..out_h {
        let yf = y as f64;
        for x in 0..out_w {
            let xf = x as f64;
            let denom = h[6] * xf + h[7] * yf + h[8];
            let dst_i = (y * out_w + x) * 4;
            if denom.abs() < 1e-8 {
                out[dst_i..dst_i + 4].copy_from_slice(&fill);
                continue;
            }
            let sx = (h[0] * xf + h[1] * yf + h[2]) / denom;
            let sy = (h[3] * xf + h[4] * yf + h[5]) / denom;
            let px = sample_bilinear_rgba(src, src_w, src_h, sx, sy, fill);
            out[dst_i..dst_i + 4].copy_from_slice(&px);
        }
    }
    out
}

/// Estimate fine skew angle (in degrees, positive = counter-clockwise correction needed)
/// by maximizing horizontal projection-profile variance over dark ink pixels.
pub fn estimate_deskew_angle_rgba(
    rgba: &[u8],
    width: usize,
    height: usize,
    max_abs_deg: f32,
) -> f32 {
    if width < 16 || height < 16 || rgba.len() < width * height * 4 {
        return 0.0;
    }
    let max_dim = 220usize;
    let (gw, gh) = if width >= height {
        let gh = ((height as f32 / width as f32) * max_dim as f32)
            .round()
            .clamp(32.0, max_dim as f32) as usize;
        (max_dim, gh)
    } else {
        let gw = ((width as f32 / height as f32) * max_dim as f32)
            .round()
            .clamp(32.0, max_dim as f32) as usize;
        (gw, max_dim)
    };

    let (pr, pg, pb) = estimate_paper_rgb(rgba, width, height);
    let plum = rgb_lum(pr, pg, pb);
    let mut ink_pts: Vec<(f32, f32)> = Vec::new();
    let cx = gw as f32 * 0.5;
    let cy = gh as f32 * 0.5;

    for gy in 0..gh {
        let sy = (((gy as f32 + 0.5) * height as f32 / gh as f32) as usize).min(height - 1);
        for gx in 0..gw {
            let sx = (((gx as f32 + 0.5) * width as f32 / gw as f32) as usize).min(width - 1);
            let i = (sy * width + sx) * 4;
            if plum - rgb_lum(rgba[i], rgba[i + 1], rgba[i + 2]) > 42.0 {
                ink_pts.push((gx as f32 - cx, gy as f32 - cy));
            }
        }
    }
    if ink_pts.len() < 32 {
        return 0.0;
    }

    let proj_variance = |deg: f32| -> f64 {
        let rad = deg.to_radians();
        let (s, c) = rad.sin_cos();
        let mut bins = vec![0u32; gh + 4];
        for &(x, y) in &ink_pts {
            let ry = (-x * s + y * c + cy).round() as isize;
            if ry >= 0 && (ry as usize) < bins.len() {
                bins[ry as usize] += 1;
            }
        }
        let n = bins.len() as f64;
        let sum: f64 = bins.iter().map(|&v| v as f64).sum();
        let mean = sum / n;
        bins.iter()
            .map(|&v| {
                let d = v as f64 - mean;
                d * d
            })
            .sum::<f64>()
            / n
    };

    let bound = max_abs_deg.clamp(0.5, 20.0);
    let mut best_deg = 0.0f32;
    let mut best_var = proj_variance(0.0);
    let mut d = -bound;
    while d <= bound + 1e-4 {
        let v = proj_variance(d);
        if v > best_var {
            best_var = v;
            best_deg = d;
        }
        d += 0.5;
    }
    // Fine refinement pass around coarse peak.
    let mut f = best_deg - 0.5;
    while f <= best_deg + 0.5 + 1e-4 {
        let v = proj_variance(f);
        if v > best_var {
            best_var = v;
            best_deg = f;
        }
        f += 0.1;
    }
    if best_deg.abs() < 0.15 {
        0.0
    } else {
        best_deg
    }
}

/// Rotate an RGBA image around its center by `angle_deg` using bilinear sampling and
/// filling uncovered margins with the median paper background color.
pub fn rotate_rgba_bilinear(src: &[u8], width: usize, height: usize, angle_deg: f32) -> Vec<u8> {
    if angle_deg.abs() < 0.05 || width < 2 || height < 2 || src.len() < width * height * 4 {
        return src.to_vec();
    }
    let (pr, pg, pb) = estimate_paper_rgb(src, width, height);
    let fill = [pr, pg, pb, 255];
    let rad = (angle_deg as f64).to_radians();
    let (s, c) = rad.sin_cos();
    let cx = width as f64 * 0.5;
    let cy = height as f64 * 0.5;
    let mut out = vec![0u8; width * height * 4];
    for y in 0..height {
        let dy = y as f64 - cy;
        for x in 0..width {
            let dx = x as f64 - cx;
            // Inverse rotation from dst -> src
            let sx = dx * c - dy * s + cx;
            let sy = dx * s + dy * c + cy;
            let i = (y * width + x) * 4;
            let px = sample_bilinear_rgba(src, width, height, sx, sy, fill);
            out[i..i + 4].copy_from_slice(&px);
        }
    }
    out
}

/// Suppress high-chroma ink stamps / colored annotations (blue/purple/red seals) by blending
/// them toward the estimated paper background while preserving neutral black/gray letterpress text.
pub fn suppress_stamps_rgba(rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
    if width == 0 || height == 0 || rgba.len() < width * height * 4 {
        return rgba.to_vec();
    }
    let (pr, pg, pb) = estimate_paper_rgb(rgba, width, height);
    let (pcb, pcr) = rgb_cb_cr(pr as f32, pg as f32, pb as f32);
    let mut out = rgba.to_vec();
    for px in out.as_chunks_mut::<4>().0 {
        let (r, g, b) = (px[0] as f32, px[1] as f32, px[2] as f32);
        let (cb, cr) = rgb_cb_cr(r, g, b);
        let chroma_diff = ((cb - pcb) * (cb - pcb) + (cr - pcr) * (cr - pcr)).sqrt();
        let lum = 0.299 * r + 0.587 * g + 0.114 * b;
        // High chromatic difference from paper AND not very dark black ink -> suppress to paper.
        if chroma_diff > 18.0 && lum > 70.0 {
            let t = ((chroma_diff - 18.0) / 24.0).clamp(0.0, 1.0);
            px[0] = (r + (pr as f32 - r) * t).round().clamp(0.0, 255.0) as u8;
            px[1] = (g + (pg as f32 - g) * t).round().clamp(0.0, 255.0) as u8;
            px[2] = (b + (pb as f32 - b) * t).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Fast $O(W \cdot H)$ integral-image **Sauvola adaptive binarization** for aged/stained
/// parchment scans (preserves thin Devanagari matras under uneven lighting).
#[inline]
fn checked_rgba_len(width: usize, height: usize) -> Option<usize> {
    width.checked_mul(height).and_then(|px| px.checked_mul(4))
}

pub fn sauvola_binarize_rgba(
    rgba: &[u8],
    width: usize,
    height: usize,
    window_radius: usize,
    k: f32,
) -> Vec<u8> {
    let Some(rgba_len) = checked_rgba_len(width, height) else {
        return rgba.to_vec();
    };
    if width == 0 || height == 0 || rgba.len() < rgba_len {
        return rgba.to_vec();
    }
    let rad = window_radius.max(3);
    let stride = width + 1;
    // Keep only `(2 * rad + 2)` integral rows in a ring buffer (`< 2 MB` even on 12MP scans)
    // instead of two full-image `f64` integral buffers (~192 MB permanent Wasm growth).
    let ring_rows = (2 * rad + 2).min(height + 1);
    let mut sum_ring = vec![0u64; stride * ring_rows];
    let mut sum_sq_ring = vec![0u64; stride * ring_rows];
    let mut next_int_y = 1usize;

    let mut out = vec![255u8; rgba_len];
    for y in 0..height {
        let y0 = y.saturating_sub(rad);
        let y1 = (y + rad + 1).min(height);
        while next_int_y <= y1 {
            let src_y = next_int_y - 1;
            let prev_off = ((next_int_y - 1) % ring_rows) * stride;
            let cur_off = (next_int_y % ring_rows) * stride;
            sum_ring[cur_off] = 0;
            sum_sq_ring[cur_off] = 0;
            let mut row_s = 0u64;
            let mut row_sq = 0u64;
            let row_px = src_y * width * 4;
            for x in 0..width {
                let i = row_px + x * 4;
                let l = rgb_lum(rgba[i], rgba[i + 1], rgba[i + 2])
                    .round()
                    .clamp(0.0, 255.0) as u64;
                row_s += l;
                row_sq += l * l;
                sum_ring[cur_off + x + 1] = sum_ring[prev_off + x + 1] + row_s;
                sum_sq_ring[cur_off + x + 1] = sum_sq_ring[prev_off + x + 1] + row_sq;
            }
            next_int_y += 1;
        }

        let r0 = (y0 % ring_rows) * stride;
        let r1 = (y1 % ring_rows) * stride;
        let dy = (y1 - y0) as f64;
        let out_row = y * width * 4;
        for x in 0..width {
            let x0 = x.saturating_sub(rad);
            let x1 = (x + rad + 1).min(width);
            let area = (x1 - x0) as f64 * dy;
            let s = (sum_ring[r1 + x1] + sum_ring[r0 + x0] - sum_ring[r0 + x1] - sum_ring[r1 + x0])
                as f64;
            let sq = (sum_sq_ring[r1 + x1] + sum_sq_ring[r0 + x0]
                - sum_sq_ring[r0 + x1]
                - sum_sq_ring[r1 + x0]) as f64;
            let mean = s / area;
            let var = (sq / area - mean * mean).max(0.0);
            let std = var.sqrt();
            let thresh = mean * (1.0 + k as f64 * (std / 128.0 - 1.0));
            let i = out_row + x * 4;
            let lum = rgb_lum(rgba[i], rgba[i + 1], rgba[i + 2]).round().clamp(0.0, 255.0) as f64;
            let val = if lum < thresh { 0u8 } else { 255u8 };
            out[i] = val;
            out[i + 1] = val;
            out[i + 2] = val;
            out[i + 3] = 255;
        }
    }
    out
}

/// Segment horizontal text-line bounding boxes from an RGBA document crop using
/// horizontal ink projection profiles (groups Devanagari *shirorekha* + descenders).
pub fn detect_text_line_bboxes_rgba(rgba: &[u8], width: usize, height: usize) -> Vec<CropRect> {
    let Some(rgba_len) = checked_rgba_len(width, height) else {
        return Vec::new();
    };
    if width < 16 || height < 16 || rgba.len() < rgba_len {
        return Vec::new();
    }
    let (pr, pg, pb) = estimate_paper_rgb(rgba, width, height);
    let plum = rgb_lum(pr, pg, pb);
    let mut row_counts = vec![0usize; height];
    let mut row_min_x = vec![width; height];
    let mut row_max_x = vec![0usize; height];

    for y in 0..height {
        for x in 0..width {
            let i = (y * width + x) * 4;
            if plum - rgb_lum(rgba[i], rgba[i + 1], rgba[i + 2]) > 45.0 {
                row_counts[y] += 1;
                if x < row_min_x[y] {
                    row_min_x[y] = x;
                }
                if x + 1 > row_max_x[y] {
                    row_max_x[y] = x + 1;
                }
            }
        }
    }

    let min_ink_per_row = (width / 120).max(3);
    let min_line_h = (height / 140).max(3);
    let mut lines = Vec::new();
    let mut y = 0usize;
    while y < height {
        if row_counts[y] < min_ink_per_row {
            y += 1;
            continue;
        }
        let start = y;
        let mut lx0 = width;
        let mut lx1 = 0usize;
        let mut gap = 0usize;
        while y < height {
            if row_counts[y] >= min_ink_per_row {
                gap = 0;
                lx0 = lx0.min(row_min_x[y]);
                lx1 = lx1.max(row_max_x[y]);
            } else {
                gap += 1;
                if gap > (height / 200).max(2) {
                    break;
                }
            }
            y += 1;
        }
        let end = y.saturating_sub(gap);
        if end > start && end - start >= min_line_h && lx1 > lx0 {
            let pad_y = 0.004;
            let pad_x = 0.006;
            lines.push(CropRect::clamped(
                lx0 as f32 / width as f32 - pad_x,
                start as f32 / height as f32 - pad_y,
                lx1 as f32 / width as f32 + pad_x,
                end as f32 / height as f32 + pad_y,
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_tilted_page(angle_deg: f32) -> (Vec<u8>, usize, usize) {
        let (w, h) = (300usize, 300usize);
        let mut rgba = vec![0u8; w * h * 4];
        let rad = angle_deg.to_radians();
        let (s, c) = rad.sin_cos();
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let rx = dx * c + dy * s + cx;
                let ry = -dx * s + dy * c + cy;
                let in_band = (40.0..260.0).contains(&rx)
                    && (40.0..260.0).contains(&ry)
                    && ((ry - 40.0) as i32 % 24) < 6;
                let (r, g, b) = if in_band {
                    (35, 35, 35)
                } else {
                    (235, 220, 185)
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
    fn deskew_recovers_known_tilt_angle() {
        let (rgba, w, h) = synthetic_tilted_page(4.0);
        let est = estimate_deskew_angle_rgba(&rgba, w, h, 12.0);
        assert!(
            (est.abs() - 4.0).abs() < 1.0,
            "expected ~4 deg tilt estimate, got {est}"
        );
    }

    #[test]
    fn detect_text_lines_segments_horizontal_rows() {
        let (rgba, w, h) = synthetic_tilted_page(0.0);
        let lines = detect_text_line_bboxes_rgba(&rgba, w, h);
        assert!(lines.len() >= 8, "expected >=8 horizontal bands, got {}", lines.len());
    }

    #[test]
    fn sauvola_and_stamp_suppression_preserve_black_ink() {
        let (w, h) = (80usize, 80usize);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = if (10..20).contains(&y) && (10..70).contains(&x) {
                    (30, 30, 30) // black printed text
                } else if (40..60).contains(&y) && (20..60).contains(&x) {
                    (190, 90, 90) // red archival stamp
                } else {
                    (230, 212, 175) // aged parchment
                };
                let i = (y * w + x) * 4;
                rgba[i] = r;
                rgba[i + 1] = g;
                rgba[i + 2] = b;
                rgba[i + 3] = 255;
            }
        }
        let muted = suppress_stamps_rgba(&rgba, w, h);
        // Black text stays dark
        assert!(muted[(15 * w + 30) * 4] < 50);
        // Red stamp lifts closer to paper luminance
        assert!(
            rgb_lum(
                muted[(50 * w + 40) * 4],
                muted[(50 * w + 40) * 4 + 1],
                muted[(50 * w + 40) * 4 + 2]
            ) > 180.0
        );
        let bin = sauvola_binarize_rgba(&muted, w, h, 8, 0.25);
        assert_eq!(bin[(15 * w + 30) * 4], 0);
        assert_eq!(bin[(5 * w + 5) * 4], 255);
    }

    #[test]
    fn red_heading_and_red_seal_in_same_ink_both_mute_in_ocr_derivative() {
        // Regression test documenting why `suppress_stamps_rgba` must NEVER overwrite the
        // archival "Original PDF" copy: a red heading and a red seal sharing the same ink
        // are indistinguishable by color formula alone, so both lift toward paper luminance.
        let (w, h) = (100usize, 80usize);
        let red_ink = (188u8, 52, 48);
        let paper = (232u8, 214, 178);
        let black_body = (30u8, 30, 30);
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = if (6..16).contains(&y) && (10..90).contains(&x) {
                    red_ink // red heading
                } else if (24..34).contains(&y) && (10..90).contains(&x) {
                    black_body // black body text
                } else if (48..68).contains(&y) && (60..80).contains(&x) {
                    red_ink // red seal in the exact same ink
                } else {
                    paper
                };
                let i = (y * w + x) * 4;
                rgba[i] = r;
                rgba[i + 1] = g;
                rgba[i + 2] = b;
                rgba[i + 3] = 255;
            }
        }
        let ocr_copy = suppress_stamps_rgba(&rgba, w, h);
        let lum = |buf: &[u8], x: usize, y: usize| {
            let i = (y * w + x) * 4;
            rgb_lum(buf[i], buf[i + 1], buf[i + 2])
        };
        // Both red heading and red seal lift toward paper in the OCR-only derivative
        assert!(lum(&ocr_copy, 50, 10) > 190.0);
        assert!(lum(&ocr_copy, 70, 58) > 190.0);
        // Black body text stays dark in the OCR-only derivative
        assert!(lum(&ocr_copy, 50, 29) < 50.0);
        // Unfiltered original buffer preserves both red heading and red seal verbatim
        assert_eq!(rgba[(10 * w + 50) * 4..][..3], [red_ink.0, red_ink.1, red_ink.2]);
        assert_eq!(rgba[(58 * w + 70) * 4..][..3], [red_ink.0, red_ink.1, red_ink.2]);
    }

    #[test]
    fn perspective_homography_warps_quad_into_rectangle() {
        let (w, h) = (100usize, 100usize);
        let mut rgba = vec![255u8; w * h * 4];
        let quad = Quad {
            tl: (0.1, 0.1),
            tr: (0.9, 0.15),
            br: (0.85, 0.9),
            bl: (0.05, 0.85),
        };
        let warped = warp_perspective_rgba(&rgba, w, h, quad, 80, 80);
        assert_eq!(warped.len(), 80 * 80 * 4);
        // Smoke-check invertibility
        rgba[0] = 10;
        assert!(compute_inverse_homography(quad, 100.0, 100.0, 80.0, 80.0).is_some());
    }
}
