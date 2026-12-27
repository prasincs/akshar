//! Branded, high-ECC (`EcLevel::H`) QR stamp renderer for `Thumbprint` / `Signature` boxes.
//!
//! Renders a crisp framed PNG card (header banner with issuer name, 4-module quiet zone,
//! subtle centered badge, and footer with short document hash + explicit mode label) so
//! replacing or poisoning a bare QR code is immediately obvious visually.
//!
//! **DEMO / POC — NOT AUDITED.** For Nepali government submissions requiring physical
//! wet ink (**औंठाको छाप**), use [`QrStampMode::SecondaryFactor`] alongside a real print.

use image::{ImageFormat, Rgba, RgbaImage, imageops};
use qrcode::{Color as QrColor, EcLevel, QrCode};
use serde::{Deserialize, Serialize};
use std::io::Cursor;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QrStampMode {
    /// Used *in addition* to a physical wet-ink thumbprint (`#0033CC` blue frame).
    #[default]
    SecondaryFactor,
    /// Used *in lieu of* a wet-ink fingerprint (demo only, `#B45309` amber frame).
    InLieuOfFingerprint,
}

impl QrStampMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SecondaryFactor => "secondary_factor",
            Self::InLieuOfFingerprint => "in_lieu",
        }
    }

    pub fn footer_label(self) -> &'static str {
        match self {
            Self::SecondaryFactor => "2FA + WET PRINT",
            Self::InLieuOfFingerprint => "DEMO IN LIEU",
        }
    }

    pub fn accent_rgba(self) -> Rgba<u8> {
        match self {
            // Royal blue (#0033CC)
            Self::SecondaryFactor => Rgba([0x00, 0x33, 0xCC, 0xFF]),
            // Amber warning (#B45309)
            Self::InLieuOfFingerprint => Rgba([0xB4, 0x53, 0x09, 0xFF]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrStampSpec {
    pub mode: QrStampMode,
    pub issuer: String,
    pub doc_sha256: String,
    pub short_nullifier: Option<String>,
    pub payload_url: String,
    /// Optional PNG/JPEG logo bytes drawn inside the white-padded `EcLevel::H` center badge.
    pub center_logo: Option<Vec<u8>>,
}

/// Sanitize issuer text for both QR card display and URL fragments.
pub fn sanitize_issuer_label(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '.' | '-' | '_'))
        .take(24)
        .collect();
    if clean.is_empty() {
        "AKSHAR".to_owned()
    } else {
        clean
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZkpQrLink {
    pub mode: QrStampMode,
    pub issuer: String,
    pub doc_sha_prefix: String,
    pub short_nullifier: String,
}

/// Parse a `#zkp=v1&m=...&i=...&d=...&n=...` URL hash fragment scanned from a QR stamp.
pub fn parse_zkp_verification_hash(hash: &str) -> Option<ZkpQrLink> {
    let trimmed = hash.strip_prefix('#').unwrap_or(hash);
    if !trimmed.starts_with("zkp=v1") {
        return None;
    }
    let mut mode = QrStampMode::SecondaryFactor;
    let mut issuer = "AKSHAR".to_owned();
    let mut doc_sha_prefix = String::new();
    let mut short_nullifier = String::new();
    for pair in trimmed.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "m" => {
                    mode = if v == "in_lieu" {
                        QrStampMode::InLieuOfFingerprint
                    } else {
                        QrStampMode::SecondaryFactor
                    };
                }
                "i" => issuer = sanitize_issuer_label(v),
                "d" => {
                    doc_sha_prefix = v
                        .chars()
                        .filter(|c| c.is_ascii_hexdigit())
                        .take(64)
                        .collect::<String>()
                        .to_ascii_lowercase();
                }
                "n" => {
                    short_nullifier = v
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .take(16)
                        .collect::<String>()
                        .to_ascii_lowercase();
                }
                _ => {}
            }
        }
    }
    Some(ZkpQrLink {
        mode,
        issuer,
        doc_sha_prefix,
        short_nullifier,
    })
}

/// Build a zero-PII verification URL fragment suitable for encoding in a printed QR stamp.
pub fn build_zkp_verification_url(
    base_url: &str,
    mode: QrStampMode,
    issuer: &str,
    doc_sha256: &str,
    short_nullifier: Option<&str>,
) -> String {
    let base = base_url
        .split('#')
        .next()
        .unwrap_or(base_url)
        .split('?')
        .next()
        .unwrap_or(base_url);
    let safe_issuer = sanitize_issuer_label(issuer);
    let sha_short: String = doc_sha256
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    let nul_part = short_nullifier
        .map(|n| {
            n.chars()
                .filter(|c| c.is_ascii_hexdigit())
                .take(10)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "demo".to_owned());
    format!(
        "{base}#zkp=v1&m={}&i={safe_issuer}&d={sha_short}&n={nul_part}",
        mode.as_str()
    )
}

/// Render a framed, high-ECC (`EcLevel::H`) branded QR stamp as PNG bytes.
pub fn render_zkp_qr_stamp_png(spec: &QrStampSpec) -> Result<Vec<u8>, String> {
    let qr = QrCode::with_error_correction_level(spec.payload_url.as_bytes(), EcLevel::H)
        .map_err(|e| format!("Could not encode QR code: {e}"))?;
    let modules = qr.width() as u32;
    let quiet: u32 = 4;
    let module_px: u32 = 8;
    let qr_inner_px = (modules + quiet * 2) * module_px;

    let border: u32 = 6;
    let header_h: u32 = 44;
    let footer_h: u32 = 44;
    let width = qr_inner_px + border * 2;
    let height = header_h + qr_inner_px + footer_h + border * 2;

    let white = Rgba([0xFF, 0xFF, 0xFF, 0xFF]);
    let ink = Rgba([0x0F, 0x17, 0x2A, 0xFF]);
    let accent = spec.mode.accent_rgba();

    let mut img = RgbaImage::from_pixel(width, height, white);

    // Outer colored frame (visual anti-poisoning border + mode cue).
    fill_rect(&mut img, 0, 0, width, border, accent);
    fill_rect(&mut img, 0, height - border, width, border, accent);
    fill_rect(&mut img, 0, 0, border, height, accent);
    fill_rect(&mut img, width - border, 0, border, height, accent);

    // Top issuer banner.
    fill_rect(&mut img, border, border, width - border * 2, header_h, accent);
    let issuer_text = sanitize_issuer_label(&spec.issuer).to_ascii_uppercase();
    draw_centered_text(
        &mut img,
        &issuer_text,
        (border, border, width - border * 2, header_h),
        3,
        white,
    );

    // QR modules with 4-module quiet zone.
    let qr_origin_x = border + quiet * module_px;
    let qr_origin_y = border + header_h + quiet * module_px;
    for y in 0..modules {
        for x in 0..modules {
            if qr[(x as usize, y as usize)] == QrColor::Dark {
                fill_rect(
                    &mut img,
                    qr_origin_x + x * module_px,
                    qr_origin_y + y * module_px,
                    module_px,
                    module_px,
                    ink,
                );
            }
        }
    }

    // Subtle center badge (safe under EcLevel::H ~30% error correction; covers < 10% area).
    let badge_w = (qr_inner_px / 7).max(44);
    let badge_h = if spec.center_logo.is_some() {
        badge_w
    } else {
        (qr_inner_px / 10).max(28)
    };
    let badge_x = border + (qr_inner_px - badge_w) / 2;
    let badge_y = border + header_h + (qr_inner_px - badge_h) / 2;
    fill_rect(&mut img, badge_x - 4, badge_y - 4, badge_w + 8, badge_h + 8, white);
    if let Some(logo_bytes) = spec.center_logo.as_deref() {
        let decoded = image::load_from_memory(logo_bytes)
            .map_err(|e| format!("Could not decode badge logo image: {e}"))?
            .to_rgba8();
        let (lw, lh) = decoded.dimensions();
        if lw == 0 || lh == 0 {
            return Err("Badge logo has zero dimensions.".to_owned());
        }
        let scale = (badge_w as f32 / lw as f32).min(badge_h as f32 / lh as f32);
        let tw = ((lw as f32 * scale).round() as u32).clamp(1, badge_w);
        let th = ((lh as f32 * scale).round() as u32).clamp(1, badge_h);
        let resized = imageops::resize(&decoded, tw, th, imageops::FilterType::Triangle);
        let ox = badge_x + (badge_w - tw) / 2;
        let oy = badge_y + (badge_h - th) / 2;
        imageops::overlay(&mut img, &resized, i64::from(ox), i64::from(oy));
    } else {
        fill_rect(&mut img, badge_x, badge_y, badge_w, badge_h, accent);
        let initials: String = issuer_text.chars().take(2).collect();
        draw_centered_text(
            &mut img,
            &initials,
            (badge_x, badge_y, badge_w, badge_h),
            2,
            white,
        );
    }

    // Footer separator + explicit mode & short hash.
    let footer_y = border + header_h + qr_inner_px;
    fill_rect(&mut img, border, footer_y, width - border * 2, 2, accent);
    let sha_short: String = spec
        .doc_sha256
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect::<String>()
        .to_ascii_uppercase();
    let footer_line = format!("{} · {}", spec.mode.footer_label(), sha_short);
    draw_centered_text(
        &mut img,
        &footer_line,
        (border, footer_y + 2, width - border * 2, footer_h - 2),
        2,
        accent,
    );

    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("Failed encoding QR stamp PNG: {e}"))?;
    Ok(out.into_inner())
}

fn fill_rect(img: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, color: Rgba<u8>) {
    let max_x = (x + w).min(img.width());
    let max_y = (y + h).min(img.height());
    for py in y.min(img.height())..max_y {
        for px in x.min(img.width())..max_x {
            img.put_pixel(px, py, color);
        }
    }
}

fn draw_centered_text(
    img: &mut RgbaImage,
    text: &str,
    (box_x, box_y, box_w, box_h): (u32, u32, u32, u32),
    scale: u32,
    color: Rgba<u8>,
) {
    let glyph_w = 5 * scale;
    let gap = scale;
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return;
    }
    let total_w = chars.len() as u32 * (glyph_w + gap) - gap;
    let eff_scale = if total_w > box_w.saturating_sub(12) && scale > 1 {
        scale - 1
    } else {
        scale
    };
    let gw = 5 * eff_scale;
    let g = eff_scale;
    let tw = chars.len() as u32 * (gw + g) - g;
    let start_x = box_x + box_w.saturating_sub(tw) / 2;
    let start_y = box_y + box_h.saturating_sub(7 * eff_scale) / 2;
    for (i, ch) in chars.iter().enumerate() {
        let gx = start_x + i as u32 * (gw + g);
        if gx + gw > box_x + box_w {
            break;
        }
        let rows = glyph_5x7(*ch);
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits >> (4 - rx)) & 1 == 1 {
                    fill_rect(
                        img,
                        gx + rx * eff_scale,
                        start_y + ry as u32 * eff_scale,
                        eff_scale,
                        eff_scale,
                        color,
                    );
                }
            }
        }
    }
}

/// Compact 5×7 uppercase bitmap font (zero external font files needed on native or Wasm).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '·' => [0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        _ => [0x00; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_distinct_branded_qr_stamps_for_both_modes() {
        let url_sec = build_zkp_verification_url(
            "https://nextdoorhacker.com/akshar/fill",
            QrStampMode::SecondaryFactor,
            "secondfactor.ai",
            "0123456789abcdef0123456789abcdef",
            Some("abcdef1234"),
        );
        assert!(url_sec.contains("#zkp=v1&m=secondary_factor&i=secondfactor.ai"));
        let png_sec = render_zkp_qr_stamp_png(&QrStampSpec {
            mode: QrStampMode::SecondaryFactor,
            issuer: "secondfactor.ai".into(),
            doc_sha256: "0123456789abcdef".into(),
            short_nullifier: Some("abcdef1234".into()),
            payload_url: url_sec,
            center_logo: None,
        })
        .unwrap();
        let png_in_lieu = render_zkp_qr_stamp_png(&QrStampSpec {
            mode: QrStampMode::InLieuOfFingerprint,
            issuer: "secondfactor.ai".into(),
            doc_sha256: "0123456789abcdef".into(),
            short_nullifier: Some("abcdef1234".into()),
            payload_url: "https://nextdoorhacker.com/akshar/fill#zkp=v1&m=in_lieu".into(),
            center_logo: None,
        })
        .unwrap();
        assert!(png_sec.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png_in_lieu.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_ne!(png_sec, png_in_lieu);
    }

    #[test]
    fn renders_custom_center_logo_in_qr_badge() {
        let logo_img = RgbaImage::from_pixel(16, 16, Rgba([0x10, 0xB9, 0x81, 0xFF]));
        let mut logo_buf = Cursor::new(Vec::new());
        logo_img.write_to(&mut logo_buf, ImageFormat::Png).unwrap();
        let base_png = render_zkp_qr_stamp_png(&QrStampSpec {
            mode: QrStampMode::SecondaryFactor,
            issuer: "secondfactor.ai".into(),
            doc_sha256: "0123456789abcdef".into(),
            short_nullifier: None,
            payload_url: "https://nextdoorhacker.com/akshar/fill#zkp=v1".into(),
            center_logo: None,
        })
        .unwrap();
        let logo_png = render_zkp_qr_stamp_png(&QrStampSpec {
            mode: QrStampMode::SecondaryFactor,
            issuer: "secondfactor.ai".into(),
            doc_sha256: "0123456789abcdef".into(),
            short_nullifier: None,
            payload_url: "https://nextdoorhacker.com/akshar/fill#zkp=v1".into(),
            center_logo: Some(logo_buf.into_inner()),
        })
        .unwrap();
        assert!(logo_png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_ne!(base_png, logo_png);
    }

    #[test]
    fn sanitizes_issuer_label() {
        assert_eq!(sanitize_issuer_label("secondfactor.ai\n\u{202E}evil"), "secondfactor.aievil");
        assert_eq!(sanitize_issuer_label("!!!"), "AKSHAR");
    }

    #[test]
    fn roundtrips_zkp_qr_hash_fragment() {
        let url = build_zkp_verification_url(
            "https://nextdoorhacker.com/akshar/fill",
            QrStampMode::InLieuOfFingerprint,
            "secondfactor.ai",
            "0123456789abcdef0123456789abcdef",
            Some("abcdef1234"),
        );
        let hash = url.split_once('#').unwrap().1;
        let parsed = parse_zkp_verification_hash(hash).unwrap();
        assert_eq!(parsed.mode, QrStampMode::InLieuOfFingerprint);
        assert_eq!(parsed.issuer, "secondfactor.ai");
        assert_eq!(parsed.doc_sha_prefix, "0123456789abcdef");
        assert_eq!(parsed.short_nullifier, "abcdef1234");
        assert!(parse_zkp_verification_hash("#schema=abc").is_none());
    }
}
