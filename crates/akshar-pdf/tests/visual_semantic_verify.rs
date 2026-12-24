use akshar_pdf::{
    AksharaErrorKind, AksharaErrorTaxonomy, EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode,
    VisualReportStatus, VisualVerdict, VisualVerifyConfig, classify_akshara_errors,
    compare_block_visual_against_text, export_unicode_pdf, extract_document_from_bytes,
    semantic_text_similarity, verify_document_visually,
};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::path::PathBuf;
use std::sync::Arc;

fn load_repo_fonts() -> EmbeddedFontBytes {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    EmbeddedFontBytes {
        devanagari_regular: Arc::new(
            std::fs::read(root.join("NotoSansDevanagari-Regular.ttf"))
                .expect("read NotoSansDevanagari-Regular.ttf"),
        ),
        devanagari_bold: Arc::new(
            std::fs::read(root.join("NotoSansDevanagari-Bold.ttf"))
                .expect("read NotoSansDevanagari-Bold.ttf"),
        ),
        latin_regular: Arc::new(
            std::fs::read(root.join("NotoSans-Regular.ttf")).expect("read NotoSans-Regular.ttf"),
        ),
        latin_bold: Arc::new(
            std::fs::read(root.join("NotoSans-Bold.ttf")).expect("read NotoSans-Bold.ttf"),
        ),
    }
}

fn build_unicode_nepali_sample_pdf(lines: &[&str], fonts: &EmbeddedFontBytes) -> Vec<u8> {
    let blocks: Vec<ExportPdfBlock> = lines
        .iter()
        .map(|&line| ExportPdfBlock::simple(1, line.to_string(), None))
        .collect();
    export_unicode_pdf("visual-sample", &blocks, ExportPdfMode::Nepali, fonts)
        .expect("export sample unicode PDF")
}

#[test]
fn visual_verify_clean_nepali_and_mixed_english_pdf_passes_with_high_fidelity() {
    let fonts = load_repo_fonts();
    let lines = [
        "नेपाल सरकार — सार्वजनिक प्रशासन तथा कानून मन्त्रालय",
        "उत्प्रेषणयुक्त परमादेश एवं रजिष्ट्रेशन शर्तहरू कार्यान्वयन",
        "आर्थिक ऐन, २०८२ · Writ No. 079-WO-1024 · Core Capital: 8.50%",
        "थियो । उपाध्यक्ष विष्णु पौडेलसहित पार्टी सचिवालयका बहुमत सदस्य नेतृत्व परिवर्तनको पक्षमा थिए ।",
    ];
    let pdf = build_unicode_nepali_sample_pdf(&lines, &fonts);

    let cfg = VisualVerifyConfig {
        dpi: 180.0,
        include_diff_pngs: true,
        ..VisualVerifyConfig::default()
    };
    let report = verify_document_visually(&pdf, &fonts, &cfg).expect("visual verify");

    assert_eq!(report.evaluated_pages, 1);
    assert_eq!(report.status, VisualReportStatus::Pass);
    assert!(report.evaluated_blocks >= 4, "got {}", report.evaluated_blocks);
    assert_eq!(
        report.failed_blocks, 0,
        "Expected 0 failed blocks on clean PDF, got report: {report:#?}"
    );
    let mean = report.mean_visual_score.expect("mean score present");
    assert!(
        mean >= 0.85,
        "Expected high mean visual score >= 0.85 on clean PDF, got {mean:.3}"
    );
    // Verify diff strip PNGs are valid PNG headers
    for blk in &report.pages[0].blocks {
        let png = blk.diff_strip_png.as_ref().expect("diff strip PNG generated");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}

#[test]
fn visual_verify_catches_missing_word_spaces_issue5_style_corruption() {
    let fonts = load_repo_fonts();
    let orig_line =
        "थियो । उपाध्यक्ष विष्णु पौडेलसहित पार्टी सचिवालयका बहुमत सदस्य नेतृत्व परिवर्तनको पक्षमा थिए ।";
    let pdf = build_unicode_nepali_sample_pdf(&[orig_line], &fonts);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract");
    let blk = extracted.pages[0]
        .blocks
        .iter()
        .find(|b| b.transcoded_text.contains("उपाध्यक्ष"))
        .expect("find target Nepali block");
    let cfg = VisualVerifyConfig::default();

    let clean = compare_block_visual_against_text(
        &pdf,
        1,
        blk.bbox,
        orig_line,
        blk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("clean compare");

    // Simulate Issue #5: all word spaces stripped
    let spaceless = orig_line.replace(' ', "");
    let broken = compare_block_visual_against_text(
        &pdf,
        1,
        blk.bbox,
        &spaceless,
        blk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("spaceless compare");

    assert_eq!(clean.verdict, VisualVerdict::Pass, "clean={clean:#?}");
    assert_eq!(
        broken.verdict,
        VisualVerdict::Fail,
        "Spaceless text MUST fail visual comparison: broken={broken:#?}"
    );
    assert!(
        broken.word_gap_score < 0.35,
        "Expected word_gap_score < 0.35 when all spaces are missing, got {:.3}",
        broken.word_gap_score
    );
    assert!(
        broken
            .flags
            .iter()
            .any(|f| f.starts_with("word_spacing_mismatch")),
        "Expected word_spacing_mismatch flag, got {:?}",
        broken.flags
    );
    assert!(
        clean.visual_score - broken.visual_score >= 0.40,
        "Expected large score separation: clean={:.3} vs broken={:.3}",
        clean.visual_score,
        broken.visual_score
    );
}

#[test]
fn visual_verify_catches_poisoned_cmap_scrambled_matras_untranscoded_preeti_and_truncation() {
    let fonts = load_repo_fonts();
    let orig_line = "नेपाल सरकारको आर्थिक ऐन २०८२ कार्यान्वयन निर्देशिका";
    let pdf = build_unicode_nepali_sample_pdf(&[orig_line], &fonts);
    let extracted = extract_document_from_bytes(&pdf, None).expect("extract");
    let blk = extracted.pages[0]
        .blocks
        .iter()
        .find(|b| b.transcoded_text.contains("कार्यान्वयन"))
        .expect("find target Nepali block");
    let cfg = VisualVerifyConfig::default();

    let clean = compare_block_visual_against_text(
        &pdf,
        1,
        blk.bbox,
        orig_line,
        blk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("clean");
    assert!(clean.visual_score >= 0.85, "clean={clean:#?}");

    // 1. Poisoned MS-Word Kalimati CMap (missing letters + wrong conjuncts like क्ष)
    let poisoned = compare_block_visual_against_text(
        &pdf,
        1,
        blk.bbox,
        "नपाले सरक रको आर्थि क्षन २०८२ कायान्वयन निदशिका",
        blk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("poisoned");
    assert!(
        poisoned.visual_score < clean.visual_score - 0.12,
        "Poisoned CMap output must score significantly below clean: clean={:.3}, poisoned={:.3}",
        clean.visual_score,
        poisoned.visual_score
    );

    // 2. Untranscoded Preeti ASCII leaked straight into Unicode output
    let raw_preeti = compare_block_visual_against_text(
        &pdf,
        1,
        blk.bbox,
        "g]kfn ;/sf/sf] cfly{s P]g @)*@ sfof{Gjog lgb]{lzsf",
        blk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("raw_preeti");
    assert_eq!(
        raw_preeti.verdict,
        VisualVerdict::Fail,
        "Untranscoded Preeti ASCII must fail visual verification: {raw_preeti:#?}"
    );

    // 3. Severe truncation / dropped clause
    let truncated = compare_block_visual_against_text(
        &pdf,
        1,
        blk.bbox,
        "नेपाल सरकारको",
        blk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("truncated");
    assert_eq!(
        truncated.verdict,
        VisualVerdict::Fail,
        "Truncated line must fail visual verification: {truncated:#?}"
    );
    assert!(
        truncated.flags.iter().any(|f| f == "length_mismatch"),
        "Expected length_mismatch flag, got {:?}",
        truncated.flags
    );

    // 4. Devanagari digits swapped to ASCII digits (२०८२ -> 2082)
    let digit_pdf = build_unicode_nepali_sample_pdf(&["मिति २०८२/०४/१५ गते"], &fonts);
    let digit_ext = extract_document_from_bytes(&digit_pdf, None).expect("extract digits");
    let dblk = digit_ext.pages[0]
        .blocks
        .iter()
        .find(|b| b.transcoded_text.contains("२०८२"))
        .expect("find digit Nepali block");
    let exact_digits = compare_block_visual_against_text(
        &digit_pdf,
        1,
        dblk.bbox,
        "मिति २०८२/०४/१५ गते",
        dblk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("exact digits");
    let ascii_digits = compare_block_visual_against_text(
        &digit_pdf,
        1,
        dblk.bbox,
        "मिति 2082/04/15 गते",
        dblk.style.bold,
        &fonts,
        &cfg,
    )
    .expect("ascii digits");
    assert!(
        exact_digits.visual_score > ascii_digits.visual_score + 0.08,
        "Exact Devanagari digits ({:.3}) should visually beat swapped ASCII digits ({:.3})",
        exact_digits.visual_score,
        ascii_digits.visual_score
    );
}

#[test]
fn semantic_text_similarity_handles_human_reading_tolerances_and_flags_defects() {
    // 1. Harmless punctuation spacing / dash style differences -> 1.0 semantic parity
    let same = semantic_text_similarity(
        "नेपाल सरकार — आर्थिक ऐन, २०८२ ।",
        "नेपाल सरकार - आर्थिक ऐन, २०८२।",
    );
    assert!(
        (same.semantic_score - 1.0).abs() < 1e-5,
        "Harmless punctuation style should score 1.0, got {same:#?}"
    );
    assert!(!same.missing_space_suspected);
    assert!(!same.digit_script_mismatch);

    // 2. Missing spaces detected even when characters match 100% spaceless
    let fused = semantic_text_similarity(
        "उपाध्यक्ष विष्णु पौडेलसहित पार्टी सचिवालयका बहुमत सदस्य थिए ।",
        "उपाध्यक्षविष्णुपौडेलसहितपार्टीसचिवालयकाबहुमतसदस्यथिए।",
    );
    assert!(fused.missing_space_suspected, "got {fused:#?}");
    assert!(fused.spaceless_char_similarity > 0.98);
    assert!(fused.word_similarity < 0.20);

    // 3. Devanagari vs ASCII digit script swap flagged
    let digit_swap = semantic_text_similarity("आर्थिक ऐन, २०८२", "आर्थिक ऐन, 2082");
    assert!(digit_swap.digit_script_mismatch, "got {digit_swap:#?}");

    // 4. Scrambled matras / poisoned letters reduce semantic score below human-acceptable threshold
    let scrambled = semantic_text_similarity("नेपाल सरकार आर्थिक ऐन", "नपाले सरक र आर्थि क्षन");
    assert!(
        scrambled.semantic_score < 0.65,
        "Scrambled text should fail semantic threshold, got {scrambled:#?}"
    );
}

fn build_blank_one_page_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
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
    doc.save_to(&mut out).expect("save blank 1-page PDF");
    out
}

#[test]
fn visual_verify_rejects_out_of_range_pages_and_marks_blank_pdf_not_evaluated() {
    let fonts = load_repo_fonts();

    // Positive control: 1-page Nepali fixture passes with --pages 1
    let positive_pdf = build_unicode_nepali_sample_pdf(
        &["नेपाल सरकार — सार्वजनिक प्रशासन तथा कानून मन्त्रालय"],
        &fonts,
    );
    let ok_cfg = VisualVerifyConfig {
        pages: Some(vec![1]),
        ..VisualVerifyConfig::default()
    };
    let ok_report = verify_document_visually(&positive_pdf, &fonts, &ok_cfg)
        .expect("page 1 on 1-page PDF should succeed");
    assert_eq!(ok_report.status, VisualReportStatus::Pass);
    assert!(ok_report.evaluated_blocks > 0);
    assert!(ok_report.mean_visual_score.is_some_and(|s| s >= 0.85));

    // Out-of-range single page (--pages 2 on 1-page PDF) must return Err
    let oob_single = verify_document_visually(
        &positive_pdf,
        &fonts,
        &VisualVerifyConfig {
            pages: Some(vec![2]),
            ..VisualVerifyConfig::default()
        },
    );
    let err_single = oob_single.expect_err("page 2 on 1-page PDF must fail");
    assert!(
        err_single.to_string().contains("out of range"),
        "unexpected error: {err_single}"
    );

    // Out-of-range in a mixed list (--pages 1,2 on 1-page PDF) must ALSO return Err
    let oob_mixed = verify_document_visually(
        &positive_pdf,
        &fonts,
        &VisualVerifyConfig {
            pages: Some(vec![1, 2]),
            ..VisualVerifyConfig::default()
        },
    );
    let err_mixed = oob_mixed.expect_err("mixed page list [1, 2] on 1-page PDF must fail");
    assert!(
        err_mixed.to_string().contains("out of range"),
        "unexpected error: {err_mixed}"
    );

    // Blank / image-only 1-page PDF must report NotEvaluated with None scores (never 1.0 / Pass)
    let blank_pdf = build_blank_one_page_pdf();
    let blank_report = verify_document_visually(&blank_pdf, &fonts, &VisualVerifyConfig::default())
        .expect("blank PDF produces NotEvaluated report");
    assert_eq!(blank_report.evaluated_blocks, 0);
    assert_eq!(blank_report.status, VisualReportStatus::NotEvaluated);
    assert_eq!(blank_report.mean_visual_score, None);
    assert_eq!(blank_report.min_visual_score, None);
    assert_eq!(blank_report.pages.len(), 1);
    assert_eq!(blank_report.pages[0].status, VisualReportStatus::NotEvaluated);
    assert_eq!(blank_report.pages[0].mean_visual_score, None);
}

fn assert_taxonomy_invariant(tax: &AksharaErrorTaxonomy) {
    let sum: usize = tax.as_ordered_pairs().into_iter().map(|(_, c)| c).sum();
    assert_eq!(sum, tax.total_edits, "bucket sum must equal total_edits: {tax:?}");
    if tax.total_edits == 0 {
        assert_eq!(tax.dominant_kind, None);
    } else {
        assert!(tax.dominant_kind.is_some());
    }
}

#[test]
fn akshara_error_taxonomy_classifies_all_devanagari_failure_buckets() {
    // 1. Clean identical text
    let clean = classify_akshara_errors("नेपाल सरकार २०८२", "नेपाल सरकार २०८२");
    assert_eq!(clean.total_edits, 0);
    assert_eq!(clean.dominant_kind, None);
    assert_taxonomy_invariant(&clean);

    // 2. Whitespace fusion / split
    let ws = classify_akshara_errors("उपाध्यक्ष विष्णु पौडेलसहित पार्टी", "उपाध्यक्षविष्णुपौडेलसहितपार्टी");
    assert_eq!(ws.dominant_kind, Some(AksharaErrorKind::WhitespaceSplit));
    assert!(ws.whitespace_split >= 3);
    assert_taxonomy_invariant(&ws);

    // 3. Matra substitution (ि vs ी)
    let matra = classify_akshara_errors("दिन", "दीन");
    assert_eq!(matra.dominant_kind, Some(AksharaErrorKind::MatraOrder));
    assert_eq!(matra.matra_order, 1);
    assert_taxonomy_invariant(&matra);

    // 4. Conjunct / halant drop (क्त -> कत)
    let conj = classify_akshara_errors("भक्तपुर", "भकतपुर");
    assert_eq!(conj.dominant_kind, Some(AksharaErrorKind::ConjunctHalant));
    assert_eq!(conj.conjunct_halant, 1);
    assert_taxonomy_invariant(&conj);

    // 5. Reph / subscript ra drop, migration & transposition (कार्य -> काय, क्रम -> कम, कार्य -> कायर्, र् -> ्र)
    let reph = classify_akshara_errors("कार्य", "काय");
    assert_eq!(reph.dominant_kind, Some(AksharaErrorKind::RephR));
    assert!(reph.reph_r >= 2);
    assert_taxonomy_invariant(&reph);

    let sub_ra = classify_akshara_errors("क्रम", "कम");
    assert_eq!(sub_ra.dominant_kind, Some(AksharaErrorKind::RephR));
    assert_eq!(sub_ra.reph_r, 2);
    assert_taxonomy_invariant(&sub_ra);

    let reph_move = classify_akshara_errors("कार्य", "कायर्");
    assert_eq!(reph_move.dominant_kind, Some(AksharaErrorKind::RephR));
    assert_eq!(reph_move.reph_r, 2);
    assert_eq!(reph_move.consonant_vowel, 0);
    assert_taxonomy_invariant(&reph_move);

    let reph_trans = classify_akshara_errors("र्", "्र");
    assert_eq!(reph_trans.dominant_kind, Some(AksharaErrorKind::RephR));
    assert_eq!(reph_trans.transpositions, 1);
    assert_taxonomy_invariant(&reph_trans);

    // Halant-free 'र' transpositions must NOT be misclassified as RephR
    let ri_trans = classify_akshara_errors("रि", "िर");
    assert_eq!(ri_trans.dominant_kind, Some(AksharaErrorKind::MatraOrder));
    assert_eq!(ri_trans.reph_r, 0);
    assert_taxonomy_invariant(&ri_trans);

    let kara_trans = classify_akshara_errors("कर", "रक");
    assert_eq!(kara_trans.dominant_kind, Some(AksharaErrorKind::ConsonantVowel));
    assert_eq!(kara_trans.reph_r, 0);
    assert_taxonomy_invariant(&kara_trans);

    // 6. Nukta / anusvara / visarga (दुःख -> दुख, संसार -> ससार)
    let nukta = classify_akshara_errors("दुःख संसार", "दुख ससार");
    assert_eq!(nukta.dominant_kind, Some(AksharaErrorKind::NuktaBindu));
    assert_eq!(nukta.nukta_bindu, 2);
    assert_taxonomy_invariant(&nukta);

    // 7. Digit script mismatch (२०८२ -> 2082)
    let digits = classify_akshara_errors("२०८२", "2082");
    assert_eq!(digits.dominant_kind, Some(AksharaErrorKind::DigitScript));
    assert_eq!(digits.digit_script, 4);
    assert_taxonomy_invariant(&digits);

    // 8. Latin mistranscode (English-as-Preeti style; unmatched ASCII letter in Devanagari context)
    let latin = classify_akshara_errors("Nepal", "लभउब");
    assert_eq!(latin.dominant_kind, Some(AksharaErrorKind::LatinMistranscode));
    assert_eq!(latin.latin_mistranscode, 5);
    assert_taxonomy_invariant(&latin);

    // Devanagari abbreviation sign '॰' (U+0970) vs ASCII '.' is PunctuationOther, not LatinMistranscode
    let abbr = classify_akshara_errors("दफा नं॰ ५", "दफा नं. ५");
    assert_eq!(abbr.dominant_kind, Some(AksharaErrorKind::PunctuationOther));
    assert_eq!(abbr.latin_mistranscode, 0);
    assert_taxonomy_invariant(&abbr);

    // Tie-breaking prioritizes structural Devanagari buckets over PunctuationOther
    let tied = classify_akshara_errors("दिन?", "दीन!");
    assert_eq!(tied.matra_order, 1);
    assert_eq!(tied.punctuation_other, 1);
    assert_eq!(tied.dominant_kind, Some(AksharaErrorKind::MatraOrder));
    assert_taxonomy_invariant(&tied);

    // 9. Core consonant mismatch
    let cons = classify_akshara_errors("कमल", "गगल");
    assert_eq!(cons.dominant_kind, Some(AksharaErrorKind::ConsonantVowel));
    assert_eq!(cons.consonant_vowel, 2);
    assert_taxonomy_invariant(&cons);

    // 10. SemanticTextSimilarity wires taxonomy seamlessly & supports legacy serde without field
    let sim = semantic_text_similarity("दिन", "दीन");
    assert_eq!(sim.error_taxonomy, matra);
    let legacy_json = r#"{
        "char_similarity": 1.0,
        "word_similarity": 1.0,
        "spaceless_char_similarity": 1.0,
        "semantic_score": 1.0,
        "missing_space_suspected": false,
        "digit_script_mismatch": false
    }"#;
    let decoded: akshar_pdf::SemanticTextSimilarity =
        serde_json::from_str(legacy_json).expect("legacy SemanticTextSimilarity JSON decodes");
    assert_eq!(decoded.error_taxonomy, AksharaErrorTaxonomy::default());

    // 11. Merge additivity
    let mut merged = AksharaErrorTaxonomy::default();
    merged.merge(&matra);
    merged.merge(&conj);
    merged.merge(&digits);
    assert_eq!(merged.total_edits, 6);
    assert_eq!(merged.dominant_kind, Some(AksharaErrorKind::DigitScript));
    assert_taxonomy_invariant(&merged);

    // 12. >512-char chunked OSA preserves reorderings, 1× substitutions, and RephR
    let long_a = "नेपाल सरकार ".repeat(60);
    let long_b = format!("{long_a} २०८२");
    let big = classify_akshara_errors(&long_a, &long_b);
    assert_eq!(big.digit_script, 4);
    assert_taxonomy_invariant(&big);

    let scrambled_b = "नपाले सरकार ".repeat(60);
    let big_scramble = classify_akshara_errors(&long_a, &scrambled_b);
    assert_eq!(big_scramble.dominant_kind, Some(AksharaErrorKind::MatraOrder));
    assert!(big_scramble.matra_order >= 60);
    assert_taxonomy_invariant(&big_scramble);

    let long_sub_a = format!("{long_a}२०८२");
    let long_sub_b = format!("{long_a}2082");
    let big_sub = classify_akshara_errors(&long_sub_a, &long_sub_b);
    assert_eq!(big_sub.digit_script, 4, "must count 1x substitutions, not 2x");
    assert_eq!(big_sub.total_edits, 4);
    assert_taxonomy_invariant(&big_sub);

    let long_reph_a = "कार्य प्रगति ".repeat(55);
    let long_reph_b = "कायर् प्रगति ".repeat(55);
    let big_reph = classify_akshara_errors(&long_reph_a, &long_reph_b);
    assert_eq!(big_reph.dominant_kind, Some(AksharaErrorKind::RephR));
    assert!(big_reph.reph_r >= 55);
    assert_taxonomy_invariant(&big_reph);

    // Regression tests from Carbon re-audit:
    // (a) No false-positive RephR on unrelated same-side consonant Del+Ins across two words
    let no_fp_reph = classify_akshara_errors("धर्म शर्म", "धर् शर्मम");
    assert_eq!(no_fp_reph.reph_r, 0, "unrelated Del+Ins must not trigger RephR");
    assert_eq!(no_fp_reph.consonant_vowel, 2);
    assert_taxonomy_invariant(&no_fp_reph);

    // (b) Drift-invariant RephR detection even after >= 3 fused spaces earlier in the string
    let drifted_reph = classify_akshara_errors(
        "उपाध्यक्ष विष्णु पौडेल सहित कार्य",
        "उपाध्यक्षविष्णुपौडेलसहित कायर्",
    );
    assert_eq!(drifted_reph.reph_r, 2);
    assert_eq!(drifted_reph.whitespace_split, 3);
    assert_taxonomy_invariant(&drifted_reph);

    // (c) No slice panic when rem_a / rem_b < 0.25 with whitespace only in an earlier chunk
    let asym_a = format!("नेपाल {}", "क".repeat(94));
    let asym_b = "ख ".repeat(1000);
    let asym_tax = classify_akshara_errors(&asym_a, &asym_b);
    assert_taxonomy_invariant(&asym_tax);

    // (d) Single edit near 512-char boundary stays localized (no 221-edit desync)
    let long_boundary_a: Vec<char> = format!(
        "{} {} {} {}",
        "क".repeat(400),
        "ख".repeat(108),
        "ग".repeat(100),
        "घ".repeat(100)
    )
    .chars()
    .collect();
    let mut long_boundary_b = long_boundary_a.clone();
    let pos = long_boundary_a
        .iter()
        .enumerate()
        .skip(490)
        .find_map(|(idx, &c)| (c == ' ').then_some(idx))
        .expect("space near boundary");
    long_boundary_b[pos] = 'क';
    let boundary_str_a: String = long_boundary_a.iter().collect();
    let boundary_str_b: String = long_boundary_b.iter().collect();
    let boundary_tax = classify_akshara_errors(&boundary_str_a, &boundary_str_b);
    assert_eq!(boundary_tax.total_edits, 1);
    assert_eq!(boundary_tax.dominant_kind, Some(AksharaErrorKind::WhitespaceSplit));
    assert_taxonomy_invariant(&boundary_tax);
}

#[test]
fn chunked_osa_repeated_word_and_drift_regression() {
    // Regression reported from PR #65: repeated `" नेपाल"` across the 512-char chunk boundary
    // must align to the nearest matching anchor (2 edits), not cross-align (82 edits).
    let a = format!("क{} नेपाल {} नेपाल {}ख", "त".repeat(469), "ग".repeat(33), "प".repeat(100));
    let b = format!("म{} नेपाल {} नेपाल {}भ", "त".repeat(469), "ग".repeat(33), "प".repeat(100));
    let tax = classify_akshara_errors(&a, &b);
    assert_eq!(tax.total_edits, 2, "expected 2 edits, got {tax:?}");
    assert_eq!(tax.consonant_vowel, 2);
    assert_taxonomy_invariant(&tax);

    // Same repeated word with identical 32+ char context on both sides still picks nearest anchor.
    let dup_ctx_a = format!(
        "क{} नेपाल {} नेपाल {}ख",
        "त".repeat(469),
        "ग".repeat(33),
        "ग".repeat(33)
    );
    let dup_ctx_b = format!(
        "म{} नेपाल {} नेपाल {}भ",
        "त".repeat(469),
        "ग".repeat(33),
        "ग".repeat(33)
    );
    let dup_tax = classify_akshara_errors(&dup_ctx_a, &dup_ctx_b);
    assert_eq!(dup_tax.total_edits, 2, "expected 2 edits, got {dup_tax:?}");
    assert_taxonomy_invariant(&dup_tax);

    // Deleted second occurrence of repeated word across the boundary must align first-to-first (0 drift).
    let del_occ_a = format!("क{} नेपाल {} नेपाल {}ख", "त".repeat(469), "ग".repeat(33), "प".repeat(100));
    let del_occ_b = format!("म{} नेपाल {} {}भ", "त".repeat(469), "ग".repeat(33), "प".repeat(100));
    let del_occ_tax = classify_akshara_errors(&del_occ_a, &del_occ_b);
    // 2 subs (`क`->`म`, `ख`->`भ`) + 6 deleted chars (`" नेपाल"`) = 8 edits
    assert_eq!(
        del_occ_tax.total_edits, 8,
        "expected 8 edits when deleting repeated word, got {del_occ_tax:?}"
    );
    assert_taxonomy_invariant(&del_occ_tax);

    // Genuine insertion drift (+30 chars inserted before repeated words spanning 512-char boundary).
    let ins_drift_a = format!("क{} नेपाल {} नेपाल {}ख", "त".repeat(469), "ग".repeat(33), "प".repeat(100));
    let ins_drift_b = format!(
        "म{}{} नेपाल {} नेपाल {}भ",
        "ज".repeat(30),
        "त".repeat(469),
        "ग".repeat(33),
        "प".repeat(100)
    );
    let ins_drift_tax = classify_akshara_errors(&ins_drift_a, &ins_drift_b);
    assert_eq!(
        ins_drift_tax.total_edits, 32,
        "expected 32 edits (30 ins + 2 sub), got {ins_drift_tax:?}"
    );
    assert_taxonomy_invariant(&ins_drift_tax);

    // Genuine deletion drift (-30 chars deleted before repeated words spanning 512-char boundary).
    let del_drift_a = format!(
        "क{}{} नेपाल {} नेपाल {}ख",
        "ज".repeat(30),
        "त".repeat(469),
        "ग".repeat(33),
        "प".repeat(100)
    );
    let del_drift_b = format!("म{} नेपाल {} नेपाल {}भ", "त".repeat(469), "ग".repeat(33), "प".repeat(100));
    let del_drift_tax = classify_akshara_errors(&del_drift_a, &del_drift_b);
    assert_eq!(
        del_drift_tax.total_edits, 32,
        "expected 32 edits (30 del + 2 sub), got {del_drift_tax:?}"
    );
    assert_taxonomy_invariant(&del_drift_tax);

    // Zero-net-drift (+20 ins before boundary, -20 del after boundary): tie in drift must
    // break on longer local context match (`ext`), keeping repeated words aligned.
    let zero_net_a = format!(
        "क{} नेपाल {} नेपाल {}{}ख",
        "त".repeat(469),
        "ग".repeat(33),
        "प".repeat(80),
        "ज".repeat(20),
    );
    let zero_net_b = format!(
        "म{}{} नेपाल {} नेपाल {}भ",
        "ज".repeat(20),
        "त".repeat(469),
        "ग".repeat(33),
        "प".repeat(80),
    );
    let zero_net_tax = classify_akshara_errors(&zero_net_a, &zero_net_b);
    assert_eq!(
        zero_net_tax.total_edits, 42,
        "expected 42 edits (20 ins + 20 del + 2 sub), got {zero_net_tax:?}"
    );
    assert_taxonomy_invariant(&zero_net_tax);

    // Single typo right after the second identical repeated word must not jump back to the
    // clean first copy (nearest drift=0 beats longer match at drift=40).
    let typo_a = format!(
        "क{} नेपाल {} नेपाल {}ख",
        "त".repeat(469),
        "ग".repeat(33),
        "ग".repeat(33)
    );
    let typo_b = format!(
        "म{} नेपाल {} नेपाल {}ध{}भ",
        "त".repeat(469),
        "ग".repeat(33),
        "ग".repeat(3),
        "ग".repeat(29)
    );
    let typo_tax = classify_akshara_errors(&typo_a, &typo_b);
    assert_eq!(
        typo_tax.total_edits, 3,
        "expected 3 edits (क->म, ग->ध, ख->भ), got {typo_tax:?}"
    );
    assert_taxonomy_invariant(&typo_tax);
}

#[test]
fn patience_hirschberg_and_taxonomy_carbon_regressions() {
    use akshar_pdf::semantic_text_similarity;

    // [C1] Cascading multi-chunk drift > 48 chars (60-char header insertion on ~2,000-char page
    // with recurring legal phrases every ~60 chars).
    let clauses: String = (0..30)
        .map(|i| format!("दफा {i} नेपाल सरकार को निर्णय रहेको छ। "))
        .collect();
    let c1_a = format!("क {clauses} ख");
    let c1_b = format!("म {} {clauses} भ", "ज".repeat(60));
    let c1_tax = classify_akshara_errors(&c1_a, &c1_b);
    // 60 ins + 1 space + 2 sub = 63 edits (must NOT cascade to 400+ phantom edits)
    assert_eq!(c1_tax.total_edits, 63, "C1 cascading drift: {c1_tax:?}");
    assert_taxonomy_invariant(&c1_tax);

    // [C2] Pure +30 insertion drift on a ~1,600-char page with unique tail words.
    let glyphs = [
        'क', 'ख', 'ग', 'घ', 'ङ', 'च', 'छ', 'ज', 'झ', 'ञ', 'ट', 'ठ', 'ड', 'ढ', 'ण',
    ];
    let mut unique_tail = String::new();
    for c1 in glyphs {
        for c2 in glyphs {
            unique_tail.push_str(&format!(" {c1}{c2}तप"));
        }
    }
    let c2_a = format!("क{} नेपाल {} नेपाल {}ख", "त".repeat(440), "ग".repeat(23), unique_tail);
    let c2_b = format!(
        "म{}{} नेपाल {} नेपाल {}भ",
        "ज".repeat(30),
        "त".repeat(440),
        "ग".repeat(23),
        unique_tail
    );
    let c2_tax = classify_akshara_errors(&c2_a, &c2_b);
    assert_eq!(c2_tax.total_edits, 32, "C2 +30 drift on 1.6k page: {c2_tax:?}");
    assert_taxonomy_invariant(&c2_tax);

    // [C3] Local zero-net-drift N=21 > spacing/2=20.
    let c3_a = format!(
        "क{} नेपाल {} नेपाल {}{}ख",
        "त".repeat(469),
        "ग".repeat(33),
        "प".repeat(80),
        "ज".repeat(21)
    );
    let c3_b = format!(
        "म{}{} नेपाल {} नेपाल {}भ",
        "ज".repeat(21),
        "त".repeat(469),
        "ग".repeat(33),
        "प".repeat(80)
    );
    let c3_tax = classify_akshara_errors(&c3_a, &c3_b);
    assert_eq!(c3_tax.total_edits, 44, "C3 zero-net-drift N=21: {c3_tax:?}");
    assert_taxonomy_invariant(&c3_tax);

    // [C4] Equal-length zero-drift strings with typo inside repeated anchor near 384-char boundary.
    let c4_a = format!(
        "क{} नेपाल-{} नेपाल-{}{}ख",
        "त".repeat(369),
        "ग".repeat(33),
        "त".repeat(102),
        "प".repeat(100)
    );
    let c4_b = format!(
        "म{} नेपाल-{} मेपाल-{}{}भ",
        "त".repeat(369),
        "ग".repeat(33),
        "त".repeat(102),
        "प".repeat(100)
    );
    let c4_sim = semantic_text_similarity(&c4_a, &c4_b);
    assert_eq!(c4_sim.error_taxonomy.total_edits, 3, "C4: {c4_sim:?}");
    assert!(c4_sim.char_similarity > 0.99, "C4 char_sim: {c4_sim:?}");
    assert_taxonomy_invariant(&c4_sim.error_taxonomy);

    // [H1] Issue-#5 fused-space text > 512 chars with variable word lengths must report
    // ZERO fake ConsonantVowel/MatraOrder errors.
    let h1_a = format!(
        "{} {}",
        "यो ऐन को दफा १ र २ मा ".repeat(18),
        "उत्प्रेषणयुक्त परमादेश कार्यान्वयन ".repeat(14),
    );
    let h1_b: String = h1_a.chars().filter(|c| !c.is_whitespace()).collect();
    let h1_sim = semantic_text_similarity(&h1_a, &h1_b);
    assert_eq!(h1_sim.error_taxonomy.consonant_vowel, 0, "H1: {:?}", h1_sim.error_taxonomy);
    assert_eq!(h1_sim.error_taxonomy.matra_order, 0, "H1: {:?}", h1_sim.error_taxonomy);
    assert_eq!(h1_sim.error_taxonomy.dominant_kind, Some(AksharaErrorKind::WhitespaceSplit));
    assert!(h1_sim.spaceless_char_similarity > 0.999);
    assert_taxonomy_invariant(&h1_sim.error_taxonomy);

    // [H2] Asymmetric truncation (m = 1200+, n = ~80) must NOT smear English into Devanagari.
    let h2_prefix = "Writ No. 079-WO-1024 Core Capital ";
    let h2_a = format!("क {h2_prefix} {} ख", "नेपाल सरकार को ऐन नियम ".repeat(55));
    let h2_b = format!("म {h2_prefix} भ");
    let h2_tax = classify_akshara_errors(&h2_a, &h2_b);
    assert_eq!(h2_tax.latin_mistranscode, 0, "H2: {h2_tax:?}");
    assert_eq!(h2_tax.digit_script, 0, "H2: {h2_tax:?}");
    assert_taxonomy_invariant(&h2_tax);

    // [H5] Canonical NFC decomposition of excluded nukta code points + Narrow NBSP + Soft Hyphen.
    let nukta_sim = semantic_text_similarity("\u{095C}", "\u{0921}\u{093C}");
    assert_eq!(nukta_sim.char_similarity, 1.0, "H5 nukta: {nukta_sim:?}");
    assert_eq!(nukta_sim.error_taxonomy.total_edits, 0);
    let nnbsp_sim = semantic_text_similarity("नेपाल सरकार", "नेपाल\u{202F}सर\u{00AD}कार\u{2060}");
    assert_eq!(nnbsp_sim.char_similarity, 1.0, "H5 ws/soft-hyphen: {nnbsp_sim:?}");
    assert_eq!(nnbsp_sim.error_taxonomy.total_edits, 0);

    // [M1] Adjacent fused space must not swallow Latin or Digit substitutions.
    let m1_latin = classify_akshara_errors("क को", "gको");
    assert_eq!(m1_latin.whitespace_split, 1, "M1 latin: {m1_latin:?}");
    assert_eq!(m1_latin.latin_mistranscode, 1, "M1 latin: {m1_latin:?}");
    assert_eq!(m1_latin.consonant_vowel, 0, "M1 latin: {m1_latin:?}");
    let m1_digit = classify_akshara_errors("क को", "5को");
    assert_eq!(m1_digit.whitespace_split, 1, "M1 digit: {m1_digit:?}");
    assert_eq!(m1_digit.digit_script, 1, "M1 digit: {m1_digit:?}");

    // [M2] Shared punctuation (`:` vs visarga `ः`) must not be flagged as LatinMistranscode,
    // and distant English truncation on a bilingual page must not be flagged as LatinMistranscode.
    let m2_visarga = classify_akshara_errors("विषयः", "विषय:");
    assert_eq!(m2_visarga.latin_mistranscode, 0, "M2 visarga: {m2_visarga:?}");
    assert_eq!(m2_visarga.nukta_bindu, 1, "M2 visarga: {m2_visarga:?}");
    let m2_bilingual = classify_akshara_errors(
        "नेपाल सरकार — Government of Nepal",
        "नेपाल सरकार — Government",
    );
    assert_eq!(m2_bilingual.latin_mistranscode, 0, "M2 bilingual: {m2_bilingual:?}");

    // [M3] Eyelash-ra (`र्‍यो` vs `र्यो`) and nukta consonant reph migration (`कर्ज़` vs `कज़र्`).
    let m3_eyelash = classify_akshara_errors("गर्\u{200D}यो", "गर्यो");
    assert_eq!(m3_eyelash.reph_r, 1, "M3 eyelash-ra: {m3_eyelash:?}");
    assert_eq!(m3_eyelash.conjunct_halant, 0, "M3 eyelash-ra: {m3_eyelash:?}");
    let m3_nukta_reph = classify_akshara_errors("कर्ज़", "कज़र्");
    assert!(m3_nukta_reph.reph_r >= 2, "M3 nukta reph: {m3_nukta_reph:?}");

    // [M4] Mixed-digit line still flags digit_script_mismatch, and structural Devanagari beats
    // WhitespaceSplit on a 1-1 dominant_kind tie.
    let m4_digits = semantic_text_similarity("दफा १ उपदफा २०८२", "दफा १ उपदफा 2082");
    assert!(m4_digits.digit_script_mismatch, "M4 mixed digits: {m4_digits:?}");
    assert_eq!(m4_digits.error_taxonomy.digit_script, 4);
    let m4_tie = classify_akshara_errors("भक्तपुर नेपाल", "भकतपुरनेपाल");
    assert_eq!(m4_tie.conjunct_halant, 1, "M4 tie: {m4_tie:?}");
    assert_eq!(m4_tie.whitespace_split, 1, "M4 tie: {m4_tie:?}");
    assert_eq!(m4_tie.dominant_kind, Some(AksharaErrorKind::ConjunctHalant), "M4 tie: {m4_tie:?}");

    // [M3.3] Matra-bearing syllable reph migration (`पर्ने` <-> `पनेर्`, `कार्यालय` <-> `कायार्लय`)
    // counts as 2 RephR edits (exact parity with `कार्य` <-> `कायर्`), not 4 diagonal Subs.
    for (exp, got) in [("पर्ने", "पनेर्"), ("गर्ने", "गनेर्"), ("कार्यालय", "कायार्लय")] {
        let reph_tax = classify_akshara_errors(exp, got);
        assert_eq!(reph_tax.total_edits, 2, "M3.3 {exp}->{got}: {reph_tax:?}");
        assert_eq!(reph_tax.reph_r, 2, "M3.3 {exp}->{got}: {reph_tax:?}");
        assert_eq!(reph_tax.dominant_kind, Some(AksharaErrorKind::RephR));
        assert_taxonomy_invariant(&reph_tax);
    }
}
