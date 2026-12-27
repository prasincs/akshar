pub mod export;
pub mod extract;
pub mod fill;
pub mod form_fields;
pub mod form_schema;
pub mod form_templates;
pub mod image_intake;
pub mod kalimati_cmap;
pub mod render;
pub mod routing;
pub mod ttf_embed;
pub mod visual_verify;
pub mod zkp_poc;
pub mod zkp_qr;

pub use export::{
    EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode, ExtraScriptFonts, export_original_ttf_pdf,
    export_unicode_pdf, export_unicode_pdf_with_scripts,
};
pub use extract::{
    CollectorSpan, ExtractedBlock, ExtractedDocument, ExtractedPage, RawSpan, SpanCollectorDev,
    extract_document_from_bytes,
};
pub use fill::{
    FillError, FillExportEncoding, FillField, FillImage, FillImageFit, FillRect, FillReport,
    FillRequest, FillTextAlign, FilledFieldReport, FilledImageReport, FilledPdf, fill_pdf,
    fill_pdf_with_scripts, inspect_form_pages,
};
pub use form_fields::{FieldSource, FormInspection, PdfFormPage, SuggestedField, inspect_form_fields};
pub use form_schema::{
    FORM_SCHEMA_VERSION, FormFieldType, FormSchema, FormSchemaField, FormSchemaSummary,
};
pub use form_templates::{
    FillProfile, FormClassification, FormTemplateKind, autofill_fields, classify_form_template,
    pdf_sha256_hex,
};
pub use image_intake::{
    detect_image_crop_bounds, image_to_single_page_pdf, is_supported_image_bytes,
};
pub use kalimati_cmap::{
    CidToGidMap, DecodedCidRun, Type0CmapRepair, build_gid_to_unicode_from_ttf,
    is_devanagari_unicode_font_name, normalize_kalimati_devanagari,
    normalize_kalimati_devanagari_safe, parse_devanagari_glyph_name,
};
pub use render::{
    VISION_OCR_MAX_PNG_BYTES, render_all_pages_png, render_block_crop, render_block_crop_bounded,
    render_page_png,
};
pub use routing::{
    PageRoutingInput, RouteTarget, RoutingDecision, RoutingPolicy, RoutingReason,
    compute_uncovered_ink_ratio, decide_page_route,
};
pub use ttf_embed::{OriginalTtfBundle, extract_original_ttf_fonts};
pub use visual_verify::{
    AksharaErrorKind, AksharaErrorTaxonomy, BlockVisualReport, DocumentVisualReport,
    PageVisualReport, SemanticTextSimilarity, VisualReportStatus, VisualVerdict,
    VisualVerifyConfig, classify_akshara_errors, compare_block_visual_against_text,
    semantic_text_similarity, verify_document_visually, verify_extracted_document_visually,
};
pub use zkp_poc::{
    MerkleSibling, VerifierPolicy, ZKP_POC_SCHEMA, ZkpError, ZkpIdentityBundle,
    build_merkle_tree_proof, prove_identity_poc, verify_identity_poc,
};
pub use zkp_qr::{
    QrStampMode, QrStampSpec, ZkpQrLink, build_zkp_verification_url,
    build_zkp_verification_url_with_attestation, build_zkp_verification_url_with_schema,
    parse_zkp_verification_hash,
    render_zkp_qr_stamp_png, sanitize_issuer_label,
};
