//! Generated fixtures only: no user documents, identifiers, or addresses.
use akshar_pdf::{
    EmbeddedFontBytes, FillField, FillRect, FillRequest, extract_document_from_bytes, fill_pdf,
    inspect_form_pages, render_page_png,
};
use lopdf::{Document, Object, Stream, dictionary};
use std::sync::Arc;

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

fn fixture(rotation: i64, cropped: bool, page_count: usize) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let logo = doc.add_object(Stream::new(dictionary! {
        "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
    }, b"0.4 g 0 0 20 20 re f\n".to_vec()));
    let image = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 2,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255],
    ));
    let resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font },
        "XObject" => dictionary! { "AksharAnswers" => logo, "DemoImage" => image },
    });
    let mut kids = Vec::new();
    for _ in 0..page_count {
        let first = doc.add_object(Stream::new(dictionary! {}, b"q\n0 g BT /F1 16 Tf 40 740 Td (SYNTHETIC FORM) Tj ET\n0 G 1 w 30 30 520 680 re S\nq 1 0 0 1 440 680 cm /AksharAnswers Do Q\nq 25 0 0 25 400 680 cm /DemoImage Do Q\nQ\n".to_vec()));
        // Deliberately leave a valid transformed graphics state at stream end.
        let second = doc.add_object(Stream::new(
            dictionary! {},
            b"1 0 0 1 12 18 cm\n0.5 G 50 40 m 200 40 l S\n".to_vec(),
        ));
        let mut page = dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => vec![first.into(), second.into()],
            "DemoMarker" => Object::string_literal("synthetic page metadata"),
        };
        if cropped {
            page.set(
                "CropBox",
                vec![10.into(), 20.into(), 580.into(), 750.into()],
            );
        }
        kids.push(doc.add_object(page).into());
    }
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => page_count as i64,
            "MediaBox" => vec![(-10).into(), (-20).into(), 602.into(), 772.into()],
            "Rotate" => rotation, "Resources" => resources,
        }
        .into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn answer() -> FillField {
    FillField {
        id: "demo_name".into(),
        page_number: 1,
        rect: FillRect {
            x: 80.,
            y: 100.,
            width: 280.,
            height: 45.,
        },
        text: "Demo Applicant".into(),
        font_size_pt: 12.,
        color: "#0033CC".into(),
    }
}

fn assert_only_answer_pixels_changed(source: &[u8], output: &[u8], rect: FillRect) {
    let before = image::load_from_memory(&render_page_png(source, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    let after = image::load_from_memory(&render_page_png(output, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    assert_eq!(before.dimensions(), after.dimensions());
    let mut changed = 0;
    for (x, y, pixel) in after.enumerate_pixels() {
        if pixel != before.get_pixel(x, y) {
            assert!(
                x as f32 >= rect.x - 1. && x as f32 <= rect.x + rect.width + 1.,
                "changed x={x}, y={y} outside answer"
            );
            assert!(
                y as f32 >= rect.y - 1. && y as f32 <= rect.y + rect.height + 1.,
                "changed x={x}, y={y} outside answer"
            );
            assert!(
                pixel[2] >= pixel[0] && pixel[2] >= pixel[1],
                "answer pixel is not blue"
            );
            changed += 1;
        }
    }
    assert!(changed > 50, "no visible answer was rendered");
}

#[test]
fn preserves_original_streams_images_boxes_and_other_pages() {
    let source = fixture(0, false, 2);
    let input = Document::load_mem(&source).unwrap();
    let field = answer();
    let result = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![field.clone()],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap();
    let output = Document::load_mem(&result.pdf_bytes).unwrap();
    assert_eq!(result.report.page_count, 2);
    assert_eq!(output.get_pages(), input.get_pages());
    for page_id in input.get_pages().values() {
        for stream_id in input.get_page_contents(*page_id) {
            assert_eq!(
                input.get_object(stream_id).unwrap(),
                output.get_object(stream_id).unwrap()
            );
        }
        assert_eq!(
            input
                .get_dictionary(*page_id)
                .unwrap()
                .get(b"DemoMarker")
                .unwrap(),
            output
                .get_dictionary(*page_id)
                .unwrap()
                .get(b"DemoMarker")
                .unwrap()
        );
    }
    let second_page = *input.get_pages().get(&2).unwrap();
    assert_eq!(
        input.get_object(second_page).unwrap(),
        output.get_object(second_page).unwrap()
    );
    assert_eq!(
        render_page_png(&source, 2, 72.).unwrap(),
        render_page_png(&result.pdf_bytes, 2, 72.).unwrap()
    );
    assert_only_answer_pixels_changed(&source, &result.pdf_bytes, field.rect);
}

#[test]
fn positions_answers_on_cropped_and_rotated_pages() {
    for rotation in [0, 90, 180, 270] {
        let source = fixture(rotation, true, 1);
        let pages = inspect_form_pages(&source).unwrap();
        let expected = if rotation == 90 || rotation == 270 {
            (730., 570.)
        } else {
            (570., 730.)
        };
        assert_eq!((pages[0].width_pt, pages[0].height_pt), expected);
        let field = answer();
        let result = fill_pdf(
            &source,
            &FillRequest {
                fields: vec![field.clone()],
                ..Default::default()
            },
            &fonts(),
        )
        .unwrap();
        assert_only_answer_pixels_changed(&source, &result.pdf_bytes, field.rect);
    }
}

#[test]
fn mixed_unicode_multiline_answers_round_trip() {
    let source = fixture(0, false, 1);
    let mut field = answer();
    field.text = "नमुना आवेदक\nDemo Applicant".into();
    let result = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![field.clone()],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap();
    // Krilla emits ActualText for shaped clusters. Use Akshar's ActualText-aware
    // extractor, rather than pdf_extract's glyph-only fallback.
    let extracted = extract_document_from_bytes(&result.pdf_bytes, None).unwrap();
    let text = extracted
        .pages
        .iter()
        .flat_map(|p| &p.blocks)
        .map(|b| b.transcoded_text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("Demo Applicant"));
    assert!(
        text.contains("नमुना"),
        "Unicode text must survive export: {text}"
    );
    assert_only_answer_pixels_changed(&source, &result.pdf_bytes, field.rect);
}

#[test]
fn blank_fields_return_identical_source_bytes() {
    let source = fixture(0, false, 1);
    let mut field = answer();
    field.text.clear();
    let result = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![field],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap();
    assert_eq!(result.pdf_bytes, source);
    assert!(result.report.filled_fields.is_empty());
    assert_eq!(result.report.skipped_field_ids, ["demo_name"]);
}

#[test]
fn glyph_ink_bounds_are_checked_beyond_text_advance() {
    let source = fixture(0, false, 1);
    let bundle = fonts();
    for (character, data) in [
        ('f', &bundle.latin_regular),
        ('क', &bundle.devanagari_regular),
    ] {
        let face = rustybuzz::Face::from_slice(data, 0).unwrap();
        let glyph = face.glyph_index(character).unwrap();
        let advance =
            f32::from(face.glyph_hor_advance(glyph).unwrap()) / face.units_per_em() as f32 * 144.;
        let field = FillField {
            text: character.to_string(),
            font_size_pt: 144.,
            rect: FillRect {
                width: advance,
                height: 240.,
                ..answer().rect
            },
            ..answer()
        };
        let error = fill_pdf(
            &source,
            &FillRequest {
                fields: vec![field],
                ..Default::default()
            },
            &bundle,
        )
        .unwrap_err();
        assert_eq!(error.code(), "FIELD_OVERFLOW");
    }
    let field = FillField {
        text: "jJ".into(),
        font_size_pt: 144.,
        rect: FillRect {
            width: 280.,
            height: 240.,
            ..answer().rect
        },
        ..answer()
    };
    let result = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![field.clone()],
            ..Default::default()
        },
        &bundle,
    )
    .unwrap();
    assert_only_answer_pixels_changed(&source, &result.pdf_bytes, field.rect);
}

#[test]
fn invalid_fields_fail_before_any_output_is_returned() {
    let source = fixture(0, false, 1);
    let cases: Vec<(&str, FillField)> = vec![
        (
            "INVALID_PAGE",
            FillField {
                page_number: 0,
                ..answer()
            },
        ),
        (
            "INVALID_PAGE",
            FillField {
                page_number: 8,
                ..answer()
            },
        ),
        (
            "INVALID_RECT",
            FillField {
                rect: FillRect {
                    x: -1.,
                    ..answer().rect
                },
                ..answer()
            },
        ),
        (
            "INVALID_RECT",
            FillField {
                rect: FillRect {
                    x: f32::NAN,
                    ..answer().rect
                },
                ..answer()
            },
        ),
        (
            "INVALID_COLOR",
            FillField {
                color: "blue".into(),
                ..answer()
            },
        ),
        (
            "INVALID_FONT_SIZE",
            FillField {
                font_size_pt: f32::INFINITY,
                ..answer()
            },
        ),
        (
            "FIELD_OVERFLOW",
            FillField {
                rect: FillRect {
                    width: 10.,
                    ..answer().rect
                },
                ..answer()
            },
        ),
        (
            "FIELD_OVERFLOW",
            FillField {
                rect: FillRect {
                    height: 2.,
                    ..answer().rect
                },
                ..answer()
            },
        ),
        (
            "MISSING_GLYPH",
            FillField {
                text: "\u{1F6F8}".into(),
                ..answer()
            },
        ),
    ];
    for (expected, field) in cases {
        let error = fill_pdf(
            &source,
            &FillRequest {
                fields: vec![field],
                ..Default::default()
            },
            &fonts(),
        )
        .unwrap_err();
        assert_eq!(error.code(), expected, "{error}");
        assert!(!error.to_string().contains("Demo Applicant"));
    }
    let error = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![answer(), answer()],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(error.code(), "INVALID_REQUEST");
}

#[test]
fn widget_overlap_is_rejected_instead_of_hiding_the_answer() {
    let mut doc = Document::load_mem(&fixture(0, false, 1)).unwrap();
    let page = *doc.get_pages().get(&1).unwrap();
    let widget = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
        "Rect" => vec![60.into(), 620.into(), 400.into(), 710.into()],
    });
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![widget.into()]);
    let mut source = Vec::new();
    doc.save_to(&mut source).unwrap();
    let error = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![answer()],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(error.code(), "INTERACTIVE_FIELD_OVERLAP");
}

#[test]
fn json_defaults_and_unknown_field_rejection_are_explicit() {
    let field: FillField = serde_json::from_str(r##"{"id":"name","page_number":1,"rect":{"x":20,"y":40,"width":200,"height":24},"text":"Demo Applicant"}"##).unwrap();
    assert_eq!(field.font_size_pt, 12.);
    assert_eq!(field.color, "#0033CC");
    assert!(serde_json::from_str::<FillRequest>(r#"{"fields":[],"unexpected":true}"#).is_err());
}

#[test]
fn compact_14pt_single_line_field_accepts_12pt_nepali_and_latin() {
    let source = fixture(0, false, 1);
    for text in ["राम बहादुर थापा", "2083-09-11", "Kathmandu"] {
        let mut field = answer();
        field.id = "manual-3".to_owned();
        field.rect.height = 14.0;
        field.font_size_pt = 12.0;
        field.text = text.to_owned();
        let filled = fill_pdf(
            &source,
            &FillRequest {
                fields: vec![field],
                ..Default::default()
            },
            &fonts(),
        )
        .unwrap_or_else(|e| panic!("expected 14pt box to fit 12pt {text:?}, got {e}"));
        assert_eq!(filled.report.filled_fields.len(), 1);
    }
}
