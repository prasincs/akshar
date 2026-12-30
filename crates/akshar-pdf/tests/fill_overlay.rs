//! Generated fixtures only: no user documents, identifiers, or addresses.
use akshar_pdf::{
    EmbeddedFontBytes, ExtraScriptFonts, FillField, FillImage, FillImageFit, FillRect, FillRequest,
    FillTextAlign, extract_document_from_bytes, fill_pdf, fill_pdf_with_scripts,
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
        align: FillTextAlign::Left,
        comb_cells: None,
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

fn blue_ink_centroid_x(source: &[u8], output: &[u8], rect: FillRect) -> (f32, usize) {
    let before = image::load_from_memory(&render_page_png(source, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    let after = image::load_from_memory(&render_page_png(output, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    let mut sum_x = 0.0_f64;
    let mut count = 0usize;
    for (x, y, pixel) in after.enumerate_pixels() {
        if pixel != before.get_pixel(x, y) {
            assert!(
                x as f32 >= rect.x - 1. && x as f32 <= rect.x + rect.width + 1.,
                "changed x={x}, y={y} outside rect {rect:?}"
            );
            assert!(
                y as f32 >= rect.y - 1. && y as f32 <= rect.y + rect.height + 1.,
                "changed x={x}, y={y} outside rect {rect:?}"
            );
            sum_x += x as f64;
            count += 1;
        }
    }
    assert!(count > 10, "expected visible ink inside {rect:?}");
    ((sum_x / count as f64) as f32, count)
}

#[test]
fn text_alignment_left_center_right_shifts_ink_centroid_within_rect() {
    let source = fixture(0, false, 1);
    let rect = FillRect {
        x: 80.0,
        y: 120.0,
        width: 300.0,
        height: 30.0,
    };
    let mut centroids = Vec::new();
    for align in [
        FillTextAlign::Left,
        FillTextAlign::Center,
        FillTextAlign::Right,
    ] {
        let field = FillField {
            rect,
            text: "ABC".into(),
            align,
            ..answer()
        };
        let filled = fill_pdf(
            &source,
            &FillRequest {
                fields: vec![field],
                ..Default::default()
            },
            &fonts(),
        )
        .unwrap();
        assert_eq!(filled.report.filled_fields[0].align, align);
        let (cx, _) = blue_ink_centroid_x(&source, &filled.pdf_bytes, rect);
        centroids.push(cx);
    }
    assert!(
        centroids[0] + 60.0 < centroids[1] && centroids[1] + 60.0 < centroids[2],
        "expected left < center < right centroids, got {centroids:?}"
    );
}

#[test]
fn checkmark_and_cross_marks_render_without_missing_glyph_in_compact_boxes() {
    let source = fixture(0, false, 1);
    for (idx, mark) in ["✓", "✔", "☑", "×", "✕", "✖", "✗", "✘", "☒"]
        .iter()
        .enumerate()
    {
        let rect = FillRect {
            x: 80.0 + (idx as f32) * 30.0,
            y: 180.0,
            width: 14.0,
            height: 14.0,
        };
        let field = FillField {
            id: format!("chk_{idx}"),
            rect,
            text: (*mark).to_owned(),
            font_size_pt: 12.0,
            align: FillTextAlign::Center,
            ..answer()
        };
        // Follow each mark with a text field to confirm stroke state is reset.
        let text_field = FillField {
            id: format!("txt_{idx}"),
            rect: FillRect {
                x: 80.0,
                y: 220.0,
                width: 160.0,
                height: 24.0,
            },
            text: "After Mark".into(),
            ..answer()
        };
        let filled = fill_pdf(
            &source,
            &FillRequest {
                fields: vec![field, text_field],
                ..Default::default()
            },
            &fonts(),
        )
        .unwrap_or_else(|e| panic!("mark {mark:?} failed: {e}"));
        assert_eq!(filled.report.filled_fields.len(), 2);
        let before = image::load_from_memory(&render_page_png(&source, 1, 72.).unwrap())
            .unwrap()
            .to_rgb8();
        let after = image::load_from_memory(&render_page_png(&filled.pdf_bytes, 1, 72.).unwrap())
            .unwrap()
            .to_rgb8();
        let mut mark_pixels = 0usize;
        for y in (rect.y as u32)..((rect.y + rect.height) as u32) {
            for x in (rect.x as u32)..((rect.x + rect.width) as u32) {
                if after.get_pixel(x, y) != before.get_pixel(x, y) {
                    mark_pixels += 1;
                }
            }
        }
        assert!(mark_pixels >= 10, "mark {mark:?} produced no visible ink");
    }
}

fn encode_png_rgba(img: &image::RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    image::DynamicImage::ImageRgba8(img.clone())
        .write_to(&mut cursor, image::ImageFormat::Png)
        .unwrap();
    out
}

fn encode_jpeg_rgb(img: &image::RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    image::DynamicImage::ImageRgb8(img.clone())
        .write_to(&mut cursor, image::ImageFormat::Jpeg)
        .unwrap();
    out
}

#[test]
fn transparent_png_signature_preserves_underlying_printed_line_across_rotations() {
    // 40x20 transparent PNG with a single vertical blue stroke at x=20.
    let mut sig = image::RgbaImage::from_pixel(40, 20, image::Rgba([0, 0, 0, 0]));
    for y in 2..18 {
        sig.put_pixel(20, y, image::Rgba([0, 51, 204, 255]));
        sig.put_pixel(21, y, image::Rgba([0, 51, 204, 255]));
    }
    let png_bytes = encode_png_rgba(&sig);

    for rotation in [0, 90, 180, 270] {
        // Draw a red horizontal line right through the middle of where the signature lands.
        let mut doc = Document::load_mem(&fixture(rotation, true, 1)).unwrap();
        let page_id = *doc.get_pages().get(&1).unwrap();
        let pages = inspect_form_pages(&fixture(rotation, true, 1)).unwrap();
        let rect = FillRect {
            x: 100.0,
            y: 300.0,
            width: 80.0,
            height: 40.0,
        };
        let (pw, ph) = (pages[0].width_pt, pages[0].height_pt);
        let [x0, y0, x1, y1] = [10.0_f32, 20.0, 580.0, 750.0];
        let (a, b, c, d, e, f) = match rotation {
            90 => (0., 1., -1., 0., x1, y0),
            180 => (-1., 0., 0., -1., x1, y1),
            270 => (0., -1., 1., 0., x0, y1),
            _ => (1., 0., 0., 1., x0, y0),
        };
        let line_pdf_y = ph - (rect.y + rect.height * 0.5);
        let line_stream = doc.add_object(Stream::new(
            dictionary! {},
            format!(
                "q\n{a} {b} {c} {d} {e} {f} cm\n1 0 0 RG 2 w {} {line_pdf_y} m {} {line_pdf_y} l S\nQ\n",
                rect.x,
                rect.x + rect.width
            )
            .into_bytes(),
        ));
        let prefix = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
        let pop = doc.add_object(Stream::new(dictionary! {}, b"Q\n".to_vec()));
        let mut contents: Vec<Object> = vec![Object::Reference(prefix)];
        contents.extend(
            doc.get_page_contents(page_id)
                .into_iter()
                .map(Object::Reference),
        );
        contents.push(Object::Reference(pop));
        contents.push(Object::Reference(line_stream));
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Contents", contents);
        let mut source = Vec::new();
        doc.save_to(&mut source).unwrap();

        let filled = fill_pdf(
            &source,
            &FillRequest {
                fields: Vec::new(),
                images: vec![FillImage {
                    id: "sig_1".into(),
                    page_number: 1,
                    rect,
                    data: png_bytes.clone(),
                    fit: FillImageFit::Stretch,
                }],
                ..Default::default()
            },
            &fonts(),
        )
        .unwrap();
        assert_eq!(filled.report.filled_images.len(), 1);
        assert_eq!(filled.report.page_count, 1);

        let before = image::load_from_memory(&render_page_png(&source, 1, 72.).unwrap())
            .unwrap()
            .to_rgb8();
        let after = image::load_from_memory(&render_page_png(&filled.pdf_bytes, 1, 72.).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!(before.dimensions(), (pw as u32, ph as u32));

        // Left side of rect along the red line should still be red (transparent PNG pixel).
        let mid_y = (rect.y + rect.height * 0.5) as u32;
        let transparent_sample = after.get_pixel(110, mid_y);
        assert!(
            transparent_sample[0] > 180 && transparent_sample[2] < 80,
            "rot={rotation}: underlying red line was overwritten at (110, {mid_y}): {transparent_sample:?}"
        );
        // Middle of rect where the blue stroke lands should be blue.
        let stroke_sample = after.get_pixel(141, mid_y);
        assert!(
            stroke_sample[2] > 150 && stroke_sample[0] < 80,
            "rot={rotation}: expected blue signature stroke at (141, {mid_y}): {stroke_sample:?}"
        );
    }
}

#[test]
fn opaque_jpeg_photo_contain_vs_stretch_letterboxes_inside_rect() {
    let source = fixture(0, false, 1);
    // Wide 60x20 solid green JPEG placed inside a square 60x60 rect.
    let img = image::RgbImage::from_pixel(60, 20, image::Rgb([20, 160, 40]));
    let jpeg_bytes = encode_jpeg_rgb(&img);
    let rect = FillRect {
        x: 100.0,
        y: 200.0,
        width: 60.0,
        height: 60.0,
    };

    let contain = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "photo_contain".into(),
                page_number: 1,
                rect,
                data: jpeg_bytes.clone(),
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap();
    let placed_contain = contain.report.filled_images[0].placed_rect;
    assert!((placed_contain.width - 60.0).abs() < 0.01);
    assert!((placed_contain.height - 20.0).abs() < 0.01);
    assert!((placed_contain.y - 220.0).abs() < 0.01);

    let stretch = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "photo_stretch".into(),
                page_number: 1,
                rect,
                data: jpeg_bytes,
                fit: FillImageFit::Stretch,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap();
    let placed_stretch = stretch.report.filled_images[0].placed_rect;
    assert_eq!(placed_stretch, rect);

    let before = image::load_from_memory(&render_page_png(&source, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    let after_contain = image::load_from_memory(&render_page_png(&contain.pdf_bytes, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    let after_stretch = image::load_from_memory(&render_page_png(&stretch.pdf_bytes, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();

    // Top margin (y=205) should remain unchanged in Contain, but painted green in Stretch.
    assert_eq!(after_contain.get_pixel(130, 205), before.get_pixel(130, 205));
    let stretched_px = after_stretch.get_pixel(130, 205);
    assert!(
        stretched_px[1] > 120 && stretched_px[0] < 80,
        "expected stretched green pixel at (130, 205), got {stretched_px:?}"
    );
}

#[test]
fn image_only_fill_request_and_validation_errors() {
    let source = fixture(0, false, 1);
    let png = encode_png_rgba(&image::RgbaImage::from_pixel(
        4,
        4,
        image::Rgba([10, 20, 200, 255]),
    ));

    // Empty image data is skipped and returns identical source bytes.
    let skipped = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "empty_img".into(),
                page_number: 1,
                rect: answer().rect,
                data: Vec::new(),
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap();
    assert_eq!(skipped.pdf_bytes, source);
    assert!(skipped.report.filled_images.is_empty());
    assert_eq!(skipped.report.skipped_field_ids, ["empty_img"]);

    // Data URI serde deserialization works for PNG.
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let req: FillRequest = serde_json::from_str(&format!(
        r#"{{"fields":[],"images":[{{"id":"sig","page_number":1,"rect":{{"x":10,"y":10,"width":20,"height":20}},"data":"data:image/png;base64,{b64}"}}]}}"#
    ))
    .unwrap();
    assert_eq!(req.images[0].data, png);
    assert_eq!(req.images[0].fit, FillImageFit::Contain);

    // Duplicate ID across fields and images is rejected.
    let dup = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![answer()],
            images: vec![FillImage {
                id: answer().id,
                page_number: 1,
                rect: FillRect {
                    x: 80.0,
                    y: 200.0,
                    width: 40.0,
                    height: 20.0,
                },
                data: png.clone(),
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(dup.code(), "INVALID_REQUEST");

    // Non-image garbage bytes rejected.
    let bad_img = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "bad".into(),
                page_number: 1,
                rect: answer().rect,
                data: b"not a png or jpeg".to_vec(),
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(bad_img.code(), "INVALID_IMAGE");

    // Invalid page and rect rejected.
    let bad_page = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "bad_page".into(),
                page_number: 5,
                rect: answer().rect,
                data: png.clone(),
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(bad_page.code(), "INVALID_PAGE");

    let bad_rect = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "bad_rect".into(),
                page_number: 1,
                rect: FillRect {
                    x: -5.0,
                    ..answer().rect
                },
                data: png.clone(),
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(bad_rect.code(), "INVALID_RECT");

    // Widget overlap is rejected for images too.
    let mut doc = Document::load_mem(&source).unwrap();
    let page = *doc.get_pages().get(&1).unwrap();
    let widget = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
        "Rect" => vec![60.into(), 620.into(), 400.into(), 710.into()],
    });
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![widget.into()]);
    let mut widget_source = Vec::new();
    doc.save_to(&mut widget_source).unwrap();
    let overlap = fill_pdf(
        &widget_source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "overlap_img".into(),
                page_number: 1,
                rect: answer().rect,
                data: png,
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(overlap.code(), "INTERACTIVE_FIELD_OVERLAP");

    // Oversized payload rejected (> 10 MB).
    let oversized = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "huge".into(),
                page_number: 1,
                rect: answer().rect,
                data: vec![0u8; 10 * 1024 * 1024 + 1],
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(oversized.code(), "IMAGE_TOO_LARGE");

    // Decompression bomb header (5000x5000 = 25 MP > 16 MP) rejected before decode.
    let mut bomb_png = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut bomb_png);
        let encoder = image::codecs::png::PngEncoder::new(&mut cursor);
        use image::ImageEncoder as _;
        // Minimal valid PNG header with 5000x5000 dimensions would require huge raw data;
        // write a 1x1 PNG and patch IHDR width/height + CRC32.
        encoder
            .write_image(&[0, 0, 0], 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
    }
    bomb_png[16..20].copy_from_slice(&5000u32.to_be_bytes());
    bomb_png[20..24].copy_from_slice(&5000u32.to_be_bytes());
    // Recompute IEEE CRC-32 over the PNG IHDR chunk type + data (bytes 12..29).
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in &bomb_png[12..29] {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    bomb_png[29..33].copy_from_slice(&(!crc).to_be_bytes());
    let bomb = fill_pdf(
        &source,
        &FillRequest {
            fields: Vec::new(),
            images: vec![FillImage {
                id: "bomb".into(),
                page_number: 1,
                rect: answer().rect,
                data: bomb_png,
                fit: FillImageFit::Contain,
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(bomb.code(), "IMAGE_TOO_LARGE");
}

#[test]
fn kannada_form_fill_renders_ink_without_missing_glyph() {
    let ttc_path = std::path::PathBuf::from("/System/Library/Fonts/NotoSansKannada.ttc");
    if !ttc_path.exists() {
        return;
    }
    let kannada_bytes = Arc::new(std::fs::read(&ttc_path).expect("read NotoSansKannada.ttc"));
    let extra_scripts = ExtraScriptFonts {
        kannada_regular: Some(kannada_bytes),
        kannada_bold: None,
    };

    let source = fixture(0, false, 1);
    let field = FillField {
        id: "kannada_name".into(),
        page_number: 1,
        rect: FillRect {
            x: 80.,
            y: 100.,
            width: 300.,
            height: 45.,
        },
        text: "ಕರ್ನಾಟಕ ಸರ್ಕಾರ".into(),
        font_size_pt: 14.,
        color: "#111111".into(),
        align: FillTextAlign::Left,
        comb_cells: None,
    };

    // Without Kannada font bytes, fill_pdf must return MISSING_GLYPH mentioning Kannada.
    let err = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![field.clone()],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(err.code(), "MISSING_GLYPH", "{err}");
    assert!(
        err.to_string().contains("Kannada"),
        "expected error mentioning Kannada, got: {err}"
    );

    // With ExtraScriptFonts containing NotoSansKannada.ttc, fill succeeds cleanly.
    let result = fill_pdf_with_scripts(
        &source,
        &FillRequest {
            fields: vec![field.clone()],
            ..Default::default()
        },
        &fonts(),
        &extra_scripts,
    )
    .expect("fill Kannada form field without MISSING_GLYPH");
    assert_eq!(result.report.filled_fields.len(), 1);
    assert!(result.report.skipped_field_ids.is_empty());

    // Verify rendered dark ink pixels in the field region via hayro (at 2x scale).
    let scale = 2.0_f32;
    let pdf = hayro::hayro_syntax::Pdf::new(Arc::new(result.pdf_bytes.clone()))
        .expect("hayro parse filled Kannada PDF");
    let pixmap = hayro::render(
        &pdf.pages()[0],
        &hayro::RenderCache::new(),
        &hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        &hayro::PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
        },
    );
    let w = pixmap.width() as usize;
    let data = pixmap.data_as_u8_slice();
    let x0 = (field.rect.x * scale).floor() as usize;
    let y0 = (field.rect.y * scale).floor() as usize;
    let x1 = ((field.rect.x + field.rect.width) * scale).ceil() as usize;
    let y1 = ((field.rect.y + field.rect.height) * scale).ceil() as usize;
    let mut dark_pixels = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = (y * w + x) * 4;
            if let Some(px) = data.get(idx..idx + 3)
                && px[0] < 128
                && px[1] < 128
                && px[2] < 128
            {
                dark_pixels += 1;
            }
        }
    }
    let mut total_dark = 0usize;
    for px in data.as_chunks::<4>().0 {
        if px[0] < 128 && px[1] < 128 && px[2] < 128 {
            total_dark += 1;
        }
    }
    assert!(
        dark_pixels > 200,
        "expected dark Kannada ink pixels in field region ({x0}..{x1}, {y0}..{y1}), got {dark_pixels} (total_dark={total_dark}, size={}x{})",
        pixmap.width(),
        pixmap.height(),
    );
}

#[test]
fn comb_box_renders_distinct_ink_in_each_cell() {
    let source = fixture(0, false, 1);
    let rect = FillRect {
        x: 80.0,
        y: 120.0,
        width: 120.0,
        height: 22.0,
    };
    let field = FillField {
        id: "kyc_year_month".into(),
        page_number: 1,
        rect,
        text: "208201".into(),
        font_size_pt: 12.0,
        color: "#0033CC".into(),
        align: FillTextAlign::Left,
        comb_cells: Some(6),
    };
    let filled = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![field],
            ..Default::default()
        },
        &fonts(),
    )
    .expect("comb-box fill should succeed");
    assert_eq!(filled.report.filled_fields.len(), 1);
    assert_only_answer_pixels_changed(&source, &filled.pdf_bytes, rect);

    let before = image::load_from_memory(&render_page_png(&source, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    let after = image::load_from_memory(&render_page_png(&filled.pdf_bytes, 1, 72.).unwrap())
        .unwrap()
        .to_rgb8();
    let cell_w = rect.width / 6.0;
    for cell_idx in 0..6 {
        let x0 = (rect.x + cell_idx as f32 * cell_w).floor() as u32;
        let x1 = (rect.x + (cell_idx + 1) as f32 * cell_w).ceil() as u32;
        let y0 = rect.y.floor() as u32;
        let y1 = (rect.y + rect.height).ceil() as u32;
        let mut cell_ink = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                if after.get_pixel(x, y) != before.get_pixel(x, y) {
                    cell_ink += 1;
                }
            }
        }
        assert!(
            cell_ink >= 5,
            "expected distinct ink inside comb cell {cell_idx} (x={x0}..{x1}), got {cell_ink} pixels"
        );
    }

    // Verify JSON backwards-compatibility (default comb_cells is None).
    let parsed: FillField = serde_json::from_str(
        r##"{"id":"plain","page_number":1,"rect":{"x":10,"y":10,"width":50,"height":20},"text":"abc"}"##,
    )
    .unwrap();
    assert_eq!(parsed.comb_cells, None);
}

#[test]
fn comb_box_rejects_overflow_newlines_and_invalid_cell_counts() {
    let source = fixture(0, false, 1);
    let base_rect = FillRect {
        x: 80.0,
        y: 120.0,
        width: 120.0,
        height: 22.0,
    };

    // 7 characters in 6 cells => FIELD_OVERFLOW.
    let overflow = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![FillField {
                id: "kyc_overflow".into(),
                page_number: 1,
                rect: base_rect,
                text: "1234567".into(),
                font_size_pt: 12.0,
                color: "#0033CC".into(),
                align: FillTextAlign::Left,
                comb_cells: Some(6),
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(overflow.code(), "FIELD_OVERFLOW", "{overflow}");

    // Newline inside comb box => UNSUPPORTED_TEXT.
    let newline = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![FillField {
                id: "kyc_newline".into(),
                page_number: 1,
                rect: base_rect,
                text: "12\n34".into(),
                font_size_pt: 12.0,
                color: "#0033CC".into(),
                align: FillTextAlign::Left,
                comb_cells: Some(6),
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(newline.code(), "UNSUPPORTED_TEXT", "{newline}");

    // Invalid comb_cells counts (1 and 200) => INVALID_REQUEST.
    for invalid_n in [1, 200] {
        let err = fill_pdf(
            &source,
            &FillRequest {
                fields: vec![FillField {
                    id: "kyc_bad_count".into(),
                    page_number: 1,
                    rect: base_rect,
                    text: "1".into(),
                    font_size_pt: 12.0,
                    color: "#0033CC".into(),
                    align: FillTextAlign::Left,
                    comb_cells: Some(invalid_n),
                }],
                ..Default::default()
            },
            &fonts(),
        )
        .unwrap_err();
        assert_eq!(
            err.code(),
            "INVALID_REQUEST",
            "comb_cells={invalid_n} should fail with INVALID_REQUEST, got {err}"
        );
    }
}

#[test]
fn missing_glyph_error_names_unsupported_character_and_codepoint() {
    let source = fixture(0, false, 1);
    let err = fill_pdf(
        &source,
        &FillRequest {
            fields: vec![FillField {
                text: "Option ☐".into(),
                ..answer()
            }],
            ..Default::default()
        },
        &fonts(),
    )
    .unwrap_err();
    assert_eq!(err.code(), "MISSING_GLYPH");
    let msg = err.to_string();
    assert!(
        msg.contains('☐') && msg.contains("U+2610"),
        "expected MISSING_GLYPH error to name '☐' and U+2610, got: {msg}"
    );
}
