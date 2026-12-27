//! Direct in-process PyO3 Python extension for `akshar`.
//!
//! Exposes `akshar-types`, `akshar-transcode`, and (with `--features pdf`) `akshar-pdf`
//! directly to Python with zero HTTP, zero server, and zero outbound calls.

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
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

fn resolve_or_parse_font(text: &str, font: Option<&str>) -> PyResult<LegacyFont> {
    match font.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(rs_resolve_font("", None, text, None).font),
        Some(label) if label.eq_ignore_ascii_case("auto") => {
            Ok(rs_resolve_font("", None, text, None).font)
        }
        Some(label) => LegacyFont::from_label(label)
            .ok_or_else(|| PyValueError::new_err(format!("Unknown legacy font: {label}"))),
    }
}

fn parse_grammar_mode(label: &str) -> PyResult<GrammarMode> {
    GrammarMode::from_label(label)
        .ok_or_else(|| PyValueError::new_err(format!("Unknown grammar mode: {label}")))
}

#[pyfunction]
fn version() -> &'static str {
    BUILD_VERSION
}

#[pyfunction]
#[pyo3(signature = (text, font_name = None))]
fn detect_font_json(text: &str, font_name: Option<&str>) -> PyResult<String> {
    let res = rs_resolve_font(font_name.unwrap_or(""), None, text, None);
    serde_json::to_string(&serde_json::json!({
        "font": res.font,
        "tier": res.tier,
    }))
    .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (text, font = None))]
fn transcode(text: &str, font: Option<&str>) -> PyResult<String> {
    Ok(rs_transcode(text, resolve_or_parse_font(text, font)?))
}

#[pyfunction]
#[pyo3(signature = (text, font = None))]
fn transcode_mixed(text: &str, font: Option<&str>) -> PyResult<String> {
    Ok(rs_transcode_mixed(text, resolve_or_parse_font(text, font)?))
}

#[pyfunction]
fn unicode_to_preeti(text: &str) -> String {
    rs_unicode_to_preeti(text)
}

#[pyfunction]
fn romanized_to_devanagari(text: &str) -> String {
    rs_romanized_to_devanagari(text)
}

#[pyfunction]
fn lint_unicode_confidence_json(text: &str) -> PyResult<String> {
    serde_json::to_string(&rs_lint_unicode_confidence(text))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (text, mode = "editorial"))]
fn check_nepali_grammar_json(text: &str, mode: &str) -> PyResult<String> {
    let m = parse_grammar_mode(mode)?;
    serde_json::to_string(&rs_check_nepali_grammar(text, m))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn extract_bs_dates_json(text: &str) -> PyResult<String> {
    serde_json::to_string(&rs_extract_bs_dates(text))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn has_pdf_support() -> bool {
    cfg!(feature = "pdf")
}

#[pyfunction]
fn classify_akshara_errors_json(expected: &str, parsed: &str) -> PyResult<String> {
    #[cfg(feature = "pdf")]
    {
        let report = akshar_pdf::classify_akshara_errors(expected, parsed);
        serde_json::to_string(&report).map_err(|e| PyValueError::new_err(e.to_string()))
    }
    #[cfg(not(feature = "pdf"))]
    {
        let _ = (expected, parsed);
        Err(PyValueError::new_err(
            "akshar_native was built without the `pdf` feature. Rebuild with `maturin develop --features pdf`.",
        ))
    }
}

#[pyfunction]
fn extract_pdf_json(pdf_bytes: &[u8]) -> PyResult<String> {
    #[cfg(feature = "pdf")]
    {
        #[derive(serde::Serialize)]
        struct PyBlock<'a> {
            block_order: usize,
            bbox: &'a akshar_types::BBox,
            raw_text: &'a str,
            font_name: &'a str,
            font_fingerprint: &'a str,
            resolved_font: &'a LegacyFont,
            resolution_tier: &'a akshar_types::FontResolutionTier,
            transcoded_text: &'a str,
            confidence: &'a akshar_types::ConfidenceReport,
            style: &'a akshar_types::BlockStyle,
        }
        #[derive(serde::Serialize)]
        struct PyPage<'a> {
            page_number: usize,
            width_pt: f32,
            height_pt: f32,
            extraction_mode: &'a str,
            font_audit: &'a [akshar_types::FontAuditEntry],
            blocks: Vec<PyBlock<'a>>,
        }
        #[derive(serde::Serialize)]
        struct PyDocument<'a> {
            page_count: usize,
            pages: Vec<PyPage<'a>>,
            bs_dates: &'a [akshar_types::BsDateMention],
        }

        let doc = akshar_pdf::extract_document_from_bytes(pdf_bytes, None)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        let out = PyDocument {
            page_count: doc.page_count,
            pages: doc
                .pages
                .iter()
                .map(|p| PyPage {
                    page_number: p.page_number,
                    width_pt: p.width_pt,
                    height_pt: p.height_pt,
                    extraction_mode: &p.extraction_mode,
                    font_audit: &p.font_audit,
                    blocks: p
                        .blocks
                        .iter()
                        .map(|b| PyBlock {
                            block_order: b.block_order,
                            bbox: &b.bbox,
                            raw_text: &b.raw_text,
                            font_name: &b.font_name,
                            font_fingerprint: &b.font_fingerprint,
                            resolved_font: &b.resolved_font,
                            resolution_tier: &b.resolution_tier,
                            transcoded_text: &b.transcoded_text,
                            confidence: &b.confidence,
                            style: &b.style,
                        })
                        .collect(),
                })
                .collect(),
            bs_dates: &doc.bs_dates,
        };
        serde_json::to_string(&out).map_err(|e| PyValueError::new_err(e.to_string()))
    }
    #[cfg(not(feature = "pdf"))]
    {
        let _ = pdf_bytes;
        Err(PyValueError::new_err(
            "akshar_native was built without the `pdf` feature. Rebuild with `maturin develop --features pdf`.",
        ))
    }
}

#[pyfunction]
fn convert_bijoy(text: &str) -> String {
    rs_convert_bijoy_to_unicode(text)
}

#[pyfunction]
fn convert_bijoy_mixed(text: &str) -> String {
    rs_convert_bijoy_mixed(text)
}

#[pyfunction]
fn looks_like_bijoy(text: &str) -> bool {
    rs_looks_like_bijoy(text)
}

#[pyfunction]
fn has_bengali_unicode(text: &str) -> bool {
    rs_has_bengali_unicode(text)
}

#[pyfunction]
fn scan_bijoy_unmapped_json(text: &str) -> PyResult<String> {
    let map: std::collections::BTreeMap<String, usize> = rs_scan_bijoy_unmapped(text)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    serde_json::to_string(&map).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn parse_kannada_font(font: Option<&str>) -> PyResult<KannadaFont> {
    match font.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(KannadaFont::Nudi),
        Some(label) => KannadaFont::from_label(label)
            .ok_or_else(|| PyValueError::new_err(format!("Unknown Kannada font: {label}"))),
    }
}

#[pyfunction]
#[pyo3(signature = (text, font = None))]
fn convert_kannada(text: &str, font: Option<&str>) -> PyResult<String> {
    Ok(rs_convert_kannada_to_unicode(text, parse_kannada_font(font)?))
}

#[pyfunction]
#[pyo3(signature = (text, font = None))]
fn convert_kannada_mixed(text: &str, font: Option<&str>) -> PyResult<String> {
    Ok(rs_convert_kannada_mixed(text, parse_kannada_font(font)?))
}

#[pyfunction]
fn looks_like_kannada_legacy(text: &str) -> bool {
    rs_looks_like_kannada_legacy(text)
}

#[pyfunction]
fn has_kannada_unicode(text: &str) -> bool {
    rs_has_kannada_unicode(text)
}

#[pyfunction]
fn scan_kannada_unmapped_json(text: &str) -> PyResult<String> {
    let map: std::collections::BTreeMap<String, usize> = rs_scan_kannada_unmapped(text)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    serde_json::to_string(&map).map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
#[pyo3(signature = (text, script="nepali", font_hint=None))]
fn should_convert(text: &str, script: &str, font_hint: Option<bool>) -> PyResult<bool> {
    let mode = ScriptMode::from_label(script)
        .ok_or_else(|| PyValueError::new_err(format!("Unknown script mode: {script}")))?;
    Ok(rs_should_convert_as(mode, text, font_hint))
}

#[pymodule]
fn akshar_native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add_function(wrap_pyfunction!(detect_font_json, m)?)?;
    m.add_function(wrap_pyfunction!(transcode, m)?)?;
    m.add_function(wrap_pyfunction!(transcode_mixed, m)?)?;
    m.add_function(wrap_pyfunction!(unicode_to_preeti, m)?)?;
    m.add_function(wrap_pyfunction!(romanized_to_devanagari, m)?)?;
    m.add_function(wrap_pyfunction!(convert_bijoy, m)?)?;
    m.add_function(wrap_pyfunction!(convert_bijoy_mixed, m)?)?;
    m.add_function(wrap_pyfunction!(looks_like_bijoy, m)?)?;
    m.add_function(wrap_pyfunction!(has_bengali_unicode, m)?)?;
    m.add_function(wrap_pyfunction!(scan_bijoy_unmapped_json, m)?)?;
    m.add_function(wrap_pyfunction!(convert_kannada, m)?)?;
    m.add_function(wrap_pyfunction!(convert_kannada_mixed, m)?)?;
    m.add_function(wrap_pyfunction!(looks_like_kannada_legacy, m)?)?;
    m.add_function(wrap_pyfunction!(has_kannada_unicode, m)?)?;
    m.add_function(wrap_pyfunction!(scan_kannada_unmapped_json, m)?)?;
    m.add_function(wrap_pyfunction!(should_convert, m)?)?;
    m.add_function(wrap_pyfunction!(lint_unicode_confidence_json, m)?)?;
    m.add_function(wrap_pyfunction!(check_nepali_grammar_json, m)?)?;
    m.add_function(wrap_pyfunction!(extract_bs_dates_json, m)?)?;
    m.add_function(wrap_pyfunction!(has_pdf_support, m)?)?;
    m.add_function(wrap_pyfunction!(classify_akshara_errors_json, m)?)?;
    m.add_function(wrap_pyfunction!(extract_pdf_json, m)?)?;
    Ok(())
}
