//! Branded, high-ECC (`EcLevel::H`) QR stamp renderer for `Thumbprint` / `Signature` boxes.
//!
//! Renders a crisp framed PNG card (header banner with issuer name, 4-module quiet zone,
//! subtle centered badge, and footer with short document hash + explicit mode label) so
//! replacing or poisoning a bare QR code is immediately obvious visually.
//!
//! **DEMO / POC — NOT AUDITED.** For Nepali government submissions requiring physical
//! wet ink (**औंठाको छाप**), use [`QrStampMode::SecondaryFactor`] alongside a real print.

use image::{ImageFormat, ImageReader, Limits, Rgba, RgbaImage, imageops};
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
    /// Attests to both the PDF SHA-256 and the canonical [`crate::FormSchema`] + items SHA-256 (`#0F766E` teal frame).
    SchemaAttestation,
}

impl QrStampMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SecondaryFactor => "secondary_factor",
            Self::InLieuOfFingerprint => "in_lieu",
            Self::SchemaAttestation => "schema_attest",
        }
    }

    pub fn footer_label(self) -> &'static str {
        match self {
            Self::SecondaryFactor => "2FA + WET PRINT",
            Self::InLieuOfFingerprint => "DEMO IN LIEU",
            Self::SchemaAttestation => "SCHEMA ATTEST",
        }
    }

    pub fn accent_rgba(self) -> Rgba<u8> {
        match self {
            // Royal blue (#0033CC)
            Self::SecondaryFactor => Rgba([0x00, 0x33, 0xCC, 0xFF]),
            // Amber warning (#B45309)
            Self::InLieuOfFingerprint => Rgba([0xB4, 0x53, 0x09, 0xFF]),
            // Teal (#0F766E)
            Self::SchemaAttestation => Rgba([0x0F, 0x76, 0x6E, 0xFF]),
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
    pub schema_sha_prefix: Option<String>,
    pub answers_sha_prefix: Option<String>,
    pub short_nullifier: String,
}

/// Parse a `#zkp=v1&m=...&i=...&d=...&n=...(&s=...)(&a=...)` URL hash fragment scanned from a QR stamp.
///
/// Validation is intentionally strict (no silent stripping, no percent-decoding, no duplicate keys):
/// - Raw fragment length must be `<= 512` bytes.
/// - First `&`-delimited token must be exact `"zkp=v1"`.
/// - Every subsequent token must be `key=value` with non-empty `key`.
/// - `m` must be strictly `"secondary_factor"`, `"in_lieu"`, or `"schema_attest"`.
/// - `i` must be `1..=24` ASCII chars in `[A-Za-z0-9._-]`.
/// - `d` must be `16..=64` ASCII hex chars (lowercase normalized).
/// - `s` (required when `m=schema_attest`) must be `16..=64` ASCII hex chars.
/// - `a` (optional OCR-verifiable answers + field rects hash) must be `16..=64` ASCII hex chars.
/// - `n` (optional, defaults to `"demo"` when omitted) must be `1..=36` ASCII chars in `[A-Za-z0-9-]` (fits full UUIDv4/UUIDv7 without truncation).
pub fn parse_zkp_verification_hash(hash: &str) -> Option<ZkpQrLink> {
    let trimmed = hash.strip_prefix('#').unwrap_or(hash);
    if trimmed.is_empty()
        || trimmed.len() > 512
        || !trimmed.bytes().all(|b| matches!(b, 0x21..=0x7E))
    {
        return None;
    }
    let mut parts = trimmed.split('&');
    if parts.next() != Some("zkp=v1") {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    seen.insert("zkp");
    let mut mode = None;
    let mut issuer = None;
    let mut doc_sha_prefix = None;
    let mut schema_sha_prefix = None;
    let mut answers_sha_prefix = None;
    let mut short_nullifier = None;
    for pair in parts {
        let (k, v) = pair.split_once('=')?;
        if k.is_empty() || !seen.insert(k) {
            return None;
        }
        match k {
            "m" => {
                if mode.is_some() {
                    return None;
                }
                mode = match v {
                    "secondary_factor" => Some(QrStampMode::SecondaryFactor),
                    "in_lieu" => Some(QrStampMode::InLieuOfFingerprint),
                    "schema_attest" => Some(QrStampMode::SchemaAttestation),
                    _ => return None,
                };
            }
            "i" => {
                if issuer.is_some()
                    || v.is_empty()
                    || v.len() > 24
                    || !v
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                {
                    return None;
                }
                issuer = Some(v.to_owned());
            }
            "d" => {
                if doc_sha_prefix.is_some()
                    || !(16..=64).contains(&v.len())
                    || !v.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return None;
                }
                doc_sha_prefix = Some(v.to_ascii_lowercase());
            }
            "s" => {
                if schema_sha_prefix.is_some()
                    || !(16..=64).contains(&v.len())
                    || !v.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return None;
                }
                schema_sha_prefix = Some(v.to_ascii_lowercase());
            }
            "a" => {
                if answers_sha_prefix.is_some()
                    || !(16..=64).contains(&v.len())
                    || !v.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return None;
                }
                answers_sha_prefix = Some(v.to_ascii_lowercase());
            }
            "n" => {
                if short_nullifier.is_some()
                    || v.is_empty()
                    || v.len() > 36
                    || !v
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return None;
                }
                short_nullifier = Some(v.to_ascii_lowercase());
            }
            _ => {}
        }
    }
    let resolved_mode = mode?;
    if resolved_mode == QrStampMode::SchemaAttestation && schema_sha_prefix.is_none() {
        return None;
    }
    Some(ZkpQrLink {
        mode: resolved_mode,
        issuer: issuer?,
        doc_sha_prefix: doc_sha_prefix?,
        schema_sha_prefix,
        answers_sha_prefix,
        short_nullifier: short_nullifier.unwrap_or_else(|| "demo".to_owned()),
    })
}

/// Normalize an app URL so the QR stamp always targets `/verify.html` (preserving subpaths
/// like `/akshar/verify.html` on GitHub Pages and handling bare origins or trailing slashes).
fn normalize_verifier_base_url(base_url: &str) -> String {
    let base = base_url
        .split('#')
        .next()
        .unwrap_or(base_url)
        .split('?')
        .next()
        .unwrap_or(base_url)
        .trim();
    if base.is_empty() || base == "verify.html" || base == "/verify.html" {
        return "/verify.html".to_owned();
    }
    let (authority, path) = if let Some(scheme_pos) = base.find("://") {
        let after_scheme = scheme_pos + 3;
        if let Some(rel_slash) = base[after_scheme..].find('/') {
            let split = after_scheme + rel_slash;
            (&base[..split], &base[split..])
        } else {
            (base, "/")
        }
    } else if base.starts_with('/') {
        ("", base)
    } else {
        (base, "/")
    };
    let mut prefix = path.trim_end_matches('/');
    prefix = prefix.strip_suffix("/verify.html").unwrap_or(prefix);
    prefix = prefix.strip_suffix("/index.html").unwrap_or(prefix);
    prefix = prefix.strip_suffix("/fill").unwrap_or(prefix);
    format!("{authority}{prefix}/verify.html")
}

/// Build a zero-PII verification URL fragment suitable for encoding in a printed QR stamp.
///
/// Emits a 32-hex-char (128-bit) SHA-256 prefix for `d=` (and optional `s=` schema hash).
pub fn build_zkp_verification_url(
    base_url: &str,
    mode: QrStampMode,
    issuer: &str,
    doc_sha256: &str,
    short_nullifier: Option<&str>,
) -> String {
    build_zkp_verification_url_with_schema(base_url, mode, issuer, doc_sha256, short_nullifier, None)
}

/// Build a verification URL optionally binding a canonical [`crate::FormSchema`] SHA-256 (`s=`).
pub fn build_zkp_verification_url_with_schema(
    base_url: &str,
    mode: QrStampMode,
    issuer: &str,
    doc_sha256: &str,
    short_nullifier: Option<&str>,
    schema_sha256: Option<&str>,
) -> String {
    build_zkp_verification_url_with_attestation(
        base_url,
        mode,
        issuer,
        doc_sha256,
        short_nullifier,
        schema_sha256,
        None,
    )
}

/// Build a verification URL binding PDF (`d=`), optional [`crate::FormSchema`] (`s=`), and
/// optional OCR-verifiable field answers digest (`a=`).
pub fn build_zkp_verification_url_with_attestation(
    base_url: &str,
    mode: QrStampMode,
    issuer: &str,
    doc_sha256: &str,
    short_nullifier: Option<&str>,
    schema_sha256: Option<&str>,
    answers_sha256: Option<&str>,
) -> String {
    let target_base = normalize_verifier_base_url(base_url);
    let safe_issuer = sanitize_issuer_label(issuer);
    let sha_short: String = doc_sha256
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    let nul_part = short_nullifier
        .map(|n| {
            n.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(36)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "demo".to_owned());
    let fmt_opt_hash = |key: &str, opt: Option<&str>| {
        opt.map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_hexdigit())
                .take(32)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|s| s.len() >= 16)
        .map(|s| format!("&{key}={s}"))
        .unwrap_or_default()
    };
    let schema_part = fmt_opt_hash("s", schema_sha256);
    let answers_part = fmt_opt_hash("a", answers_sha256);
    format!(
        "{target_base}#zkp=v1&m={}&i={safe_issuer}&d={sha_short}&n={nul_part}{schema_part}{answers_part}",
        mode.as_str()
    )
}

/// Render a framed, high-ECC (`EcLevel::H`) branded QR stamp as PNG bytes.
pub fn render_zkp_qr_stamp_png(spec: &QrStampSpec) -> Result<Vec<u8>, String> {
    let doc_hex_len = spec
        .doc_sha256
        .bytes()
        .filter(|b| b.is_ascii_hexdigit())
        .count();
    if doc_hex_len < 16 {
        return Err(
            "Open a PDF before generating a QR stamp (document SHA-256 requires at least 16 hex characters)."
                .to_owned(),
        );
    }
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

    // Subtle center badge sized from the QR matrix itself (safe under EcLevel::H).
    let qr_matrix_px = modules * module_px;
    let badge_w = (qr_matrix_px / 8).max(34);
    let badge_h = if spec.center_logo.is_some() {
        badge_w
    } else {
        (qr_matrix_px / 10).max(26)
    };
    let badge_x = border + (qr_inner_px - badge_w) / 2;
    let badge_y = border + header_h + (qr_inner_px - badge_h) / 2;
    fill_rect(&mut img, badge_x - 4, badge_y - 4, badge_w + 8, badge_h + 8, white);
    if let Some(logo_bytes) = spec.center_logo.as_deref() {
        let mut limits = Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(64 * 1024 * 1024);
        let mut reader = ImageReader::new(Cursor::new(logo_bytes))
            .with_guessed_format()
            .map_err(|e| format!("Could not read badge logo format: {e}"))?;
        reader.limits(limits);
        let decoded = reader
            .decode()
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
            "0123456789abcdef0123456789abcdef00112233",
            Some("abcdef1234"),
        );
        assert!(url.starts_with("https://nextdoorhacker.com/akshar/verify.html#zkp=v1&"));
        let hash = url.split_once('#').unwrap().1;
        let parsed = parse_zkp_verification_hash(hash).unwrap();
        assert_eq!(parsed.mode, QrStampMode::InLieuOfFingerprint);
        assert_eq!(parsed.issuer, "secondfactor.ai");
        assert_eq!(parsed.doc_sha_prefix, "0123456789abcdef0123456789abcdef");
        assert_eq!(parsed.short_nullifier, "abcdef1234");
        assert!(parse_zkp_verification_hash("#schema=abc").is_none());
    }

    #[test]
    fn normalizes_verifier_url_across_deployments() {
        let sha = "0123456789abcdef0123456789abcdef";
        for (input, expected_base) in [
            ("https://example.com", "https://example.com/verify.html"),
            ("https://example.com/", "https://example.com/verify.html"),
            ("https://example.com/fill", "https://example.com/verify.html"),
            ("https://example.com/fill/", "https://example.com/verify.html"),
            (
                "https://example.com/verify.html#old",
                "https://example.com/verify.html",
            ),
            (
                "https://nextdoorhacker.com/akshar/",
                "https://nextdoorhacker.com/akshar/verify.html",
            ),
            (
                "https://nextdoorhacker.com/akshar/fill/",
                "https://nextdoorhacker.com/akshar/verify.html",
            ),
            (
                "https://nextdoorhacker.com/akshar/fill/index.html",
                "https://nextdoorhacker.com/akshar/verify.html",
            ),
            ("verify.html", "/verify.html"),
            (
                "http://127.0.0.1:8794/fill?foo=bar",
                "http://127.0.0.1:8794/verify.html",
            ),
        ] {
            let got = build_zkp_verification_url(
                input,
                QrStampMode::SecondaryFactor,
                "secondfactor.ai",
                sha,
                None,
            );
            assert!(
                got.starts_with(&format!("{expected_base}#zkp=v1&")),
                "input={input} got={got} expected_base={expected_base}"
            );
        }
    }

    #[test]
    fn rejects_malformed_or_short_zkp_hash_fragments() {
        assert!(parse_zkp_verification_hash("#zkp=v1999&m=in_lieu&i=a&d=0123456789abcdef").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=official_verified&i=a&d=0123456789abcdef").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=abc").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdeg").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=bad!label&d=0123456789abcdef").is_none());
        // Parser differential hardening: duplicate keys, empty n=, trailing &, empty key, schema_attest without s=
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&d=fedcba9876543210").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&n=").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&=x").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=schema_attest&i=a&d=0123456789abcdef").is_none());
        // Valid schema_attest URL with s=
        let attest = build_zkp_verification_url_with_schema(
            "https://nextdoorhacker.com/akshar/fill",
            QrStampMode::SchemaAttestation,
            "akshar",
            "0123456789abcdef0123456789abcdef",
            Some("demo"),
            Some("fedcba9876543210fedcba9876543210"),
        );
        let parsed = parse_zkp_verification_hash(attest.split_once('#').unwrap().1).unwrap();
        assert_eq!(parsed.mode, QrStampMode::SchemaAttestation);
        assert_eq!(parsed.short_nullifier, "demo");
        assert_eq!(
            parsed.schema_sha_prefix.as_deref(),
            Some("fedcba9876543210fedcba9876543210")
        );
        // Valid answers attestation (d= + s= + a=)
        let with_answers = build_zkp_verification_url_with_attestation(
            "https://nextdoorhacker.com/akshar/fill",
            QrStampMode::SchemaAttestation,
            "akshar",
            "0123456789abcdef0123456789abcdef",
            Some("demo"),
            Some("fedcba9876543210fedcba9876543210"),
            Some("aabbccddeeff00112233445566778899"),
        );
        let parsed_a = parse_zkp_verification_hash(with_answers.split_once('#').unwrap().1).unwrap();
        assert_eq!(
            parsed_a.answers_sha_prefix.as_deref(),
            Some("aabbccddeeff00112233445566778899")
        );
        assert!(
            parse_zkp_verification_hash(
                "#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&a=short"
            )
            .is_none()
        );
        // Round 3 hardening: duplicate zkp=, duplicate unknown key, non-ASCII, empty s=/a=
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&zkp=v2").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&x=1&x=2").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&s=").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&a=").is_none());
        assert!(parse_zkp_verification_hash("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&x=ने").is_none());
        let oversized = format!("#zkp=v1&m=in_lieu&i=a&d=0123456789abcdef&x={}", "a".repeat(600));
        assert!(parse_zkp_verification_hash(&oversized).is_none());
    }

    #[test]
    fn rejects_empty_doc_sha_in_qr_renderer() {
        let err = render_zkp_qr_stamp_png(&QrStampSpec {
            mode: QrStampMode::SecondaryFactor,
            issuer: "akshar".into(),
            doc_sha256: String::new(),
            short_nullifier: None,
            payload_url: "https://example.com/verify.html#zkp=v1".into(),
            center_logo: None,
        })
        .unwrap_err();
        assert!(err.contains("16 hex"));
    }

    #[test]
    fn verify_html_respects_policy_guardrails() {
        let html = include_str!("../../akshar-web/verify.html");
        assert!(
            html.lines().count() <= 320,
            "verify.html exceeded 320 lines ({})",
            html.lines().count()
        );
        let lower = html.to_ascii_lowercase();
        for forbidden in [
            "innerhtml",
            "outerhtml",
            "insertadjacenthtml",
            "document.write",
            "eval(",
            "function(",
            "fetch(",
            "xmlhttprequest",
            "websocket",
            "sendbeacon",
            "eventsource",
            "worker(",
            "import(",
            "@font-face",
            ".wasm",
            "http://",
            "https://",
        ] {
            assert!(
                !lower.contains(forbidden),
                "verify.html contains forbidden token: {forbidden}"
            );
        }
    }
}
