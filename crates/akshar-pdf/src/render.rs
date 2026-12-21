use akshar_types::BBox;
use anyhow::{Context, Result, anyhow, bail};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::Pixmap;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use std::sync::Arc;

/// Maximum raw PNG size (`3.5 MB`) for Vision OCR image payloads.
/// Base64 encoding expands `3_500_000` bytes to `ceil(3_500_000 / 3) * 4 = 4_666_668` bytes
/// (~4.67 MB), staying safely below Anthropic's 5 MB base64 image payload cap.
pub const VISION_OCR_MAX_PNG_BYTES: usize = 3_500_000;

/// Fallback DPI ladder tried with `CompressionType::Best` when a Vision OCR crop exceeds
/// `max_png_bytes`. Primary OCR steps (`220 -> 160 -> 120 -> 96`) cover standard documents,
/// followed by low-DPI fallbacks (`72 -> 48 -> 36`) for oversized scanned/poster pages.
const BOUNDED_OCR_FALLBACK_DPIS: [f32; 7] = [220.0, 160.0, 120.0, 96.0, 72.0, 48.0, 36.0];

/// Encode tightly packed RGB8 pixel bytes as PNG with explicit compression and filter settings.
fn encode_rgb_png(
    rgb: &[u8],
    width: u32,
    height: u32,
    compression: CompressionType,
    filter: FilterType,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((rgb.len() / 8).max(4096));
    let encoder = PngEncoder::new_with_quality(&mut out, compression, filter);
    encoder
        .write_image(rgb, width, height, ExtendedColorType::Rgb8)
        .context("failed to encode opaque RGB PNG")?;
    Ok(out)
}

/// Encode tightly packed RGB8 pixel bytes as a fast PNG (`CompressionType::Fast` / `fdeflate` +
/// `FilterType::Sub`). Because all renders composite over opaque `WHITE`, RGB8 is lossless and
/// avoids both alpha-channel overhead and slow default deflate compression.
fn encode_fast_rgb_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    encode_rgb_png(rgb, width, height, CompressionType::Fast, FilterType::Sub)
}

/// Strip opaque alpha (`a == 255` guaranteed by `bg_color: WHITE`) into tightly packed RGB8
/// without any premultiplied-alpha division, then encode as fast PNG.
fn encode_pixmap_fast_rgb_png(pixmap: &Pixmap) -> Result<Vec<u8>> {
    let width = pixmap.width() as u32;
    let height = pixmap.height() as u32;
    if width == 0 || height == 0 {
        bail!("rendered page has zero dimensions");
    }

    let rgba = pixmap.data_as_u8_slice();
    let pixel_count = (width as usize) * (height as usize);
    let mut rgb = vec![0u8; pixel_count * 3];
    let (dst_chunks, _) = rgb.as_chunks_mut::<3>();
    let (src_chunks, _) = rgba.as_chunks::<4>();
    for (dst, src) in dst_chunks.iter_mut().zip(src_chunks.iter()) {
        *dst = [src[0], src[1], src[2]];
    }

    encode_fast_rgb_png(&rgb, width, height)
}

/// Render a single 1-based PDF page into PNG bytes at the specified DPI (e.g. 150.0 for UI,
/// 300.0 for Vision OCR) using pure-Rust `#![forbid(unsafe_code)]` `hayro`.
pub fn render_page_png(pdf_bytes: &[u8], page_number_1based: usize, dpi: f32) -> Result<Vec<u8>> {
    if page_number_1based == 0 {
        bail!("page_number_1based must be >= 1");
    }
    let pdf = Pdf::new(Arc::new(pdf_bytes.to_vec()))
        .map_err(|e| anyhow!("hayro failed to parse PDF: {e:?}"))?;
    let pages = pdf.pages();
    let page = pages
        .get(page_number_1based - 1)
        .ok_or_else(|| anyhow!("page {page_number_1based} out of range (total {})", pages.len()))?;

    let scale = (dpi / 72.0).clamp(0.5, 6.0);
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

    encode_pixmap_fast_rgb_png(&pixmap)
}

/// Render all pages of a PDF (in parallel via `rayon` on native targets, sequentially on `wasm32`),
/// parsing `hayro::Pdf` once and reusing per-worker `RenderCache` across pages.
pub fn render_all_pages_png(pdf_bytes: &[u8], dpi: f32) -> Result<Vec<Vec<u8>>> {
    let pdf = Arc::new(
        Pdf::new(Arc::new(pdf_bytes.to_vec()))
            .map_err(|e| anyhow!("hayro failed to parse PDF: {e:?}"))?,
    );
    let page_count = pdf.pages().len();
    let scale = (dpi / 72.0).clamp(0.5, 6.0);
    let interp = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let pixmap_settings = PixmapSettings {
        x_scale: scale,
        y_scale: scale,
        bg_color: WHITE,
    };

    #[cfg(not(target_arch = "wasm32"))]
    {
        (0..page_count)
            .into_par_iter()
            .map_init(RenderCache::new, |cache, page_idx| {
                let pages = pdf.pages();
                let page = pages.get(page_idx).ok_or_else(|| {
                    anyhow!(
                        "page {} out of range (total {})",
                        page_idx + 1,
                        pages.len()
                    )
                })?;
                let pixmap = render(page, cache, &interp, &render_settings, &pixmap_settings);
                encode_pixmap_fast_rgb_png(&pixmap)
            })
            .collect()
    }

    #[cfg(target_arch = "wasm32")]
    {
        let cache = RenderCache::new();
        let pages = pdf.pages();
        (0..page_count)
            .map(|page_idx| {
                let page = pages.get(page_idx).ok_or_else(|| {
                    anyhow!(
                        "page {} out of range (total {})",
                        page_idx + 1,
                        pages.len()
                    )
                })?;
                let pixmap = render(page, &cache, &interp, &render_settings, &pixmap_settings);
                encode_pixmap_fast_rgb_png(&pixmap)
            })
            .collect()
    }
}

/// Extract ONLY the cropped sub-rectangle as opaque RGB8 (`bg_color: WHITE` guarantees `a == 255`)
/// without copying or scanning the full-page RGBA buffer.
fn crop_pixmap_to_rgb(pixmap: &Pixmap, bbox: BBox, padding: f32) -> Result<(Vec<u8>, u32, u32)> {
    let full_w = pixmap.width() as u32;
    let full_h = pixmap.height() as u32;
    if full_w == 0 || full_h == 0 {
        bail!("rendered page has zero dimensions");
    }

    // Compute crop pixel bounds FIRST so we never copy or process the full 300 DPI RGBA buffer.
    let pad = padding.max(0.0);
    let x0 = ((bbox.x0 - pad).clamp(0.0, 1.0) * full_w as f32).floor() as u32;
    let y0 = ((bbox.y0 - pad).clamp(0.0, 1.0) * full_h as f32).floor() as u32;
    let x1 = ((bbox.x1 + pad).clamp(0.0, 1.0) * full_w as f32).ceil() as u32;
    let y1 = ((bbox.y1 + pad).clamp(0.0, 1.0) * full_h as f32).ceil() as u32;

    let crop_x = x0.min(full_w.saturating_sub(1));
    let crop_y = y0.min(full_h.saturating_sub(1));
    let crop_w = x1.saturating_sub(crop_x).max(1).min(full_w - crop_x);
    let crop_h = y1.saturating_sub(crop_y).max(1).min(full_h - crop_y);

    // Copy ONLY the cropped sub-rectangle as opaque RGB8 (bg_color: WHITE guarantees a == 255).
    let rgba = pixmap.data_as_u8_slice();
    let full_stride = (full_w as usize) * 4;
    let crop_x_bytes = (crop_x as usize) * 4;
    let crop_row_rgba_bytes = (crop_w as usize) * 4;
    let crop_row_rgb_bytes = (crop_w as usize) * 3;

    let mut rgb = vec![0u8; (crop_w as usize) * (crop_h as usize) * 3];
    for row in 0..(crop_h as usize) {
        let src_start = (crop_y as usize + row) * full_stride + crop_x_bytes;
        let src_row = &rgba[src_start..src_start + crop_row_rgba_bytes];
        let dst_start = row * crop_row_rgb_bytes;
        let dst_row = &mut rgb[dst_start..dst_start + crop_row_rgb_bytes];
        let (dst_chunks, _) = dst_row.as_chunks_mut::<3>();
        let (src_chunks, _) = src_row.as_chunks::<4>();
        for (dst, src) in dst_chunks.iter_mut().zip(src_chunks.iter()) {
            *dst = [src[0], src[1], src[2]];
        }
    }

    Ok((rgb, crop_w, crop_h))
}

/// Render a crisp cropped PNG strip of a single block (`bbox` in normalized `0.0..=1.0` page
/// coordinates) with optional relative padding (e.g. `0.015`) at `dpi` (e.g. `300.0`).
pub fn render_block_crop(
    pdf_bytes: &[u8],
    page_number_1based: usize,
    bbox: BBox,
    padding: f32,
    dpi: f32,
) -> Result<Vec<u8>> {
    if page_number_1based == 0 {
        bail!("page_number_1based must be >= 1");
    }
    let pdf = Pdf::new(Arc::new(pdf_bytes.to_vec()))
        .map_err(|e| anyhow!("hayro failed to parse PDF: {e:?}"))?;
    let pages = pdf.pages();
    let page = pages
        .get(page_number_1based - 1)
        .ok_or_else(|| anyhow!("page {page_number_1based} out of range (total {})", pages.len()))?;

    let scale = (dpi / 72.0).clamp(0.5, 6.0);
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

    let (rgb, crop_w, crop_h) = crop_pixmap_to_rgb(&pixmap, bbox, padding)?;
    encode_fast_rgb_png(&rgb, crop_w, crop_h).context("failed to encode cropped block PNG")
}

/// Render a cropped PNG for Vision OCR bounded to `max_png_bytes` (use
/// [`VISION_OCR_MAX_PNG_BYTES`] to keep base64 payloads safely under Anthropic's 5 MB cap).
///
/// Strategy:
/// 1. Render once at `dpi` (e.g. `300.0`) and encode with fast PNG (`CompressionType::Fast`).
///    Most crops fit immediately with zero extra cost.
/// 2. If the fast PNG exceeds `max_png_bytes`, re-encode the **same** rasterized RGB crop
///    with `CompressionType::Best` + `FilterType::Adaptive` (avoiding re-rasterization).
/// 3. If still oversized, step down DPI (`220.0 -> 160.0 -> 120.0 -> 96.0`, plus
///    `72.0 -> 48.0 -> 36.0` for oversized pages) with `CompressionType::Best` until
///    `png.len() <= max_png_bytes`.
pub fn render_block_crop_bounded(
    pdf_bytes: &[u8],
    page_number_1based: usize,
    bbox: BBox,
    padding: f32,
    dpi: f32,
    max_png_bytes: usize,
) -> Result<Vec<u8>> {
    if page_number_1based == 0 {
        bail!("page_number_1based must be >= 1");
    }
    if max_png_bytes == 0 {
        bail!("max_png_bytes must be > 0");
    }

    let pdf = Pdf::new(Arc::new(pdf_bytes.to_vec()))
        .map_err(|e| anyhow!("hayro failed to parse PDF: {e:?}"))?;
    let pages = pdf.pages();
    let page = pages
        .get(page_number_1based - 1)
        .ok_or_else(|| anyhow!("page {page_number_1based} out of range (total {})", pages.len()))?;

    let interp = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let cache = RenderCache::new();

    let initial_scale = (dpi / 72.0).clamp(0.5, 6.0);
    let pixmap = render(
        page,
        &cache,
        &interp,
        &render_settings,
        &PixmapSettings {
            x_scale: initial_scale,
            y_scale: initial_scale,
            bg_color: WHITE,
        },
    );

    let (rgb, crop_w, crop_h) = crop_pixmap_to_rgb(&pixmap, bbox, padding)?;
    let fast_png = encode_fast_rgb_png(&rgb, crop_w, crop_h)
        .context("failed to encode fast cropped block PNG")?;
    if fast_png.len() <= max_png_bytes {
        return Ok(fast_png);
    }

    // Re-encode the SAME rasterized crop with maximum PNG compression before lowering DPI.
    let best_initial = encode_rgb_png(
        &rgb,
        crop_w,
        crop_h,
        CompressionType::Best,
        FilterType::Adaptive,
    )
    .context("failed to re-encode cropped block PNG with best compression")?;
    let mut smallest = if best_initial.len() <= fast_png.len() {
        best_initial
    } else {
        fast_png
    };
    if smallest.len() <= max_png_bytes {
        return Ok(smallest);
    }

    // Step down DPI progressively until the PNG fits within `max_png_bytes`.
    let effective_initial_dpi = initial_scale * 72.0;
    for step_dpi in BOUNDED_OCR_FALLBACK_DPIS {
        if step_dpi >= effective_initial_dpi - 0.5 {
            continue;
        }
        let scale = (step_dpi / 72.0).clamp(0.5, 6.0);
        let step_pixmap = render(
            page,
            &cache,
            &interp,
            &render_settings,
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let (step_rgb, step_w, step_h) = crop_pixmap_to_rgb(&step_pixmap, bbox, padding)?;
        let candidate = encode_rgb_png(
            &step_rgb,
            step_w,
            step_h,
            CompressionType::Best,
            FilterType::Adaptive,
        )
        .with_context(|| format!("failed to encode bounded block PNG at {step_dpi} DPI"))?;
        if candidate.len() < smallest.len() {
            smallest = candidate;
        }
        if smallest.len() <= max_png_bytes {
            return Ok(smallest);
        }
    }

    bail!(
        "Vision OCR crop PNG ({} bytes) still exceeds max_png_bytes ({max_png_bytes}) after DPI step-down",
        smallest.len()
    )
}
