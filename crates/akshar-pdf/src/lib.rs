pub mod export;
pub mod extract;
pub mod kalimati_cmap;
pub mod render;
pub mod ttf_embed;

pub use export::{
    EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode, export_original_ttf_pdf, export_unicode_pdf,
};
pub use extract::{
    CollectorSpan, ExtractedBlock, ExtractedDocument, ExtractedPage, RawSpan, SpanCollectorDev,
    extract_document_from_bytes,
};
pub use kalimati_cmap::{
    CidToGidMap, DecodedCidRun, Type0CmapRepair, build_gid_to_unicode_from_ttf,
    is_devanagari_unicode_font_name, normalize_kalimati_devanagari, parse_devanagari_glyph_name,
};
pub use render::{
    VISION_OCR_MAX_PNG_BYTES, render_all_pages_png, render_block_crop, render_block_crop_bounded,
    render_page_png,
};
pub use ttf_embed::{OriginalTtfBundle, extract_original_ttf_fonts};
