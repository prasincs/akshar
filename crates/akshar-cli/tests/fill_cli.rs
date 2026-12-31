//! The fixture is constructed from fictional text and vector rules in memory.
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn synthetic_form() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![40.into(), 350.into()]),
            Operation::new("Tj", vec![Object::string_literal("Synthetic Example Form")]),
            Operation::new("ET", vec![]),
            Operation::new("re", vec![40.into(), 240.into(), 400.into(), 32.into()]),
            Operation::new("S", vec![]),
        ],
    };
    let contents_id = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 500.into(), 400.into()],
        "Resources" => dictionary! {"Font" => dictionary! {"F1" => font_id}},
        "Contents" => contents_id,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages", "Count" => 1, "Kids" => vec![page_id.into()],
        }
        .into(),
    );
    let catalog_id = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn run_fill(dir: &Path, prefix: &str, width: f32) -> Output {
    run_fill_text(dir, prefix, width, "नमुना आवेदक")
}

fn run_fill_text(dir: &Path, prefix: &str, width: f32, text: &str) -> Output {
    let answers = serde_json::json!({"fields": [{
        "id": "demo-name", "page_number": 1,
        "rect": {"x": 48.0, "y": 132.0, "width": width, "height": 24.0},
        "text": text, "font_size_pt": 12.0, "color": "#0033CC"
    }]});
    fs::write(
        dir.join("answers.json"),
        serde_json::to_vec(&answers).unwrap(),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_akshar"))
        .arg("fill")
        .arg(dir.join("source.pdf"))
        .arg("--answers")
        .arg(dir.join("answers.json"))
        .arg("--output")
        .arg(dir.join(format!("{prefix}.pdf")))
        .arg("--report")
        .arg(dir.join(format!("{prefix}.json")))
        .arg("--preview")
        .arg(dir.join(format!("{prefix}.png")))
        .output()
        .unwrap()
}

#[test]
fn fill_cli_writes_pdf_report_and_first_page_preview() {
    let dir = tempfile::tempdir().unwrap();
    let source = synthetic_form();
    fs::write(dir.path().join("source.pdf"), &source).unwrap();
    let result = run_fill(dir.path(), "filled", 380.0);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(dir.path().join("source.pdf")).unwrap(), source);
    let pdf = Document::load(dir.path().join("filled.pdf")).unwrap();
    assert_eq!(pdf.get_pages().len(), 1);
    let report_bytes = fs::read(dir.path().join("filled.json")).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&report_bytes).unwrap();
    assert_eq!(report["page_count"], 1);
    assert_eq!(report["filled_fields"][0]["id"], "demo-name");
    assert_eq!(report["filled_fields"][0]["color"], "#0033CC");
    assert!(
        !String::from_utf8(report_bytes)
            .unwrap()
            .contains("नमुना आवेदक")
    );
    assert!(
        fs::read(dir.path().join("filled.png"))
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
}

#[test]
fn fill_cli_reports_overflow_before_creating_any_outputs() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("source.pdf"), synthetic_form()).unwrap();
    let result = run_fill(dir.path(), "overflow", 1.0);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("FIELD_OVERFLOW"));
    for extension in ["pdf", "json", "png"] {
        assert!(!dir.path().join(format!("overflow.{extension}")).exists());
    }
}

#[test]
fn fill_cli_renders_kannada_answers_with_the_bundled_font() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("source.pdf"), synthetic_form()).unwrap();
    let result = run_fill_text(dir.path(), "kannada", 380.0, "ಕರ್ನಾಟಕ ಸರ್ಕಾರ");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pdf = Document::load(dir.path().join("kannada.pdf")).unwrap();
    let embeds_kannada = pdf.objects.values().any(|object| {
        object
            .as_dict()
            .ok()
            .and_then(|dict| dict.get(b"BaseFont").ok())
            .and_then(|name| name.as_name().ok())
            .is_some_and(|name| String::from_utf8_lossy(name).contains("NotoSansKannada"))
    });
    assert!(embeds_kannada, "filled PDF should embed Noto Sans Kannada");
}
