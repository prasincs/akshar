use akshar_pdf::{
    build_gid_to_unicode_from_ttf, extract_document_from_bytes, is_devanagari_unicode_font_name,
    normalize_kalimati_devanagari, parse_devanagari_glyph_name,
};
use akshar_types::{CmapHealth, ConfidenceIssueKind, CorpusManifest};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, StringFormat, dictionary};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crate sits in crates/akshar-pdf")
        .to_path_buf()
}

fn load_noto_devanagari_ttf() -> Vec<u8> {
    std::fs::read(workspace_root().join("assets/fonts/NotoSansDevanagari-Regular.ttf"))
        .expect("bundled NotoSansDevanagari-Regular.ttf must exist")
}

/// Shape Unicode Devanagari text using `rustybuzz` against the embedded TTF to obtain the exact
/// visual TrueType GID sequence that Word/LibreOffice/Chrome emits into a Type0 CIDFont PDF.
fn shape_to_gids(ttf_bytes: &[u8], text: &str) -> Vec<u16> {
    let face = rustybuzz::Face::from_slice(ttf_bytes, 0).expect("parse NotoSansDevanagari TTF");
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    let output = rustybuzz::shape(&face, &[], buffer);
    output
        .glyph_infos()
        .iter()
        .map(|info| info.glyph_id as u16)
        .collect()
}

fn encode_u16_be(codes: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(codes.len() * 2);
    for &c in codes {
        bytes.extend_from_slice(&c.to_be_bytes());
    }
    bytes
}

enum CidMapSpec {
    Identity,
    /// Custom mapping where `CID = index + 1` maps to `gids[index]`.
    CustomStream(Vec<u16>),
}

/// Build a synthetic Type0 CIDFont PDF (`ABCDEF+Kalimati`) embedding `NotoSansDevanagari-Regular.ttf`
/// with optional `/ToUnicode` CMap stream and `/CIDToGIDMap` configuration.
fn build_synthetic_kalimati_type0_pdf(
    ttf_bytes: &[u8],
    base_font_name: &str,
    to_unicode_cmap: Option<&str>,
    cid_map_spec: CidMapSpec,
    lines: &[Vec<Vec<u16>>],
) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let font_file_id = doc.add_object(Stream::new(
        dictionary! {
            "Length1" => ttf_bytes.len() as i64,
        },
        ttf_bytes.to_vec(),
    ));

    let font_descriptor_id = doc.add_object(dictionary! {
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

    let cid_to_gid_obj: Object = match cid_map_spec {
        CidMapSpec::Identity => Object::Name(b"Identity".to_vec()),
        CidMapSpec::CustomStream(table) => {
            let stream_id = doc.add_object(Stream::new(Dictionary::new(), encode_u16_be(&table)));
            Object::Reference(stream_id)
        }
    };

    let cid_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => base_font_name,
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => font_descriptor_id,
        "DW" => 600,
        "CIDToGIDMap" => cid_to_gid_obj,
    });

    let mut type0_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => base_font_name,
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_font_id.into()],
    };

    if let Some(cmap_str) = to_unicode_cmap {
        let cmap_id = doc.add_object(Stream::new(Dictionary::new(), cmap_str.as_bytes().to_vec()));
        type0_dict.set("ToUnicode", cmap_id);
    }

    let type0_id = doc.add_object(type0_dict);
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => type0_id,
        },
    });

    let mut ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
    ];

    for (line_idx, segments) in lines.iter().enumerate() {
        let y = 740 - (line_idx as i64) * 24;
        ops.push(Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), y.into()],
        ));
        if segments.len() == 1 {
            ops.push(Operation::new(
                "Tj",
                vec![Object::String(
                    encode_u16_be(&segments[0]),
                    StringFormat::Hexadecimal,
                )],
            ));
        } else {
            let mut tj_arr = Vec::new();
            for (seg_idx, seg) in segments.iter().enumerate() {
                if seg_idx > 0 {
                    tj_arr.push(Object::Integer(-15)); // small kerning adjustment inside word
                }
                tj_arr.push(Object::String(
                    encode_u16_be(seg),
                    StringFormat::Hexadecimal,
                ));
            }
            ops.push(Operation::new("TJ", vec![Object::Array(tj_arr)]));
        }
    }
    ops.push(Operation::new("ET", vec![]));

    let content = Content { operations: ops };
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
    doc.save_to(&mut out).expect("save synthetic Kalimati PDF");
    out
}

#[test]
fn missing_to_unicode_identity_cmap_recovers_shaped_nepali_words() {
    let ttf = load_noto_devanagari_ttf();
    let expected_lines = [
        "नेपाल सरकार महालेखापरीक्षकको कार्यालय",
        "पर्ने गर्ने निर्देशन वार्षिक रजिष्ट्रेशन",
        "आर्थिक वर्ष २०८१/०४/१५ को बजेट प्रतिवेदन हिंसा",
        "उत्प्रेषणयुक्त परमादेश प्रतिनिधि संविधान",
    ];

    let shaped_lines: Vec<Vec<Vec<u16>>> = expected_lines
        .iter()
        .map(|line| vec![shape_to_gids(&ttf, line)])
        .collect();

    let pdf = build_synthetic_kalimati_type0_pdf(
        &ttf,
        "ABCDEF+Kalimati",
        None, // NO /ToUnicode CMap at all!
        CidMapSpec::Identity,
        &shaped_lines,
    );

    let extracted = extract_document_from_bytes(&pdf, None).expect("extract missing-ToUnicode PDF");
    assert_eq!(extracted.page_count, 1);
    let page = &extracted.pages[0];
    assert_eq!(page.extraction_mode, "unicode_cmap_repaired");
    assert_eq!(page.blocks.len(), expected_lines.len());

    let (gid_map, _) = build_gid_to_unicode_from_ttf(&ttf);
    for (idx, (blk, expected)) in page.blocks.iter().zip(expected_lines.iter()).enumerate() {
        let gids = &shaped_lines[idx][0];
        let debug_gids: Vec<(u16, Option<&String>)> =
            gids.iter().map(|g| (*g, gid_map.get(g))).collect();
        assert_eq!(
            blk.transcoded_text, *expected,
            "failed to recover exact Unicode from missing-/ToUnicode Type0 Kalimati PDF; gids={debug_gids:?}"
        );
        assert!(
            blk.confidence.score >= 0.99 && !blk.confidence.needs_review,
            "expected clean confidence for `{expected}`, got {:?}",
            blk.confidence
        );
    }

    assert_eq!(page.font_audit.len(), 1);
    assert_eq!(
        page.font_audit[0].cmap_health,
        CmapHealth::MissingToUnicodeRepaired
    );
    assert!(page.font_audit[0].recovered_cid_count > 30);
    assert_eq!(page.font_audit[0].unresolved_cid_count, 0);

    // Verify BS date extraction works on the recovered text
    assert!(
        extracted
            .bs_dates
            .iter()
            .any(|d| d.bs_year == 2081 && d.bs_month == 4 && d.bs_day == 15 && d.ad_iso == "2024-07-30"),
        "expected BS date 2081/04/15 -> 2024-07-30 in {:?}",
        extracted.bs_dates
    );
}

#[test]
fn missing_to_unicode_with_custom_cid_to_gid_map_stream() {
    let ttf = load_noto_devanagari_ttf();
    let expected = "कार्यालय निर्देशन पर्ने";
    let gids = shape_to_gids(&ttf, expected);

    // Build a custom non-identity CIDToGIDMap stream where CID 1..=N -> gids[0..N]
    let mut cid_to_gid_table = vec![0u16]; // CID 0 -> GID 0 (.notdef)
    let mut cids = Vec::with_capacity(gids.len());
    for (idx, &gid) in gids.iter().enumerate() {
        cid_to_gid_table.push(gid);
        cids.push((idx + 1) as u16);
    }

    let pdf = build_synthetic_kalimati_type0_pdf(
        &ttf,
        "XYZABC+Kalimati-Regular",
        None,
        CidMapSpec::CustomStream(cid_to_gid_table),
        &[vec![cids]],
    );

    let extracted = extract_document_from_bytes(&pdf, None).expect("extract custom CIDToGIDMap PDF");
    let page = &extracted.pages[0];
    assert_eq!(page.blocks.len(), 1);
    assert_eq!(page.blocks[0].transcoded_text, expected);
    assert_eq!(
        page.font_audit[0].cmap_health,
        CmapHealth::MissingToUnicodeRepaired
    );
    assert_eq!(page.font_audit[0].unresolved_cid_count, 0);
}

#[test]
fn partial_broken_to_unicode_recovers_missing_and_flags_unrecoverable_cids() {
    let ttf = load_noto_devanagari_ttf();
    let word_ok = "नेपाल सरकार";
    let gids_ok = shape_to_gids(&ttf, word_ok);

    // Build a partial/broken /ToUnicode CMap that:
    // - maps ONLY the first 2 GIDs accurately,
    // - maps the 3rd GID to `\u{FFFD}` (broken!),
    // - maps the 4th GID to PUA `U+E001` (broken!),
    // - omits all remaining GIDs completely!
    let (gid_map, has_dev) = build_gid_to_unicode_from_ttf(&ttf);
    assert!(has_dev, "NotoSansDevanagari must report Devanagari coverage");

    let mut bfchar_entries = String::new();
    let mut entry_count = 0usize;
    for (idx, &gid) in gids_ok.iter().take(4).enumerate() {
        let hex_code = format!("{gid:04X}");
        let hex_uni = match idx {
            0 | 1 => {
                let s = gid_map.get(&gid).expect("base glyph in cmap");
                s.encode_utf16()
                    .map(|u| format!("{u:04X}"))
                    .collect::<String>()
            }
            2 => "FFFD".to_string(), // corrupted replacement char
            3 => "E001".to_string(), // corrupted PUA char
            _ => unreachable!(),
        };
        bfchar_entries.push_str(&format!("<{hex_code}> <{hex_uni}>\n"));
        entry_count += 1;
    }

    let partial_cmap = format!(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         {entry_count} beginbfchar\n\
         {bfchar_entries}\
         endbfchar\n\
         endcmap\n\
         end\n\
         end\n"
    );

    // Case A: Partial/broken /ToUnicode where ALL broken/missing CIDs exist in the embedded TTF
    let pdf_repaired = build_synthetic_kalimati_type0_pdf(
        &ttf,
        "KLMNOP+Kalimati",
        Some(&partial_cmap),
        CidMapSpec::Identity,
        &[vec![gids_ok.clone()]],
    );

    let ext_repaired =
        extract_document_from_bytes(&pdf_repaired, None).expect("extract partial-ToUnicode PDF");
    let page_a = &ext_repaired.pages[0];
    assert_eq!(page_a.extraction_mode, "unicode_cmap_repaired");
    assert_eq!(page_a.blocks[0].transcoded_text, word_ok);
    assert!(!page_a.blocks[0].confidence.needs_review);
    assert_eq!(
        page_a.font_audit[0].cmap_health,
        CmapHealth::PartialToUnicodeRepaired
    );
    assert!(page_a.font_audit[0].recovered_cid_count >= 4);
    assert_eq!(page_a.font_audit[0].unresolved_cid_count, 0);

    // Case B: Partial/broken /ToUnicode PLUS a truly unrecoverable CID (0x9999 not in TTF)
    let mut gids_with_unmapped = gids_ok;
    gids_with_unmapped.push(0x9999);
    let pdf_unres = build_synthetic_kalimati_type0_pdf(
        &ttf,
        "KLMNOP+Kalimati",
        Some(&partial_cmap),
        CidMapSpec::Identity,
        &[vec![gids_with_unmapped]],
    );

    let ext_unres = extract_document_from_bytes(&pdf_unres, None).expect("extract unresolved PDF");
    let page_b = &ext_unres.pages[0];
    let blk_b = &page_b.blocks[0];
    assert!(
        blk_b.transcoded_text.starts_with(word_ok),
        "recoverable prefix should still decode cleanly, got: {}",
        blk_b.transcoded_text
    );
    assert!(
        blk_b.transcoded_text.contains('\u{FFFD}'),
        "unrecoverable CID must emit U+FFFD marker"
    );
    assert!(
        blk_b.confidence.needs_review,
        "unrecoverable CID must set needs_review = true"
    );
    assert!(
        blk_b.confidence.score < 0.85,
        "unrecoverable CID must lower confidence score, got {}",
        blk_b.confidence.score
    );
    assert!(
        blk_b
            .confidence
            .issues
            .iter()
            .any(|i| i.kind == ConfidenceIssueKind::UnresolvedCid),
        "expected UnresolvedCid diagnostic in {:?}",
        blk_b.confidence.issues
    );
    assert_eq!(page_b.font_audit[0].cmap_health, CmapHealth::UnresolvedCids);
    assert_eq!(page_b.font_audit[0].unresolved_cid_count, 1);
}

#[test]
fn tj_split_e_matra_repha_and_visual_devanagari_normalization() {
    let ttf = load_noto_devanagari_ttf();

    // Test TJ array splitting a shaped word right before its `eMatra_reph` / `reph` glyph
    let gids = shape_to_gids(&ttf, "पर्ने");
    assert!(gids.len() >= 2);
    let split_at = gids.len() - 1;
    let seg1 = gids[..split_at].to_vec();
    let seg2 = gids[split_at..].to_vec();

    let pdf = build_synthetic_kalimati_type0_pdf(
        &ttf,
        "ABCDEF+Kalimati",
        None,
        CidMapSpec::Identity,
        &[vec![seg1, seg2]],
    );
    let ext = extract_document_from_bytes(&pdf, None).expect("extract TJ-split PDF");
    assert_eq!(ext.pages[0].blocks[0].transcoded_text, "पर्ने");

    // Test broken /ToUnicode CMap emitting single-CID `ेर्` and `र्े` ligature strings
    let broken_reph_cmap = "/CIDInit /ProcSet findresource begin\n\
        12 dict begin\n\
        begincmap\n\
        5 beginbfchar\n\
        <0001> <092A>\n\
        <0002> <0928>\n\
        <0003> <09470930094D>\n\
        <0004> <0917>\n\
        <0005> <0930094D0947>\n\
        endbfchar\n\
        endcmap\n\
        end\n\
        end\n";
    let pdf_cmap_reph = build_synthetic_kalimati_type0_pdf(
        &ttf,
        "ABCDEF+Kalimati",
        Some(broken_reph_cmap),
        CidMapSpec::Identity,
        &[
            vec![vec![1, 2, 3]], // प + न + (ेर्) -> पर्ने
            vec![vec![4, 2, 5]], // ग + न + (र्े) -> गर्ने
        ],
    );
    let ext_reph = extract_document_from_bytes(&pdf_cmap_reph, None).expect("extract reph CMap PDF");
    assert_eq!(ext_reph.pages[0].blocks[0].transcoded_text, "पर्ने");
    assert_eq!(ext_reph.pages[0].blocks[1].transcoded_text, "गर्ने");

    // Direct unit checks on `normalize_kalimati_devanagari`: broken inputs repaired
    assert_eq!(normalize_kalimati_devanagari("पनर्े"), "पर्ने");
    assert_eq!(normalize_kalimati_devanagari("गनर्े"), "गर्ने");
    assert_eq!(normalize_kalimati_devanagari("पनेर्"), "पर्ने");
    assert_eq!(normalize_kalimati_devanagari("गनेर्"), "गर्ने");
    assert_eq!(normalize_kalimati_devanagari("निदर्ेशन"), "निर्देशन");
    assert_eq!(normalize_kalimati_devanagari("िनर्देशन"), "निर्देशन");
    assert_eq!(normalize_kalimati_devanagari("कायर्ालय"), "कार्यालय");
    assert_eq!(normalize_kalimati_devanagari("अिधकार"), "अधिकार");
    assert_eq!(normalize_kalimati_devanagari("संिवधान"), "संविधान");
    assert_eq!(normalize_kalimati_devanagari("व्यक्ित"), "व्यक्ति");
    assert_eq!(normalize_kalimati_devanagari("रजिष्ट्््र्रेशन"), "रजिष्ट्रेशन");

    // Valid logical Nepali Unicode MUST NEVER be corrupted (idempotent & lossless)
    let valid_samples = [
        "पर्ने",
        "गर्ने",
        "निर्देशन",
        "कार्यालय",
        "रजिष्ट्रेशन",
        "हेर्",
        "हेर्नु",
        "शेर्पा",
        "कार्की",
        "वार्षिक",
        "आर्थिक",
        "गर्\u{200D}यो",
        "उत्प्रेषणयुक्त परमादेश",
        "महालेखापरीक्षकको ६१औँ वार्षिक प्रतिवेदन",
    ];
    for sample in valid_samples {
        assert_eq!(
            normalize_kalimati_devanagari(sample),
            sample,
            "valid Unicode sample `{sample}` must not be modified"
        );
    }
}

#[test]
fn glyph_name_parser_and_font_detection() {
    assert!(is_devanagari_unicode_font_name("ABCDEF+Kalimati"));
    assert!(is_devanagari_unicode_font_name("Mangal-Bold"));
    assert!(is_devanagari_unicode_font_name("NotoSansDevanagari-Regular"));
    assert!(!is_devanagari_unicode_font_name("ABCDEF+Preeti"));
    assert!(!is_devanagari_unicode_font_name("Helvetica"));

    assert_eq!(parse_devanagari_glyph_name("uni0915").as_deref(), Some("क"));
    assert_eq!(
        parse_devanagari_glyph_name("uni0915094D0937").as_deref(),
        Some("क्ष")
    );
    assert_eq!(
        parse_devanagari_glyph_name("ka_virama_ssa").as_deref(),
        Some("क्ष")
    );
    assert_eq!(
        parse_devanagari_glyph_name("dvK_SSA").as_deref(),
        Some("क्ष")
    );
    assert_eq!(parse_devanagari_glyph_name("ka.half").as_deref(), Some("क्"));
    assert_eq!(
        parse_devanagari_glyph_name("eMatra_reph")
            .as_deref()
            .map(|s| normalize_kalimati_devanagari(&format!("पन{s}"))),
        Some("पर्ने".to_string())
    );
    assert_eq!(
        parse_devanagari_glyph_name("dvE_Reph")
            .as_deref()
            .map(|s| normalize_kalimati_devanagari(&format!("गन{s}"))),
        Some("गर्ने".to_string())
    );
    assert_eq!(
        parse_devanagari_glyph_name("iMatra.wide")
            .as_deref()
            .map(|s| normalize_kalimati_devanagari(&format!("{s}नर्देशन"))),
        Some("निर्देशन".to_string())
    );
}

#[test]
fn corpus_manifest_parses_with_kalimati_gov_np_entries() {
    let raw = std::fs::read_to_string(workspace_root().join("corpus_manifest.json"))
        .expect("read corpus_manifest.json");
    let manifest: CorpusManifest =
        serde_json::from_str(&raw).expect("corpus_manifest.json must parse as CorpusManifest");

    assert_eq!(manifest.schema_version, 1);
    assert!(
        manifest.documents.len() >= 10,
        "expected >= 10 corpus entries after Kalimati expansion, got {}",
        manifest.documents.len()
    );

    let mut seen_ids = HashSet::new();
    for doc in &manifest.documents {
        assert!(seen_ids.insert(doc.id.as_str()), "duplicate id {}", doc.id);
        assert!(
            doc.source_url.starts_with("https://") && doc.pdf_url.starts_with("https://"),
            "invalid URLs for {}",
            doc.id
        );
        if let Some(ref sha) = doc.sha256 {
            assert_eq!(sha.len(), 64, "invalid sha256 length for {}", doc.id);
        }
    }

    // Verify all 5 public-domain Kalimati .gov.np sources are present
    for expected_host in [
        "oag.gov.np",
        "mof.gov.np",
        "parliament.gov.np",
        "rajpatra.dop.gov.np",
        "moljpa.gov.np",
    ] {
        assert!(
            manifest
                .documents
                .iter()
                .any(|d| d.source_url.contains(expected_host) && d.notes.contains("Kalimati")),
            "missing Kalimati corpus entry for {expected_host}"
        );
    }
}

/// Hide a 4-byte SFNT table from `ttf-parser` by renaming its directory tag in place.
fn hide_sfnt_table(ttf_bytes: &[u8], tag: &[u8; 4], replacement: &[u8; 4]) -> Vec<u8> {
    let mut out = ttf_bytes.to_vec();
    let num_tables = u16::from_be_bytes([out[4], out[5]]) as usize;
    for i in 0..num_tables {
        let base = 12 + i * 16;
        if &out[base..base + 4] == tag {
            out[base..base + 4].copy_from_slice(replacement);
        }
    }
    out
}

#[test]
fn independent_gsub_only_and_post_only_recovery_layers() {
    let full_ttf = load_noto_devanagari_ttf();

    // 1. Strip `post` table: verify `cmap` + `GSUB` alone recovers shaped Nepali conjuncts & repha
    let no_post_ttf = hide_sfnt_table(&full_ttf, b"post", b"Xpst");
    let expected_gsub = "नेपाल सरकार पर्ने गर्ने निर्देशन कार्यालय रजिष्ट्रेशन";
    let gids_gsub = shape_to_gids(&full_ttf, expected_gsub);
    let pdf_no_post = build_synthetic_kalimati_type0_pdf(
        &no_post_ttf,
        "NOPOST+Kalimati",
        None,
        CidMapSpec::Identity,
        &[vec![gids_gsub]],
    );
    let ext_no_post = extract_document_from_bytes(&pdf_no_post, None).expect("extract no-post PDF");
    assert_eq!(ext_no_post.pages[0].blocks[0].transcoded_text, expected_gsub);

    // 2. Strip `GSUB` table: verify `cmap` + `post` v2.0 glyph names alone recover conjuncts & iMatra_reph
    let no_gsub_ttf = hide_sfnt_table(&full_ttf, b"GSUB", b"XGSB");
    let expected_post = "पर्ने गर्ने निर्देशन वार्षिक रजिष्ट्रेशन हिंसा";
    let gids_post = shape_to_gids(&full_ttf, expected_post);
    let pdf_no_gsub = build_synthetic_kalimati_type0_pdf(
        &no_gsub_ttf,
        "NOGSUB+Kalimati",
        None,
        CidMapSpec::Identity,
        &[vec![gids_post]],
    );
    let ext_no_gsub = extract_document_from_bytes(&pdf_no_gsub, None).expect("extract no-gsub PDF");
    assert_eq!(ext_no_gsub.pages[0].blocks[0].transcoded_text, expected_post);
}

/// Regression test for GitHub Issue #23: MS Word PDFs with a non-empty, non-PUA `/ToUnicode`
/// CMap that actively contradicts `/FontFile2`'s own `cmap` (mapping `त` -> `" "`, `द` -> `ि`,
/// `ख` -> `ि`, `य` -> `र्`, `ि` -> `क्ष`, `ः` -> `िः`) must be detected as poisoned and
/// repaired cleanly via the embedded TTF (`cmap` + `GSUB` + `post`).
#[test]
fn issue23_poisoned_msword_kalimati_to_unicode_repaired_via_embedded_ttf() {
    let ttf = load_noto_devanagari_ttf();
    let face = rustybuzz::Face::from_slice(&ttf, 0).expect("parse NotoSansDevanagari TTF");

    let gid_of = |ch: char| -> u16 {
        face.glyph_index(ch)
            .unwrap_or_else(|| panic!("glyph for U+{:04X} must exist", ch as u32))
            .0
    };

    let expected_lines = [
        "संवत् २०८२ सालको ऐन दफा मूल्य अभिवृद्धि कर",
        "अन्तःशुल्क नेपालभित्रको कारखानाबाट उत्पादन",
        "व्यक्तिले वार्षिक पन्ध्र प्रतिशतका दरले व्याज लगाई असुल गरिनेछ",
    ];
    let shaped_lines: Vec<Vec<Vec<u16>>> = expected_lines
        .iter()
        .map(|line| vec![shape_to_gids(&ttf, line)])
        .collect();

    // Craft an MS-Word-style poisoned /ToUnicode CMap: non-empty, valid UTF-16BE (no PUA/FFFD),
    // yet actively contradicting the embedded TTF's direct cmap on key Devanagari scalars!
    let gid_ta = gid_of('त');
    let gid_da = gid_of('द');
    let gid_kha = gid_of('ख');
    let gid_ya = gid_of('य');
    let gid_i = gid_of('ि');
    let gid_visarga = gid_of('ः');
    let gid_ka = gid_of('क');
    let gid_na = gid_of('न');

    let poisoned_cmap = format!(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         8 beginbfchar\n\
         <{gid_ta:04X}> <0020>\n\
         <{gid_da:04X}> <093F>\n\
         <{gid_kha:04X}> <093F>\n\
         <{gid_ya:04X}> <0930094D>\n\
         <{gid_i:04X}> <0915094D0937>\n\
         <{gid_visarga:04X}> <093F0903>\n\
         <{gid_ka:04X}> <0915>\n\
         <{gid_na:04X}> <0928>\n\
         endbfchar\n\
         endcmap\n\
         end\n\
         end\n"
    );

    let pdf = build_synthetic_kalimati_type0_pdf(
        &ttf,
        "ABCDEE+Kalimati",
        Some(&poisoned_cmap),
        CidMapSpec::Identity,
        &shaped_lines,
    );

    let extracted = extract_document_from_bytes(&pdf, None).expect("extract poisoned-CMap PDF");
    assert_eq!(extracted.page_count, 1);
    let page = &extracted.pages[0];
    assert_eq!(page.extraction_mode, "unicode_cmap_repaired");
    assert_eq!(page.blocks.len(), expected_lines.len());

    for (blk, expected) in page.blocks.iter().zip(expected_lines.iter()) {
        assert_eq!(
            blk.transcoded_text, *expected,
            "poisoned /ToUnicode CMap was not cleanly overridden by embedded TTF"
        );
        assert!(
            blk.confidence.score >= 0.99 && !blk.confidence.needs_review,
            "expected clean confidence for `{expected}`, got {:?}",
            blk.confidence
        );
    }

    assert_eq!(page.font_audit.len(), 1);
    assert_eq!(
        page.font_audit[0].cmap_health,
        CmapHealth::PartialToUnicodeRepaired
    );
    assert!(
        page.font_audit[0].recovered_cid_count >= 10,
        "expected overridden CIDs to be counted as recovered, got {}",
        page.font_audit[0].recovered_cid_count
    );
    assert_eq!(page.font_audit[0].unresolved_cid_count, 0);

    // Also verify `इ` + visual `REPH_MARK` (`\u{E052}`) normalizes to `ई` (`लगाई`, `दुई`)
    assert_eq!(normalize_kalimati_devanagari("लगाइ\u{E052}"), "लगाई");
    assert_eq!(normalize_kalimati_devanagari("दुइ\u{E052}"), "दुई");
}

/// Regression test for GitHub Issue #23: MS Word emits GPOS-positioned Devanagari combining
/// marks (`े`, `ु`, `्`, `ं`, etc.) as standalone `Tj` spans immediately after their base
/// consonant with `x0` slightly to the RIGHT of the following consonant's `x0`, then steps
/// backward via negative `TD`. Combining-mark spans must attach to their immediately preceding
/// span in content-stream order BEFORE line X-sorting so words never scramble (`नेपाल` != `नपाले`).
#[test]
fn issue23_combining_mark_spans_attach_before_line_x_sorting() {
    let ttf = load_noto_devanagari_ttf();
    let face = rustybuzz::Face::from_slice(&ttf, 0).expect("parse NotoSansDevanagari TTF");
    let gid = |ch: char| -> u16 { face.glyph_index(ch).expect("glyph must exist").0 };

    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let font_file_id = doc.add_object(Stream::new(
        dictionary! { "Length1" => ttf.len() as i64 },
        ttf.clone(),
    ));
    let fd_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "ABCDEE+Kalimati",
        "Flags" => 32,
        "FontBBox" => vec![(-200).into(), (-300).into(), 1200.into(), 1000.into()],
        "ItalicAngle" => 0,
        "Ascent" => 900,
        "Descent" => -250,
        "CapHeight" => 700,
        "StemV" => 80,
        "FontFile2" => font_file_id,
    });

    // Zero advance width (`0`) on combining marks `े`, `ु`, `्`, positive width (`600`) on bases
    let g_e = gid('े');
    let g_u = gid('ु');
    let g_hal = gid('्');
    let g_sp = gid(' ');
    let cid_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "ABCDEE+Kalimati",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => fd_id,
        "DW" => 600,
        "W" => vec![
            (g_sp as i64).into(), vec![330.into()].into(),
            (g_e as i64).into(), vec![0.into()].into(),
            (g_u as i64).into(), vec![0.into()].into(),
            (g_hal as i64).into(), vec![0.into()].into(),
        ],
        "CIDToGIDMap" => Object::Name(b"Identity".to_vec()),
    });
    let type0_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "ABCDEE+Kalimati",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_font_id.into()],
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F3" => type0_id },
    });

    let tj = |codes: &[u16]| -> Operation {
        Operation::new(
            "Tj",
            vec![Object::String(
                encode_u16_be(codes),
                StringFormat::Hexadecimal,
            )],
        )
    };
    let tm = |x: f32, y: f32| -> Operation {
        Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), x.into(), y.into()],
        )
    };
    let td = |dx: f32, dy: f32| -> Operation { Operation::new("TD", vec![dx.into(), dy.into()]) };

    // Replicate exact MS Word coordinates from `moljpa_watermark.pdf`:
    // Line 1: `नेपाल बनेको`
    //   `न` at x=55.944, `े` at x=61.944 (y-0.12), `पाल` at x=61.824 (< 61.944!)
    //   `ब` + `न` + `े` (x+6.0) then `-0.24 0.12 TD` + `क` + `ो`
    // Line 2: `हुनेछन् असुल`
    //   `ह` + `ु` (6.0, -0.36) then `-0.36 0.36 TD` + `न` + `े` + `छ` + `न` + `्` (6.6, 0.12)
    //   space, then `अ` + `स` + `ु` (7.32, 0.12) then `-0.72 -0.12 TD` + `ल`
    // Line 3: `गरिनेछ` with standalone pre-base `ि` between `ग` and `र` (must NOT attach to `ग`!)
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F3".into(), 9.96f32.into()]),
        // Line 1: नेपाल
        tm(55.944, 700.0),
        tj(&[gid('न')]),
        td(6.0, -0.12),
        tj(&[g_e]),
        tm(61.824, 700.0),
        tj(&[gid('प'), gid('ा'), gid('ल'), g_sp]),
        // बनेको
        tm(90.0, 700.0),
        tj(&[gid('ब')]),
        td(6.12, 0.0),
        tj(&[gid('न')]),
        td(6.0, -0.12),
        tj(&[g_e]),
        td(-0.24, 0.12),
        tj(&[gid('क')]),
        td(6.0, 0.0),
        tj(&[gid('ो')]),
        // Line 2: हुनेछन् असुल
        tm(55.944, 670.0),
        tj(&[gid('ह')]),
        td(6.0, -0.36),
        tj(&[g_u]),
        td(-0.36, 0.36),
        tj(&[gid('न')]),
        td(6.0, -0.12),
        tj(&[g_e]),
        td(-0.24, 0.12),
        tj(&[gid('छ')]),
        td(6.0, 0.0),
        tj(&[gid('न')]),
        td(6.6, 0.12),
        tj(&[g_hal]),
        td(-0.6, -0.12),
        tj(&[g_sp]),
        td(3.3, 0.0),
        tj(&[gid('अ')]),
        td(6.5, 0.0),
        tj(&[gid('स')]),
        td(7.32, 0.12),
        tj(&[g_u]),
        td(-0.72, -0.12),
        tj(&[gid('ल')]),
        // Line 3: गरिनेछ (standalone pre-base `ि` between `ग` and `र`)
        tm(55.944, 640.0),
        tj(&[gid('ग')]),
        td(6.48, 0.0),
        tj(&[gid('ि')]),
        td(2.28, 0.0),
        tj(&[gid('र')]),
        td(4.8, 0.0),
        tj(&[gid('न')]),
        td(6.0, -0.12),
        tj(&[g_e]),
        td(-0.24, 0.12),
        tj(&[gid('छ')]),
        Operation::new("ET", vec![]),
    ];

    let content = Content { operations: ops };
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

    let mut pdf = Vec::new();
    doc.save_to(&mut pdf).expect("save combining-mark PDF");

    let ext = extract_document_from_bytes(&pdf, None).expect("extract combining-mark PDF");
    assert_eq!(ext.page_count, 1);
    let blocks = &ext.pages[0].blocks;
    assert_eq!(blocks.len(), 3, "got blocks: {:?}", blocks.iter().map(|b| &b.transcoded_text).collect::<Vec<_>>());
    assert_eq!(blocks[0].transcoded_text, "नेपाल बनेको");
    assert_eq!(blocks[1].transcoded_text, "हुनेछन् असुल");
    assert_eq!(blocks[2].transcoded_text, "गरिनेछ");
}

#[test]
fn safe_kalimati_normalization_preserves_valid_verbs_and_respects_zwnj() {
    use akshar_pdf::normalize_kalimati_devanagari_safe;

    // Clean-Unicode 2-consonant Nepali verbs/imperatives ending in `<top_matra> + र्`
    // must NOT be mangled by heuristic Pass 5.
    for valid in ["बेहोर्", "निचोर्", "चिथोर्", "नहेर्", "नफेर्"] {
        assert_eq!(
            normalize_kalimati_devanagari_safe(valid),
            valid,
            "clean Unicode Nepali word `{valid}` was corrupted"
        );
    }

    // Visual-order `PRE_I_MARK` (`\u{E03F}`) and `REPH_MARK` (`\u{E052}`) must NOT cross
    // explicit `ZWNJ` (`U+200C`).
    assert_eq!(
        normalize_kalimati_devanagari_safe("\u{E03F}क्\u{200C}त"),
        "कि\u{094D}\u{200C}त",
        "PRE_I_MARK must not cross ZWNJ"
    );
    assert_eq!(
        normalize_kalimati_devanagari_safe("क्\u{200C}त\u{E052}"),
        "क्\u{200C}र्त",
        "REPH_MARK must not cross ZWNJ"
    );
}

