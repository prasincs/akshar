//! Local, source-preserving form filling. Source bytes and answers live only in memory.

use crate::api;
use crate::form_schema::{
    self, FORM_SCHEMA_VERSION, FormFieldType, FormSchema, FormSchemaField,
    decode_schema_hash_fragment, encode_schema_hash_fragment,
};
use crate::issue_report::{
    DragState as SelectionDrag, RedactionRect, map_client_coords_to_normalized,
};
use crate::saved_forms::{self, SavedFormField, SavedFormMeta, SavedFormRecord};
use crate::script_fonts;
use crate::webmcp;
use akshar_pdf::{
    EmbeddedFontBytes, FillError, FillField, FillImage, FillImageFit, FillRect, FillRequest,
    FillTextAlign, PdfFormPage, QrStampMode, QrStampSpec, ZkpQrLink,
    build_zkp_verification_url_with_schema, extract_document_from_bytes, fill_pdf_with_scripts,
    inspect_form_fields, parse_zkp_verification_hash, render_page_png, render_zkp_qr_stamp_png,
};
use gloo_net::http::Request;
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::use_query_map;
use serde_json::{Value, json};
use std::sync::Arc;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_PREVIEW_PIXELS: f64 = 12_000_000.0;

const SDK_EMBED_SNIPPET: &str = r##"import { initAkshar, inspectFormFields, fillPdf } from "@akshar/sdk/direct";

await initAkshar();

// 1. Detect writable blanks, ruled lines, boxes & tables locally in Wasm
const pdfBytes = new Uint8Array(await pdfFile.arrayBuffer());
const { pages, fields, warnings } = inspectFormFields(pdfBytes);

// 2. Render your own HTML inputs from `fields`, then collect user values
const filledFields = fields.map((field) => ({
  id: field.id,
  page_number: field.page_number,
  rect: field.rect,
  text: answers[field.id] ?? "",
  font_size_pt: Math.max(4, Math.min(12, field.rect.height / 1.65)),
  color: "#0033CC",
}));

// 3. Fill the PDF locally (zero uploads, zero server)
const outBytes = fillPdf(pdfBytes, { fields: filledFields, encoding: "unicode" }, fonts);
const blob = new Blob([outBytes], { type: "application/pdf" });"##;

fn preview_dpi(page: &PdfFormPage) -> Result<f32, String> {
    if !page.width_pt.is_finite()
        || !page.height_pt.is_finite()
        || page.width_pt <= 0.0
        || page.height_pt <= 0.0
    {
        return Err("This page has invalid dimensions.".into());
    }
    // The renderer has a minimum scale of 0.5 (36 DPI). Account for that floor
    // before allocating, including for unusually large but otherwise valid PDFs.
    let dpi = (2200.0 / page.width_pt.max(page.height_pt) * 72.0).clamp(36.0, 120.0);
    let width = (f64::from(page.width_pt) * f64::from(dpi) / 72.0).ceil();
    let height = (f64::from(page.height_pt) * f64::from(dpi) / 72.0).ceil();
    if width * height > MAX_PREVIEW_PIXELS {
        return Err("This page is too large to preview in the browser. Use a PDF with smaller page dimensions.".into());
    }
    Ok(dpi)
}

fn render_preview(bytes: &[u8], page: &PdfFormPage) -> Result<Vec<u8>, String> {
    let dpi = preview_dpi(page)?;
    render_page_png(bytes, page.page_number, dpi).map_err(|e| e.to_string())
}

#[derive(Clone)]
struct EditorField {
    answer: FillField,
    label: String,
    suggested: bool,
    field_type: FormFieldType,
    max_length: Option<usize>,
    required: bool,
    /// Session-local only (never stored in localStorage or FormSchema).
    image_data: Option<Arc<Vec<u8>>>,
    image_preview_url: Option<String>,
}

/// Remove bright/white paper background pixels from a scanned ink image (thumbprint/signature)
/// on an offscreen canvas so printed form borders stay visible underneath via PDF `/SMask`.
async fn process_image_bytes(
    raw_bytes: &[u8],
    mime: &str,
    remove_white_bg: bool,
) -> Result<(Vec<u8>, String), String> {
    if !remove_white_bg {
        let url = blob_url(raw_bytes, mime)?;
        return Ok((raw_bytes.to_vec(), url));
    }
    let src_url = blob_url(raw_bytes, mime)?;
    let result = async {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or_else(|| "Browser document unavailable".to_string())?;
        let img = document
            .create_element("img")
            .map_err(js_error)?
            .dyn_into::<web_sys::HtmlImageElement>()
            .map_err(|e| js_error(e.into()))?;
        img.set_src(&src_url);
        let load_promise = js_sys::Promise::new(&mut |resolve, reject| {
            let ok = wasm_bindgen::closure::Closure::once(move |_: web_sys::Event| {
                let _ = resolve.call0(&wasm_bindgen::JsValue::NULL);
            });
            let err = wasm_bindgen::closure::Closure::once(move |_: web_sys::Event| {
                let _ = reject.call1(
                    &wasm_bindgen::JsValue::NULL,
                    &wasm_bindgen::JsValue::from_str("Could not decode image"),
                );
            });
            img.set_onload(Some(ok.as_ref().unchecked_ref()));
            img.set_onerror(Some(err.as_ref().unchecked_ref()));
            ok.forget();
            err.forget();
        });
        JsFuture::from(load_promise).await.map_err(js_error)?;
        let nat_w = img.natural_width();
        let nat_h = img.natural_height();
        if nat_w == 0 || nat_h == 0 {
            return Err("Image has zero dimensions.".to_string());
        }
        // Cap working canvas at 1200px on longest side for fast mobile processing.
        let scale = (1200.0_f64 / f64::from(nat_w.max(nat_h))).min(1.0);
        let w = (f64::from(nat_w) * scale).round().max(1.0) as u32;
        let h = (f64::from(nat_h) * scale).round().max(1.0) as u32;
        let canvas = document
            .create_element("canvas")
            .map_err(js_error)?
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .map_err(|e| js_error(e.into()))?;
        canvas.set_width(w);
        canvas.set_height(h);
        let ctx = canvas
            .get_context("2d")
            .map_err(js_error)?
            .ok_or_else(|| "Canvas 2D context unavailable".to_string())?
            .dyn_into::<web_sys::CanvasRenderingContext2d>()
            .map_err(|e| js_error(e.into()))?;
        ctx.draw_image_with_html_image_element_and_dw_and_dh(&img, 0.0, 0.0, w as f64, h as f64)
            .map_err(js_error)?;
        let img_data = ctx
            .get_image_data(0.0, 0.0, w as f64, h as f64)
            .map_err(js_error)?;
        let mut pixels = img_data.data().0;
        for px in pixels.as_chunks_mut::<4>().0 {
            let lum =
                (u32::from(px[0]) * 299 + u32::from(px[1]) * 587 + u32::from(px[2]) * 114) / 1000;
            if lum >= 205 {
                px[3] = 0;
            }
        }
        let cleaned = web_sys::ImageData::new_with_u8_clamped_array_and_sh(
            wasm_bindgen::Clamped(&pixels),
            w,
            h,
        )
        .map_err(js_error)?;
        ctx.put_image_data(&cleaned, 0.0, 0.0).map_err(js_error)?;
        let data_url = canvas.to_data_url_with_type("image/png").map_err(js_error)?;
        let png_bytes = decode_data_url_base64(&data_url)?;
        let out_url = blob_url(&png_bytes, "image/png")?;
        Ok((png_bytes, out_url))
    }
    .await;
    let _ = web_sys::Url::revoke_object_url(&src_url);
    result
}

fn decode_data_url_base64(data_url: &str) -> Result<Vec<u8>, String> {
    let b64 = data_url
        .split_once(',')
        .map(|(_, rest)| rest)
        .ok_or_else(|| "Invalid canvas data URL".to_string())?;
    let mut out = Vec::with_capacity(b64.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in b64.bytes() {
        let val: u32 = match b {
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'a'..=b'z' => u32::from(b - b'a' + 26),
            b'0'..=b'9' => u32::from(b - b'0' + 52),
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return Err(format!("Invalid base64 byte in data URL: {b}")),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

#[derive(Clone)]
struct DeletedFieldEntry {
    field: EditorField,
    index: usize,
}

fn clear_last_deleted(last_deleted: RwSignal<Option<DeletedFieldEntry>>) {
    if let Some(prev) = last_deleted.get_untracked()
        && let Some(url) = prev.field.image_preview_url.as_deref()
    {
        let _ = web_sys::Url::revoke_object_url(url);
    }
    last_deleted.set(None);
}

fn remove_field_by_id(
    fields: RwSignal<Vec<EditorField>>,
    selected: RwSignal<Option<String>>,
    last_deleted: RwSignal<Option<DeletedFieldEntry>>,
    id: &str,
) -> Option<EditorField> {
    let mut removed_entry = None;
    fields.update(|all| {
        if let Some(index) = all.iter().position(|f| f.answer.id == id) {
            let field = all.remove(index);
            removed_entry = Some(DeletedFieldEntry { field, index });
        }
    });
    if let Some(entry) = removed_entry {
        let field = entry.field.clone();
        if let Some(prev) = last_deleted.get_untracked()
            && let Some(url) = prev.field.image_preview_url.as_deref()
        {
            let _ = web_sys::Url::revoke_object_url(url);
        }
        last_deleted.set(Some(entry));
        if selected.get_untracked().as_deref() == Some(id) {
            selected.set(None);
        }
        Some(field)
    } else {
        None
    }
}

fn restore_last_deleted(
    fields: RwSignal<Vec<EditorField>>,
    selected: RwSignal<Option<String>>,
    last_deleted: RwSignal<Option<DeletedFieldEntry>>,
) -> Option<EditorField> {
    let entry = last_deleted.get_untracked()?;
    let already_exists =
        fields.with_untracked(|all| all.iter().any(|f| f.answer.id == entry.field.answer.id));
    if already_exists {
        clear_last_deleted(last_deleted);
        return None;
    }
    let restored = entry.field.clone();
    fields.update(|all| {
        let insert_at = entry.index.min(all.len());
        all.insert(insert_at, entry.field);
    });
    last_deleted.set(None);
    selected.set(Some(restored.answer.id.clone()));
    Some(restored)
}

fn round_pt(value: f32) -> f32 {
    (value * 100.0).round() / 100.0
}

fn editor_fields_to_schema(
    pdf_sha256: String,
    title: String,
    page_count: usize,
    fields: &[EditorField],
) -> FormSchema {
    FormSchema {
        schema_version: FORM_SCHEMA_VERSION,
        pdf_sha256,
        title,
        page_count,
        fields: fields
            .iter()
            .map(|f| FormSchemaField {
                id: f.answer.id.clone(),
                page_number: f.answer.page_number,
                label: f.label.clone(),
                rect: f.answer.rect,
                field_type: f.field_type,
                max_length: f.max_length,
                required: f.required,
                font_size_pt: f.answer.font_size_pt,
                color: f.answer.color.clone(),
                align: f.answer.align,
            })
            .collect(),
    }
}

fn sanitize_hex_color(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        trimmed.to_ascii_uppercase()
    } else {
        "#0033CC".to_string()
    }
}

fn next_manual_id_after(fields: &[EditorField]) -> usize {
    fields
        .iter()
        .filter_map(|f| f.answer.id.strip_prefix("manual-")?.parse::<usize>().ok())
        .max()
        .unwrap_or(0)
        + 1
}

fn schema_to_editor_fields(schema: FormSchema, pages: &[PdfFormPage]) -> Vec<EditorField> {
    schema
        .fields
        .into_iter()
        .filter_map(|sf| {
            let page = pages.iter().find(|p| p.page_number == sf.page_number)?;
            Some(EditorField {
                answer: FillField {
                    id: sf.id,
                    page_number: sf.page_number,
                    rect: clamp_rect(sf.rect, page),
                    text: String::new(),
                    font_size_pt: sf.font_size_pt.clamp(4.0, 144.0),
                    color: sanitize_hex_color(&sf.color),
                    align: sf.align,
                    comb_cells: None,
                },
                label: sf.label,
                suggested: false,
                field_type: sf.field_type,
                max_length: sf.max_length,
                required: sf.required,
                image_data: None,
                image_preview_url: None,
            })
        })
        .collect()
}

#[derive(Clone)]
struct DragState {
    id: String,
    pointer_id: i32,
    start: (f32, f32),
    original: FillRect,
    resize: bool,
}

fn clamp_rect(mut rect: FillRect, page: &PdfFormPage) -> FillRect {
    rect.width = rect.width.clamp(8.0_f32.min(page.width_pt), page.width_pt);
    rect.height = rect
        .height
        .clamp(8.0_f32.min(page.height_pt), page.height_pt);
    rect.x = rect.x.clamp(0.0, page.width_pt - rect.width);
    rect.y = rect.y.clamp(0.0, page.height_pt - rect.height);
    rect
}

fn new_field_rect(x: f32, y: f32, page: &PdfFormPage) -> FillRect {
    clamp_rect(
        FillRect {
            x,
            y,
            width: 180.0_f32.min(page.width_pt),
            height: 30.0,
        },
        page,
    )
}

fn selected_field_rect(rect: RedactionRect, page: &PdfFormPage) -> FillRect {
    clamp_rect(
        FillRect {
            x: rect.x0 * page.width_pt,
            y: rect.y0 * page.height_pt,
            width: rect.width() * page.width_pt,
            height: rect.height() * page.height_pt,
        },
        page,
    )
}

fn suggested_font_size(rect: &FillRect) -> f32 {
    // Match the editor's line height and leave room for ascenders/descenders
    // in compact government form lines and table cells (down to 4 pt min).
    (rect.height / 1.65).clamp(4.0, 12.0)
}

fn pointer_position(
    ev: &web_sys::PointerEvent,
    image: &web_sys::HtmlImageElement,
) -> Option<(f32, f32)> {
    let bounds = image.get_bounding_client_rect();
    // Reuse the redaction canvas mapping against the actual preview image, not
    // its padded scroll container. PDF rotation/crop is already in page space.
    map_client_coords_to_normalized(
        (f64::from(ev.client_x()), f64::from(ev.client_y())),
        (bounds.left(), bounds.top()),
        (bounds.width(), bounds.height()),
        (image.natural_width(), image.natural_height()),
    )
}

fn js_error(error: wasm_bindgen::JsValue) -> String {
    error.as_string().unwrap_or_else(|| format!("{error:?}"))
}

fn blob_url(bytes: &[u8], mime: &str) -> Result<String, String> {
    let parts = js_sys::Array::new();
    parts.push(&js_sys::Uint8Array::from(bytes));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type(mime);
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options)
        .map_err(js_error)?;
    web_sys::Url::create_object_url_with_blob(&blob).map_err(js_error)
}

fn replace_preview_url(target: RwSignal<String>, next: String) {
    let previous = target.get_untracked();
    target.set(next);
    if !previous.is_empty() {
        let _ = web_sys::Url::revoke_object_url(&previous);
    }
}

async fn load_fonts() -> Result<EmbeddedFontBytes, String> {
    async fn get(name: &str) -> Result<Arc<Vec<u8>>, String> {
        let url = format!("{}/assets/fonts/{name}", api::app_base_path());
        let response = Request::get(&url).send().await.map_err(|e| e.to_string())?;
        if !response.ok() {
            return Err("The text fonts could not be loaded. Please try again.".into());
        }
        response
            .binary()
            .await
            .map(Arc::new)
            .map_err(|e| e.to_string())
    }
    Ok(EmbeddedFontBytes {
        devanagari_regular: get("NotoSansDevanagari-Regular.ttf").await?,
        devanagari_bold: get("NotoSansDevanagari-Bold.ttf").await?,
        latin_regular: get("NotoSans-Regular.ttf").await?,
        latin_bold: get("NotoSans-Bold.ttf").await?,
    })
}

fn download_pdf(url: &str, filename: &str) -> Result<(), String> {
    let document = web_sys::window()
        .and_then(|w| w.document())
        .ok_or_else(|| "Browser document unavailable".to_string())?;
    let anchor = document
        .create_element("a")
        .map_err(js_error)?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|e| js_error(e.into()))?;
    anchor.set_href(url);
    anchor.set_download(filename);
    anchor.set_hidden(true);
    let body = document
        .body()
        .ok_or_else(|| "Browser document unavailable".to_string())?;
    body.append_child(&anchor).map_err(js_error)?;
    anchor.click();
    body.remove_child(&anchor).map_err(js_error)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SaveStatus {
    Off,
    Saving,
    Saved,
    Failed(String),
}

#[component]
pub fn PdfFillPage() -> impl IntoView {
    let query = use_query_map();
    let source = StoredValue::new(Option::<Arc<Vec<u8>>>::None);
    let fonts = StoredValue::new(Option::<EmbeddedFontBytes>::None);
    let fields = RwSignal::new(Vec::<EditorField>::new());
    let pages = RwSignal::new(Vec::<PdfFormPage>::new());
    let selected = RwSignal::new(Option::<String>::None);
    let last_deleted = RwSignal::new(Option::<DeletedFieldEntry>::None);
    let current_page = RwSignal::new(1usize);
    let default_font_size = RwSignal::new(10.0f32);
    let toolbar_open = RwSignal::new(
        web_sys::window()
            .and_then(|w| w.inner_width().ok())
            .and_then(|v| v.as_f64())
            .is_none_or(|width| width > 900.0),
    );
    let save_enabled = RwSignal::new(
        query.get_untracked().get("save").as_deref() == Some("1")
            || query.get_untracked().get("saved").is_some(),
    );
    let save_status = RwSignal::new(SaveStatus::Off);
    let save_sequence = StoredValue::new(0u64);
    let pdf_persisted_for_draft = StoredValue::new(Option::<String>::None);
    let loaded_saved_id = RwSignal::new(Option::<String>::None);
    let pending_saved_id = StoredValue::new(Option::<String>::None);
    let draft_id = RwSignal::new(Option::<String>::None);
    let form_id = RwSignal::new(Option::<String>::None);
    let pending_schema = RwSignal::new(Option::<FormSchema>::None);
    let scanned_zkp = RwSignal::new(Option::<ZkpQrLink>::None);
    let filename = RwSignal::new(String::new());
    let preview_url = RwSignal::new(String::new());
    let exported_urls = StoredValue::new(Vec::<String>::new());
    let previewing = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let adding = RwSignal::new(false);
    let dragging_file = RwSignal::new(false);
    let error = RwSignal::new(Option::<String>::None);
    let notice = RwSignal::new(Option::<String>::None);
    let warnings = RwSignal::new(Vec::<String>::new());
    let load_sequence = StoredValue::new(0u64);
    // Detector IDs are local to a PDF. A successful replacement must remount
    // keyed controls even when the next document reuses the same field IDs.
    let document_revision = RwSignal::new(0u64);
    let next_id = StoredValue::new(1usize);
    let drag = RwSignal::new(Option::<DragState>::None);
    let placement = RwSignal::new(SelectionDrag::Idle);
    let page_ref = NodeRef::<leptos::html::Div>::new();
    let image_ref = NodeRef::<leptos::html::Img>::new();

    let render_original = Callback::new(move |page_number: usize| {
        if let Some(bytes) = source.get_value() {
            let Some(page) = pages
                .with_untracked(|all| all.iter().find(|p| p.page_number == page_number).cloned())
            else {
                return;
            };
            match render_preview(&bytes, &page).and_then(|png| blob_url(&png, "image/png")) {
                Ok(url) => {
                    replace_preview_url(preview_url, url);
                    current_page.set(page_number);
                    previewing.set(false);
                    error.set(None);
                }
                Err(message) => error.set(Some(message)),
            }
        }
    });

    let load_file = Callback::new(move |file: web_sys::File| {
        if file.size() as u64 > MAX_FILE_BYTES {
            error.set(Some("Please choose a PDF smaller than 25 MB.".into()));
            return;
        }
        let sequence = load_sequence.get_value() + 1;
        load_sequence.set_value(sequence);
        busy.set(true);
        error.set(None);
        notice.set(None);
        spawn_local(async move {
            let result = async {
                let buffer = JsFuture::from(file.array_buffer())
                    .await
                    .map_err(js_error)?;
                let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                if !bytes.windows(5).take(1024).any(|window| window == b"%PDF-") {
                    return Err("This file does not appear to be a PDF.".to_string());
                }
                let inspection = inspect_form_fields(&bytes).map_err(|e| e.to_string())?;
                let first_page = inspection
                    .pages
                    .first()
                    .ok_or_else(|| "This PDF has no pages.".to_string())?;
                let png = render_preview(&bytes, first_page)?;
                let loaded_fonts = match fonts.get_value() {
                    Some(cached) => cached,
                    None => load_fonts().await?,
                };
                Ok((bytes, inspection, loaded_fonts, png))
            }
            .await;
            if load_sequence.get_value() != sequence {
                return;
            }
            match result {
                Ok((bytes, inspection, loaded_fonts, png)) => {
                    match blob_url(&png, "image/png") {
                        Ok(url) => replace_preview_url(preview_url, url),
                        Err(message) => {
                            error.set(Some(message));
                            busy.set(false);
                            return;
                        }
                    }
                    let new_sha = saved_forms::form_id_from_bytes(&bytes);
                    let new_draft =
                        saved_forms::new_draft_id(&new_sha, saved_forms::now_ms(), sequence);
                    let arc_bytes = Arc::new(bytes);
                    source.set_value(Some(arc_bytes.clone()));
                    form_id.set(Some(new_sha.clone()));
                    draft_id.set(Some(new_draft.clone()));
                    pdf_persisted_for_draft.set_value(None);
                    loaded_saved_id.set(None);
                    pending_saved_id.set_value(None);
                    fonts.set_value(Some(loaded_fonts));
                    filename.set(file.name());
                    current_page.set(1);
                    selected.set(None);
                    clear_last_deleted(last_deleted);
                    previewing.set(false);
                    adding.set(false);
                    drag.set(None);
                    placement.set(SelectionDrag::Idle);
                    document_revision.set(sequence);
                    next_id.set_value(1);
                    warnings.set(inspection.warnings);
                    let loaded_pages = inspection.pages;
                    pages.set(loaded_pages.clone());
                    let mut applied_schema = false;
                    if let Some(schema) = pending_schema.get_untracked() {
                        if schema.matches_pdf_sha256(&new_sha) {
                            let mapped = schema_to_editor_fields(schema, &loaded_pages);
                            next_id.set_value(next_manual_id_after(&mapped));
                            fields.set(mapped);
                            pending_schema.set(None);
                            applied_schema = true;
                        } else {
                            warnings.update(|w| {
                                w.push(
                                    "Shared schema SHA-256 did not match this PDF — ignored to prevent misaligned fields."
                                        .into(),
                                );
                            });
                        }
                    }
                    if !applied_schema {
                        fields.set(
                            inspection
                                .fields
                                .into_iter()
                                .map(|field| EditorField {
                                    answer: FillField {
                                        id: field.id,
                                        page_number: field.page_number,
                                        rect: field.rect,
                                        text: String::new(),
                                        font_size_pt: suggested_font_size(&field.rect),
                                        color: "#0033CC".into(),
                                        align: Default::default(),
                                        comb_cells: None,
                                    },
                                    label: field.label,
                                    suggested: true,
                                    field_type: if field.multiline {
                                        FormFieldType::Multiline
                                    } else {
                                        FormFieldType::Text
                                    },
                                    max_length: None,
                                    required: false,
                                    image_data: None,
                                    image_preview_url: None,
                                })
                                .collect(),
                        );
                    }
                    let has_fields = fields.with_untracked(|all| !all.is_empty());
                    notice.set(Some(if applied_schema {
                        "Applied shared form schema (SHA-256 verified).".into()
                    } else if has_fields {
                        "Review the suggested fields, or use Add text to place your own.".into()
                    } else {
                        "No fields were detected automatically. Use Add text to place fields manually.".into()
                    }));
                }
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    });

    let add_rect = Callback::new(move |rect: FillRect| {
        let page = pages.with_untracked(|p| {
            p.iter()
                .find(|p| p.page_number == current_page.get_untracked())
                .cloned()
        });
        if let Some(page) = page {
            let number = next_id.get_value();
            next_id.set_value(number + 1);
            let id = format!("manual-{number}");
            fields.update(|all| {
                let clamped = clamp_rect(rect, &page);
                let configured = default_font_size.get_untracked().clamp(4.0, 144.0);
                all.push(EditorField {
                    answer: FillField {
                        id: id.clone(),
                        page_number: page.page_number,
                        rect: clamped,
                        text: String::new(),
                        font_size_pt: configured,
                        color: "#0033CC".into(),
                        align: Default::default(),
                        comb_cells: None,
                    },
                    label: format!("Text {number}"),
                    suggested: false,
                    field_type: FormFieldType::Text,
                    max_length: None,
                    required: false,
                    image_data: None,
                    image_preview_url: None,
                })
            });
            selected.set(Some(id));
            adding.set(false);
        }
    });

    let add_at = Callback::new(move |(x, y): (f32, f32)| {
        if let Some(page) = pages.with_untracked(|all| {
            all.iter()
                .find(|p| p.page_number == current_page.get_untracked())
                .cloned()
        }) {
            add_rect.run(new_field_rect(x, y, &page));
        }
    });

    let begin_placement = move |ev: web_sys::PointerEvent| {
        if !adding.get_untracked()
            || busy.get_untracked()
            || previewing.get_untracked()
            || ev.button() != 0
            || placement.get_untracked() != SelectionDrag::Idle
        {
            return;
        }
        let Some(position) = image_ref
            .get()
            .and_then(|image| pointer_position(&ev, &image))
        else {
            return;
        };
        ev.prevent_default();
        if let Some(page) = page_ref.get() {
            let _ = page.set_pointer_capture(ev.pointer_id());
        }
        placement.set(SelectionDrag::Dragging {
            pointer_id: ev.pointer_id(),
            start: position,
            current: position,
        });
    };

    let move_placement = move |ev: web_sys::PointerEvent| {
        let SelectionDrag::Dragging {
            pointer_id, start, ..
        } = placement.get_untracked()
        else {
            return;
        };
        if ev.pointer_id() != pointer_id {
            return;
        }
        if let Some(current) = image_ref
            .get()
            .and_then(|image| pointer_position(&ev, &image))
        {
            ev.prevent_default();
            placement.set(SelectionDrag::Dragging {
                pointer_id,
                start,
                current,
            });
        }
    };

    let finish_placement = move |ev: web_sys::PointerEvent| {
        let SelectionDrag::Dragging {
            pointer_id, start, ..
        } = placement.get_untracked()
        else {
            return;
        };
        if ev.pointer_id() != pointer_id {
            return;
        }
        let end = image_ref
            .get()
            .and_then(|image| pointer_position(&ev, &image));
        let mut rect = None;
        placement.update(|state| rect = state.commit(pointer_id, end));
        if let Some(page) = pages.with_untracked(|all| {
            all.iter()
                .find(|p| p.page_number == current_page.get_untracked())
                .cloned()
        }) {
            if let Some(rect) = rect {
                add_rect.run(selected_field_rect(rect, &page));
            } else {
                add_at.run((start.0 * page.width_pt, start.1 * page.height_pt));
            }
        }
        if let Some(page) = page_ref.get() {
            let _ = page.release_pointer_capture(pointer_id);
        }
    };

    let cancel_placement = move |ev: web_sys::PointerEvent| {
        placement.update(|state| state.cancel(ev.pointer_id()));
        if drag.with_untracked(|state| {
            state
                .as_ref()
                .is_some_and(|state| state.pointer_id == ev.pointer_id())
        }) {
            drag.set(None);
        }
        if let Some(page) = page_ref.get() {
            let _ = page.release_pointer_capture(ev.pointer_id());
        }
    };

    let begin_drag = Callback::new(
        move |(id, ev, resize): (String, web_sys::PointerEvent, bool)| {
            if ev.button() != 0 || busy.get_untracked() || previewing.get_untracked() {
                return;
            }
            ev.prevent_default();
            ev.stop_propagation();
            let Some(element) = page_ref.get() else {
                return;
            };
            let Some(start) = image_ref
                .get()
                .and_then(|image| pointer_position(&ev, &image))
            else {
                return;
            };
            let Some(field) =
                fields.with_untracked(|f| f.iter().find(|f| f.answer.id == id).cloned())
            else {
                return;
            };
            selected.set(Some(id.clone()));
            let _ = element.set_pointer_capture(ev.pointer_id());
            drag.set(Some(DragState {
                id,
                pointer_id: ev.pointer_id(),
                start,
                original: field.answer.rect,
                resize,
            }));
        },
    );
    let drag_move = window_event_listener(ev::pointermove, move |ev| {
        let Some(state) = drag.get_untracked() else {
            return;
        };
        if ev.pointer_id() != state.pointer_id {
            return;
        }
        let Some(page) = pages.with_untracked(|p| {
            p.iter()
                .find(|p| p.page_number == current_page.get_untracked())
                .cloned()
        }) else {
            return;
        };
        let Some(current) = image_ref
            .get()
            .and_then(|image| pointer_position(&ev, &image))
        else {
            return;
        };
        let dx = (current.0 - state.start.0) * page.width_pt;
        let dy = (current.1 - state.start.1) * page.height_pt;
        let mut rect = state.original;
        if state.resize {
            rect.width += dx;
            rect.height += dy;
        } else {
            rect.x += dx;
            rect.y += dy;
        }
        fields.update(|all| {
            if let Some(field) = all.iter_mut().find(|f| f.answer.id == state.id) {
                field.answer.rect = clamp_rect(rect, &page);
            }
        });
    });
    let drag_up = window_event_listener(ev::pointerup, cancel_placement);
    let drag_cancel = window_event_listener(ev::pointercancel, cancel_placement);

    // Generate the exact PDF used by preview, download and print. No screenshot export.
    let export = Callback::new(move |action: &'static str| {
        error.set(None);
        notice.set(None);
        let Some(bytes) = source.get_value() else {
            return;
        };
        let Some(font_bundle) = fonts.get_value() else {
            return;
        };
        let request = FillRequest {
            fields: fields.with_untracked(|all| {
                all.iter()
                    .filter(|f| !f.field_type.is_manual_only())
                    .map(|f| f.answer.clone())
                    .collect()
            }),
            images: fields.with_untracked(|all| {
                all.iter()
                    .filter(|f| f.field_type.is_manual_only())
                    .filter_map(|f| {
                        let bytes = f.image_data.as_ref()?;
                        Some(FillImage {
                            id: f.answer.id.clone(),
                            page_number: f.answer.page_number,
                            rect: f.answer.rect,
                            data: bytes.as_ref().clone(),
                            fit: FillImageFit::Contain,
                        })
                    })
                    .collect()
            }),
            ..Default::default()
        };
        // Normally already fetched by the effect below; export stays synchronous either way.
        if script_fonts::missing_for(request.fields.iter().map(|f| f.text.as_str())) {
            let texts = request.fields.iter().map(|f| f.text.clone()).collect();
            error.set(Some(script_fonts::load_in_background(texts)));
            return;
        }
        let print_window = if action == "print" {
            match web_sys::window().and_then(|w| {
                w.open_with_url_and_target("about:blank", "_blank")
                    .ok()
                    .flatten()
            }) {
                Some(window) => {
                    let _ = window.set_opener(&wasm_bindgen::JsValue::NULL);
                    Some(window)
                }
                None => {
                    error.set(Some(
                        "Allow this page to open a new tab, or download the PDF to print it."
                            .into(),
                    ));
                    return;
                }
            }
        } else {
            None
        };
        let result =
            fill_pdf_with_scripts(&bytes, &request, &font_bundle, &script_fonts::loaded());
        match result {
            Ok(filled) => {
                if action == "preview" {
                    let Some(page) = pages.with_untracked(|all| {
                        all.iter()
                            .find(|p| p.page_number == current_page.get_untracked())
                            .cloned()
                    }) else {
                        return;
                    };
                    match render_preview(&filled.pdf_bytes, &page)
                        .and_then(|png| blob_url(&png, "image/png"))
                    {
                        Ok(url) => {
                            replace_preview_url(preview_url, url);
                            previewing.set(true);
                        }
                        Err(message) => error.set(Some(message)),
                    }
                } else {
                    match blob_url(&filled.pdf_bytes, "application/pdf") {
                        Ok(url) => {
                            exported_urls.update_value(|urls| urls.push(url.clone()));
                            if let Some(window) = print_window {
                                if let Err(err) = window.location().set_href(&url) {
                                    let _ = window.close();
                                    error.set(Some(js_error(err)));
                                } else {
                                    notice.set(Some("The filled PDF is open in a new tab. Use the PDF viewer’s Print button.".into()));
                                }
                            } else {
                                let stem = filename.get_untracked();
                                let stem = stem
                                    .strip_suffix(".pdf")
                                    .or_else(|| stem.strip_suffix(".PDF"))
                                    .unwrap_or(&stem);
                                if let Err(message) =
                                    download_pdf(&url, &format!("{stem}-filled.pdf"))
                                {
                                    error.set(Some(message));
                                }
                            }
                        }
                        Err(message) => {
                            if let Some(window) = print_window {
                                let _ = window.close();
                            }
                            error.set(Some(message));
                        }
                    }
                }
            }
            Err(fill_error) => {
                if let Some(window) = print_window {
                    let _ = window.close();
                }
                if let FillError::Field { field_id, .. } = &fill_error
                    && let Some(field) = fields.with_untracked(|all| {
                        all.iter().find(|f| &f.answer.id == field_id).cloned()
                    })
                {
                    render_original.run(field.answer.page_number);
                    selected.set(Some(field_id.clone()));
                }
                error.set(Some(fill_error.to_string()));
            }
        }
    });

    // Fetch script fonts beyond Devanagari/Latin as soon as an answer needs them.
    Effect::new(move |_| {
        let texts: Vec<String> =
            fields.with(|all| all.iter().map(|f| f.answer.text.clone()).collect());
        if script_fonts::missing_for(texts.iter().map(String::as_str)) {
            script_fonts::prefetch(texts);
        }
    });

    let change_page = Callback::new(move |page_number: usize| {
        placement.set(SelectionDrag::Idle);
        drag.set(None);
        adding.set(false);
        if previewing.get_untracked() {
            let previous = current_page.get_untracked();
            current_page.set(page_number);
            export.run("preview");
            if error.get_untracked().is_some() {
                current_page.set(previous);
            }
        } else {
            render_original.run(page_number);
        }
    });

    // Auto-persist form state (IndexedDB PDF bytes written once per draft, then
    // synchronous localStorage metadata writes on every edit). Reports real status.
    Effect::new(move |_| {
        let should_save = save_enabled.get();
        let current_fields = fields.get();
        let current_pages = pages.get();
        let Some(did) = draft_id.get() else {
            if !should_save {
                save_status.set(SaveStatus::Off);
            }
            return;
        };
        let Some(sha) = form_id.get_untracked() else {
            return;
        };
        if !should_save || current_pages.is_empty() {
            if !should_save {
                save_status.set(SaveStatus::Off);
            }
            return;
        }
        let saved_fields: Vec<SavedFormField> = current_fields
            .into_iter()
            .map(|f| SavedFormField {
                id: f.answer.id,
                page_number: f.answer.page_number,
                rect: f.answer.rect,
                text: f.answer.text,
                font_size_pt: f.answer.font_size_pt,
                color: f.answer.color,
                align: f.answer.align,
                label: f.label,
                suggested: f.suggested,
                field_type: f.field_type,
                max_length: f.max_length,
                required: f.required,
            })
            .collect();
        let (filled_count, total_count) = saved_forms::compute_progress(&saved_fields);
        let record = SavedFormRecord {
            meta: SavedFormMeta {
                id: did.clone(),
                pdf_sha256: sha,
                filename: filename.get_untracked(),
                page_count: current_pages.len(),
                updated_at_ms: saved_forms::now_ms(),
                filled_count,
                total_count,
            },
            fields: saved_fields,
        };
        let op_gen = saved_forms::begin_draft_save(&did);
        let seq = save_sequence.get_value() + 1;
        save_sequence.set_value(seq);

        // Fast path: PDF bytes already committed in IndexedDB for this draft.
        if pdf_persisted_for_draft.get_value().as_deref() == Some(did.as_str()) {
            if !saved_forms::can_commit_draft_save(&did, op_gen) {
                return;
            }
            match saved_forms::save_form_record(record) {
                Ok(()) => save_status.set(SaveStatus::Saved),
                Err(err) => {
                    save_status.set(SaveStatus::Failed(err.clone()));
                    error.set(Some(err));
                }
            }
            return;
        }

        let Some(pdf_bytes) = source.get_value() else {
            return;
        };
        save_status.set(SaveStatus::Saving);
        spawn_local(async move {
            // Commit PDF bytes to IndexedDB first so Library never points at an unresumable entry.
            if let Err(err) = saved_forms::save_pdf_bytes(&did, &pdf_bytes).await {
                if saved_forms::can_commit_draft_save(&did, op_gen)
                    && save_sequence.try_get_value() == Some(seq)
                {
                    let _ = save_status.try_set(SaveStatus::Failed(err.clone()));
                    let _ = error.try_set(Some(format!(
                        "Could not save PDF to browser storage: {err}"
                    )));
                }
                return;
            }
            // Check lifetime-independent coordinator BEFORE committing metadata so a stale
            // save after opt-out (even after unmount) can never resurrect deleted answers.
            if !saved_forms::can_commit_draft_save(&did, op_gen) {
                return;
            }
            if let Err(err) = saved_forms::save_form_record(record) {
                if save_sequence.try_get_value() == Some(seq) {
                    let _ = save_status.try_set(SaveStatus::Failed(err.clone()));
                    let _ = error.try_set(Some(err));
                } else {
                    web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(&format!(
                        "Failed persisting saved form metadata after unmount: {err}"
                    )));
                }
                return;
            }
            if save_sequence.try_get_value() == Some(seq) {
                pdf_persisted_for_draft.set_value(Some(did));
                let _ = save_status.try_set(SaveStatus::Saved);
            }
        });
    });

    // Check URL hash fragment for a shared answer-free #schema=<base64url> or scanned #zkp=v1 QR stamp
    Effect::new(move |_| {
        if let Some(hash) = web_sys::window().and_then(|w| w.location().hash().ok()) {
            if let Some(parsed) = decode_schema_hash_fragment(&hash) {
                match parsed {
                    Ok(schema) => {
                        notice.set(Some(format!(
                            "Shared schema loaded for '{}' (SHA-256 {}…). Open the matching PDF to apply.",
                            schema.title,
                            &schema.pdf_sha256[..schema.pdf_sha256.len().min(12)]
                        )));
                        pending_schema.set(Some(schema));
                    }
                    Err(msg) => error.set(Some(msg)),
                }
            }
            if let Some(link) = parse_zkp_verification_hash(&hash) {
                scanned_zkp.set(Some(link));
            }
        }
    });

    // Keep scanned QR banner in sync across live #hash edits/navigation.
    // Delete the selected field with Delete/Backspace when focus is not inside a text control.
    let key_delete_listener = window_event_listener(ev::keydown, move |ev| {
        if previewing.get_untracked() {
            return;
        }
        let key = ev.key();
        if key != "Delete" && key != "Backspace" {
            return;
        }
        let is_editing = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
            .is_some_and(|el| {
                let tag = el.tag_name().to_ascii_uppercase();
                tag == "INPUT" || tag == "TEXTAREA" || tag == "SELECT" || el.is_content_editable()
            });
        if is_editing {
            return;
        }
        if let Some(id) = selected.get_untracked() {
            ev.prevent_default();
            remove_field_by_id(fields, selected, last_deleted, &id);
        }
    });
    on_cleanup(move || key_delete_listener.remove());

    let hashchange_listener = window_event_listener(leptos::ev::hashchange, move |_| {
        let hash = web_sys::window()
            .and_then(|w| w.location().hash().ok())
            .unwrap_or_default();
        scanned_zkp.set(parse_zkp_verification_hash(&hash));
    });
    on_cleanup(move || hashchange_listener.remove());

    // Reactively resume a saved draft whenever router query `?saved=<id>` changes.
    // Clears previous unsaved editor state BEFORE enabling save so private unsaved
    // PDFs can never be persisted during navigation.
    Effect::new(move |_| {
        let q = query.get();
        let Some(saved_id) = q.get("saved").filter(|s| !s.is_empty()) else {
            return;
        };
        if loaded_saved_id.get_untracked().as_deref() == Some(saved_id.as_str())
            && pending_saved_id.get_value().is_none()
        {
            return;
        }
        let sequence = load_sequence.get_value() + 1;
        load_sequence.set_value(sequence);
        let Some(record) = saved_forms::get_saved_form(&saved_id) else {
            pending_saved_id.set_value(None);
            error.set(Some("Saved form was not found in browser storage.".into()));
            return;
        };
        // Clear previous state BEFORE toggling save_enabled so an unsaved PDF is never leaked.
        draft_id.set(None);
        form_id.set(None);
        pdf_persisted_for_draft.set_value(None);
        source.set_value(None);
        pages.set(Vec::new());
        fields.set(Vec::new());
        selected.set(None);
        clear_last_deleted(last_deleted);
        pending_saved_id.set_value(Some(saved_id.clone()));
        save_enabled.set(true);
        save_status.set(SaveStatus::Off);
        busy.set(true);
        error.set(None);
        let resume_start_gen = saved_forms::draft_generation(&saved_id);
        spawn_local(async move {
            let loaded = async {
                let bytes = saved_forms::load_pdf_bytes(&saved_id)
                    .await?
                    .ok_or_else(|| "Saved PDF bytes are missing from browser storage.".to_string())?;
                let inspection = inspect_form_fields(&bytes).map_err(|e| e.to_string())?;
                let first_page = inspection
                    .pages
                    .first()
                    .ok_or_else(|| "This PDF has no pages.".to_string())?;
                let png = render_preview(&bytes, first_page)?;
                let loaded_fonts = match fonts.try_get_value().flatten() {
                    Some(cached) => cached,
                    None => load_fonts().await?,
                };
                Ok((bytes, inspection, loaded_fonts, png))
            }
            .await;
            if load_sequence.try_get_value() != Some(sequence) {
                return;
            }
            pending_saved_id.set_value(None);
            match loaded {
                Ok((bytes, inspection, loaded_fonts, png)) => {
                    if let Ok(url) = blob_url(&png, "image/png") {
                        replace_preview_url(preview_url, url);
                    }
                    let pdf_sha = if record.meta.pdf_sha256.len() == 64
                        && record
                            .meta
                            .pdf_sha256
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit())
                    {
                        record.meta.pdf_sha256.to_ascii_lowercase()
                    } else {
                        saved_forms::form_id_from_bytes(&bytes)
                    };
                    source.set_value(Some(Arc::new(bytes)));
                    form_id.set(Some(pdf_sha));
                    draft_id.set(Some(record.meta.id.clone()));
                    loaded_saved_id.set(Some(record.meta.id.clone()));
                    fonts.set_value(Some(loaded_fonts));
                    filename.set(record.meta.filename);
                    current_page.set(1);
                    selected.set(None);
                    clear_last_deleted(last_deleted);
                    previewing.set(false);
                    document_revision.set(sequence);
                    warnings.set(inspection.warnings);
                    pages.set(inspection.pages);
                    let max_manual = record
                        .fields
                        .iter()
                        .filter_map(|f| f.id.strip_prefix("manual-")?.parse::<usize>().ok())
                        .max()
                        .unwrap_or(0);
                    next_id.set_value(max_manual + 1);
                    fields.set(
                        record
                            .fields
                            .into_iter()
                            .map(|f| EditorField {
                                answer: FillField {
                                    id: f.id,
                                    page_number: f.page_number,
                                    rect: f.rect,
                                    text: f.text,
                                    font_size_pt: f.font_size_pt,
                                    color: sanitize_hex_color(&f.color),
                                    align: f.align,
                                    comb_cells: None,
                                },
                                label: f.label,
                                suggested: f.suggested,
                                field_type: f.field_type,
                                max_length: f.max_length,
                                required: f.required,
                                image_data: None,
                                image_preview_url: None,
                            })
                            .collect(),
                    );
                    // Preserve explicit opt-out and detect any intervening delete->opt-in
                    // while resume was pending (so we never mark deleted PDF bytes persisted).
                    if save_enabled.try_get_untracked() == Some(true) {
                        if saved_forms::draft_generation(&record.meta.id) == resume_start_gen {
                            pdf_persisted_for_draft.set_value(Some(record.meta.id.clone()));
                            save_status.set(SaveStatus::Saved);
                        } else {
                            pdf_persisted_for_draft.set_value(None);
                        }
                        notice.set(Some("Resumed saved form from browser storage.".into()));
                    } else {
                        pdf_persisted_for_draft.set_value(None);
                        save_status.set(SaveStatus::Off);
                        let del_id = saved_id.clone();
                        let del_gen = saved_forms::begin_draft_delete(&del_id);
                        spawn_local(async move {
                            match saved_forms::delete_pdf_bytes(&del_id).await {
                                Ok(()) => {
                                    if !saved_forms::can_commit_draft_delete(&del_id, del_gen) {
                                        return;
                                    }
                                    match saved_forms::delete_form_record(&del_id) {
                                        Ok(()) => {
                                            let _ = notice.try_set(Some(
                                                "Resumed form with saving turned off; saved copy removed."
                                                    .into(),
                                            ));
                                        }
                                        Err(err) => {
                                            let _ = error.try_set(Some(format!(
                                                "Could not remove saved form metadata: {err}"
                                            )));
                                        }
                                    }
                                }
                                Err(err) => {
                                    let _ = error.try_set(Some(format!(
                                        "Could not remove saved PDF: {err}"
                                    )));
                                }
                            }
                        });
                    }
                }
                Err(message) => {
                    let _ = error.try_set(Some(message));
                }
            }
            let _ = busy.try_set(false);
        });
    });

    let mcp_list_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_list_fields",
        "List the loaded PDF form metadata, pages, current page, last error, and all form fields (id, label, rect in top-left PDF points, text, font_size_pt, color, suggested).",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            let page_list: Vec<Value> = pages.with_untracked(|all| {
                all.iter()
                    .map(|p| {
                        json!({
                            "page_number": p.page_number,
                            "width_pt": p.width_pt,
                            "height_pt": p.height_pt,
                        })
                    })
                    .collect()
            });
            let field_list: Vec<Value> = fields.with_untracked(|all| {
                all.iter()
                    .map(|f| {
                        json!({
                            "id": f.answer.id,
                            "page_number": f.answer.page_number,
                            "label": f.label,
                            "suggested": f.suggested,
                            "field_type": f.field_type.as_str(),
                            "manual_only": f.field_type.is_manual_only(),
                            "max_length": f.max_length,
                            "required": f.required,
                            "text": f.answer.text,
                            "font_size_pt": f.answer.font_size_pt,
                            "color": f.answer.color,
                            "align": f.answer.align.as_str(),
                            "rect": {
                                "x": f.answer.rect.x,
                                "y": f.answer.rect.y,
                                "width": f.answer.rect.width,
                                "height": f.answer.rect.height,
                            },
                        })
                    })
                    .collect()
            });
            let fillable_fields: Vec<&Value> = field_list
                .iter()
                .filter(|f| !f.get("manual_only").and_then(|v| v.as_bool()).unwrap_or(false))
                .collect();
            let total_count = fillable_fields.len();
            let filled_count = fillable_fields
                .iter()
                .filter(|f| {
                    f.get("text")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.trim().is_empty())
                })
                .count();
            let percent_filled = if total_count == 0 {
                0
            } else {
                ((filled_count as f64 / total_count as f64) * 100.0).round() as u32
            };
            Ok(json!({
                "filename": filename.get_untracked(),
                "form_id": form_id.get_untracked(),
                "draft_id": draft_id.get_untracked(),
                "save_enabled": save_enabled.get_untracked(),
                "filled_count": filled_count,
                "total_count": total_count,
                "percent_filled": percent_filled,
                "current_page": current_page.get_untracked(),
                "page_count": page_list.len(),
                "pages": page_list,
                "previewing": previewing.get_untracked(),
                "busy": busy.get_untracked(),
                "last_error": error.get_untracked(),
                "warnings": warnings.get_untracked(),
                "fields": field_list,
            }))
        },
    );

    let mcp_set_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_set_fields",
        "Bulk-update one or more PDF form fields by id (text, font_size_pt, color #RRGGBB, and/or rect in top-left PDF points). Leaves omitted properties unchanged.",
        json!({
            "type": "object",
            "required": ["fields"],
            "properties": {
                "fields": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["id"],
                        "properties": {
                            "id": { "type": "string" },
                            "text": { "type": "string" },
                            "font_size_pt": { "type": "number", "minimum": 4, "maximum": 144 },
                            "color": { "type": "string", "description": "#RRGGBB hex color" },
                            "rect": {
                                "type": "object",
                                "properties": {
                                    "x": { "type": "number" },
                                    "y": { "type": "number" },
                                    "width": { "type": "number" },
                                    "height": { "type": "number" }
                                }
                            }
                        }
                    }
                }
            }
        }),
        move |args| {
            let items = args
                .get("fields")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "Missing required array 'fields'.".to_string())?;
            let page_snapshot = pages.get_untracked();
            if page_snapshot.is_empty() {
                return Err("No PDF is currently loaded in /fill.".into());
            }
            let mut updated = Vec::new();
            let mut missing = Vec::new();
            let mut validation_error: Option<String> = None;
            for item in items {
                let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                    validation_error =
                        Some("Every item in 'fields' must have a string 'id'.".to_string());
                    break;
                };
                if let Some(v) = item.get("text")
                    && !v.is_string()
                {
                    validation_error =
                        Some(format!("Field '{id}': 'text' must be a string."));
                    break;
                }
                if let Some(v) = item.get("font_size_pt")
                    && v.as_f64().is_none_or(|n| !n.is_finite())
                {
                    validation_error = Some(format!(
                        "Field '{id}': 'font_size_pt' must be a finite number."
                    ));
                    break;
                }
                if let Some(v) = item.get("color") {
                    let ok = v.as_str().is_some_and(|raw| {
                        let c = raw.trim();
                        c.len() == 7
                            && c.starts_with('#')
                            && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
                    });
                    if !ok {
                        validation_error = Some(format!(
                            "Field '{id}': 'color' must be a #RRGGBB hex string."
                        ));
                        break;
                    }
                }
                if let Some(v) = item.get("align")
                    && v.as_str()
                        .and_then(FillTextAlign::from_label)
                        .is_none()
                {
                    validation_error = Some(format!(
                        "Field '{id}': 'align' must be one of 'left', 'center', or 'right'."
                    ));
                    break;
                }
                if let Some(v) = item.get("rect") {
                    let Some(rect_obj) = v.as_object() else {
                        validation_error =
                            Some(format!("Field '{id}': 'rect' must be an object."));
                        break;
                    };
                    for key in ["x", "y", "width", "height"] {
                        if let Some(coord) = rect_obj.get(key)
                            && coord.as_f64().is_none_or(|n| !n.is_finite())
                        {
                            validation_error = Some(format!(
                                "Field '{id}': 'rect.{key}' must be a finite number."
                            ));
                            break;
                        }
                    }
                    if validation_error.is_some() {
                        break;
                    }
                }
            }
            if let Some(err) = validation_error {
                return Err(err);
            }
            fields.update(|all| {
                for item in items {
                    let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some(field) = all.iter_mut().find(|f| f.answer.id == id) else {
                        missing.push(id.to_string());
                        continue;
                    };
                    if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                        field.answer.text = text.to_string();
                    }
                    if let Some(sz) = item.get("font_size_pt").and_then(|v| v.as_f64())
                        && sz.is_finite()
                    {
                        field.answer.font_size_pt = (sz as f32).clamp(4.0, 144.0);
                    }
                    if let Some(color) = item.get("color").and_then(|v| v.as_str()) {
                        field.answer.color = color.trim().to_ascii_uppercase();
                    }
                    if let Some(align_str) = item.get("align").and_then(|v| v.as_str())
                        && let Some(align) = FillTextAlign::from_label(align_str)
                    {
                        field.answer.align = align;
                    }
                    if let Some(rect_obj) = item.get("rect").and_then(|v| v.as_object()) {
                        let mut r = field.answer.rect;
                        if let Some(x) = rect_obj.get("x").and_then(|v| v.as_f64())
                            && x.is_finite()
                        {
                            r.x = x as f32;
                        }
                        if let Some(y) = rect_obj.get("y").and_then(|v| v.as_f64())
                            && y.is_finite()
                        {
                            r.y = y as f32;
                        }
                        if let Some(w) = rect_obj.get("width").and_then(|v| v.as_f64())
                            && w.is_finite()
                        {
                            r.width = w as f32;
                        }
                        if let Some(h) = rect_obj.get("height").and_then(|v| v.as_f64())
                            && h.is_finite()
                        {
                            r.height = h as f32;
                        }
                        if let Some(page) = page_snapshot
                            .iter()
                            .find(|p| p.page_number == field.answer.page_number)
                        {
                            field.answer.rect = clamp_rect(r, page);
                        }
                    }
                    updated.push(id.to_string());
                }
            });
            Ok(json!({
                "ok": true,
                "updated": updated,
                "missing": missing,
            }))
        },
    );

    let mcp_add_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_add_field",
        "Add a new text field at explicit top-left PDF point coordinates (page_number, x, y, width, height).",
        json!({
            "type": "object",
            "required": ["x", "y"],
            "properties": {
                "page_number": { "type": "integer", "minimum": 1 },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "width": { "type": "number" },
                "height": { "type": "number" },
                "label": { "type": "string" },
                "text": { "type": "string" },
                "font_size_pt": { "type": "number", "minimum": 4, "maximum": 144 },
                "color": { "type": "string" },
                "align": { "type": "string", "enum": ["left", "center", "right"] },
                "field_type": { "type": "string", "enum": ["text", "textarea", "date", "checkbox", "signature", "thumbprint", "photo"] }
            }
        }),
        move |args| {
            let page_number = args
                .get("page_number")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or_else(|| current_page.get_untracked());
            let page = pages
                .with_untracked(|all| all.iter().find(|p| p.page_number == page_number).cloned())
                .ok_or_else(|| format!("Page {page_number} is not available in the loaded PDF."))?;
            let x = args
                .get("x")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .ok_or_else(|| "Missing finite number 'x'.".to_string())? as f32;
            let y = args
                .get("y")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .ok_or_else(|| "Missing finite number 'y'.".to_string())? as f32;
            let width = args
                .get("width")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .map(|v| v as f32)
                .unwrap_or_else(|| 180.0_f32.min(page.width_pt));
            let height = args
                .get("height")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .map(|v| v as f32)
                .unwrap_or(30.0);
            let clamped = clamp_rect(
                FillRect {
                    x,
                    y,
                    width,
                    height,
                },
                &page,
            );
            let number = next_id.get_value();
            next_id.set_value(number + 1);
            let id = format!("manual-{number}");
            let label = args
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("Text {number}"));
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let font_size_pt = args
                .get("font_size_pt")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .map(|v| (v as f32).clamp(4.0, 144.0))
                .unwrap_or_else(|| default_font_size.get_untracked().clamp(4.0, 144.0));
            let color = args
                .get("color")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|c| {
                    c.len() == 7
                        && c.starts_with('#')
                        && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
                })
                .map(|c| c.to_ascii_uppercase())
                .unwrap_or_else(|| "#0033CC".into());
            let align = match args.get("align") {
                None => FillTextAlign::default(),
                Some(v) => v
                    .as_str()
                    .and_then(FillTextAlign::from_label)
                    .ok_or_else(|| {
                        "Invalid 'align' (expected 'left', 'center', or 'right').".to_string()
                    })?,
            };
            let field_type = match args.get("field_type") {
                None => FormFieldType::Text,
                Some(v) => {
                    let raw = v
                        .as_str()
                        .ok_or_else(|| "Invalid 'field_type' (expected a string).".to_string())?;
                    serde_json::from_value::<FormFieldType>(Value::String(
                        raw.trim().to_ascii_lowercase(),
                    ))
                    .map_err(|_| {
                        format!("Invalid 'field_type': '{raw}' (expected text, textarea, date, checkbox, signature, thumbprint, or photo).")
                    })?
                }
            };

            fields.update(|all| {
                all.push(EditorField {
                    answer: FillField {
                        id: id.clone(),
                        page_number: page.page_number,
                        rect: clamped,
                        text: text.clone(),
                        font_size_pt,
                        color: color.clone(),
                        align,
                        comb_cells: None,
                    },
                    label: label.clone(),
                    suggested: false,
                    field_type,
                    max_length: None,
                    required: false,
                    image_data: None,
                    image_preview_url: None,
                });
            });
            selected.set(Some(id.clone()));
            if current_page.get_untracked() != page.page_number {
                render_original.run(page.page_number);
            }
            Ok(json!({
                "ok": true,
                "field": {
                    "id": id,
                    "page_number": page.page_number,
                    "label": label,
                    "text": text,
                    "font_size_pt": font_size_pt,
                    "color": color,
                    "align": align.as_str(),
                    "field_type": field_type,
                    "rect": {
                        "x": clamped.x,
                        "y": clamped.y,
                        "width": clamped.width,
                        "height": clamped.height,
                    },
                }
            }))
        },
    );

    let mcp_delete_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_delete_field",
        "Delete a PDF form field by id and store it in the single-level undo slot so it can be restored with akshar_fill_undo_delete.",
        json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "description": "Field id to delete." }
            }
        }),
        move |args| {
            if pages.with_untracked(|p| p.is_empty()) {
                return Err("No PDF is currently loaded in /fill.".into());
            }
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing required non-empty string 'id'.".to_string())?;
            let Some(removed) = remove_field_by_id(fields, selected, last_deleted, id) else {
                return Err(format!("Field '{id}' was not found."));
            };
            Ok(json!({
                "ok": true,
                "deleted": {
                    "id": removed.answer.id,
                    "label": removed.label,
                    "page_number": removed.answer.page_number,
                },
                "can_undo": true,
            }))
        },
    );

    let mcp_undo_delete_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_undo_delete",
        "Restore the most recently deleted PDF form field from the single-level undo slot.",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            let Some(restored) = restore_last_deleted(fields, selected, last_deleted) else {
                return Err("No deleted field available to undo.".into());
            };
            if current_page.get_untracked() != restored.answer.page_number {
                render_original.run(restored.answer.page_number);
            }
            Ok(json!({
                "ok": true,
                "restored": {
                    "id": restored.answer.id,
                    "label": restored.label,
                    "page_number": restored.answer.page_number,
                    "rect": {
                        "x": restored.answer.rect.x,
                        "y": restored.answer.rect.y,
                        "width": restored.answer.rect.width,
                        "height": restored.answer.rect.height,
                    },
                },
            }))
        },
    );

    let mcp_set_page_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_set_page",
        "Switch the active PDF page (1..=page_count) and render the original page preview.",
        json!({
            "type": "object",
            "required": ["page_number"],
            "properties": {
                "page_number": { "type": "integer", "minimum": 1, "description": "1-based page number to display." }
            }
        }),
        move |args| {
            let page_count = pages.with_untracked(|p| p.len());
            if page_count == 0 {
                return Err("No PDF is currently loaded in /fill.".into());
            }
            let page_number = args
                .get("page_number")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .ok_or_else(|| "Missing required integer 'page_number'.".to_string())?;
            if page_number < 1 || page_number > page_count {
                return Err(format!(
                    "page_number {page_number} is out of bounds (expected 1..={page_count})."
                ));
            }
            placement.set(SelectionDrag::Idle);
            drag.set(None);
            adding.set(false);
            render_original.run(page_number);
            let last_error = error.get_untracked();
            Ok(json!({
                "ok": last_error.is_none(),
                "current_page": current_page.get_untracked(),
                "page_count": page_count,
                "last_error": last_error,
            }))
        },
    );

    let mcp_inspect_page_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_inspect_page",
        "Inspect text/label spans and page dimensions (width_pt, height_pt) with top-left PDF point bboxes from the loaded PDF bytes via akshar_pdf::extract_document_from_bytes.",
        json!({
            "type": "object",
            "properties": {
                "page_number": { "type": "integer", "minimum": 1, "description": "1-based page number to inspect (defaults to current_page)." }
            }
        }),
        move |args| {
            let Some(bytes) = source.get_value() else {
                return Err("No PDF is currently loaded in /fill.".into());
            };
            let page_count = pages.with_untracked(|p| p.len());
            if page_count == 0 {
                return Err("No PDF is currently loaded in /fill.".into());
            }
            let page_number = args
                .get("page_number")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or_else(|| current_page.get_untracked());
            if page_number < 1 || page_number > page_count {
                return Err(format!(
                    "page_number {page_number} is out of bounds (expected 1..={page_count})."
                ));
            }
            let extracted = extract_document_from_bytes(&bytes, None)
                .map_err(|e| format!("Failed to inspect PDF text spans: {e}"))?;
            let Some(page) = extracted
                .pages
                .iter()
                .find(|p| p.page_number == page_number)
            else {
                return Err(format!("Page {page_number} not found in extracted PDF."));
            };
            let spans: Vec<Value> = page
                .blocks
                .iter()
                .filter_map(|block| {
                    let text = block.transcoded_text.trim();
                    if text.is_empty() {
                        return None;
                    }
                    let b = block.bbox;
                    Some(json!({
                        "text": text,
                        "x": round_pt(b.x0 * page.width_pt),
                        "y": round_pt(b.y0 * page.height_pt),
                        "width": round_pt((b.x1 - b.x0) * page.width_pt),
                        "height": round_pt((b.y1 - b.y0) * page.height_pt),
                    }))
                })
                .collect();
            Ok(json!({
                "ok": true,
                "page_number": page.page_number,
                "page_count": extracted.page_count,
                "width_pt": round_pt(page.width_pt),
                "height_pt": round_pt(page.height_pt),
                "extraction_mode": page.extraction_mode,
                "span_count": spans.len(),
                "spans": spans,
            }))
        },
    );

    let mcp_preview_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_preview",
        "Render the filled PDF preview and run the fit check synchronously. Returns { ok, status, last_error }.",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            if pages.with_untracked(|p| p.is_empty()) {
                return Ok(json!({
                    "ok": false,
                    "status": "no_pdf_loaded",
                    "last_error": "No PDF is currently loaded in /fill.",
                }));
            }
            if busy.get_untracked() {
                return Ok(json!({
                    "ok": false,
                    "status": "busy",
                    "last_error": "PDF fill editor is currently busy.",
                }));
            }
            export.run("preview");
            let last_error = error.get_untracked();
            Ok(json!({
                "ok": last_error.is_none(),
                "status": if last_error.is_none() { "preview_rendered" } else { "error" },
                "last_error": last_error,
            }))
        },
    );

    let mcp_download_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_download",
        "Export and trigger download of the filled PDF locally (zero server upload). Returns { ok, status, last_error }.",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            if pages.with_untracked(|p| p.is_empty()) {
                return Ok(json!({
                    "ok": false,
                    "status": "no_pdf_loaded",
                    "last_error": "No PDF is currently loaded in /fill.",
                }));
            }
            if busy.get_untracked() {
                return Ok(json!({
                    "ok": false,
                    "status": "busy",
                    "last_error": "PDF fill editor is currently busy.",
                }));
            }
            export.run("download");
            let last_error = error.get_untracked();
            Ok(json!({
                "ok": last_error.is_none(),
                "status": if last_error.is_none() { "download_triggered" } else { "error" },
                "last_error": last_error,
            }))
        },
    );

    let mcp_export_schema_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_export_schema",
        "Export the answer-free, SHA-256-bound FormSchema JSON (labels, rects, field types, max_length, required) for sharing or reuse.",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            let Some(sha) = form_id.get_untracked() else {
                return Err("No PDF is currently loaded in /fill.".into());
            };
            let schema = fields.with_untracked(|all| {
                editor_fields_to_schema(
                    sha,
                    filename.get_untracked(),
                    pages.with_untracked(|p| p.len()),
                    all,
                )
            });
            serde_json::to_value(&schema).map_err(|e| e.to_string())
        },
    );

    let mcp_import_schema_owner = webmcp::register_sync_tool_owned(
        "akshar_fill_import_schema",
        "Replace all fields in the loaded PDF with a FormSchema JSON definition (discards existing typed answers). Rejects SHA-256 mismatches unless force=true.",
        json!({
            "type": "object",
            "required": ["schema"],
            "properties": {
                "schema": { "type": "object" },
                "force": { "type": "boolean" }
            }
        }),
        move |args| {
            let Some(sha) = form_id.get_untracked() else {
                return Err("No PDF is currently loaded in /fill.".into());
            };
            let schema_val = args
                .get("schema")
                .ok_or_else(|| "Missing required object 'schema'.".to_string())?;
            let schema: FormSchema = serde_json::from_value(schema_val.clone())
                .map_err(|e| format!("Invalid FormSchema JSON: {e}"))?;
            if schema.schema_version != FORM_SCHEMA_VERSION {
                return Err(format!(
                    "Unsupported schema_version {} (expected {FORM_SCHEMA_VERSION}).",
                    schema.schema_version
                ));
            }
            let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            if !force && !schema.matches_pdf_sha256(&sha) {
                return Err("Schema pdf_sha256 does not match the loaded PDF.".into());
            }
            let replaced = fields.with_untracked(|all| all.len());
            let page_snapshot = pages.get_untracked();
            let applied = schema_to_editor_fields(schema, &page_snapshot);
            let count = applied.len();
            next_id.set_value(next_manual_id_after(&applied));
            clear_last_deleted(last_deleted);
            fields.set(applied);
            Ok(json!({
                "ok": true,
                "applied_fields": count,
                "replaced_fields": replaced,
                "pdf_sha256": sha,
            }))
        },
    );

    on_cleanup(move || {
        webmcp::unregister_tool_owned("akshar_fill_list_fields", mcp_list_owner);
        webmcp::unregister_tool_owned("akshar_fill_set_fields", mcp_set_owner);
        webmcp::unregister_tool_owned("akshar_fill_add_field", mcp_add_owner);
        webmcp::unregister_tool_owned("akshar_fill_delete_field", mcp_delete_owner);
        webmcp::unregister_tool_owned("akshar_fill_undo_delete", mcp_undo_delete_owner);
        webmcp::unregister_tool_owned("akshar_fill_set_page", mcp_set_page_owner);
        webmcp::unregister_tool_owned("akshar_fill_inspect_page", mcp_inspect_page_owner);
        webmcp::unregister_tool_owned("akshar_fill_preview", mcp_preview_owner);
        webmcp::unregister_tool_owned("akshar_fill_download", mcp_download_owner);
        webmcp::unregister_tool_owned("akshar_fill_export_schema", mcp_export_schema_owner);
        webmcp::unregister_tool_owned("akshar_fill_import_schema", mcp_import_schema_owner);
        drag_move.remove();
        drag_up.remove();
        drag_cancel.remove();
        clear_last_deleted(last_deleted);
        let url = preview_url.get_untracked();
        if !url.is_empty() {
            let _ = web_sys::Url::revoke_object_url(&url);
        }
        for url in exported_urls.get_value() {
            let _ = web_sys::Url::revoke_object_url(&url);
        }
    });

    view! {
        <div class="container pdf-fill" data-testid="pdf-fill-editor">
            <header class="pdf-fill-heading">
                <div><h1>"Fill a PDF"</h1><p>"Drop a form, add your answers, then download or print."</p></div>
                <div class="pdf-fill-privacy-controls">
                    <span class="pdf-fill-private" data-testid="pdf-fill-save-status">
                        {move || match save_status.get() {
                            SaveStatus::Off => "Files stay in this browser tab".to_string(),
                            SaveStatus::Saving => "Saving locally…".to_string(),
                            SaveStatus::Saved => "Saved locally in this browser".to_string(),
                            SaveStatus::Failed(ref msg) => format!("Save failed: {msg}"),
                        }}
                    </span>
                    <label class="pdf-fill-save-toggle">
                        <input
                            type="checkbox"
                            data-testid="pdf-fill-save-toggle"
                            prop:checked=move || save_enabled.get()
                            on:change=move |ev| {
                                let checked = ev
                                    .target()
                                    .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
                                    .is_some_and(|input| input.checked());
                                save_enabled.set(checked);
                                if !checked {
                                    let seq = save_sequence.get_value() + 1;
                                    save_sequence.set_value(seq);
                                    // Prefer pending_saved_id when switching drafts so we never delete the wrong form.
                                    let target_id = pending_saved_id
                                        .get_value()
                                        .or_else(|| draft_id.get_untracked());
                                    pdf_persisted_for_draft.set_value(None);
                                    if let Some(id) = target_id {
                                        let op_gen = saved_forms::begin_draft_delete(&id);
                                        save_status.set(SaveStatus::Saving);
                                        spawn_local(async move {
                                            // Delete IndexedDB bytes first so sensitive PDFs are never orphaned.
                                            if let Err(err) = saved_forms::delete_pdf_bytes(&id).await {
                                                if saved_forms::can_commit_draft_delete(&id, op_gen)
                                                    && save_sequence.try_get_value() == Some(seq)
                                                {
                                                    let _ = save_status.try_set(SaveStatus::Failed(err.clone()));
                                                    let _ = error.try_set(Some(format!(
                                                        "Could not remove saved PDF: {err}"
                                                    )));
                                                }
                                                return;
                                            }
                                            // Check lifetime-independent coordinator (NOT disposed signals)
                                            // so unmounting /fill mid-delete still removes localStorage answers.
                                            if !saved_forms::can_commit_draft_delete(&id, op_gen) {
                                                return;
                                            }
                                            match saved_forms::delete_form_record(&id) {
                                                Ok(()) => {
                                                    if save_sequence.try_get_value() == Some(seq) {
                                                        let _ = save_status.try_set(SaveStatus::Off);
                                                        let _ = notice.try_set(Some(
                                                            "Removed saved form from Library.".into(),
                                                        ));
                                                    }
                                                }
                                                Err(err) => {
                                                    if save_sequence.try_get_value() == Some(seq) {
                                                        let _ = save_status.try_set(SaveStatus::Failed(err.clone()));
                                                        let _ = error.try_set(Some(format!(
                                                            "Could not remove saved form metadata: {err}"
                                                        )));
                                                    } else {
                                                        web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(&format!(
                                                            "Failed removing saved form metadata after unmount: {err}"
                                                        )));
                                                    }
                                                }
                                            }
                                        });
                                    } else {
                                        save_status.set(SaveStatus::Off);
                                    }
                                }
                            }
                        />
                        <span>"Save state to Library"</span>
                    </label>
                </div>
            </header>
            <section class="pdf-fill-drop" class:dragging=move || dragging_file.get()
                on:dragover=move |ev| { ev.prevent_default(); dragging_file.set(true); }
                on:dragleave=move |_| dragging_file.set(false)
                on:drop=move |ev| {
                    ev.prevent_default(); dragging_file.set(false);
                    if let Some(file) = ev.data_transfer().and_then(|d| d.files()).and_then(|f| f.get(0)) { load_file.run(file); }
                }>
                <label for="pdf-fill-file">{move || if filename.get().is_empty() { "Choose or drop a PDF" } else { "Replace PDF" }}</label>
                <input id="pdf-fill-file" data-testid="pdf-fill-file" type="file" accept="application/pdf,.pdf" disabled=move || busy.get()
                    on:change=move |ev| {
                        if let Some(input) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) {
                            if let Some(file) = input.files().and_then(|f| f.get(0)) { load_file.run(file); }
                            input.set_value("");
                        }
                    } />
                <span>{move || if busy.get() { "Opening PDF…".to_string() } else { filename.get() }}</span>
            </section>
            <Show when=move || scanned_zkp.get().is_some()>
                {move || scanned_zkp.get().map(|zkp| {
                    let is_in_lieu = zkp.mode == QrStampMode::InLieuOfFingerprint;
                    let is_schema = zkp.mode == QrStampMode::SchemaAttestation;
                    let prefix = zkp.doc_sha_prefix.clone();
                    let schema_part = zkp
                        .schema_sha_prefix
                        .as_deref()
                        .map(|s| format!("&s={s}"))
                        .unwrap_or_default();
                    let answers_part = zkp
                        .answers_sha_prefix
                        .as_deref()
                        .map(|a| format!("&a={a}"))
                        .unwrap_or_default();
                    let verifier_href = format!(
                        "{}/verify.html#zkp=v1&m={}&i={}&d={}&n={}{schema_part}{answers_part}",
                        api::app_base_path(),
                        zkp.mode.as_str(),
                        zkp.issuer,
                        zkp.doc_sha_prefix,
                        zkp.short_nullifier
                    );
                    let match_text = move || {
                        if prefix.len() < 16 {
                            "Invalid or missing PDF hash prefix (minimum 16 hex chars required).".to_string()
                        } else if let Some(loaded) = form_id.get() {
                            if loaded.to_ascii_lowercase().starts_with(&prefix) {
                                format!("✓ File SHA-256 prefix matches ({prefix}… · file match only — issuer NOT verified)")
                            } else {
                                format!("⚠ Loaded PDF does NOT match stamp hash ({prefix}…)")
                            }
                        } else {
                            format!("Stamp bound to PDF SHA-256: {prefix}… — drop that PDF below to verify.")
                        }
                    };
                    let expected_schema = zkp.schema_sha_prefix.clone();
                    let schema_match_text = Memo::new(move |_| {
                        let expected = expected_schema.as_deref()?;
                        let Some(loaded_sha) = form_id.get() else {
                            return Some(format!("Schema SHA-256: {expected}… — open the PDF to compare current fields."));
                        };
                        let cur_schema = form_schema::FormSchema {
                            schema_version: form_schema::FORM_SCHEMA_VERSION,
                            pdf_sha256: loaded_sha,
                            title: String::new(),
                            page_count: pages.with(|p| p.len()),
                            fields: fields.with(|all| {
                                all.iter()
                                    .map(|f| form_schema::FormSchemaField {
                                        id: f.answer.id.clone(),
                                        page_number: f.answer.page_number,
                                        label: f.label.clone(),
                                        rect: f.answer.rect,
                                        field_type: f.field_type,
                                        max_length: f.max_length,
                                        required: f.required,
                                        font_size_pt: f.answer.font_size_pt,
                                        color: f.answer.color.clone(),
                                        align: f.answer.align,
                                    })
                                    .collect()
                            }),
                        };
                        let actual = cur_schema.canonical_sha256_hex();
                        if actual.starts_with(expected) {
                            Some(format!("✓ Form schema + field items match ({expected}…)"))
                        } else {
                            Some(format!(
                                "⚠ Schema mismatch: current fields hash to {}… (expected {expected}…)",
                                &actual[..expected.len().min(actual.len())]
                            ))
                        }
                    });
                    let answers_banner_text = zkp
                        .answers_sha_prefix
                        .as_deref()
                        .map(|a| {
                            format!(
                                "Answers commitment prefix: {a}… (requires salted sidecar/OCR verifier — not checked here)"
                            )
                        });
                    view! {
                        <div
                            class=if is_in_lieu { "pdf-fill-warning" } else { "pdf-fill-notice" }
                            role="status"
                            data-testid="pdf-fill-zkp-banner"
                        >
                            <strong>
                                {if is_in_lieu {
                                    "Scanned QR Stamp · DEMO in lieu of wet print (NOT AUDITED)"
                                } else if is_schema {
                                    "Scanned QR Stamp · Form schema + field items attestation"
                                } else {
                                    "Scanned QR Stamp · 2FA secondary factor (+ wet print required)"
                                }}
                            </strong>
                            <div>
                                {format!(
                                    "Self-asserted label (UNVERIFIED): {} · Ref: {}",
                                    zkp.issuer, zkp.short_nullifier
                                )}
                            </div>
                            <div>{match_text}</div>
                            <Show when=move || schema_match_text.get().is_some()>
                                <div>{move || schema_match_text.get().unwrap_or_default()}</div>
                            </Show>
                            {answers_banner_text.map(|txt| view! { <div>{txt}</div> })}
                            <div>
                                <a rel="external" href=verifier_href>
                                    "Open lightweight verifier →"
                                </a>
                            </div>
                        </div>
                    }
                })}
            </Show>
            <Show when=move || error.get().is_some()>
                <p class="pdf-fill-error" role="alert" data-testid="pdf-fill-error">{move || error.get().unwrap_or_default()}</p>
            </Show>
            <Show when=move || notice.get().is_some()><p class="pdf-fill-notice" role="status">{move || notice.get().unwrap_or_default()}</p></Show>
            <Show when=move || last_deleted.get().is_some() && !previewing.get()>
                <p class="pdf-fill-notice" role="status" data-testid="pdf-fill-undo-bar">
                    <span>
                        {move || {
                            last_deleted
                                .get()
                                .map(|entry| format!("Deleted \"{}\". ", entry.field.label))
                                .unwrap_or_default()
                        }}
                    </span>
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="pdf-fill-undo-delete"
                        on:click=move |_| {
                            if let Some(restored) =
                                restore_last_deleted(fields, selected, last_deleted)
                            {
                                if current_page.get_untracked() != restored.answer.page_number {
                                    render_original.run(restored.answer.page_number);
                                }
                                notice.set(Some(format!("Restored \"{}\".", restored.label)));
                            }
                        }
                    >
                        "Undo delete"
                    </button>
                </p>
            </Show>
            <For each=move || warnings.get() key=|warning| warning.clone() children=|warning| view! { <p class="pdf-fill-warning">{warning}</p> } />
            <Show when=move || !pages.get().is_empty()>
                <div
                    class="pdf-fill-toolbar"
                    class:collapsed=move || !toolbar_open.get()
                    role="toolbar"
                    aria-label="PDF Fill & Sign tools"
                >
                    <button
                        type="button"
                        class="btn btn-sm pdf-fill-toolbar-toggle"
                        data-testid="pdf-fill-toolbar-toggle"
                        aria-expanded=move || if toolbar_open.get() { "true" } else { "false" }
                        title="Show or hide drawing and sizing tools"
                        on:click=move |_| toolbar_open.update(|v| *v = !*v)
                    >
                        {move || if toolbar_open.get() { "Tools ▾" } else { "Tools ▸" }}
                    </button>
                    <div class="pdf-fill-tool-strip" role="group" aria-label="Insert tools">
                        <button
                            class="pdf-fill-tool-btn"
                            class:active=move || adding.get()
                            disabled=move || busy.get() || previewing.get()
                            title="Add text box"
                            data-testid="pdf-fill-add"
                            on:click=move |_| {
                                placement.set(SelectionDrag::Idle);
                                adding.set(!adding.get_untracked());
                                if adding.get_untracked() && let Some(page) = page_ref.get() {
                                    let _ = page.focus();
                                }
                            }
                        >
                            {move || if adding.get() { "✕ Cancel" } else { "T Text" }}
                        </button>
                        <button
                            class="pdf-fill-tool-btn"
                            disabled=move || busy.get() || previewing.get()
                            title="Add checkbox mark (✓ / ×)"
                            data-testid="pdf-fill-add-checkbox"
                            on:click=move |_| {
                                let page = pages.with_untracked(|all| {
                                    all.iter()
                                        .find(|p| p.page_number == current_page.get_untracked())
                                        .cloned()
                                });
                                if let Some(page) = page {
                                    let number = next_id.get_value();
                                    next_id.set_value(number + 1);
                                    let id = format!("manual-{number}");
                                    let rect = clamp_rect(
                                        FillRect {
                                            x: (page.width_pt * 0.5 - 7.0).max(0.0),
                                            y: (page.height_pt * 0.5 - 7.0).max(0.0),
                                            width: 14.0,
                                            height: 14.0,
                                        },
                                        &page,
                                    );
                                    fields.update(|all| {
                                        all.push(EditorField {
                                            answer: FillField {
                                                id: id.clone(),
                                                page_number: page.page_number,
                                                rect,
                                                text: "✓".into(),
                                                font_size_pt: 12.0,
                                                color: "#0033CC".into(),
                                                align: FillTextAlign::Center,
                                                comb_cells: None,
                                            },
                                            label: format!("Checkbox {number}"),
                                            suggested: false,
                                            field_type: FormFieldType::Checkbox,
                                            max_length: None,
                                            required: false,
                                            image_data: None,
                                            image_preview_url: None,
                                        });
                                    });
                                    selected.set(Some(id));
                                }
                            }
                        >
                            "✓ Check"
                        </button>
                        <button
                            class="pdf-fill-tool-btn"
                            disabled=move || busy.get() || previewing.get()
                            title="Add signature box (draw, upload, or QR stamp)"
                            data-testid="pdf-fill-add-signature"
                            on:click=move |_| {
                                let page = pages.with_untracked(|all| {
                                    all.iter()
                                        .find(|p| p.page_number == current_page.get_untracked())
                                        .cloned()
                                });
                                if let Some(page) = page {
                                    let number = next_id.get_value();
                                    next_id.set_value(number + 1);
                                    let id = format!("manual-{number}");
                                    let rect = clamp_rect(
                                        FillRect {
                                            x: (page.width_pt * 0.5 - 80.0).max(0.0),
                                            y: (page.height_pt * 0.5 - 24.0).max(0.0),
                                            width: 160.0_f32.min(page.width_pt),
                                            height: 48.0_f32.min(page.height_pt),
                                        },
                                        &page,
                                    );
                                    fields.update(|all| {
                                        all.push(EditorField {
                                            answer: FillField {
                                                id: id.clone(),
                                                page_number: page.page_number,
                                                rect,
                                                text: String::new(),
                                                font_size_pt: 10.0,
                                                color: "#0033CC".into(),
                                                align: FillTextAlign::Left,
                                                comb_cells: None,
                                            },
                                            label: format!("Signature {number}"),
                                            suggested: false,
                                            field_type: FormFieldType::Signature,
                                            max_length: None,
                                            required: false,
                                            image_data: None,
                                            image_preview_url: None,
                                        });
                                    });
                                    selected.set(Some(id));
                                }
                            }
                        >
                            "✎ Sign"
                        </button>
                        <button
                            class="pdf-fill-tool-btn"
                            disabled=move || busy.get() || previewing.get()
                            title="Add thumbprint scan or branded QR stamp (demo)"
                            data-testid="pdf-fill-add-thumbprint"
                            on:click=move |_| {
                                let page = pages.with_untracked(|all| {
                                    all.iter()
                                        .find(|p| p.page_number == current_page.get_untracked())
                                        .cloned()
                                });
                                if let Some(page) = page {
                                    let number = next_id.get_value();
                                    next_id.set_value(number + 1);
                                    let id = format!("manual-{number}");
                                    let rect = clamp_rect(
                                        FillRect {
                                            x: (page.width_pt * 0.5 - 36.0).max(0.0),
                                            y: (page.height_pt * 0.5 - 36.0).max(0.0),
                                            width: 72.0_f32.min(page.width_pt),
                                            height: 72.0_f32.min(page.height_pt),
                                        },
                                        &page,
                                    );
                                    fields.update(|all| {
                                        all.push(EditorField {
                                            answer: FillField {
                                                id: id.clone(),
                                                page_number: page.page_number,
                                                rect,
                                                text: String::new(),
                                                font_size_pt: 10.0,
                                                color: "#0033CC".into(),
                                                align: FillTextAlign::Center,
                                                comb_cells: None,
                                            },
                                            label: format!("Thumbprint / QR {number}"),
                                            suggested: false,
                                            field_type: FormFieldType::Thumbprint,
                                            max_length: None,
                                            required: false,
                                            image_data: None,
                                            image_preview_url: None,
                                        });
                                    });
                                    selected.set(Some(id));
                                }
                            }
                        >
                            "▦ Thumb/QR"
                        </button>
                    </div>

                    <div class="pdf-fill-format-strip">
                        <div class="pdf-fill-default-size" role="group" aria-label="Default text size">
                            <button
                                type="button"
                                class="btn btn-sm"
                                aria-label="Decrease default text size"
                                disabled=move || busy.get() || previewing.get()
                                on:click=move |_| {
                                    let next = (default_font_size.get_untracked() - 0.5).clamp(4.0, 144.0);
                                    default_font_size.set(next);
                                }
                            >
                                "A−"
                            </button>
                            <input
                                id="pdf-fill-default-font-size"
                                data-testid="pdf-fill-default-font-size"
                                aria-label="Default text size in points"
                                class="input"
                                type="number"
                                min="4"
                                max="144"
                                step="0.5"
                                prop:value=move || format!("{:.1}", default_font_size.get())
                                on:change=move |ev| {
                                    if let Ok(v) = api::event_target_value(&ev).trim().parse::<f32>()
                                        && v.is_finite()
                                    {
                                        default_font_size.set(v.clamp(4.0, 144.0));
                                    }
                                }
                            />
                            <button
                                type="button"
                                class="btn btn-sm"
                                aria-label="Increase default text size"
                                disabled=move || busy.get() || previewing.get()
                                on:click=move |_| {
                                    let next = (default_font_size.get_untracked() + 0.5).clamp(4.0, 144.0);
                                    default_font_size.set(next);
                                }
                            >
                                "A+"
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="pdf-fill-apply-font-size"
                                disabled=move || busy.get() || previewing.get() || fields.with(|f| f.is_empty())
                                on:click=move |_| {
                                    let sz = default_font_size.get_untracked().clamp(4.0, 144.0);
                                    fields.update(|all| {
                                        for f in all.iter_mut() {
                                            f.answer.font_size_pt = sz;
                                        }
                                    });
                                }
                            >
                                "Apply all"
                            </button>
                        </div>
                        <div class="pdf-fill-pagination" aria-label="PDF page navigation">
                            <button class="btn btn-sm" aria-label="Previous page" disabled=move || busy.get() || current_page.get() <= 1
                                on:click=move |_| change_page.run(current_page.get_untracked() - 1)>"←"</button>
                            <span>{move || format!("{}/{}", current_page.get(), pages.with(|p| p.len()))}</span>
                            <button class="btn btn-sm" aria-label="Next page" disabled=move || { busy.get() || current_page.get() >= pages.with(|p| p.len()) }
                                on:click=move |_| change_page.run(current_page.get_untracked() + 1)>"→"</button>
                        </div>
                    </div>

                    <div class="pdf-fill-action-strip" role="group" aria-label="Preview and export">
                        <button class="btn btn-sm" disabled=move || busy.get() on:click=move |_| {
                            if previewing.get_untracked() { render_original.run(current_page.get_untracked()); } else { export.run("preview"); }
                        } data-testid="pdf-fill-preview">{move || if previewing.get() { "Edit" } else { "Preview" }}</button>
                        <button class="btn btn-sm" disabled=move || busy.get() on:click=move |_| export.run("print") data-testid="pdf-fill-print" title="Open the filled PDF in a new tab for printing">"Print"</button>
                        <button class="btn btn-sm btn-primary" disabled=move || busy.get() on:click=move |_| export.run("download") data-testid="pdf-fill-download">"Download"</button>
                    </div>
                </div>
                <Show when=move || adding.get()><p role="status">"Drag a box on the page, click to place one, or focus the page and press Enter."</p></Show>
                <div class="pdf-fill-layout">
                    <div class="pdf-fill-canvas-scroll">
                        <div class="pdf-fill-page" class:placing=move || adding.get() node_ref=page_ref tabindex="0" role="group" aria-label="PDF page. Choose Add text to place a field." data-testid="pdf-fill-page"
                            style=move || pages.with(|all| all.iter().find(|p| p.page_number == current_page.get()).map(|p| format!("aspect-ratio:{} / {};touch-action:{};", p.width_pt,p.height_pt,if adding.get() { "none" } else { "auto" })).unwrap_or_default())
                            on:pointerdown=begin_placement on:pointermove=move_placement on:pointerup=finish_placement
                            on:pointercancel=cancel_placement on:lostpointercapture=cancel_placement
                            on:keydown=move |ev| {
                                if adding.get_untracked() && matches!(ev.key().as_str(), "Enter" | " ") { ev.prevent_default(); add_at.run((72.0,72.0)); }
                            }>
                            <img node_ref=image_ref src=move || preview_url.get() alt=move || format!("PDF page {}", current_page.get()) draggable="false" />
                            <Show when=move || placement.get().active_rect().is_some()>
                                <div aria-hidden="true" data-testid="pdf-fill-placement"
                                    style=move || placement.get().active_rect().map(|r| format!("position:absolute;z-index:3;pointer-events:none;border:2px solid #2457bf;background:#edf4ff66;left:{}%;top:{}%;width:{}%;height:{}%;",r.x0*100.0,r.y0*100.0,r.width()*100.0,r.height()*100.0)).unwrap_or_default() />
                            </Show>
                            <Show when=move || !previewing.get()>
                                <For each=move || fields.with(|all| all.iter().filter(|f| f.answer.page_number == current_page.get()).map(|f| (document_revision.get(), f.answer.id.clone())).collect::<Vec<_>>())
                                    key=|key| key.clone() children=move |(_, id)| view! { <FieldOverlay id=id fields=fields pages=pages selected=selected last_deleted=last_deleted placing=adding begin_drag=begin_drag /> } />
                            </Show>
                        </div>
                    </div>
                    <aside class="pdf-fill-sidebar" aria-label="Form fields">
                        <h2>"Fields"</h2>
                        <p>"Suggested positions are a starting point. Move or resize a box to match the form."</p>
                        <div class="pdf-fill-field-list">
                            <For each=move || fields.with(|all| all.iter().map(|f| (document_revision.get(), f.answer.id.clone())).collect::<Vec<_>>())
                                key=|key| key.clone() children=move |(_, id)| view! {
                                    <FieldChoice id=id fields=fields selected=selected last_deleted=last_deleted current_page=current_page previewing=previewing render_original=render_original />
                                } />
                        </div>
                        <Show when=move || fields.with(|f| f.is_empty())><p>"No fields found. Use Add text to place one anywhere on the page."</p></Show>
                        <FieldInspector fields=fields pages=pages selected=selected last_deleted=last_deleted previewing=previewing form_id=form_id exported_urls=exported_urls />
                        <p class="pdf-fill-help">"Empty fields stay blank. Use line breaks for multiple lines. Preview checks the fit and shows the PDF that will be downloaded or printed."</p>
                    </aside>
                </div>
            </Show>
            <Show when=move || !pages.get().is_empty()>
                <div class="row" style="gap: 0.5rem; flex-wrap: wrap; margin: 0.6rem 0;" data-testid="pdf-fill-schema-bar">
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="pdf-fill-copy-schema-link"
                        on:click=move |_| {
                            let Some(sha) = form_id.get_untracked() else { return; };
                            let schema = fields.with_untracked(|all| {
                                editor_fields_to_schema(sha, filename.get_untracked(), pages.with_untracked(|p| p.len()), all)
                            });
                            match encode_schema_hash_fragment(&schema) {
                                Ok(frag) => {
                                    if let Some(window) = web_sys::window() {
                                        let base = window.location().href().unwrap_or_default();
                                        // Strip both query params (?saved=, ?save=) and hash so recipients start clean.
                                        let base = base.split('#').next().unwrap_or(&base);
                                        let base = base.split('?').next().unwrap_or(base);
                                        let link = format!("{base}#{frag}");
                                        let promise = window.navigator().clipboard().write_text(&link);
                                        notice.set(Some("Copied shareable form schema link (no answers included).".into()));
                                        spawn_local(async move { let _ = JsFuture::from(promise).await; });
                                    }
                                }
                                Err(msg) => error.set(Some(msg)),
                            }
                        }
                    >
                        "Copy schema link"
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="pdf-fill-export-schema"
                        on:click=move |_| {
                            let Some(sha) = form_id.get_untracked() else { return; };
                            let schema = fields.with_untracked(|all| {
                                editor_fields_to_schema(sha, filename.get_untracked(), pages.with_untracked(|p| p.len()), all)
                            });
                            if let Ok(json_bytes) = serde_json::to_vec_pretty(&schema)
                                && let Ok(url) = blob_url(&json_bytes, "application/json")
                            {
                                let _ = download_pdf(&url, "form-map.json");
                                notice.set(Some("Downloaded form-map.json (SHA-256 bound, no answers).".into()));
                            }
                        }
                    >
                        "Export form-map.json"
                    </button>
                    <label class="btn btn-sm" style="cursor: pointer;" data-testid="pdf-fill-import-schema-label">
                        "Import form-map.json"
                        <input
                            type="file"
                            accept="application/json,.json"
                            style="display: none;"
                            data-testid="pdf-fill-import-schema"
                            on:change=move |ev| {
                                let Some(file) = ev
                                    .target()
                                    .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
                                    .and_then(|i| i.files())
                                    .and_then(|f| f.get(0))
                                else {
                                    return;
                                };
                                spawn_local(async move {
                                    let Ok(buf) = JsFuture::from(file.array_buffer()).await else {
                                        error.set(Some("Could not read schema JSON file.".into()));
                                        return;
                                    };
                                    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                                    let schema: FormSchema = match serde_json::from_slice(&bytes) {
                                        Ok(s) => s,
                                        Err(e) => {
                                            error.set(Some(format!("Invalid form-map.json: {e}")));
                                            return;
                                        }
                                    };
                                    if schema.schema_version != FORM_SCHEMA_VERSION {
                                        error.set(Some(format!(
                                            "Unsupported schema_version {} (expected {FORM_SCHEMA_VERSION}).",
                                            schema.schema_version
                                        )));
                                        return;
                                    }
                                    let Some(sha) = form_id.get_untracked() else { return; };
                                    if !schema.matches_pdf_sha256(&sha) {
                                        error.set(Some("Schema SHA-256 does not match this PDF. Import blocked to avoid misaligned fields.".into()));
                                        return;
                                    }
                                    let applied = schema_to_editor_fields(schema, &pages.get_untracked());
                                    next_id.set_value(next_manual_id_after(&applied));
                                    clear_last_deleted(last_deleted);
                                    fields.set(applied);
                                    error.set(None);
                                    notice.set(Some("Imported form-map.json (SHA-256 verified).".into()));
                                });
                            }
                        />
                    </label>
                </div>
            </Show>
            <SdkEmbedPanel />
        </div>
    }
}

#[component]
fn SdkEmbedPanel() -> impl IntoView {
    let copied = RwSignal::new(false);
    let copy_sdk = move |_| {
        if let Some(window) = web_sys::window() {
            let clipboard = window.navigator().clipboard();
            let promise = clipboard.write_text(SDK_EMBED_SNIPPET);
            copied.set(true);
            let _ = set_timeout_with_handle(
                move || {
                    copied.set(false);
                },
                std::time::Duration::from_secs(2),
            );
            spawn_local(async move {
                let _ = JsFuture::from(promise).await;
            });
        }
    };
    view! {
        <details class="pdf-fill-sdk" data-testid="pdf-fill-sdk">
            <summary>"Embed this form engine in your own site (JS/TS SDK)"</summary>
            <p class="pdf-fill-sdk-note">
                "Use "
                <code>"@akshar/sdk/direct"</code>
                " to detect fields and fill Nepali/Bangla PDFs directly in the browser with WebAssembly — no backend or file uploads."
            </p>
            <div class="pdf-fill-sdk-actions">
                <button
                    type="button"
                    class="btn btn-sm"
                    data-testid="pdf-fill-copy-sdk"
                    on:click=copy_sdk
                >
                    {move || if copied.get() { "Copied!" } else { "Copy SDK code" }}
                </button>
            </div>
            <pre class="pdf-fill-sdk-code"><code>{SDK_EMBED_SNIPPET}</code></pre>
        </details>
    }
}

#[component]
fn FieldChoice(
    id: String,
    fields: RwSignal<Vec<EditorField>>,
    selected: RwSignal<Option<String>>,
    last_deleted: RwSignal<Option<DeletedFieldEntry>>,
    current_page: RwSignal<usize>,
    previewing: RwSignal<bool>,
    render_original: Callback<usize>,
) -> impl IntoView {
    let id = StoredValue::new(id);
    let field =
        move || fields.with(|all| all.iter().find(|f| f.answer.id == id.get_value()).cloned());
    view! {
        <div class="pdf-fill-field-row">
            <button class="pdf-fill-field-choice" data-testid="pdf-fill-field-choice"
                class:active=move || selected.get() == Some(id.get_value())
                disabled=move || previewing.get()
                on:click=move |_| {
                    if let Some(field) = field() {
                        if current_page.get_untracked() != field.answer.page_number {
                            render_original.run(field.answer.page_number);
                        }
                        selected.set(Some(id.get_value()));
                    }
                }>
                <span>{move || field().map(|f| f.label).unwrap_or_default()}</span>
                <small>{move || field().map(|f| format!("Page {}{}", f.answer.page_number, if f.suggested { " · suggested" } else { "" })).unwrap_or_default()}</small>
            </button>
            <button
                type="button"
                class="pdf-fill-list-delete"
                data-testid="pdf-fill-list-delete"
                disabled=move || previewing.get()
                aria-label="Delete field"
                title="Delete field"
                on:click=move |_| {
                    remove_field_by_id(fields, selected, last_deleted, &id.get_value());
                }
            >
                "×"
            </button>
        </div>
    }
}

#[component]
fn FieldOverlay(
    id: String,
    fields: RwSignal<Vec<EditorField>>,
    pages: RwSignal<Vec<PdfFormPage>>,
    selected: RwSignal<Option<String>>,
    last_deleted: RwSignal<Option<DeletedFieldEntry>>,
    placing: RwSignal<bool>,
    begin_drag: Callback<(String, web_sys::PointerEvent, bool)>,
) -> impl IntoView {
    let id = StoredValue::new(id);
    let input_ref = NodeRef::<leptos::html::Textarea>::new();
    Effect::new(move |_| {
        if selected.get() == Some(id.get_value())
            && let Some(input) = input_ref.get()
        {
            let _ = input.focus();
        }
    });
    let field =
        move || fields.with(|all| all.iter().find(|f| f.answer.id == id.get_value()).cloned());
    view! {
        <div class="pdf-fill-field" class:selected=move || selected.get() == Some(id.get_value())
            style=move || field().and_then(|f| pages.with(|p| p.iter().find(|p| p.page_number == f.answer.page_number).cloned()).map(|p| {
                let r=f.answer.rect;
                format!("left:{}%;top:{}%;width:{}%;height:{}%;--answer-color:{};--answer-align:{};--answer-size:{}cqw;pointer-events:{};",
                    r.x/p.width_pt*100.0,r.y/p.height_pt*100.0,r.width/p.width_pt*100.0,r.height/p.height_pt*100.0,f.answer.color,f.answer.align.as_str(),f.answer.font_size_pt/p.width_pt*100.0,if placing.get() { "none" } else { "auto" })
            })).unwrap_or_default()>
            <Show
                when=move || field().is_some_and(|f| f.field_type.is_manual_only())
                fallback=move || view! {
                    <textarea data-testid="pdf-fill-answer" node_ref=input_ref spellcheck="false" wrap="off"
                        aria-label=move || field().map(|f| f.label).unwrap_or_else(|| "Answer".into())
                        placeholder=move || field().map(|f| f.label).unwrap_or_default()
                        prop:value=move || field().map(|f| f.answer.text).unwrap_or_default()
                        on:focus=move |_| selected.set(Some(id.get_value()))
                        on:click=move |ev| ev.stop_propagation()
                        on:keydown=move |ev| ev.stop_propagation()
                        on:input=move |ev| {
                            let value=api::event_target_value(&ev);
                            fields.update(|all| { if let Some(f)=all.iter_mut().find(|f| f.answer.id==id.get_value()) { f.answer.text=value; } });
                        } />
                }
            >
                <div
                    class="pdf-fill-field-placeholder"
                    data-testid="pdf-fill-image-overlay"
                    on:click=move |ev| {
                        ev.stop_propagation();
                        selected.set(Some(id.get_value()));
                    }
                >
                    <Show
                        when=move || field().and_then(|f| f.image_preview_url).is_some()
                        fallback=move || view! {
                            <span>{move || match field().map(|f| f.field_type) {
                                Some(FormFieldType::Thumbprint) => "Thumbprint (demo)",
                                Some(FormFieldType::Signature) => "Signature (demo)",
                                _ => "Photo",
                            }}</span>
                        }
                    >
                        <img
                            class="pdf-fill-field-img"
                            src=move || field().and_then(|f| f.image_preview_url).unwrap_or_default()
                            alt=move || field().map(|f| f.label).unwrap_or_else(|| "Uploaded image".into())
                        />
                    </Show>
                </div>
            </Show>
            <Show when=move || selected.get()==Some(id.get_value())>
                <button class="pdf-fill-move" aria-label="Move field; position can also be changed in field settings" title="Drag to move" tabindex="-1"
                    on:pointerdown=move |ev| begin_drag.run((id.get_value(),ev,false)) on:click=move |ev| ev.stop_propagation()>"⠿"</button>
                <button type="button" class="pdf-fill-delete" data-testid="pdf-fill-quick-delete" aria-label="Delete field" title="Delete field (Del)" tabindex="-1"
                    on:pointerdown=move |ev| ev.stop_propagation()
                    on:click=move |ev| {
                        ev.stop_propagation();
                        remove_field_by_id(fields, selected, last_deleted, &id.get_value());
                    }>"×"</button>
                <button class="pdf-fill-resize" aria-label="Resize field; size can also be changed in field settings" title="Drag to resize" tabindex="-1"
                    on:pointerdown=move |ev| begin_drag.run((id.get_value(),ev,true)) on:click=move |ev| ev.stop_propagation()>"↘"</button>
            </Show>
        </div>
    }
}

#[component]
fn FieldInspector(
    fields: RwSignal<Vec<EditorField>>,
    pages: RwSignal<Vec<PdfFormPage>>,
    selected: RwSignal<Option<String>>,
    last_deleted: RwSignal<Option<DeletedFieldEntry>>,
    previewing: RwSignal<bool>,
    form_id: RwSignal<Option<String>>,
    exported_urls: StoredValue<Vec<String>>,
) -> impl IntoView {
    let field = move || {
        fields.with(|all| {
            all.iter()
                .find(|f| Some(&f.answer.id) == selected.get().as_ref())
                .cloned()
        })
    };
    let edit = Callback::new(move |(property, value): (&'static str, String)| {
        let Some(id) = selected.get_untracked() else {
            return;
        };
        fields.update(|all| {
            let Some(field) = all.iter_mut().find(|f| f.answer.id == id) else {
                return;
            };
            if property == "color" {
                field.answer.color = value;
                return;
            }
            if property == "align" {
                if let Some(a) = FillTextAlign::from_label(&value) {
                    field.answer.align = a;
                }
                return;
            }
            if property == "text" {
                field.answer.text = value;
                return;
            }
            if property == "label" {
                field.label = value;
                return;
            }
            if property == "field_type" {
                if let Some(ft) = FormFieldType::from_label(&value) {
                    field.field_type = ft;
                }
                return;
            }
            if property == "max_length" {
                field.max_length = value.trim().parse::<usize>().ok().filter(|n| *n > 0);
                return;
            }
            if property == "required" {
                field.required = value == "true";
                return;
            }
            let Ok(number) = value.parse::<f32>() else {
                return;
            };
            if !number.is_finite() {
                return;
            }
            match property {
                "font_size" => field.answer.font_size_pt = number.clamp(4.0, 144.0),
                "x" => field.answer.rect.x = number,
                "y" => field.answer.rect.y = number,
                "width" => field.answer.rect.width = number,
                "height" => field.answer.rect.height = number,
                _ => return,
            }
            if let Some(page) = pages.with_untracked(|p| {
                p.iter()
                    .find(|p| p.page_number == field.answer.page_number)
                    .cloned()
            }) {
                field.answer.rect = clamp_rect(field.answer.rect, &page);
            }
        });
    });
    view! {
        <Show when=move || field().is_some()>
            <fieldset class="pdf-fill-inspector" disabled=move || previewing.get()>
                <legend>{move || field().map(|f| f.label).unwrap_or_default()}</legend>
                <label>"Label"<input class="input" type="text" data-testid="pdf-fill-inspector-label"
                    prop:value=move || field().map(|f| f.label).unwrap_or_default()
                    on:input=move |ev| edit.run(("label", api::event_target_value(&ev))) /></label>
                <div class="pdf-fill-size-controls">
                    <label>"Type"<select class="select" data-testid="pdf-fill-field-type"
                        prop:value=move || field().map(|f| f.field_type.as_str()).unwrap_or("text")
                        on:change=move |ev| edit.run(("field_type", api::event_target_value(&ev)))>
                        <For each=|| FormFieldType::ALL.iter().copied() key=|ft| ft.as_str()
                            children=|ft| view! { <option value=ft.as_str()>{ft.label()}</option> } />
                    </select></label>
                    <label>"Max length"<input class="input" type="number" min="1" placeholder="No limit" data-testid="pdf-fill-max-length"
                        prop:value=move || field().and_then(|f| f.max_length).map(|n| n.to_string()).unwrap_or_default()
                        on:change=move |ev| edit.run(("max_length", api::event_target_value(&ev))) /></label>
                </div>
                <label style="display:flex;align-items:center;gap:.4rem;font-size:.85rem;">
                    <input type="checkbox" data-testid="pdf-fill-required"
                        prop:checked=move || field().is_some_and(|f| f.required)
                        on:change=move |ev| {
                            let checked = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()).is_some_and(|i| i.checked());
                            edit.run(("required", checked.to_string()));
                        } />
                    "Required field"
                </label>
                <Show
                    when=move || field().is_some_and(|f| f.field_type.is_manual_only())
                    fallback=move || view! {
                        <label>"Answer"<textarea class="input" data-testid="pdf-fill-inspector-answer" wrap="off"
                            prop:value=move || field().map(|f| f.answer.text).unwrap_or_default()
                            on:input=move |ev| edit.run(("text",api::event_target_value(&ev))) /></label>
                    }
                >
                    <ImageFieldControls fields=fields pages=pages selected=selected form_id=form_id exported_urls=exported_urls />
                </Show>
                <div class="pdf-fill-size-controls">
                    <label>"Text size"<input class="input" type="number" min="4" max="144" step="0.5" data-testid="pdf-fill-font-size"
                        prop:value=move || field().map(|f| f.answer.font_size_pt.to_string()).unwrap_or_default()
                        on:change=move |ev| edit.run(("font_size",api::event_target_value(&ev))) /></label>
                    <label>"Ink color"<select class="select" data-testid="pdf-fill-color" prop:value=move || field().map(|f| f.answer.color).unwrap_or_default()
                        on:change=move |ev| edit.run(("color",api::event_target_value(&ev)))>
                        <option value="#0033CC">"Blue"</option><option value="#000000">"Black"</option>
                    </select></label>
                    <label>"Align"<select class="select" data-testid="pdf-fill-align"
                        prop:value=move || field().map(|f| f.answer.align.as_str()).unwrap_or("left")
                        on:change=move |ev| edit.run(("align", api::event_target_value(&ev)))>
                        <option value="left">"Left"</option>
                        <option value="center">"Center"</option>
                        <option value="right">"Right"</option>
                    </select></label>
                </div>
                <Show when=move || field().is_some_and(|f| f.field_type == FormFieldType::Checkbox)>
                    <div class="pdf-fill-check-row" role="group" aria-label="Checkbox mark">
                        <button type="button" class="btn btn-sm" data-testid="pdf-fill-mark-check" on:click=move |_| edit.run(("text", "✓".into()))>"✓"</button>
                        <button type="button" class="btn btn-sm" data-testid="pdf-fill-mark-cross" on:click=move |_| edit.run(("text", "×".into()))>"×"</button>
                        <button type="button" class="btn btn-sm" data-testid="pdf-fill-mark-clear" on:click=move |_| edit.run(("text", "".into()))>"Blank"</button>
                    </div>
                </Show>
                <details><summary>"Position and size"</summary><p>"Measured in points from the top-left of the page."</p>
                    <div class="pdf-fill-size-controls">
                        <For each=|| [("x","Left"),("y","Top"),("width","Width"),("height","Height")]
                            key=|(key,_)| *key children=move |(key,label)| view! {
                                <label>{label}<input class="input" type="number" min="0" step="1" data-testid=format!("pdf-fill-{key}")
                                    prop:value=move || field().map(|f| {
                                        let n=match key {"x"=>f.answer.rect.x,"y"=>f.answer.rect.y,"width"=>f.answer.rect.width,_=>f.answer.rect.height};
                                        format!("{n:.1}")
                                    }).unwrap_or_default()
                                    on:change=move |ev| edit.run((key,api::event_target_value(&ev))) /></label>
                            } />
                    </div>
                </details>
                <button class="btn" data-testid="pdf-fill-delete" on:click=move |_| {
                    if let Some(id) = selected.get_untracked() {
                        remove_field_by_id(fields, selected, last_deleted, &id);
                    }
                }>"Remove field"</button>
            </fieldset>
        </Show>
    }
}

#[component]
fn ImageFieldControls(
    fields: RwSignal<Vec<EditorField>>,
    pages: RwSignal<Vec<PdfFormPage>>,
    selected: RwSignal<Option<String>>,
    form_id: RwSignal<Option<String>>,
    exported_urls: StoredValue<Vec<String>>,
) -> impl IntoView {
    let field = move || {
        fields.with(|all| {
            all.iter()
                .find(|f| Some(&f.answer.id) == selected.get().as_ref())
                .cloned()
        })
    };
    let remove_bg = RwSignal::new(true);
    let qr_mode = RwSignal::new(QrStampMode::SecondaryFactor);
    let qr_issuer = RwSignal::new("secondfactor.ai".to_string());
    let qr_logo = StoredValue::new(Option::<Vec<u8>>::None);
    let qr_logo_name = RwSignal::new(String::new());
    let img_error = RwSignal::new(Option::<String>::None);
    let sig_canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let drawing = RwSignal::new(false);
    let last_pt = StoredValue::new(Option::<(f64, f64)>::None);

    let set_image = move |bytes: Vec<u8>, url: String| {
        let Some(id) = selected.get_untracked() else {
            let _ = web_sys::Url::revoke_object_url(&url);
            return;
        };
        let mut applied = false;
        fields.update(|all| {
            if let Some(f) = all.iter_mut().find(|f| f.answer.id == id) {
                applied = true;
                if let Some(old) = f.image_preview_url.replace(url.clone()) {
                    let _ = web_sys::Url::revoke_object_url(&old);
                }
                f.image_data = Some(Arc::new(bytes));
            }
        });
        if !applied {
            let _ = web_sys::Url::revoke_object_url(&url);
        }
    };

    let clear_image = move |_| {
        let Some(id) = selected.get_untracked() else {
            return;
        };
        fields.update(|all| {
            if let Some(f) = all.iter_mut().find(|f| f.answer.id == id) {
                if let Some(old) = f.image_preview_url.take() {
                    let _ = web_sys::Url::revoke_object_url(&old);
                }
                f.image_data = None;
            }
        });
    };

    let on_upload = move |ev: web_sys::Event| {
        let Some(input) = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
        else {
            return;
        };
        let Some(file) = input.files().and_then(|f| f.get(0)) else {
            return;
        };
        input.set_value("");
        if file.size() > (10 * 1024 * 1024) as f64 {
            img_error.set(Some("Image exceeds the 10 MB upload limit.".to_string()));
            return;
        }
        let Some(target_id) = selected.get_untracked() else {
            return;
        };
        let clean_bg = remove_bg.get_untracked()
            && field().is_some_and(|f| {
                matches!(f.field_type, FormFieldType::Thumbprint | FormFieldType::Signature)
            });
        img_error.set(None);
        spawn_local(async move {
            let res = async {
                let buf = JsFuture::from(file.array_buffer()).await.map_err(js_error)?;
                let raw = js_sys::Uint8Array::new(&buf).to_vec();
                let resolved_mime = if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
                    "image/png"
                } else if raw.starts_with(&[0xFF, 0xD8, 0xFF]) {
                    "image/jpeg"
                } else {
                    return Err("Only PNG and JPEG images are supported.".to_string());
                };
                process_image_bytes(&raw, resolved_mime, clean_bg).await
            }
            .await;
            match res {
                Ok((bytes, url)) => {
                    if selected.try_get_untracked().flatten().as_deref() != Some(target_id.as_str()) {
                        let _ = web_sys::Url::revoke_object_url(&url);
                        return;
                    }
                    set_image(bytes, url);
                }
                Err(msg) => {
                    let _ = img_error.try_set(Some(msg));
                }
            }
        });
    };

    let canvas_pt = move |ev: &web_sys::PointerEvent| -> Option<(f64, f64)> {
        let canvas = sig_canvas_ref.get()?;
        let rect = canvas.get_bounding_client_rect();
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return None;
        }
        let x = (f64::from(ev.client_x()) - rect.left()) * (f64::from(canvas.width()) / rect.width());
        let y = (f64::from(ev.client_y()) - rect.top()) * (f64::from(canvas.height()) / rect.height());
        Some((x, y))
    };

    let clear_canvas = move |_| {
        if let Some(canvas) = sig_canvas_ref.get()
            && let Ok(Some(ctx)) = canvas.get_context("2d")
            && let Ok(ctx) = ctx.dyn_into::<web_sys::CanvasRenderingContext2d>()
        {
            ctx.clear_rect(0.0, 0.0, f64::from(canvas.width()), f64::from(canvas.height()));
        }
    };

    let apply_canvas = move |_| {
        let Some(canvas) = sig_canvas_ref.get() else {
            return;
        };
        if let Ok(Some(ctx)) = canvas.get_context("2d")
            && let Ok(ctx) = ctx.dyn_into::<web_sys::CanvasRenderingContext2d>()
            && let Ok(data) = ctx.get_image_data(0.0, 0.0, f64::from(canvas.width()), f64::from(canvas.height()))
            && data.data().0.as_chunks::<4>().0.iter().all(|px| px[3] == 0)
        {
            img_error.set(Some("Draw a signature before applying.".to_string()));
            return;
        }
        match canvas
            .to_data_url_with_type("image/png")
            .map_err(js_error)
            .and_then(|url| decode_data_url_base64(&url))
            .and_then(|bytes| {
                let url = blob_url(&bytes, "image/png")?;
                Ok((bytes, url))
            }) {
            Ok((bytes, url)) => {
                img_error.set(None);
                set_image(bytes, url);
            }
            Err(msg) => img_error.set(Some(msg)),
        }
    };

    let render_current_qr_bytes = move || -> Result<Vec<u8>, String> {
        let mode = qr_mode.get_untracked();
        let issuer = qr_issuer.get_untracked();
        let doc_sha = form_id.get_untracked().unwrap_or_default();
        if doc_sha.bytes().filter(|b| b.is_ascii_hexdigit()).count() < 16 {
            return Err("Open a PDF before generating a QR stamp.".to_owned());
        }
        let schema_sha = if mode == QrStampMode::SchemaAttestation {
            let schema = form_schema::FormSchema {
                schema_version: form_schema::FORM_SCHEMA_VERSION,
                pdf_sha256: doc_sha.clone(),
                title: String::new(),
                page_count: pages.with_untracked(|p| p.len()),
                fields: fields.with_untracked(|all| {
                    all.iter()
                        .map(|f| form_schema::FormSchemaField {
                            id: f.answer.id.clone(),
                            page_number: f.answer.page_number,
                            label: f.label.clone(),
                            rect: f.answer.rect,
                            field_type: f.field_type,
                            max_length: f.max_length,
                            required: f.required,
                            font_size_pt: f.answer.font_size_pt,
                            color: f.answer.color.clone(),
                            align: f.answer.align,
                        })
                        .collect()
                }),
            };
            Some(schema.canonical_sha256_hex())
        } else {
            None
        };
        let base_url = api::current_app_base_url();
        let payload_url = build_zkp_verification_url_with_schema(
            &base_url,
            mode,
            &issuer,
            &doc_sha,
            None,
            schema_sha.as_deref(),
        );
        render_zkp_qr_stamp_png(&QrStampSpec {
            mode,
            issuer,
            doc_sha256: doc_sha,
            short_nullifier: None,
            payload_url,
            center_logo: qr_logo.get_value(),
        })
    };

    let generate_qr = move |_| match render_current_qr_bytes().and_then(|bytes| {
        let url = blob_url(&bytes, "image/png")?;
        Ok((bytes, url))
    }) {
        Ok((bytes, url)) => {
            let small_box = field().is_some_and(|f| {
                f.answer.rect.width.min(f.answer.rect.height) < 84.0
            });
            img_error.set(small_box.then(|| {
                "QR generated, but this box is smaller than 84×84 pt — resize larger for reliable printing & scanning."
                    .to_owned()
            }));
            set_image(bytes, url);
        }
        Err(msg) => img_error.set(Some(msg)),
    };

    let download_qr = move |_| match render_current_qr_bytes().and_then(|bytes| {
        let dl_url = blob_url(&bytes, "image/png")?;
        exported_urls.update_value(|urls| urls.push(dl_url.clone()));
        download_pdf(&dl_url, "akshar-qr-stamp.png")
    }) {
        Ok(()) => img_error.set(None),
        Err(msg) => img_error.set(Some(msg)),
    };

    view! {
        <div class="pdf-fill-image-controls">
            <p class="pdf-fill-demo-warn" role="note" data-testid="pdf-fill-demo-warning">
                {move || match field().map(|f| f.field_type) {
                    Some(FormFieldType::Thumbprint) =>
                        "Demo · Not audited — most Nepali offices require a wet-ink thumbprint on the printed paper form. Uploaded scans stay only in this browser tab (never saved to Library or shared schemas).",
                    Some(FormFieldType::Signature) =>
                        "Demo · Not audited — visual ink only, not a cryptographic PAdES signature. Stays only in this browser tab.",
                    _ =>
                        "Demo · Not audited — image stays only in this browser tab (never saved to Library or shared schemas).",
                }}
            </p>
            <Show when=move || field().is_some_and(|f| matches!(f.field_type, FormFieldType::Thumbprint | FormFieldType::Signature))>
                <div style="border:1px solid var(--border);border-radius:6px;padding:.5rem;margin-bottom:.5rem;">
                    <div style="font-size:.8rem;font-weight:600;margin-bottom:.35rem;">"Branded QR Stamp (demo)"</div>
                    <label style="display:block;font-size:.78rem;margin-bottom:.3rem;">
                        "Issuer label"
                        <input
                            class="input"
                            type="text"
                            data-testid="pdf-fill-qr-issuer"
                            prop:value=move || qr_issuer.get()
                            on:input=move |ev| qr_issuer.set(api::event_target_value(&ev))
                        />
                    </label>
                    <label style="display:block;font-size:.78rem;margin-bottom:.35rem;">
                        "Purpose"
                        <select
                            class="select"
                            data-testid="pdf-fill-qr-mode"
                            prop:value=move || qr_mode.get().as_str()
                            on:change=move |ev| {
                                let v = api::event_target_value(&ev);
                                qr_mode.set(match v.as_str() {
                                    "in_lieu" => QrStampMode::InLieuOfFingerprint,
                                    "schema_attest" => QrStampMode::SchemaAttestation,
                                    _ => QrStampMode::SecondaryFactor,
                                });
                            }
                        >
                            <option value="secondary_factor">"2FA + Wet Print (secondary factor)"</option>
                            <option value="schema_attest">"Schema + Field Items Attestation (tamper-evident)"</option>
                            <option value="in_lieu">"Demo in lieu of wet print (not audited)"</option>
                        </select>
                    </label>
                    <label style="display:block;font-size:.78rem;margin-bottom:.35rem;">
                        "Badge logo (optional PNG/JPEG)"
                        <input
                            type="file"
                            accept="image/png,image/jpeg"
                            data-testid="pdf-fill-qr-logo"
                            on:change=move |ev| {
                                let Some(file) = ev
                                    .target()
                                    .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
                                    .and_then(|i| i.files())
                                    .and_then(|f| f.get(0))
                                else {
                                    return;
                                };
                                let name = file.name();
                                if file.size() > (2 * 1024 * 1024) as f64 {
                                    img_error.set(Some("Badge logo exceeds the 2 MB size limit.".to_owned()));
                                    return;
                                }
                                spawn_local(async move {
                                    match JsFuture::from(file.array_buffer()).await {
                                        Ok(buf) => {
                                            let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                                            qr_logo.set_value(Some(bytes));
                                            qr_logo_name.set(name);
                                            img_error.set(None);
                                        }
                                        Err(e) => img_error.set(Some(js_error(e))),
                                    }
                                });
                            }
                        />
                    </label>
                    <Show when=move || !qr_logo_name.get().is_empty()>
                        <div style="display:flex;justify-content:space-between;align-items:center;font-size:.74rem;color:var(--ink-muted);margin-bottom:.35rem;">
                            <span>{move || qr_logo_name.get()}</span>
                            <button type="button" class="btn btn-sm" on:click=move |_| {
                                qr_logo.set_value(None);
                                qr_logo_name.set(String::new());
                            }>"Clear logo"</button>
                        </div>
                    </Show>
                    <div style="display:flex;flex-wrap:wrap;gap:.35rem;">
                        <button
                            type="button"
                            class="btn btn-sm btn-primary"
                            data-testid="pdf-fill-qr-generate"
                            on:click=generate_qr
                        >
                            "Generate QR stamp"
                        </button>
                        <button
                            type="button"
                            class="btn btn-sm"
                            data-testid="pdf-fill-qr-download"
                            on:click=download_qr
                        >
                            "Download QR PNG"
                        </button>
                    </div>
                </div>
            </Show>
            <Show when=move || field().is_some_and(|f| matches!(f.field_type, FormFieldType::Thumbprint | FormFieldType::Signature))>
                <label style="display:flex;align-items:center;gap:.4rem;font-size:.82rem;margin-bottom:.4rem;">
                    <input
                        type="checkbox"
                        data-testid="pdf-fill-remove-white-bg"
                        prop:checked=move || remove_bg.get()
                        on:change=move |ev| {
                            let checked = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()).is_some_and(|i| i.checked());
                            remove_bg.set(checked);
                        }
                    />
                    "Remove white paper background (transparent ink)"
                </label>
            </Show>
            <label>
                "Upload PNG/JPEG"
                <input
                    type="file"
                    accept="image/png,image/jpeg"
                    data-testid="pdf-fill-image-upload"
                    on:change=on_upload
                />
            </label>
            <Show when=move || field().is_some_and(|f| f.field_type == FormFieldType::Signature)>
                <div style="margin-top:.4rem;">
                    <span style="font-size:.8rem;color:var(--ink-muted);">"Or draw signature (demo):"</span>
                    <canvas
                        node_ref=sig_canvas_ref
                        class="pdf-fill-sig-pad"
                        width="360"
                        height="110"
                        data-testid="pdf-fill-signature-pad"
                        on:pointerdown=move |ev| {
                            if let Some(pt) = canvas_pt(&ev) {
                                drawing.set(true);
                                last_pt.set_value(Some(pt));
                                if let Some(c) = sig_canvas_ref.get() {
                                    let _ = c.set_pointer_capture(ev.pointer_id());
                                }
                            }
                        }
                        on:pointermove=move |ev| {
                            if !drawing.get_untracked() {
                                return;
                            }
                            if let (Some(prev), Some(next), Some(canvas)) =
                                (last_pt.get_value(), canvas_pt(&ev), sig_canvas_ref.get())
                                && let Ok(Some(ctx)) = canvas.get_context("2d")
                                && let Ok(ctx) = ctx.dyn_into::<web_sys::CanvasRenderingContext2d>()
                            {
                                let color = field().map(|f| f.answer.color).unwrap_or_else(|| "#0033CC".into());
                                ctx.set_stroke_style_str(&color);
                                ctx.set_line_width(2.5);
                                ctx.set_line_cap("round");
                                ctx.set_line_join("round");
                                ctx.begin_path();
                                ctx.move_to(prev.0, prev.1);
                                ctx.line_to(next.0, next.1);
                                ctx.stroke();
                                last_pt.set_value(Some(next));
                            }
                        }
                        on:pointerup=move |_| { drawing.set(false); last_pt.set_value(None); }
                        on:pointercancel=move |_| { drawing.set(false); last_pt.set_value(None); }
                    />
                    <div class="pdf-fill-check-row">
                        <button type="button" class="btn btn-sm btn-primary" data-testid="pdf-fill-sig-apply" on:click=apply_canvas>"Apply signature"</button>
                        <button type="button" class="btn btn-sm" data-testid="pdf-fill-sig-clear" on:click=clear_canvas>"Clear pad"</button>
                    </div>
                </div>
            </Show>
            <Show when=move || field().is_some_and(|f| f.image_data.is_some())>
                <button type="button" class="btn btn-sm" data-testid="pdf-fill-image-clear" on:click=clear_image>"Clear image"</button>
            </Show>
            <Show when=move || img_error.get().is_some()>
                <p class="pdf-fill-error" role="alert">{move || img_error.get().unwrap_or_default()}</p>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> PdfFormPage {
        PdfFormPage {
            page_number: 1,
            width_pt: 600.0,
            height_pt: 800.0,
        }
    }

    #[test]
    fn manual_placement_near_edge_remains_on_page() {
        let rect = new_field_rect(590.0, 795.0, &page());
        assert_eq!(rect.x + rect.width, 600.0);
        assert_eq!(rect.y + rect.height, 800.0);
    }

    #[test]
    fn drag_and_resize_keep_usable_bounds() {
        let rect = clamp_rect(
            FillRect {
                x: -40.0,
                y: 900.0,
                width: 900.0,
                height: -12.0,
            },
            &page(),
        );
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (0.0, 792.0, 600.0, 8.0)
        );
    }

    #[test]
    fn redaction_drag_geometry_maps_to_displayed_pdf_points() {
        let rect = selected_field_rect(RedactionRect::clamped(0.7, 0.4, 0.2, 0.1), &page());
        assert_eq!(rect.x, 120.0);
        assert_eq!(rect.y, 80.0);
        assert!((rect.width - 300.0).abs() < 0.001);
        assert!((rect.height - 240.0).abs() < 0.001);
    }

    #[test]
    fn automatic_text_size_fits_compact_table_rows() {
        let mut rect = new_field_rect(0.0, 0.0, &page());
        assert_eq!(suggested_font_size(&rect), 12.0);
        rect.height = 16.5;
        assert!((suggested_font_size(&rect) - 10.0).abs() < 0.001);
    }

    #[test]
    fn preview_rejects_oversized_raster_even_at_renderer_minimum_scale() {
        let oversized = PdfFormPage {
            page_number: 1,
            width_pt: 14_400.0,
            height_pt: 14_400.0,
        };
        assert!(preview_dpi(&oversized).is_err());
    }

    #[test]
    fn preview_reduces_resolution_for_large_pages() {
        let large = PdfFormPage {
            page_number: 1,
            width_pt: 2000.0,
            height_pt: 3000.0,
        };
        let dpi = preview_dpi(&large).unwrap();
        assert!(dpi < 120.0);
        assert!((large.height_pt * dpi / 72.0 - 2200.0).abs() < 0.01);
    }
}
