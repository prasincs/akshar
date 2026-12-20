use akshar_pdf::{
    EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode, export_unicode_pdf,
    extract_document_from_bytes, render_block_crop, render_page_png,
};
use akshar_types::BBox;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use serde::Deserialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct FitzSpan {
    text: String,
    font: String,
    bbox: [f32; 4],
}

#[derive(Debug, Deserialize)]
struct FitzPageDump {
    width: f32,
    height: f32,
    spans: Vec<FitzSpan>,
    render_w_150: u32,
    render_h_150: u32,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crate sits in crates/akshar-pdf")
        .to_path_buf()
}

fn find_uv() -> Option<PathBuf> {
    let uv_name = if cfg!(windows) { "uv.exe" } else { "uv" };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(uv_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home = PathBuf::from(home);
        for rel in [".local/bin", ".cargo/bin"] {
            let candidate = home.join(rel).join(uv_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn ensure_pymupdf_python() -> PathBuf {
    let root = workspace_root();
    let venv_dir = root.join("target/test-python-venv");
    let python = if cfg!(windows) {
        venv_dir.join("Scripts/python.exe")
    } else {
        venv_dir.join("bin/python")
    };

    if python.exists() {
        let ok = Command::new(&python)
            .args(["-c", "import fitz"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return python;
        }
    }

    // Bootstrap isolated venv inside target/test-python-venv, preferring uv
    if let Some(uv) = find_uv() {
        if !python.exists() {
            let status = Command::new(&uv)
                .args(["venv", "--allow-existing", venv_dir.to_str().unwrap()])
                .status()
                .expect("failed to run uv venv");
            assert!(status.success(), "uv venv failed");
        }
        let status = Command::new(&uv)
            .args([
                "pip",
                "install",
                "--python",
                python.to_str().unwrap(),
                "pymupdf",
            ])
            .status()
            .expect("uv pip install pymupdf");
        assert!(status.success(), "uv pip install pymupdf failed");
    } else {
        if !python.exists() {
            let status = Command::new("python3")
                .args(["-m", "venv", venv_dir.to_str().unwrap()])
                .status()
                .expect("failed to create python3 venv");
            assert!(status.success(), "python3 -m venv failed");
        }
        let status = Command::new(&python)
            .args(["-m", "pip", "install", "pymupdf"])
            .status()
            .expect("pip install pymupdf");
        assert!(status.success(), "pip install pymupdf failed");
    }
    python
}

/// Build a synthetic multi-font PDF with subset-prefixed `ABCDEF+Preeti` and `Helvetica`
/// on the exact same line, plus a second Preeti legal-conjunct line.
fn build_synthetic_multifont_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let preeti_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => "WinAnsiEncoding",
    });

    let helv_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => preeti_font_id,
            "F2" => helv_font_id,
        },
    });

    // Line 1 (y = 720): ABCDEF+Preeti "g]kfn ;/sf/" followed by Helvetica "Writ No. 079-WO-1024" on the same line
    // Line 2 (y = 680): ABCDEF+Preeti "pTk|]if0fo'St k/dfb]z ldlt @)*!÷)$÷!%"
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal("g]kfn ;/sf/")]),
            Operation::new("Tf", vec!["F2".into(), 12.into()]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 220.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal("Writ No. 079-WO-1024")]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 680.into()]),
            Operation::new("Tj", vec![Object::string_literal("pTk|]if0fo'St k/dfb]z")]),
            Operation::new("ET", vec![]),
        ],
    };

    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });

    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![page_id.into()],
        "Count" => 1,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save synthetic PDF");
    out
}

fn load_workspace_fonts() -> EmbeddedFontBytes {
    let dir = workspace_root().join("assets/fonts");
    EmbeddedFontBytes {
        devanagari_regular: Arc::new(std::fs::read(dir.join("NotoSansDevanagari-Regular.ttf")).unwrap()),
        devanagari_bold: Arc::new(std::fs::read(dir.join("NotoSansDevanagari-Bold.ttf")).unwrap()),
        latin_regular: Arc::new(std::fs::read(dir.join("NotoSans-Regular.ttf")).unwrap()),
        latin_bold: Arc::new(std::fs::read(dir.join("NotoSans-Bold.ttf")).unwrap()),
    }
}

#[test]
fn pymupdf_differential_spans_and_hayro_crops() {
    let python = ensure_pymupdf_python();
    let pdf_bytes = build_synthetic_multifont_pdf();

    // Write temporary PDF inside target/ for fitz inspection
    let tmp_pdf = workspace_root().join("target/test-multifont-oracle.pdf");
    std::fs::write(&tmp_pdf, &pdf_bytes).expect("write temp pdf");

    let py_code = r#"
import sys, json, fitz
doc = fitz.open(sys.argv[1])
page = doc[0]
w, h = page.rect.width, page.rect.height
spans = []
for blk in page.get_text("dict")["blocks"]:
    for line in blk.get("lines", []):
        for sp in line.get("spans", []):
            x0, y0, x1, y1 = sp["bbox"]
            spans.append({
                "text": sp["text"],
                "font": sp["font"],
                "bbox": [x0 / w, y0 / h, x1 / w, y1 / h],
            })
pix = page.get_pixmap(dpi=150)
print(json.dumps({
    "width": w,
    "height": h,
    "spans": spans,
    "render_w_150": pix.width,
    "render_h_150": pix.height,
}))
"#;

    let output = Command::new(&python)
        .args(["-c", py_code, tmp_pdf.to_str().unwrap()])
        .output()
        .expect("run pymupdf oracle");
    let _ = std::fs::remove_file(&tmp_pdf);
    assert!(
        output.status.success(),
        "pymupdf failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let fitz_dump: FitzPageDump =
        serde_json::from_slice(&output.stdout).expect("parse fitz dump json");

    // 1. Run pure-Rust akshar-pdf extraction
    let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract pdf");
    assert_eq!(extracted.page_count, 1);
    let page = &extracted.pages[0];
    assert_eq!(page.raw_spans.len(), fitz_dump.spans.len());

    // 2. Assert exact font names & normalized vertical/horizontal span alignment against PyMuPDF
    for (rust_sp, fitz_sp) in page.raw_spans.iter().zip(fitz_dump.spans.iter()) {
        assert_eq!(rust_sp.raw_text.trim(), fitz_sp.text.trim());
        assert_eq!(
            akshar_transcode::strip_subset_prefix(&rust_sp.raw_font_name),
            fitz_sp.font
        );
        assert!(
            (rust_sp.bbox.x0 - fitz_sp.bbox[0]).abs() < 0.02,
            "x0 mismatch: rust={} fitz={}",
            rust_sp.bbox.x0,
            fitz_sp.bbox[0]
        );
        assert!(
            (rust_sp.bbox.y0 - fitz_sp.bbox[1]).abs() < 0.03,
            "y0 mismatch: rust={} fitz={}",
            rust_sp.bbox.y0,
            fitz_sp.bbox[1]
        );
    }

    // 3. Assert transcoded Unicode Nepali + untouched inline English on Line 1, plus Line 2 conjuncts
    assert_eq!(page.blocks.len(), 2);
    assert!(
        page.blocks[0].transcoded_text.contains("नेपाल सरकार"),
        "expected नेपाल सरकार in {:?}",
        page.blocks[0].transcoded_text
    );
    assert!(
        page.blocks[0].transcoded_text.contains("Writ No. 079-WO-1024"),
        "expected untouched English span in {:?}",
        page.blocks[0].transcoded_text
    );
    assert_eq!(page.blocks[1].transcoded_text, "उत्प्रेषणयुक्त परमादेश");

    // 4. Assert hayro full-page 150 DPI render dimensions match PyMuPDF within 2px
    let page_png = render_page_png(&pdf_bytes, 1, 150.0).expect("hayro render page");
    let decoded_page = image::load_from_memory(&page_png).expect("decode hayro page png");
    assert!(
        (decoded_page.width() as i32 - fitz_dump.render_w_150 as i32).abs() <= 2,
        "width mismatch: hayro={} fitz={}",
        decoded_page.width(),
        fitz_dump.render_w_150
    );
    assert!(
        (decoded_page.height() as i32 - fitz_dump.render_h_150 as i32).abs() <= 2,
        "height mismatch: hayro={} fitz={}",
        decoded_page.height(),
        fitz_dump.render_h_150
    );

    // 5. Assert hayro 300 DPI block crop PNG dimensions match bbox ratio
    let bbox = BBox::clamped(0.10, 0.08, 0.65, 0.14);
    let crop_png = render_block_crop(&pdf_bytes, 1, bbox, 0.01, 300.0).expect("hayro crop");
    let decoded_crop = image::load_from_memory(&crop_png).expect("decode crop png");
    let full_w_300 = (fitz_dump.width * 300.0 / 72.0).round();
    let full_h_300 = (fitz_dump.height * 300.0 / 72.0).round();
    let expected_w = ((bbox.x1 - bbox.x0 + 0.02) * full_w_300) as i32;
    let expected_h = ((bbox.y1 - bbox.y0 + 0.02) * full_h_300) as i32;
    assert!(
        (decoded_crop.width() as i32 - expected_w).abs() <= 4,
        "crop width mismatch: got={} expected={}",
        decoded_crop.width(),
        expected_w
    );
    assert!(
        (decoded_crop.height() as i32 - expected_h).abs() <= 4,
        "crop height mismatch: got={} expected={}",
        decoded_crop.height(),
        expected_h
    );
}

#[test]
fn krilla_unicode_pdf_export_and_reparse_roundtrip() {
    let fonts = load_workspace_fonts();
    let blocks = vec![
        ExportPdfBlock::simple(
            1,
            "नेपाल सरकार — उत्प्रेषणयुक्त परमादेश".to_string(),
            Some("Government of Nepal — Writ of Certiorari and Mandamus".to_string()),
        ),
        ExportPdfBlock::simple(
            1,
            "रजिष्ट्रेशन तथा कार्यान्वयन मिति २०८१/०४/१५".to_string(),
            Some("Registration and Implementation Date 2024-07-30".to_string()),
        ),
    ];

    let pdf_bytes = export_unicode_pdf(
        "नेपाल राजपत्र नमुना",
        &blocks,
        ExportPdfMode::Bilingual,
        &fonts,
    )
    .expect("export krilla pdf");

    assert!(pdf_bytes.starts_with(b"%PDF-"));

    // Verify hayro can rasterize the krilla-exported PDF cleanly
    let png = render_page_png(&pdf_bytes, 1, 150.0).expect("render krilla pdf via hayro");
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));

    // Verify akshar-pdf extracts searchable UTF-8 strings from the exported PDF
    let reparsed = extract_document_from_bytes(&pdf_bytes, None).expect("reparse krilla pdf");
    assert_eq!(reparsed.page_count, 1);
    let combined: String = reparsed.pages[0]
        .blocks
        .iter()
        .map(|b| b.transcoded_text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        combined.contains("नेपाल") && combined.contains("Government of Nepal"),
        "Expected searchable UTF-8 Devanagari & English in reparsed krilla PDF, got: {combined:?}"
    );

    // Also verify PyMuPDF reads searchable UTF-8 Devanagari from the krilla PDF
    let python = ensure_pymupdf_python();
    let mut tmp = tempfile::NamedTempFile::new().expect("temp file");
    tmp.write_all(&pdf_bytes).expect("write krilla pdf");
    let out = Command::new(&python)
        .args([
            "-c",
            "import sys, fitz; d=fitz.open(sys.argv[1]); print(d[0].get_text())",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("fitz text extract on krilla pdf");
    assert!(out.status.success());
    let fitz_text = String::from_utf8_lossy(&out.stdout);
    assert!(
        fitz_text.contains("नेपाल") && fitz_text.contains("Government of Nepal"),
        "PyMuPDF did not extract searchable UTF-8 from krilla PDF: {fitz_text:?}"
    );
}
