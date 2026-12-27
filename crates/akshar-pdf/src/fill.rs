//! Add shaped text to an existing PDF without reconstructing its pages.
//!
//! Rectangles use points from the top-left of the visible, rotated crop box.
//! Empty answers are left untouched. No files, network requests, or persistent
//! document state are involved in this API.

use crate::export::{EmbeddedFontBytes, fill_render::render_fill_overlay};
use crate::form_fields::PdfFormPage;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FillReport {
    pub page_count: usize,
    #[serde(default)]
    pub encoding: FillExportEncoding,
    pub filled_fields: Vec<FilledFieldReport>,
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
    field: &FillField,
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
        let r = field.rect;
        if r.x < ax.max(bx)
            && r.x + r.width > ax.min(bx)
            && r.y < ay.max(by)
            && r.y + r.height > ay.min(by)
        {
            return Err(FillError::field(
                field,
                "INTERACTIVE_FIELD_OVERLAP",
                "this region contains an interactive PDF widget; use a flattened copy before adding an overlay here",
            ));
        }
    }
    Ok(())
}

/// Fill an existing PDF using Unicode text, preserving all original page content.
///
/// Uses bundled Unicode fonts for new answers, independently of legacy subset
/// fonts on the original page. Lines must fit their rectangles; this operation
/// never silently shrinks text, shifts a field, or adds a page.
pub fn fill_pdf(
    source: &[u8],
    request: &FillRequest,
    fonts: &EmbeddedFontBytes,
) -> Result<FilledPdf, FillError> {
    let mut doc = Document::load_mem(source).map_err(pdf_error)?;
    let pages = page_geometries(&doc)?;
    let mut ids = HashSet::new();
    let mut skipped = Vec::new();
    for field in &request.fields {
        if field.id.trim().is_empty() || !ids.insert(field.id.as_str()) {
            return Err(FillError::InvalidRequest(
                "field IDs must be nonempty and unique".to_owned(),
            ));
        }
        if field.text.is_empty() {
            skipped.push(field.id.clone());
            continue;
        }
        let page = field
            .page_number
            .checked_sub(1)
            .and_then(|index| pages.get(index))
            .ok_or_else(|| {
                FillError::field(field, "INVALID_PAGE", "page number is outside the document")
            })?;
        let r = field.rect;
        if ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite())
            || r.x < 0.
            || r.y < 0.
            || r.width <= 0.
            || r.height <= 0.
            || r.x + r.width > page.width + 0.01
            || r.y + r.height > page.height + 0.01
        {
            return Err(FillError::field(
                field,
                "INVALID_RECT",
                "rectangle must lie entirely within the visible page",
            ));
        }
        if !field.font_size_pt.is_finite() || !(4.0..=144.0).contains(&field.font_size_pt) {
            return Err(FillError::field(
                field,
                "INVALID_FONT_SIZE",
                "font size must be between 4 and 144 points",
            ));
        }
        parse_color(field)?;
        check_widget_overlap(&doc, page, field)?;
    }
    if skipped.len() == request.fields.len() {
        return Ok(FilledPdf {
            pdf_bytes: source.to_vec(),
            report: FillReport {
                page_count: pages.len(),
                encoding: request.encoding,
                filled_fields: Vec::new(),
                skipped_field_ids: skipped,
            },
        });
    }
    let dimensions: Vec<_> = pages.iter().map(|p| (p.width, p.height)).collect();
    let encoded_fields: std::borrow::Cow<'_, [FillField]> = match request.encoding {
        FillExportEncoding::Unicode => std::borrow::Cow::Borrowed(&request.fields),
        FillExportEncoding::PreetiLegacy => std::borrow::Cow::Owned(
            request
                .fields
                .iter()
                .map(|f| {
                    let mut cloned = f.clone();
                    if !cloned.text.is_empty() && akshar_transcode::contains_devanagari(&cloned.text)
                    {
                        cloned.text = akshar_transcode::unicode_to_preeti(&cloned.text);
                    }
                    cloned
                })
                .collect(),
        ),
    };
    let (overlay_bytes, filled_fields) =
        render_fill_overlay(&dimensions, &encoded_fields, fonts)?;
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
    for (index, page) in pages.iter().enumerate() {
        if !filled_fields.iter().any(|f| f.page_number == index + 1) {
            continue;
        }
        let overlay_id = overlay_pages[index];
        let resources = inherited(&overlay, overlay_id, b"Resources")?
            .cloned()
            .unwrap_or_else(|| Object::Dictionary(Dictionary::new()));
        let content = overlay.get_page_content(overlay_id).map_err(pdf_error)?;
        let form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form", "FormType" => 1,
                "BBox" => vec![0.into(), 0.into(), page.width.into(), page.height.into()],
                "Resources" => resources,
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
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).map_err(pdf_error)?;
    Ok(FilledPdf {
        pdf_bytes,
        report: FillReport {
            page_count: pages.len(),
            encoding: request.encoding,
            filled_fields,
            skipped_field_ids: skipped,
        },
    })
}
