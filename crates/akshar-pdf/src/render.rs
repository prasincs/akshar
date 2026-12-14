use akshar_types::BBox;
use anyhow::{Context, Result, anyhow, bail};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use image::{ImageFormat, RgbaImage};
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use std::io::Cursor;
use std::sync::Arc;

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

    pixmap
        .into_png()
        .context("failed to encode hayro pixmap as PNG")
}

/// Render all pages of a PDF (in parallel via `rayon` on native targets, sequentially on `wasm32`).
pub fn render_all_pages_png(pdf_bytes: &[u8], dpi: f32) -> Result<Vec<Vec<u8>>> {
    let shared = Arc::new(pdf_bytes.to_vec());
    let pdf = Pdf::new(shared.clone()).map_err(|e| anyhow!("hayro failed to parse PDF: {e:?}"))?;
    let page_count = pdf.pages().len();
    drop(pdf);

    #[cfg(not(target_arch = "wasm32"))]
    {
        (1..=page_count)
            .into_par_iter()
            .map(|page_num| render_page_png(&shared, page_num, dpi))
            .collect()
    }

    #[cfg(target_arch = "wasm32")]
    {
        (1..=page_count)
            .map(|page_num| render_page_png(&shared, page_num, dpi))
            .collect()
    }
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

    let full_w = pixmap.width() as u32;
    let full_h = pixmap.height() as u32;
    if full_w == 0 || full_h == 0 {
        bail!("rendered page has zero dimensions");
    }

    // Convert premultiplied RGBA8 into straight RGBA8 image
    let mut raw_rgba = pixmap.data_as_u8_slice().to_vec();
    for px in raw_rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as u16;
        if a > 0 && a < 255 {
            px[0] = ((px[0] as u16 * 255) / a).min(255) as u8;
            px[1] = ((px[1] as u16 * 255) / a).min(255) as u8;
            px[2] = ((px[2] as u16 * 255) / a).min(255) as u8;
        }
    }

    let img = RgbaImage::from_raw(full_w, full_h, raw_rgba)
        .ok_or_else(|| anyhow!("failed to construct RGBA image from hayro pixmap"))?;

    let pad = padding.max(0.0);
    let x0 = ((bbox.x0 - pad).clamp(0.0, 1.0) * full_w as f32).floor() as u32;
    let y0 = ((bbox.y0 - pad).clamp(0.0, 1.0) * full_h as f32).floor() as u32;
    let x1 = ((bbox.x1 + pad).clamp(0.0, 1.0) * full_w as f32).ceil() as u32;
    let y1 = ((bbox.y1 + pad).clamp(0.0, 1.0) * full_h as f32).ceil() as u32;

    let crop_x = x0.min(full_w.saturating_sub(1));
    let crop_y = y0.min(full_h.saturating_sub(1));
    let crop_w = x1.saturating_sub(crop_x).max(1).min(full_w - crop_x);
    let crop_h = y1.saturating_sub(crop_y).max(1).min(full_h - crop_y);

    let cropped = image::imageops::crop_imm(&img, crop_x, crop_y, crop_w, crop_h).to_image();

    let mut out = Cursor::new(Vec::new());
    cropped
        .write_to(&mut out, ImageFormat::Png)
        .context("failed to encode cropped block PNG")?;
    Ok(out.into_inner())
}
