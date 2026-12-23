//! Pure-Rust raster image intake (JPG/JPEG/PNG): archival document auto-cropping,
//! rotation, and single-page PDF wrapping (`/DCTDecode`) so downstream `hayro` rendering,
//! Vision OCR block crops, exports, and SQLite/IndexedDB storage work identically to PDFs.

use akshar_types::{AutoCropMode, CropRect, detect_document_crop_rgba};
use anyhow::{Context, Result, bail};
use image::codecs::jpeg::JpegEncoder;
use image::DynamicImage;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};

const JPEG_QUALITY: u8 = 92;
const TARGET_MAX_PAGE_PT: f32 = 792.0;

/// Returns `true` when `bytes` begins with a supported raster image signature (JPEG or PNG).
pub fn is_supported_image_bytes(bytes: &[u8]) -> bool {
    // JPEG: FF D8 FF
    let is_jpeg = bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF;
    // PNG: 89 50 4E 47 0D 0A 1A 0A
    let is_png = bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n";
    is_jpeg || is_png
}

/// Detect the parseable crop area for encoded JPEG/PNG bytes.
pub fn detect_image_crop_bounds(bytes: &[u8], mode: AutoCropMode) -> Result<CropRect> {
    let img = image::load_from_memory(bytes).context("failed to decode uploaded image")?;
    let rgba = img.to_rgba8();
    Ok(detect_document_crop_rgba(
        rgba.as_raw(),
        rgba.width() as usize,
        rgba.height() as usize,
        mode,
    ))
}

/// Decode JPEG/PNG bytes, apply optional 90-degree rotations and crop (explicit `manual_crop`
/// overrides `auto_crop`), re-encode as high-quality JPEG, and wrap inside a single-page PDF.
pub fn image_to_single_page_pdf(
    bytes: &[u8],
    auto_crop: Option<AutoCropMode>,
    manual_crop: Option<CropRect>,
    rotate_quarters: u8,
) -> Result<(Vec<u8>, CropRect)> {
    let mut img: DynamicImage =
        image::load_from_memory(bytes).context("failed to decode uploaded image")?;

    img = match rotate_quarters % 4 {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img,
    };

    let applied_crop = if let Some(rect) = manual_crop {
        CropRect::clamped(rect.x0, rect.y0, rect.x1, rect.y1)
    } else if let Some(mode) = auto_crop {
        let rgba = img.to_rgba8();
        detect_document_crop_rgba(
            rgba.as_raw(),
            rgba.width() as usize,
            rgba.height() as usize,
            mode,
        )
    } else {
        CropRect::FULL
    };

    let cropped = if applied_crop.is_full() {
        img
    } else {
        let (x, y, cw, ch) = applied_crop.to_pixels(img.width(), img.height());
        if cw == 0 || ch == 0 {
            bail!("crop region is empty");
        }
        img.crop_imm(x, y, cw, ch)
    };

    let rgb = cropped.to_rgb8();
    let (img_w, img_h) = (rgb.width(), rgb.height());
    if img_w == 0 || img_h == 0 {
        bail!("cropped image has zero dimensions");
    }

    let mut jpeg_bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_bytes, JPEG_QUALITY);
    encoder
        .encode(
            rgb.as_raw(),
            img_w,
            img_h,
            image::ExtendedColorType::Rgb8,
        )
        .context("failed to encode cropped image as JPEG")?;

    let pdf_bytes = wrap_jpeg_in_single_page_pdf(&jpeg_bytes, img_w, img_h)?;
    Ok((pdf_bytes, applied_crop))
}

fn wrap_jpeg_in_single_page_pdf(jpeg_bytes: &[u8], img_w: u32, img_h: u32) -> Result<Vec<u8>> {
    // Normalize page coordinates so the longest edge is 792pt (11 in) while preserving aspect ratio.
    let scale = TARGET_MAX_PAGE_PT / (img_w.max(img_h) as f32).max(1.0);
    let page_w = (img_w as f32 * scale).max(72.0);
    let page_h = (img_h as f32 * scale).max(72.0);

    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let image_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => img_w as i64,
        "Height" => img_h as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8,
        "Filter" => "DCTDecode",
    };
    let image_id = doc.add_object(Stream::new(image_dict, jpeg_bytes.to_vec()));

    let content = Content {
        operations: vec![
            Operation::new("q", vec![]),
            Operation::new(
                "cm",
                vec![
                    page_w.into(),
                    0.into(),
                    0.into(),
                    page_h.into(),
                    0.into(),
                    0.into(),
                ],
            ),
            Operation::new("Do", vec![Object::Name(b"Im0".to_vec())]),
            Operation::new("Q", vec![]),
        ],
    };
    let content_bytes = content.encode().context("failed to encode PDF image stream")?;
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content_bytes));

    let resources_id = doc.add_object(dictionary! {
        "XObject" => dictionary! {
            "Im0" => image_id,
        },
    });

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), page_w.into(), page_h.into()],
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
    doc.save_to(&mut out)
        .context("failed to serialize single-page image PDF")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{extract_document_from_bytes, render_page_png};
    use image::{ImageBuffer, Rgb};

    fn make_synthetic_archival_jpeg() -> Vec<u8> {
        let (w, h) = (400u32, 400u32);
        let img = ImageBuffer::from_fn(w, h, |x, y| {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            if (0.02..0.80).contains(&fx) && (0.02..0.78).contains(&fy) {
                if (0.12..0.70).contains(&fx) && (0.20..0.60).contains(&fy) && (y / 10) % 2 == 0 {
                    Rgb([40u8, 38, 35])
                } else {
                    Rgb([228u8, 205, 162])
                }
            } else if (0.84..0.98).contains(&fx) && (0.02..0.75).contains(&fy) {
                Rgb([242u8, 249, 252]) // ruler
            } else if (0.15..0.82).contains(&fx) && (0.785..0.98).contains(&fy) {
                Rgb([172u8, 168, 174]) // calibration card
            } else {
                Rgb([58u8, 62, 66]) // scanner mat
            }
        });
        let mut buf = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(&mut buf, 90);
        enc.encode(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        buf
    }

    #[test]
    fn jpeg_autocrops_wraps_in_pdf_and_renders_with_hayro() {
        let jpg = make_synthetic_archival_jpeg();
        assert!(is_supported_image_bytes(&jpg));

        let (pdf_bytes, crop) =
            image_to_single_page_pdf(&jpg, Some(AutoCropMode::Sheet), None, 0).unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-"));
        assert!(crop.x1 <= 0.84, "ruler should be cropped out: {crop:?}");
        assert!(crop.y1 <= 0.82, "color card should be cropped out: {crop:?}");

        let extracted = extract_document_from_bytes(&pdf_bytes, None).unwrap();
        assert_eq!(extracted.page_count, 1);
        assert_eq!(extracted.pages[0].extraction_mode, "scanned_image");

        let rendered_png = render_page_png(&pdf_bytes, 1, 72.0).unwrap();
        assert!(rendered_png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&rendered_png).unwrap();
        assert!(decoded.width() > 50 && decoded.height() > 50);
    }
}
