//! Generate a fictional form and fill it without committing any PDF binary.
//! Run: cargo run -p akshar-pdf --example form_fill_demo -- target/form-fill-demo
use akshar_pdf::{
    EmbeddedFontBytes, FillField, FillRequest, fill_pdf, inspect_form_fields, render_page_png,
};
use anyhow::{Context, Result};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::path::PathBuf;
use std::sync::Arc;

fn synthetic_form() -> Result<Vec<u8>> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
        "Encoding" => "WinAnsiEncoding",
    });
    let content = b"q
0.15 0.15 0.15 RG 0.8 w 36 36 540 720 re S
0 g
BT /F1 18 Tf 50 738 Td (SYNTHETIC COMMUNITY FORM) Tj ET
BT /F1 10 Tf 50 717 Td (Fictional example - not for submission) Tj ET
BT /F1 12 Tf 50 660 Td (Name:) Tj ET
140 657 m 500 657 l S
BT /F1 12 Tf 50 600 Td (City:) Tj ET
BT /F1 12 Tf 140 600 Td (..................................................) Tj ET
BT /F1 12 Tf 50 530 Td (Notes:) Tj ET
140 460 360 80 re S
BT /F1 12 Tf 50 390 Td (Signature:) Tj ET
140 387 m 360 387 l S
BT /F1 12 Tf 450 390 Td (Photo) Tj ET
450 290 80 80 re S
BT /F1 10 Tf 50 240 Td (Leave the signature and photo areas empty.) Tj ET
BT /F1 10 Tf 50 215 Td (No real person's information is used in this example.) Tj ET
Q";
    let contents = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {"Font" => dictionary! {"F1" => font}},
        "Contents" => contents,
    });
    doc.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
        }
        .into(),
    );
    let root = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
    doc.trailer.set("Root", root);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

fn fonts() -> EmbeddedFontBytes {
    EmbeddedFontBytes {
        devanagari_regular: Arc::new(
            include_bytes!("../../../assets/fonts/NotoSansDevanagari-Regular.ttf").to_vec(),
        ),
        devanagari_bold: Arc::new(
            include_bytes!("../../../assets/fonts/NotoSansDevanagari-Bold.ttf").to_vec(),
        ),
        latin_regular: Arc::new(
            include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf").to_vec(),
        ),
        latin_bold: Arc::new(include_bytes!("../../../assets/fonts/NotoSans-Bold.ttf").to_vec()),
    }
}

fn main() -> Result<()> {
    let out_dir = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/form-fill-demo"));
    std::fs::create_dir_all(&out_dir).context("create demonstration output directory")?;
    let source = synthetic_form()?;
    let inspection = inspect_form_fields(&source)?;
    let mut fields = Vec::new();
    for (label, text, font_size_pt) in [
        ("Name", "Demo Applicant", 12.0),
        ("City", "Example City", 12.0),
        ("Notes", "नमुना पाठ", 14.0),
    ] {
        let suggested = inspection
            .fields
            .iter()
            .find(|field| field.label == label)
            .with_context(|| format!("expected synthetic {label} field suggestion"))?;
        fields.push(FillField {
            id: suggested.id.clone(),
            page_number: suggested.page_number,
            rect: suggested.rect,
            text: text.into(),
            font_size_pt,
            color: "#0033CC".into(),
            align: Default::default(),
            comb_cells: None,
        });
    }
    let request = FillRequest {
        fields,
        ..Default::default()
    };
    let filled = fill_pdf(&source, &request, &fonts())?;
    std::fs::write(out_dir.join("synthetic-form.pdf"), &source)?;
    std::fs::write(out_dir.join("synthetic-filled.pdf"), &filled.pdf_bytes)?;
    std::fs::write(
        out_dir.join("synthetic-answers.json"),
        serde_json::to_vec_pretty(&request)?,
    )?;
    std::fs::write(
        out_dir.join("synthetic-fields.json"),
        serde_json::to_vec_pretty(&inspection)?,
    )?;
    std::fs::write(
        out_dir.join("synthetic-report.json"),
        serde_json::to_vec_pretty(&filled.report)?,
    )?;
    std::fs::write(
        out_dir.join("synthetic-form.png"),
        render_page_png(&source, 1, 144.0)?,
    )?;
    std::fs::write(
        out_dir.join("synthetic-filled.png"),
        render_page_png(&filled.pdf_bytes, 1, 144.0)?,
    )?;
    println!("Generated fictional form, answers, field suggestions, filled PDF and previews.");
    Ok(())
}
