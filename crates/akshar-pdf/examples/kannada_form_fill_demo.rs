//! Synthetic Kannada PDF form-fill demo (zero PII).
//!
//! Creates a minimal blank single-page PDF in memory, fills it with synthetic
//! Kannada Unicode answers using `fill_pdf_with_scripts` + `ExtraScriptFonts`,
//! and prints the structured `FillReport`.
//!
//! Run with:
//! ```bash
//! cargo run -p akshar-pdf --example kannada_form_fill_demo
//! # Optional custom Kannada TTF/TTC font and output PDF path:
//! cargo run -p akshar-pdf --example kannada_form_fill_demo -- \
//!     --font /path/to/NotoSansKannada-Regular.ttf \
//!     --out /tmp/kannada_demo_filled.pdf
//! ```

use akshar_pdf::{
    EmbeddedFontBytes, ExtraScriptFonts, FillField, FillRect, FillRequest, FillTextAlign,
    fill_pdf_with_scripts,
};
use lopdf::{Document, Object, dictionary};
use std::path::PathBuf;
use std::sync::Arc;

fn build_blank_a4_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        "Resources" => dictionary! {},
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
    doc.save_to(&mut out).expect("serialize synthetic PDF");
    out
}

fn bundled_base_fonts() -> EmbeddedFontBytes {
    EmbeddedFontBytes {
        devanagari_regular: Arc::new(
            include_bytes!("../../../assets/fonts/NotoSansDevanagari-Regular.ttf").to_vec(),
        ),
        devanagari_bold: Arc::new(
            include_bytes!("../../../assets/fonts/NotoSansDevanagari-Bold.ttf").to_vec(),
        ),
        latin_regular: Arc::new(include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf").to_vec()),
        latin_bold: Arc::new(include_bytes!("../../../assets/fonts/NotoSans-Bold.ttf").to_vec()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut font_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--font" => font_path = args.next().map(PathBuf::from),
            "--out" => out_path = args.next().map(PathBuf::from),
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }

    let candidate = font_path.unwrap_or_else(|| {
        let mac = PathBuf::from("/System/Library/Fonts/NotoSansKannada.ttc");
        if mac.exists() {
            mac
        } else {
            PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansKannada-Regular.ttf")
        }
    });

    if !candidate.exists() {
        println!(
            "No Kannada font found at {}. Pass --font /path/to/NotoSansKannada.ttf to run the PDF overlay.",
            candidate.display()
        );
        return Ok(());
    }

    let kannada_bytes = Arc::new(std::fs::read(&candidate)?);
    let extra_scripts = ExtraScriptFonts {
        kannada_regular: Some(kannada_bytes),
        kannada_bold: None,
    };

    let source_pdf = build_blank_a4_pdf();
    let request = FillRequest {
        fields: vec![
            FillField {
                id: "org_name".into(),
                page_number: 1,
                rect: FillRect {
                    x: 72.0,
                    y: 96.0,
                    width: 420.0,
                    height: 36.0,
                },
                text: "ಕರ್ನಾಟಕ ಸರ್ಕಾರ (Synthetic Sample)".into(),
                font_size_pt: 16.0,
                color: "#111827".into(),
                align: FillTextAlign::Left,
                comb_cells: None,
            },
            FillField {
                id: "applicant_name".into(),
                page_number: 1,
                rect: FillRect {
                    x: 72.0,
                    y: 152.0,
                    width: 420.0,
                    height: 28.0,
                },
                text: "ಹೆಸರು: ಉದಾಹರಣೆ ಅರ್ಜಿದಾರ".into(),
                font_size_pt: 13.0,
                color: "#1D4ED8".into(),
                align: FillTextAlign::Left,
                comb_cells: None,
            },
        ],
        ..Default::default()
    };

    let filled = fill_pdf_with_scripts(&source_pdf, &request, &bundled_base_fonts(), &extra_scripts)?;
    println!(
        "Filled {} page(s), {} field(s), skipped {} ({} bytes PDF)",
        filled.report.page_count,
        filled.report.filled_fields.len(),
        filled.report.skipped_field_ids.len(),
        filled.pdf_bytes.len()
    );
    for f in &filled.report.filled_fields {
        println!(
            "  - {} (page {}, font {:.1} pt, align {})",
            f.id,
            f.page_number,
            f.font_size_pt,
            f.align.as_str()
        );
    }

    if let Some(path) = out_path {
        std::fs::write(&path, &filled.pdf_bytes)?;
        println!("Wrote filled PDF to {}", path.display());
    }
    Ok(())
}
