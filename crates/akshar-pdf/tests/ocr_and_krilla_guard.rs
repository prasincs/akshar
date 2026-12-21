use akshar_pdf::ttf_embed::{
    MAX_POSTSCRIPT_NAME_LEN, ensure_krilla_safe_font, extract_original_ttf_fonts,
    has_safe_krilla_postscript_name, is_valid_postscript_name, sanitize_ttf_postscript_name,
};
use akshar_pdf::{
    EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode, VISION_OCR_MAX_PNG_BYTES,
    export_original_ttf_pdf, export_unicode_pdf, render_block_crop, render_block_crop_bounded,
};
use akshar_types::BBox;
use image::ImageFormat;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crate sits in crates/akshar-pdf")
        .to_path_buf()
}

fn load_bundled_fonts() -> EmbeddedFontBytes {
    let dir = workspace_root().join("assets/fonts");
    EmbeddedFontBytes {
        devanagari_regular: Arc::new(
            std::fs::read(dir.join("NotoSansDevanagari-Regular.ttf"))
                .expect("NotoSansDevanagari-Regular.ttf must exist"),
        ),
        devanagari_bold: Arc::new(
            std::fs::read(dir.join("NotoSansDevanagari-Bold.ttf"))
                .expect("NotoSansDevanagari-Bold.ttf must exist"),
        ),
        latin_regular: Arc::new(
            std::fs::read(dir.join("NotoSans-Regular.ttf"))
                .expect("NotoSans-Regular.ttf must exist"),
        ),
        latin_bold: Arc::new(
            std::fs::read(dir.join("NotoSans-Bold.ttf"))
                .expect("NotoSans-Bold.ttf must exist"),
        ),
    }
}

/// Build a synthetic 1-page PDF containing a deterministic high-entropy RGB image XObject
/// covering the full page, so 300 DPI fast PNG encoding is substantially larger than
/// `CompressionType::Best` and DPI step-down yields progressively smaller PNGs.
fn build_high_entropy_image_pdf(img_w: u32, img_h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((img_w * img_h * 3) as usize);
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for y in 0..img_h {
        for x in 0..img_w {
            // Deterministic LCG + spatial gradient so Adaptive PNG filtering beats Fast/Sub
            // while remaining high-entropy enough that DPI step-down strongly shrinks PNG size.
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let noise = (state >> 56) as u8;
            let r = ((x * 3 + y) as u8).wrapping_add(noise & 0x3F);
            let g = ((x + y * 5) as u8).wrapping_add((noise >> 1) & 0x3F);
            let b = ((x ^ y) as u8).wrapping_add((noise >> 2) & 0x3F);
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }

    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let image_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => img_w as i64,
            "Height" => img_h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        rgb,
    ));

    let resources_id = doc.add_object(dictionary! {
        "XObject" => dictionary! {
            "Im0" => image_id,
        },
    });

    let content = Content {
        operations: vec![
            Operation::new("q", vec![]),
            Operation::new(
                "cm",
                vec![
                    300.into(),
                    0.into(),
                    0.into(),
                    300.into(),
                    0.into(),
                    0.into(),
                ],
            ),
            Operation::new("Do", vec!["Im0".into()]),
            Operation::new("Q", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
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
    doc.save_to(&mut out).expect("save synthetic image PDF");
    out
}

/// Replace the `name` table in an existing TrueType SFNT binary with a synthetic format-0
/// `name` table containing custom `(platform_id, encoding_id, language_id, name_id, raw_bytes)`
/// records, recomputing all table checksums and `head.checkSumAdjustment`.
fn rewrite_ttf_name_table(
    base_ttf: &[u8],
    new_name_table: Vec<u8>,
) -> Vec<u8> {
    let sfnt_ver = u32::from_be_bytes([base_ttf[0], base_ttf[1], base_ttf[2], base_ttf[3]]);
    let num_tables = u16::from_be_bytes([base_ttf[4], base_ttf[5]]) as usize;
    let mut tables: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
    for i in 0..num_tables {
        let base = 12 + i * 16;
        let tag = [
            base_ttf[base],
            base_ttf[base + 1],
            base_ttf[base + 2],
            base_ttf[base + 3],
        ];
        let offset = u32::from_be_bytes([
            base_ttf[base + 8],
            base_ttf[base + 9],
            base_ttf[base + 10],
            base_ttf[base + 11],
        ]) as usize;
        let length = u32::from_be_bytes([
            base_ttf[base + 12],
            base_ttf[base + 13],
            base_ttf[base + 14],
            base_ttf[base + 15],
        ]) as usize;
        tables.insert(tag, base_ttf[offset..offset + length].to_vec());
    }

    tables.insert(*b"name", new_name_table);
    if let Some(head) = tables.get_mut(b"head")
        && head.len() >= 12
    {
        head[8..12].copy_from_slice(&[0, 0, 0, 0]);
    }

    let num = tables.len() as u16;
    let mut pow2 = 1u16;
    let mut entry_selector = 0u16;
    while pow2 * 2 <= num {
        pow2 *= 2;
        entry_selector += 1;
    }
    let search_range = pow2 * 16;
    let range_shift = num * 16 - search_range;

    let calc_sum = |data: &[u8]| -> u32 {
        let mut sum = 0u32;
        let mut i = 0;
        while i < data.len() {
            let b0 = *data.get(i).unwrap_or(&0);
            let b1 = *data.get(i + 1).unwrap_or(&0);
            let b2 = *data.get(i + 2).unwrap_or(&0);
            let b3 = *data.get(i + 3).unwrap_or(&0);
            sum = sum.wrapping_add(u32::from_be_bytes([b0, b1, b2, b3]));
            i += 4;
        }
        sum
    };

    let header_len = 12 + (num as usize) * 16;
    let mut out = Vec::with_capacity(base_ttf.len() + 1024);
    out.extend_from_slice(&sfnt_ver.to_be_bytes());
    out.extend_from_slice(&num.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut cur_offset = header_len;
    let mut head_offset = None;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_offset = Some(cur_offset);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&calc_sum(data).to_be_bytes());
        out.extend_from_slice(&(cur_offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        cur_offset += (data.len() + 3) & !3;
    }
    for data in tables.values() {
        out.extend_from_slice(data);
        let pad = (4 - (data.len() % 4)) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    if let Some(hoff) = head_offset {
        let adj = 0xB1B0_AFBAu32.wrapping_sub(calc_sum(&out));
        out[hoff + 8..hoff + 12].copy_from_slice(&adj.to_be_bytes());
    }
    out
}

type NameRecordSpec = (u16, u16, u16, u16, Vec<u8>);

fn build_format0_name_table(records: &[NameRecordSpec]) -> Vec<u8> {
    let mut sorted = records.to_vec();
    sorted.sort_by_key(|r| (r.0, r.1, r.2, r.3));
    let count = sorted.len() as u16;
    let storage_offset = 6 + count * 12;
    let mut storage = Vec::new();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes()); // version = 0
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&storage_offset.to_be_bytes());
    for (pid, eid, lid, nid, bytes) in sorted {
        let off = storage.len() as u16;
        let len = bytes.len() as u16;
        storage.extend_from_slice(&bytes);
        out.extend_from_slice(&pid.to_be_bytes());
        out.extend_from_slice(&eid.to_be_bytes());
        out.extend_from_slice(&lid.to_be_bytes());
        out.extend_from_slice(&nid.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
    }
    out.extend_from_slice(&storage);
    out
}

fn encode_utf16be(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for cu in s.encode_utf16() {
        out.extend_from_slice(&cu.to_be_bytes());
    }
    out
}

/// Build a minimal synthetic PDF embedding `ttf_bytes` inside `/FontDescriptor -> /FontFile2`.
fn build_pdf_with_embedded_ttf(base_font_name: &str, ttf_bytes: &[u8]) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let font_file_id = doc.add_object(Stream::new(
        dictionary! { "Length1" => ttf_bytes.len() as i64 },
        ttf_bytes.to_vec(),
    ));
    let fd_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => base_font_name,
        "Flags" => 32,
        "FontBBox" => vec![(-200).into(), (-300).into(), 1200.into(), 1000.into()],
        "ItalicAngle" => 0,
        "Ascent" => 900,
        "Descent" => -250,
        "CapHeight" => 700,
        "StemV" => 80,
        "FontFile2" => font_file_id,
    });
    let cid_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => base_font_name,
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => fd_id,
        "DW" => 600,
        "CIDToGIDMap" => "Identity",
    });
    let type0_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => base_font_name,
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_id.into()],
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => type0_id },
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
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
    doc.save_to(&mut out).expect("save synthetic TTF PDF");
    out
}

// ===========================================================================
// Issue #15 Tests: Vision OCR PNG Payload Budget & DPI Step-Down
// ===========================================================================

#[test]
fn vision_ocr_default_budget_stays_below_5mb_base64_limit() {
    let base64_bytes = VISION_OCR_MAX_PNG_BYTES.div_ceil(3) * 4;
    assert!(
        base64_bytes < 5_000_000,
        "base64 of VISION_OCR_MAX_PNG_BYTES ({base64_bytes}) must stay safely under 5 MB"
    );
}

#[test]
fn render_block_crop_bounded_uses_fast_path_then_best_compression_then_dpi_stepdown() {
    let pdf = build_high_entropy_image_pdf(360, 360);
    let full_bbox = BBox::clamped(0.0, 0.0, 1.0, 1.0);

    // 1. Fast path: generous budget matches `render_block_crop` directly at 300 DPI.
    let baseline_fast = render_block_crop(&pdf, 1, full_bbox, 0.0, 300.0)
        .expect("baseline fast crop should succeed");
    let bounded_generous = render_block_crop_bounded(
        &pdf,
        1,
        full_bbox,
        0.0,
        300.0,
        VISION_OCR_MAX_PNG_BYTES,
    )
    .expect("generous bounded crop should succeed");
    assert_eq!(bounded_generous.len(), baseline_fast.len());
    let fast_img = image::load_from_memory_with_format(&bounded_generous, ImageFormat::Png)
        .expect("valid PNG");
    let (fast_w, fast_h) = (fast_img.width(), fast_img.height());
    assert!(fast_w >= 1200 && fast_h >= 1200, "expected 300 DPI ~1250x1250, got {fast_w}x{fast_h}");

    // 2. Compression-only path: budget just below fast PNG size triggers `CompressionType::Best`
    //    on the SAME 300 DPI pixmap without losing resolution!
    let compression_budget = baseline_fast.len().saturating_sub(1024);
    let compressed_300 =
        render_block_crop_bounded(&pdf, 1, full_bbox, 0.0, 300.0, compression_budget)
            .expect("best-compression re-encode should satisfy budget");
    assert!(
        compressed_300.len() <= compression_budget,
        "compressed PNG {} exceeded budget {}",
        compressed_300.len(),
        compression_budget
    );
    let compressed_img = image::load_from_memory_with_format(&compressed_300, ImageFormat::Png)
        .expect("valid re-encoded PNG");
    assert_eq!(
        (compressed_img.width(), compressed_img.height()),
        (fast_w, fast_h),
        "CompressionType::Best pass must preserve full 300 DPI dimensions when sufficient"
    );

    // 3. Tight budget forcing DPI step-down (220 -> 160 -> 120 -> 96 DPI).
    let tight_budget = (compressed_300.len() / 3).max(40_000);
    assert!(
        tight_budget < compressed_300.len(),
        "test requires tight_budget ({tight_budget}) < 300-DPI best PNG ({})",
        compressed_300.len()
    );
    let stepped_down = render_block_crop_bounded(&pdf, 1, full_bbox, 0.0, 300.0, tight_budget)
        .expect("DPI step-down should satisfy tight budget");
    assert!(
        stepped_down.len() <= tight_budget,
        "stepped-down PNG {} exceeded tight budget {}",
        stepped_down.len(),
        tight_budget
    );
    let stepped_img = image::load_from_memory_with_format(&stepped_down, ImageFormat::Png)
        .expect("valid stepped-down PNG");
    assert!(
        stepped_img.width() < fast_w && stepped_img.height() < fast_h,
        "tight budget must step down dimensions below 300 DPI ({}x{} vs {}x{})",
        stepped_img.width(),
        stepped_img.height(),
        fast_w,
        fast_h
    );

    // 4. Invalid arguments & impossible budget fail cleanly without panicking.
    assert!(render_block_crop_bounded(&pdf, 0, full_bbox, 0.0, 300.0, 100_000).is_err());
    assert!(render_block_crop_bounded(&pdf, 1, full_bbox, 0.0, 300.0, 0).is_err());
    assert!(render_block_crop_bounded(&pdf, 1, full_bbox, 0.0, 300.0, 32).is_err());
}

// ===========================================================================
// Issue #16 Tests: Krilla Non-ASCII PostScript Font Name Panic Guard
// ===========================================================================

#[test]
fn postscript_name_validator_and_sanitizer_handle_all_malformed_cases() {
    assert!(is_valid_postscript_name("NotoSansDevanagari-Regular"));
    assert!(is_valid_postscript_name("Preeti"));
    assert!(!is_valid_postscript_name(""));
    assert!(!is_valid_postscript_name(&"A".repeat(MAX_POSTSCRIPT_NAME_LEN + 1)));
    assert!(!is_valid_postscript_name("Bad Name"));
    assert!(!is_valid_postscript_name("Bad/Name"));
    assert!(!is_valid_postscript_name("Bad(Name)"));
    assert!(!is_valid_postscript_name("नेपाल-फन्ट"));

    let fonts = load_bundled_fonts();
    // Bundled Noto fonts are already safe -> zero-copy fast path (`sanitize` returns `None`).
    assert!(has_safe_krilla_postscript_name(&fonts.devanagari_regular));
    assert!(has_safe_krilla_postscript_name(&fonts.devanagari_bold));
    assert!(has_safe_krilla_postscript_name(&fonts.latin_regular));
    assert!(has_safe_krilla_postscript_name(&fonts.latin_bold));
    assert!(sanitize_ttf_postscript_name(&fonts.devanagari_regular, "Noto").is_none());

    // Long non-ASCII Devanagari PostScript name (> 109 UTF-8 bytes so krilla 0.8 would panic
    // slicing byte index 109 inside a 3-byte Devanagari UTF-8 sequence — 109 % 3 == 1!).
    let long_devanagari_ps =
        "नेपालसरकारमहालेखापरीक्षककोकार्यालयअक्षरपरीक्षणफन्ट२०८२संस्करणअतिरिक्त";
    assert!(long_devanagari_ps.len() > 120);
    assert!(!long_devanagari_ps.is_char_boundary(109));

    let cases: &[(&str, Vec<NameRecordSpec>)] = &[
        (
            "long_non_ascii_utf16be",
            vec![
                (3, 1, 0x0409, 1, encode_utf16be("SyntheticDev")),
                (3, 1, 0x0409, 6, encode_utf16be(long_devanagari_ps)),
            ],
        ),
        (
            "empty_ps_name",
            vec![(3, 1, 0x0409, 6, Vec::new())],
        ),
        (
            "oversized_ascii_ps_name",
            vec![(3, 1, 0x0409, 6, encode_utf16be(&"X".repeat(80)))],
        ),
        (
            "whitespace_and_pdf_delimiters",
            vec![(3, 1, 0x0409, 6, encode_utf16be("Bad Font/(Name)[1]%<>{}"))],
        ),
        (
            "mac_roman_high_bytes_long",
            // 70 bytes of 0x80 (MacRoman 'Ä' -> 2 UTF-8 bytes each = 140 UTF-8 bytes!)
            vec![(1, 0, 0, 6, vec![0x80u8; 70])],
        ),
    ];

    for (label, records) in cases {
        let name_tbl = build_format0_name_table(records);
        let mutated_ttf = rewrite_ttf_name_table(&fonts.devanagari_regular, name_tbl);
        assert!(
            !has_safe_krilla_postscript_name(&mutated_ttf),
            "case `{label}` must be detected as unsafe"
        );
        let sanitized = sanitize_ttf_postscript_name(&mutated_ttf, "SyntheticFallback")
            .unwrap_or_else(|| panic!("case `{label}` should be cleanly sanitized"));
        assert!(
            has_safe_krilla_postscript_name(&sanitized),
            "case `{label}` must be safe after sanitization"
        );
        assert!(
            krilla::text::Font::new(Arc::new(sanitized).into(), 0).is_some(),
            "case `{label}` sanitized TTF must load in krilla"
        );
    }
}

#[test]
fn export_original_ttf_and_unicode_pdf_do_not_panic_on_long_non_ascii_postscript_name() {
    let fonts = load_bundled_fonts();

    // Create a synthetic Devanagari TTF whose `name` ID 6 is > 120 UTF-8 bytes of Devanagari
    // where byte 109 falls mid-character (the exact LaurenzV/krilla#528/#531 panic trigger!).
    let long_devanagari_ps =
        "नेपालसरकारमहालेखापरीक्षककोकार्यालयअक्षरपरीक्षणफन्ट२०८२संस्करणअतिरिक्त";
    assert!(!long_devanagari_ps.is_char_boundary(109));

    let bad_name_table = build_format0_name_table(&[
        (3, 1, 0x0409, 1, encode_utf16be("SyntheticDevanagari")),
        (3, 1, 0x0409, 6, encode_utf16be(long_devanagari_ps)),
        // Also add a MacRoman ID 6 with high bytes so both records must be sanitized!
        (1, 0, 0, 6, vec![0x80u8; 70]),
    ]);
    let bad_ttf = rewrite_ttf_name_table(&fonts.devanagari_regular, bad_name_table);
    assert!(!has_safe_krilla_postscript_name(&bad_ttf));

    // Prove our synthetic fixture genuinely reproduces upstream krilla 0.8's `text/cid.rs` panic
    // when passed directly to `krilla` without our sanitizer/guard!
    let raw_krilla_panicked = std::panic::catch_unwind(|| {
        let font = krilla::text::Font::new(Arc::new(bad_ttf.clone()).into(), 0)
            .expect("krilla parses the unsanitized TTF before panicking at finish()");
        let mut doc = krilla::Document::new();
        let mut page = doc.start_page();
        let mut surface = page.surface();
        surface.draw_text(
            krilla::geom::Point::from_xy(36.0, 72.0),
            font,
            12.0,
            "नेपाल",
            false,
            krilla::text::TextDirection::Auto,
        );
        surface.finish();
        page.finish();
        let _ = doc.finish();
    })
    .is_err();
    assert!(
        raw_krilla_panicked,
        "unsanitized synthetic TTF must trigger the upstream krilla 0.8 cid.rs panic"
    );

    // 1. Embedded inside a source PDF -> `extract_original_ttf_fonts` + `export_original_ttf_pdf`
    let source_pdf = build_pdf_with_embedded_ttf("ABCDEF+SyntheticDevanagari", &bad_ttf);
    let extracted = extract_original_ttf_fonts(&source_pdf);
    assert!(
        extracted.unicode_dev_regular.is_some(),
        "sanitized embedded Devanagari TTF should be recovered cleanly"
    );

    let layout_blocks = vec![ExportPdfBlock {
        page_number: 1,
        nepali: "नेपाल सरकारको वार्षिक प्रतिवेदन २०८१/०४/१५ (Synthetic Test 123)".to_string(),
        english: Some("Annual Report of the Government of Nepal".to_string()),
        bbox: Some(BBox::clamped(0.08, 0.10, 0.92, 0.16)),
        page_width_pt: Some(595.0),
        page_height_pt: Some(842.0),
        style: None,
    }];

    let exported_orig = export_original_ttf_pdf(
        &source_pdf,
        "Synthetic Guard Test",
        &layout_blocks,
        &fonts,
    )
    .expect("export_original_ttf_pdf must not panic or fail on non-ASCII PostScript name");
    assert!(exported_orig.starts_with(b"%PDF-"));

    // 2. Passed directly via `EmbeddedFontBytes` to `export_unicode_pdf` (layout + flow modes)
    let bad_embedded_fonts = EmbeddedFontBytes {
        devanagari_regular: Arc::new(bad_ttf.clone()),
        devanagari_bold: fonts.devanagari_bold.clone(),
        latin_regular: fonts.latin_regular.clone(),
        latin_bold: fonts.latin_bold.clone(),
    };
    let exported_layout = export_unicode_pdf(
        "Synthetic Guard Layout",
        &layout_blocks,
        ExportPdfMode::Nepali,
        &bad_embedded_fonts,
    )
    .expect("export_unicode_pdf (layout) must not panic on non-ASCII PostScript name");
    assert!(exported_layout.starts_with(b"%PDF-"));

    let flow_blocks = vec![ExportPdfBlock::simple(
        1,
        "संविधान र कानूनको शासन".to_string(),
        Some("Rule of constitution and law".to_string()),
    )];
    let exported_flow = export_unicode_pdf(
        "Synthetic Guard Flow",
        &flow_blocks,
        ExportPdfMode::Bilingual,
        &bad_embedded_fonts,
    )
    .expect("export_unicode_pdf (flow) must not panic on non-ASCII PostScript name");
    assert!(exported_flow.starts_with(b"%PDF-"));

    // 3. Unsanitizable corrupt `name` table (version = 99) is safely rejected and falls back to Noto.
    let corrupt_name_table = vec![0x00, 0x63, 0x00, 0x00, 0x00, 0x06];
    let corrupt_ttf = rewrite_ttf_name_table(&fonts.devanagari_regular, corrupt_name_table);
    assert!(!has_safe_krilla_postscript_name(&corrupt_ttf));
    assert!(ensure_krilla_safe_font(Arc::new(corrupt_ttf.clone()), "Corrupt").is_none());

    let corrupt_pdf = build_pdf_with_embedded_ttf("ABCDEF+CorruptDev", &corrupt_ttf);
    let fallback_exported = export_original_ttf_pdf(
        &corrupt_pdf,
        "Corrupt Fallback Test",
        &layout_blocks,
        &fonts,
    )
    .expect("corrupt embedded TTF should fall back cleanly to bundled NotoSansDevanagari");
    assert!(fallback_exported.starts_with(b"%PDF-"));
}
