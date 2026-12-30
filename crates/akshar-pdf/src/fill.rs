//! Add shaped text to an existing PDF without reconstructing its pages.
//!
//! Rectangles use points from the top-left of the visible, rotated crop box.
//! Empty answers are left untouched. No files, network requests, or persistent
//! document state are involved in this API.

use crate::export::{EmbeddedFontBytes, ExtraScriptFonts, fill_render::render_fill_overlay};
use crate::form_fields::PdfFormPage;
use image::{ImageFormat, ImageReader};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Cursor;

const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 16_000_000;

/// Horizontal text (and vector mark) alignment inside a [`FillRect`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillTextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl FillTextAlign {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "center" => Some(Self::Center),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// Image scaling strategy inside a [`FillRect`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillImageFit {
    /// Preserve aspect ratio and center within the rectangle (default).
    #[default]
    Contain,
    /// Stretch non-uniformly to fill the entire rectangle.
    Stretch,
}

mod serde_base64_image {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        let payload = if trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
        {
            const PREFIXES: &[&str] = &[
                "data:image/png;base64,",
                "data:image/jpeg;base64,",
                "data:image/jpg;base64,",
            ];
            let mut matched = None;
            for prefix in PREFIXES {
                if let Some(rest) = trimmed.get(prefix.len()..)
                    && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix)
                {
                    matched = Some(rest);
                    break;
                }
            }
            matched.ok_or_else(|| {
                serde::de::Error::custom(
                    "data URI must be data:image/png;base64,... or data:image/jpeg;base64,...",
                )
            })?
        } else {
            trimmed
        };
        if payload.len() > super::MAX_IMAGE_BYTES.div_ceil(3) * 4 + 64 {
            return Err(serde::de::Error::custom(
                "image payload exceeds the 10 MB limit",
            ));
        }
        base64::engine::general_purpose::STANDARD
            .decode(payload)
            .map_err(|e| serde::de::Error::custom(format!("invalid base64 image data: {e}")))
    }
}

/// One raster image placement (PNG or JPEG, e.g. transparent signature or passport photo).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillImage {
    pub id: String,
    /// One-based page number.
    pub page_number: usize,
    pub rect: FillRect,
    /// Raw PNG or JPEG bytes (serialized as base64; deserializes raw base64 or
    /// `data:image/{png,jpeg};base64,...`).
    #[serde(with = "serde_base64_image")]
    pub data: Vec<u8>,
    #[serde(default)]
    pub fit: FillImageFit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilledImageReport {
    pub id: String,
    pub page_number: usize,
    pub rect: FillRect,
    pub placed_rect: FillRect,
    pub pixel_width: u32,
    pub pixel_height: u32,
}

/// A rectangle in displayed page coordinates, in PDF points.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// One answer. An empty `text` intentionally leaves the region blank.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillField {
    pub id: String,
    /// One-based page number.
    pub page_number: usize,
    pub rect: FillRect,
    pub text: String,
    #[serde(default = "default_font_size")]
    pub font_size_pt: f32,
    /// An sRGB color written as `#RRGGBB`.
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default)]
    pub align: FillTextAlign,
    /// Optional number of equal-width comb cells (`2..=128`) for fixed-box ID / KYC rows.
    /// When set, each Unicode scalar character is centered inside its own cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comb_cells: Option<usize>,
}

fn default_font_size() -> f32 {
    12.0
}

fn default_color() -> String {
    "#0033CC".to_owned()
}

/// Answer text encoding used when rendering overlay text into the exported PDF.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillExportEncoding {
    /// Standard shaped Unicode (Devanagari / Latin via bundled Noto fonts).
    #[default]
    Unicode,
    /// Transcode Devanagari answers through `akshar_transcode::unicode_to_preeti`
    /// before laying out the overlay (reuses the existing reverse Preeti encoder).
    PreetiLegacy,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillRequest {
    pub fields: Vec<FillField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<FillImage>,
    #[serde(default)]
    pub encoding: FillExportEncoding,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilledFieldReport {
    pub id: String,
    pub page_number: usize,
    pub rect: FillRect,
    pub font_size_pt: f32,
    pub color: String,
    #[serde(default)]
    pub align: FillTextAlign,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FillReport {
    pub page_count: usize,
    #[serde(default)]
    pub encoding: FillExportEncoding,
    pub filled_fields: Vec<FilledFieldReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filled_images: Vec<FilledImageReport>,
    pub skipped_field_ids: Vec<String>,
}

#[derive(Debug)]
pub struct FilledPdf {
    pub pdf_bytes: Vec<u8>,
    pub report: FillReport,
}

/// Errors deliberately identify the field without echoing its answer text.
#[derive(Debug, thiserror::Error)]
pub enum FillError {
    #[error("Invalid PDF: {0}")]
    InvalidPdf(String),
    #[error("Invalid fill request: {0}")]
    InvalidRequest(String),
    #[error("Field '{field_id}': {message}")]
    Field {
        field_id: String,
        code: &'static str,
        message: String,
    },
    #[error("Could not render answers: {0}")]
    Render(String),
}

impl FillError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPdf(_) => "INVALID_PDF",
            Self::InvalidRequest(_) => "INVALID_REQUEST",
            Self::Field { code, .. } => code,
            Self::Render(_) => "RENDER_FAILED",
        }
    }

    pub(crate) fn field(field: &FillField, code: &'static str, message: impl Into<String>) -> Self {
        Self::Field {
            field_id: field.id.clone(),
            code,
            message: message.into(),
        }
    }

    pub(crate) fn field_id(
        field_id: &str,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self::Field {
            field_id: field_id.to_owned(),
            code,
            message: message.into(),
        }
    }
}

fn pdf_error(error: impl std::fmt::Display) -> FillError {
    FillError::InvalidPdf(error.to_string())
}

pub(crate) fn parse_color(field: &FillField) -> Result<[u8; 3], FillError> {
    let value = field.color.as_bytes();
    if value.len() != 7 || value[0] != b'#' || !value[1..].iter().all(u8::is_ascii_hexdigit) {
        return Err(FillError::field(
            field,
            "INVALID_COLOR",
            "use a color in #RRGGBB format",
        ));
    }
    let mut rgb = [0; 3];
    for (i, channel) in rgb.iter_mut().enumerate() {
        *channel = u8::from_str_radix(&field.color[1 + i * 2..3 + i * 2], 16)
            .map_err(|_| FillError::field(field, "INVALID_COLOR", "invalid RGB color"))?;
    }
    Ok(rgb)
}

#[derive(Debug, Clone, Copy)]
struct PageGeometry {
    page_id: ObjectId,
    crop: [f32; 4],
    rotation: i64,
    width: f32,
    height: f32,
}

impl PageGeometry {
    /// Map the normal PDF coordinates of a displayed overlay back to the source page.
    fn overlay_matrix(&self) -> [f32; 6] {
        let [x0, y0, x1, y1] = self.crop;
        match self.rotation {
            90 => [0., 1., -1., 0., x1, y0],
            180 => [-1., 0., 0., -1., x1, y1],
            270 => [0., -1., 1., 0., x0, y1],
            _ => [1., 0., 0., 1., x0, y0],
        }
    }

    fn user_to_visual(&self, x: f32, y: f32) -> (f32, f32) {
        let [x0, y0, x1, y1] = self.crop;
        match self.rotation {
            90 => (y - y0, x - x0),
            180 => (x1 - x, y - y0),
            270 => (y1 - y, x1 - x),
            _ => (x - x0, y1 - y),
        }
    }
}

fn resolve<'a>(doc: &'a Document, mut object: &'a Object) -> Result<&'a Object, FillError> {
    let mut visited = HashSet::new();
    while let Object::Reference(id) = object {
        if !visited.insert(*id) || visited.len() > 64 {
            return Err(pdf_error("cyclic or excessive object references"));
        }
        object = doc.get_object(*id).map_err(pdf_error)?;
    }
    Ok(object)
}

fn inherited<'a>(
    doc: &'a Document,
    page_id: ObjectId,
    key: &[u8],
) -> Result<Option<&'a Object>, FillError> {
    let mut current = Some(page_id);
    let mut visited = HashSet::new();
    while let Some(id) = current {
        if !visited.insert(id) || visited.len() > 64 {
            return Err(pdf_error("cyclic or excessive page inheritance"));
        }
        let dict = doc.get_dictionary(id).map_err(pdf_error)?;
        if let Ok(value) = dict.get(key) {
            return resolve(doc, value).map(Some);
        }
        current = dict
            .get(b"Parent")
            .ok()
            .map(|o| o.as_reference())
            .transpose()
            .map_err(pdf_error)?;
    }
    Ok(None)
}

fn number(doc: &Document, value: &Object) -> Result<f32, FillError> {
    let n = match resolve(doc, value)? {
        Object::Integer(n) => *n as f32,
        Object::Real(n) => *n,
        _ => return Err(pdf_error("expected a numeric page coordinate")),
    };
    if !n.is_finite() {
        return Err(pdf_error("non-finite page coordinate"));
    }
    Ok(n)
}

fn raw_rect_corners(doc: &Document, value: &Object) -> Result<[f32; 4], FillError> {
    let values = resolve(doc, value)?.as_array().map_err(pdf_error)?;
    if values.len() != 4 {
        return Err(pdf_error("a page rectangle must contain four coordinates"));
    }
    let a = number(doc, &values[0])?;
    let b = number(doc, &values[1])?;
    let c = number(doc, &values[2])?;
    let d = number(doc, &values[3])?;
    Ok([a.min(c), b.min(d), a.max(c), b.max(d)])
}

fn rect_array(doc: &Document, value: &Object) -> Result<[f32; 4], FillError> {
    let rect = raw_rect_corners(doc, value)?;
    if rect[2] <= rect[0] || rect[3] <= rect[1] {
        return Err(pdf_error("empty or inverted page rectangle"));
    }
    Ok(rect)
}

fn page_geometries(doc: &Document) -> Result<Vec<PageGeometry>, FillError> {
    if doc.is_encrypted() {
        return Err(pdf_error(
            "encrypted PDFs are not supported by the form editor",
        ));
    }
    let mut pages = Vec::new();
    for page_id in doc.get_pages().values().copied() {
        let media = rect_array(
            doc,
            inherited(doc, page_id, b"MediaBox")?.ok_or_else(|| pdf_error("missing MediaBox"))?,
        )?;
        let crop = inherited(doc, page_id, b"CropBox")?
            .map(|v| rect_array(doc, v))
            .transpose()?
            .unwrap_or(media);
        let crop = [
            crop[0].max(media[0]),
            crop[1].max(media[1]),
            crop[2].min(media[2]),
            crop[3].min(media[3]),
        ];
        let width = crop[2] - crop[0];
        let height = crop[3] - crop[1];
        if width <= 0. || height <= 0. || width > 14_400. || height > 14_400. {
            return Err(pdf_error("unsupported visible page dimensions"));
        }
        let raw_rotation = inherited(doc, page_id, b"Rotate")?
            .map(|v| number(doc, v))
            .transpose()?
            .unwrap_or(0.);
        if raw_rotation.fract() != 0. || raw_rotation.abs() > i32::MAX as f32 {
            return Err(pdf_error("invalid page rotation"));
        }
        let rotation = (raw_rotation as i64).rem_euclid(360);
        if ![0, 90, 180, 270].contains(&rotation) {
            return Err(pdf_error("page rotation must be a multiple of 90 degrees"));
        }
        let user_unit = doc
            .get_dictionary(page_id)
            .map_err(pdf_error)?
            .get(b"UserUnit")
            .ok()
            .map(|v| number(doc, v))
            .transpose()?
            .unwrap_or(1.);
        if (user_unit - 1.).abs() > f32::EPSILON {
            return Err(pdf_error(
                "pages with a non-default UserUnit are not yet supported",
            ));
        }
        let (width, height) = if rotation == 90 || rotation == 270 {
            (height, width)
        } else {
            (width, height)
        };
        pages.push(PageGeometry {
            page_id,
            crop,
            rotation,
            width,
            height,
        });
    }
    if pages.is_empty() {
        return Err(pdf_error("the document contains no pages"));
    }
    Ok(pages)
}

/// Inspect visible page dimensions in the same coordinate system used by [`fill_pdf`].
pub fn inspect_form_pages(source: &[u8]) -> Result<Vec<PdfFormPage>, FillError> {
    let doc = Document::load_mem(source).map_err(pdf_error)?;
    Ok(page_geometries(&doc)?
        .iter()
        .enumerate()
        .map(|(index, page)| PdfFormPage {
            page_number: index + 1,
            width_pt: page.width,
            height_pt: page.height,
        })
        .collect())
}

fn check_widget_overlap(
    doc: &Document,
    page: &PageGeometry,
    field_id: &str,
    r: FillRect,
) -> Result<(), FillError> {
    let dict = doc.get_dictionary(page.page_id).map_err(pdf_error)?;
    let Ok(annotations) = dict.get(b"Annots") else {
        return Ok(());
    };
    for object in resolve(doc, annotations)?.as_array().map_err(pdf_error)? {
        // Tolerate deleted/null indirect `/Annots` entries (ISO 32000-1 §7.3.9).
        let Ok(resolved) = resolve(doc, object) else {
            continue;
        };
        let Ok(annotation) = resolved.as_dict() else {
            continue;
        };
        let subtype = annotation
            .get(b"Subtype")
            .ok()
            .and_then(|o| resolve(doc, o).ok())
            .and_then(|o| o.as_name().ok());
        if subtype != Some(b"Widget") {
            continue;
        }
        let Ok(rect) = annotation.get(b"Rect") else {
            continue;
        };
        let [x0, y0, x1, y1] = raw_rect_corners(doc, rect)?;
        // Skip hidden zero-area widgets (`/Rect [0 0 0 0]`) commonly left by form tools.
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let (ax, ay) = page.user_to_visual(x0, y0);
        let (bx, by) = page.user_to_visual(x1, y1);
        if r.x < ax.max(bx)
            && r.x + r.width > ax.min(bx)
            && r.y < ay.max(by)
            && r.y + r.height > ay.min(by)
        {
            return Err(FillError::field_id(
                field_id,
                "INTERACTIVE_FIELD_OVERLAP",
                "this region contains an interactive PDF widget; use a flattened copy before adding an overlay here",
            ));
        }
    }
    Ok(())
}

struct PreparedImage {
    report: FilledImageReport,
    rgb_bytes: Vec<u8>,
    alpha_bytes: Option<Vec<u8>>,
}

fn validate_page_and_rect<'a>(
    pages: &'a [PageGeometry],
    field_id: &str,
    page_number: usize,
    r: FillRect,
) -> Result<&'a PageGeometry, FillError> {
    let page = page_number
        .checked_sub(1)
        .and_then(|index| pages.get(index))
        .ok_or_else(|| {
            FillError::field_id(field_id, "INVALID_PAGE", "page number is outside the document")
        })?;
    if ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite())
        || r.x < 0.
        || r.y < 0.
        || r.width <= 0.
        || r.height <= 0.
        || r.x + r.width > page.width + 0.01
        || r.y + r.height > page.height + 0.01
    {
        return Err(FillError::field_id(
            field_id,
            "INVALID_RECT",
            "rectangle must lie entirely within the visible page",
        ));
    }
    Ok(page)
}

fn prepare_image(img: &FillImage) -> Result<PreparedImage, FillError> {
    if img.data.len() > MAX_IMAGE_BYTES {
        return Err(FillError::field_id(
            &img.id,
            "IMAGE_TOO_LARGE",
            "image payload exceeds the 10 MB limit",
        ));
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_000);
    limits.max_image_height = Some(16_000);
    limits.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::new(Cursor::new(&img.data))
        .with_guessed_format()
        .map_err(|e| {
            FillError::field_id(&img.id, "INVALID_IMAGE", format!("could not read image: {e}"))
        })?;
    reader.limits(limits);
    match reader.format() {
        Some(ImageFormat::Png | ImageFormat::Jpeg) => {}
        _ => {
            return Err(FillError::field_id(
                &img.id,
                "INVALID_IMAGE",
                "only PNG and JPEG images are supported",
            ));
        }
    }
    // Single decoder pass with strict limits guards against header & zTXt/iCCP bombs.
    use image::ImageDecoder;
    let mut decoder = reader.into_decoder().map_err(|e| {
        FillError::field_id(
            &img.id,
            "INVALID_IMAGE",
            format!("invalid image header: {e}"),
        )
    })?;
    let (hdr_w, hdr_h) = decoder.dimensions();
    if hdr_w == 0 || hdr_h == 0 {
        return Err(FillError::field_id(
            &img.id,
            "INVALID_IMAGE",
            "image dimensions must be positive",
        ));
    }
    if (hdr_w as u64).saturating_mul(hdr_h as u64) > MAX_IMAGE_PIXELS {
        return Err(FillError::field_id(
            &img.id,
            "IMAGE_TOO_LARGE",
            "image dimensions exceed the 16 megapixel limit",
        ));
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(|e| {
        FillError::field_id(
            &img.id,
            "INVALID_IMAGE",
            format!("could not decode image: {e}"),
        )
    })?;
    decoded.apply_orientation(orientation);
    let rgba = decoded.to_rgba8();
    let (pixel_width, pixel_height) = rgba.dimensions();
    if (pixel_width as u64).saturating_mul(pixel_height as u64) > MAX_IMAGE_PIXELS {
        return Err(FillError::field_id(
            &img.id,
            "IMAGE_TOO_LARGE",
            "image dimensions exceed the 16 megapixel limit",
        ));
    }
    let mut rgb_bytes = Vec::with_capacity((pixel_width as usize) * (pixel_height as usize) * 3);
    let mut has_alpha = false;
    for px in rgba.pixels() {
        rgb_bytes.extend_from_slice(&[px[0], px[1], px[2]]);
        if px[3] < 255 {
            has_alpha = true;
        }
    }
    let alpha_bytes = has_alpha.then(|| rgba.pixels().map(|px| px[3]).collect());
    let placed_rect = match img.fit {
        FillImageFit::Stretch => img.rect,
        FillImageFit::Contain => {
            let scale = (img.rect.width / pixel_width as f32)
                .min(img.rect.height / pixel_height as f32);
            let width = pixel_width as f32 * scale;
            let height = pixel_height as f32 * scale;
            FillRect {
                x: img.rect.x + (img.rect.width - width) * 0.5,
                y: img.rect.y + (img.rect.height - height) * 0.5,
                width,
                height,
            }
        }
    };
    if placed_rect.width < 0.5 || placed_rect.height < 0.5 {
        return Err(FillError::field_id(
            &img.id,
            "FIELD_OVERFLOW",
            "placed image dimensions are too small (< 0.5 pt)",
        ));
    }
    Ok(PreparedImage {
        report: FilledImageReport {
            id: img.id.clone(),
            page_number: img.page_number,
            rect: img.rect,
            placed_rect,
            pixel_width,
            pixel_height,
        },
        rgb_bytes,
        alpha_bytes,
    })
}

fn embed_prepared_image(
    doc: &mut Document,
    resources: &mut Dictionary,
    content: &mut Vec<u8>,
    page_height: f32,
    img: &PreparedImage,
    index: usize,
) -> Result<(), FillError> {
    let mut image_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => img.report.pixel_width as i64,
        "Height" => img.report.pixel_height as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8,
    };
    if let Some(alpha) = &img.alpha_bytes {
        let mut smask_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => img.report.pixel_width as i64,
                "Height" => img.report.pixel_height as i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            alpha.clone(),
        );
        let _ = smask_stream.compress();
        let smask_id = doc.add_object(smask_stream);
        image_dict.set("SMask", smask_id);
    }
    let mut image_stream = Stream::new(image_dict, img.rgb_bytes.clone());
    let _ = image_stream.compress();
    let image_id = doc.add_object(image_stream);

    let mut xobjects = resources
        .get(b"XObject")
        .ok()
        .and_then(|o| resolve(doc, o).ok())
        .and_then(|o| o.as_dict().ok().cloned())
        .unwrap_or_default();
    let mut name = format!("AksharImg{index}");
    let mut suffix = 0usize;
    while xobjects.has(name.as_bytes()) {
        suffix += 1;
        name = format!("AksharImg{index}_{suffix}");
    }
    xobjects.set(name.as_bytes(), image_id);
    resources.set("XObject", xobjects);

    let placed = img.report.placed_rect;
    let pdf_y = page_height - (placed.y + placed.height);
    let op = format!(
        "\nq\n{} 0 0 {} {} {} cm\n/{} Do\nQ\n",
        placed.width, placed.height, placed.x, pdf_y, name
    );
    content.extend_from_slice(op.as_bytes());
    Ok(())
}

/// Fill an existing PDF using Unicode text and optional raster images, preserving all original page content.
///
/// Uses bundled Unicode fonts for new answers, independently of legacy subset
/// fonts on the original page. Lines must fit their rectangles; this operation
/// never silently shrinks text, shifts a field, or adds a page.
pub fn fill_pdf(
    source: &[u8],
    request: &FillRequest,
    fonts: &EmbeddedFontBytes,
) -> Result<FilledPdf, FillError> {
    fill_pdf_with_scripts(source, request, fonts, &ExtraScriptFonts::default())
}

/// Fill an existing PDF using Unicode text with optional additional script fonts
/// (such as Kannada) alongside the bundled Devanagari and Latin fonts.
pub fn fill_pdf_with_scripts(
    source: &[u8],
    request: &FillRequest,
    fonts: &EmbeddedFontBytes,
    extra_scripts: &ExtraScriptFonts,
) -> Result<FilledPdf, FillError> {
    let mut doc = Document::load_mem(source).map_err(pdf_error)?;
    let pages = page_geometries(&doc)?;
    let mut ids = HashSet::new();
    let mut skipped = Vec::new();
    let mut has_fields = false;
    for field in &request.fields {
        if field.id.trim().is_empty() || !ids.insert(field.id.as_str()) {
            return Err(FillError::InvalidRequest(
                "field IDs must be nonempty and unique".to_owned(),
            ));
        }
        if let Some(n) = field.comb_cells
            && !(2..=128).contains(&n)
        {
            return Err(FillError::InvalidRequest(format!(
                "field '{}' comb_cells must be between 2 and 128",
                field.id
            )));
        }
        if field.text.is_empty() {
            skipped.push(field.id.clone());
            continue;
        }
        has_fields = true;
        let page = validate_page_and_rect(&pages, &field.id, field.page_number, field.rect)?;
        if !field.font_size_pt.is_finite() || !(4.0..=144.0).contains(&field.font_size_pt) {
            return Err(FillError::field(
                field,
                "INVALID_FONT_SIZE",
                "font size must be between 4 and 144 points",
            ));
        }
        parse_color(field)?;
        check_widget_overlap(&doc, page, &field.id, field.rect)?;
    }
    const MAX_IMAGES_PER_REQUEST: usize = 64;
    const MAX_TOTAL_IMAGE_PIXELS: u64 = 32_000_000;
    if request.images.len() > MAX_IMAGES_PER_REQUEST {
        return Err(FillError::InvalidRequest(
            "request exceeds maximum of 64 images".to_owned(),
        ));
    }
    let mut prepared_images = Vec::new();
    let mut total_pixels: u64 = 0;
    for img in &request.images {
        if img.id.trim().is_empty() || !ids.insert(img.id.as_str()) {
            return Err(FillError::InvalidRequest(
                "field and image IDs must be nonempty and unique".to_owned(),
            ));
        }
        if img.data.is_empty() {
            skipped.push(img.id.clone());
            continue;
        }
        let page = validate_page_and_rect(&pages, &img.id, img.page_number, img.rect)?;
        check_widget_overlap(&doc, page, &img.id, img.rect)?;
        let prepared = prepare_image(img)?;
        total_pixels = total_pixels.saturating_add(
            (prepared.report.pixel_width as u64)
                .saturating_mul(prepared.report.pixel_height as u64),
        );
        if total_pixels > MAX_TOTAL_IMAGE_PIXELS {
            return Err(FillError::InvalidRequest(
                "cumulative decoded image pixels exceed 32 megapixel limit".to_owned(),
            ));
        }
        prepared_images.push(prepared);
    }
    if !has_fields && prepared_images.is_empty() {
        return Ok(FilledPdf {
            pdf_bytes: source.to_vec(),
            report: FillReport {
                page_count: pages.len(),
                encoding: request.encoding,
                filled_fields: Vec::new(),
                filled_images: Vec::new(),
                skipped_field_ids: skipped,
            },
        });
    }
    let (overlay_doc, overlay_pages, filled_fields) = if has_fields {
        let dimensions: Vec<_> = pages.iter().map(|p| (p.width, p.height)).collect();
        let encoded_fields: std::borrow::Cow<'_, [FillField]> = match request.encoding {
            FillExportEncoding::Unicode => std::borrow::Cow::Borrowed(&request.fields),
            FillExportEncoding::PreetiLegacy => std::borrow::Cow::Owned(
                request
                    .fields
                    .iter()
                    .map(|f| {
                        let mut cloned = f.clone();
                        if !cloned.text.is_empty()
                            && akshar_transcode::contains_devanagari(&cloned.text)
                        {
                            cloned.text = akshar_transcode::unicode_to_preeti(&cloned.text);
                        }
                        cloned
                    })
                    .collect(),
            ),
        };
        let (overlay_bytes, filled_fields) =
            render_fill_overlay(&dimensions, &encoded_fields, fonts, extra_scripts)?;
        let mut overlay = Document::load_mem(&overlay_bytes).map_err(pdf_error)?;
        overlay.renumber_objects_with(doc.max_id + 1);
        let overlay_pages: Vec<_> = overlay.get_pages().values().copied().collect();
        if overlay_pages.len() != pages.len() {
            return Err(FillError::Render(
                "overlay page count changed unexpectedly".to_owned(),
            ));
        }
        doc.max_id = doc.max_id.max(overlay.max_id);
        doc.objects.extend(overlay.objects.clone());
        (Some(overlay), overlay_pages, filled_fields)
    } else {
        (None, Vec::new(), Vec::new())
    };
    for (index, page) in pages.iter().enumerate() {
        let page_num = index + 1;
        let page_has_fields = filled_fields.iter().any(|f| f.page_number == page_num);
        let page_images: Vec<(usize, &PreparedImage)> = prepared_images
            .iter()
            .enumerate()
            .filter(|(_, img)| img.report.page_number == page_num)
            .collect();
        if !page_has_fields && page_images.is_empty() {
            continue;
        }
        let (mut form_resources, mut content) = if page_has_fields
            && let Some(overlay) = overlay_doc.as_ref()
        {
            let overlay_id = overlay_pages[index];
            let res = inherited(overlay, overlay_id, b"Resources")?
                .and_then(|o| o.as_dict().ok().cloned())
                .unwrap_or_default();
            let bytes = overlay.get_page_content(overlay_id).map_err(pdf_error)?;
            (res, bytes)
        } else {
            (Dictionary::new(), Vec::new())
        };
        for (img_idx, img) in page_images {
            embed_prepared_image(
                &mut doc,
                &mut form_resources,
                &mut content,
                page.height,
                img,
                img_idx,
            )?;
        }
        let form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form", "FormType" => 1,
                "BBox" => vec![0.into(), 0.into(), page.width.into(), page.height.into()],
                "Resources" => Object::Dictionary(form_resources),
            },
            content,
        ));
        let mut resources = inherited(&doc, page.page_id, b"Resources")?
            .map(|o| o.as_dict().cloned())
            .transpose()
            .map_err(pdf_error)?
            .unwrap_or_default();
        let mut xobjects = resources
            .get(b"XObject")
            .ok()
            .map(|o| resolve(&doc, o).and_then(|o| o.as_dict().cloned().map_err(pdf_error)))
            .transpose()?
            .unwrap_or_default();
        let mut name = "AksharAnswers".to_owned();
        let mut suffix = 0;
        while xobjects.has(name.as_bytes()) {
            suffix += 1;
            name = format!("AksharAnswers{suffix}");
        }
        xobjects.set(name.as_bytes(), form_id);
        resources.set("XObject", xobjects);
        // Isolate any transform, clipping, or color left by the original content,
        // balancing unbalanced `q`/`Q` pairs (e.g. unclosed `q` or excess `Q` in scans).
        let (prefix_qs, suffix_qs) = match doc
            .get_page_content(page.page_id)
            .and_then(|bytes| lopdf::content::Content::decode(&bytes))
        {
            Ok(decoded) => {
                let mut depth = 0i64;
                let mut min_depth = 0i64;
                for op in &decoded.operations {
                    match op.operator.as_str() {
                        "q" => depth += 1,
                        "Q" => {
                            depth -= 1;
                            min_depth = min_depth.min(depth);
                        }
                        _ => {}
                    }
                }
                let p = (1 - min_depth).clamp(1, 64) as usize;
                let s = (p as i64 + depth).clamp(0, 128) as usize;
                (p, s)
            }
            Err(_) => (1, 1),
        };
        let prefix_id = doc.add_object(Stream::new(Dictionary::new(), "q\n".repeat(prefix_qs).into_bytes()));
        let [a, b, c, d, e, f] = page.overlay_matrix();
        let suffix_pops = "Q\n".repeat(suffix_qs);
        let suffix_id = doc.add_object(Stream::new(
            Dictionary::new(),
            format!("\n{suffix_pops}q\n{a} {b} {c} {d} {e} {f} cm\n/{name} Do\nQ\n").into_bytes(),
        ));
        let mut contents = vec![Object::Reference(prefix_id)];
        contents.extend(
            doc.get_page_contents(page.page_id)
                .into_iter()
                .map(Object::Reference),
        );
        contents.push(Object::Reference(suffix_id));
        let target = doc
            .get_object_mut(page.page_id)
            .map_err(pdf_error)?
            .as_dict_mut()
            .map_err(pdf_error)?;
        target.set("Resources", resources);
        target.set("Contents", contents);
    }
    let filled_images = prepared_images.into_iter().map(|i| i.report).collect();
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).map_err(pdf_error)?;
    Ok(FilledPdf {
        pdf_bytes,
        report: FillReport {
            page_count: pages.len(),
            encoding: request.encoding,
            filled_fields,
            filled_images,
            skipped_field_ids: skipped,
        },
    })
}
