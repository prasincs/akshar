//! Direct in-process WebAssembly library for JS/TS (`@akshar/sdk/direct`).
//!
//! Runs 100% offline in Node.js, Deno, Bun, Vite, and browsers with zero server
//! and zero HTTP calls, exposing the exact same pure-Rust `akshar-transcode` and
//! `akshar-types` engines used by the CLI and Web UI.

use akshar_pdf::{
    EmbeddedFontBytes, FillProfile, FillRequest, SuggestedField,
    autofill_fields as rs_autofill_fields, classify_form_template as rs_classify_form_template,
    fill_pdf as rs_fill_pdf, inspect_form_fields as rs_inspect_form_fields,
};
use akshar_transcode::{
    GrammarMode, KannadaFont, ScriptMode, check_nepali_grammar as rs_check_nepali_grammar,
    convert_bijoy_mixed as rs_convert_bijoy_mixed,
    convert_bijoy_to_unicode as rs_convert_bijoy_to_unicode,
    convert_kannada_mixed as rs_convert_kannada_mixed,
    convert_kannada_to_unicode as rs_convert_kannada_to_unicode,
    has_bengali_unicode as rs_has_bengali_unicode,
    has_kannada_unicode as rs_has_kannada_unicode,
    lint_unicode_confidence as rs_lint_unicode_confidence,
    looks_like_bijoy as rs_looks_like_bijoy,
    looks_like_kannada_legacy as rs_looks_like_kannada_legacy, resolve_font as rs_resolve_font,
    romanized_to_devanagari as rs_romanized_to_devanagari,
    scan_bijoy_unmapped as rs_scan_bijoy_unmapped,
    scan_kannada_unmapped as rs_scan_kannada_unmapped, should_convert_as as rs_should_convert_as,
    transcode as rs_transcode, transcode_mixed as rs_transcode_mixed,
    unicode_to_preeti as rs_unicode_to_preeti,
};
use akshar_types::{BUILD_VERSION, LegacyFont, extract_bs_dates as rs_extract_bs_dates};
use std::sync::Arc;
use wasm_bindgen::prelude::*;

fn resolve_or_parse_font(text: &str, font: Option<&str>) -> Result<LegacyFont, JsValue> {
    match font.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(rs_resolve_font("", None, text, None).font),
        Some(label) if label.eq_ignore_ascii_case("auto") => {
            Ok(rs_resolve_font("", None, text, None).font)
        }
        Some(label) => LegacyFont::from_label(label)
            .ok_or_else(|| JsValue::from_str(&format!("Unknown legacy font: {label}"))),
    }
}

fn parse_grammar_mode(label: &str) -> Result<GrammarMode, JsValue> {
    GrammarMode::from_label(label)
        .ok_or_else(|| JsValue::from_str(&format!("Unknown grammar mode: {label}")))
}

#[wasm_bindgen]
pub fn version() -> String {
    BUILD_VERSION.to_string()
}

#[wasm_bindgen(js_name = capabilitiesJson)]
pub fn capabilities_json() -> Result<String, JsValue> {
    serde_json::to_string(&serde_json::json!({
        "version": BUILD_VERSION,
        "capabilities": [
            "transcode",
            "transcode_mixed",
            "unicode_to_preeti",
            "romanized_to_devanagari",
            "lint_unicode_confidence",
            "check_nepali_grammar",
            "extract_bs_dates",
            "convert_bijoy",
            "should_convert",
            "inspect_form_fields",
            "classify_form_template",
            "autofill_form_fields",
            "fill_pdf",
        ],
    }))
    .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = detectFontJson)]
pub fn detect_font_json(text: &str, font_name: Option<String>) -> Result<String, JsValue> {
    let res = rs_resolve_font(font_name.as_deref().unwrap_or(""), None, text, None);
    serde_json::to_string(&serde_json::json!({
        "font": res.font,
        "tier": res.tier,
    }))
    .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen]
pub fn transcode(text: &str, font: Option<String>) -> Result<String, JsValue> {
    let f = resolve_or_parse_font(text, font.as_deref())?;
    Ok(rs_transcode(text, f))
}

#[wasm_bindgen(js_name = transcodeMixed)]
pub fn transcode_mixed(text: &str, font: Option<String>) -> Result<String, JsValue> {
    let f = resolve_or_parse_font(text, font.as_deref())?;
    Ok(rs_transcode_mixed(text, f))
}

#[wasm_bindgen(js_name = unicodeToPreeti)]
pub fn unicode_to_preeti(text: &str) -> String {
    rs_unicode_to_preeti(text)
}

#[wasm_bindgen(js_name = romanizedToDevanagari)]
pub fn romanized_to_devanagari(text: &str) -> String {
    rs_romanized_to_devanagari(text)
}

#[wasm_bindgen(js_name = lintUnicodeConfidenceJson)]
pub fn lint_unicode_confidence_json(text: &str) -> Result<String, JsValue> {
    serde_json::to_string(&rs_lint_unicode_confidence(text))
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = checkNepaliGrammarJson)]
pub fn check_nepali_grammar_json(text: &str, mode: Option<String>) -> Result<String, JsValue> {
    let m = parse_grammar_mode(mode.as_deref().unwrap_or("editorial"))?;
    serde_json::to_string(&rs_check_nepali_grammar(text, m))
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = extractBsDatesJson)]
pub fn extract_bs_dates_json(text: &str) -> Result<String, JsValue> {
    serde_json::to_string(&rs_extract_bs_dates(text))
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = convertBijoy)]
pub fn convert_bijoy(text: &str) -> String {
    rs_convert_bijoy_to_unicode(text)
}

#[wasm_bindgen(js_name = convertBijoyMixed)]
pub fn convert_bijoy_mixed(text: &str) -> String {
    rs_convert_bijoy_mixed(text)
}

#[wasm_bindgen(js_name = looksLikeBijoy)]
pub fn looks_like_bijoy(text: &str) -> bool {
    rs_looks_like_bijoy(text)
}

#[wasm_bindgen(js_name = hasBengaliUnicode)]
pub fn has_bengali_unicode(text: &str) -> bool {
    rs_has_bengali_unicode(text)
}

#[wasm_bindgen(js_name = scanBijoyUnmappedJson)]
pub fn scan_bijoy_unmapped_json(text: &str) -> Result<String, JsValue> {
    let map: std::collections::BTreeMap<String, usize> = rs_scan_bijoy_unmapped(text)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    serde_json::to_string(&map).map_err(|e| JsValue::from_str(&e.to_string()))
}

fn parse_kannada_font(font: Option<&str>) -> Result<KannadaFont, JsValue> {
    match font.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(KannadaFont::Nudi),
        Some(label) => KannadaFont::from_label(label)
            .ok_or_else(|| JsValue::from_str(&format!("Unknown Kannada font: {label}"))),
    }
}

#[wasm_bindgen(js_name = convertKannada)]
pub fn convert_kannada(text: &str, font: Option<String>) -> Result<String, JsValue> {
    Ok(rs_convert_kannada_to_unicode(
        text,
        parse_kannada_font(font.as_deref())?,
    ))
}

#[wasm_bindgen(js_name = convertKannadaMixed)]
pub fn convert_kannada_mixed(text: &str, font: Option<String>) -> Result<String, JsValue> {
    Ok(rs_convert_kannada_mixed(
        text,
        parse_kannada_font(font.as_deref())?,
    ))
}

#[wasm_bindgen(js_name = looksLikeKannadaLegacy)]
pub fn looks_like_kannada_legacy(text: &str) -> bool {
    rs_looks_like_kannada_legacy(text)
}

#[wasm_bindgen(js_name = hasKannadaUnicode)]
pub fn has_kannada_unicode(text: &str) -> bool {
    rs_has_kannada_unicode(text)
}

#[wasm_bindgen(js_name = scanKannadaUnmappedJson)]
pub fn scan_kannada_unmapped_json(text: &str) -> Result<String, JsValue> {
    let map: std::collections::BTreeMap<String, usize> = rs_scan_kannada_unmapped(text)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    serde_json::to_string(&map).map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = shouldConvert)]
pub fn should_convert(
    text: &str,
    script: Option<String>,
    font_hint: Option<bool>,
) -> Result<bool, JsValue> {
    let raw = script.as_deref().unwrap_or("nepali");
    let mode = ScriptMode::from_label(raw)
        .ok_or_else(|| JsValue::from_str(&format!("Unknown script mode: {raw}")))?;
    Ok(rs_should_convert_as(mode, text, font_hint))
}

#[wasm_bindgen(js_name = inspectFormFieldsJson)]
pub fn inspect_form_fields_json(pdf_bytes: &[u8]) -> Result<String, JsValue> {
    let inspection = rs_inspect_form_fields(pdf_bytes)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_json::to_string(&inspection).map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = classifyFormTemplateJson)]
pub fn classify_form_template_json(labels_json: &str) -> Result<String, JsValue> {
    let labels: Vec<String> = serde_json::from_str(labels_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid labels JSON: {e}")))?;
    serde_json::to_string(&rs_classify_form_template(&labels))
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = autofillFormFieldsJson)]
pub fn autofill_form_fields_json(
    fields_json: &str,
    profile_json: &str,
) -> Result<String, JsValue> {
    let fields: Vec<SuggestedField> = serde_json::from_str(fields_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid fields JSON: {e}")))?;
    let profile: FillProfile = serde_json::from_str(profile_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid profile JSON: {e}")))?;
    serde_json::to_string(&rs_autofill_fields(&fields, &profile))
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = fillPdf)]
pub fn fill_pdf(
    pdf_bytes: &[u8],
    request_json: &str,
    devanagari_regular: &[u8],
    devanagari_bold: &[u8],
    latin_regular: &[u8],
    latin_bold: &[u8],
) -> Result<Vec<u8>, JsValue> {
    let request: FillRequest = serde_json::from_str(request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid fill request JSON: {e}")))?;
    let fonts = EmbeddedFontBytes {
        devanagari_regular: Arc::new(devanagari_regular.to_vec()),
        devanagari_bold: Arc::new(devanagari_bold.to_vec()),
        latin_regular: Arc::new(latin_regular.to_vec()),
        latin_bold: Arc::new(latin_bold.to_vec()),
    };
    let filled = rs_fill_pdf(pdf_bytes, &request, &fonts)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(filled.pdf_bytes)
}
