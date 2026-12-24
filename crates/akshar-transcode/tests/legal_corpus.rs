use akshar_transcode::{
    lint_unicode_confidence, transcode, transcode_mixed, transcode_span,
};
use akshar_types::{LegacyFont, RegressionRecord};
use proptest::prelude::*;
use std::path::Path;

#[test]
fn legal_conjuncts_and_reph_torture_suite() {
    let cases = [
        ("pTk|]if0fo'St k/dfb]z", "उत्प्रेषणयुक्त परमादेश"),
        ("/lhi6«]zg", "रजिष्ट्रेशन"),
        ("åGåu|:t", "द्वन्द्वग्रस्त"),
        (":jfldTj", "स्वामित्व"),
        (":jLs[lt", "स्वीकृति"),
        ("l;+st{Joljd\"9", "सिंकर्तव्यविमूढ"),
        ("ls+st{Joljd\"9", "किंकर्तव्यविमूढ"),
        ("zt{x¿", "शर्तहरू"),
        ("zt{x?", "शर्तहरु"),
        ("sfof{Gjog", "कार्यान्वयन"),
        ("l:ylt", "स्थिति"),
        ("låtLo", "द्वितीय"),
        ("laqmL", "बिक्री"),
        ("plNnlvt", "उल्लिखित"),
        ("lgdf{0f", "निर्माण"),
        ("btf{", "दर्ता"),
        ("cGtu{t", "अन्तर्गत"),
        ("¿= !,@%,)))÷–", "रू. १,२५,०००/–"),
        ("?k}ofF / ¿=", "रुपैयाँ र रू."),
        // Real-world macOS/Word Preeti extended glyphs (Ð, Ç, », è, ö)
        (";Demf}tfÐkq", "सम्झौता–पत्र"),
        ("/lhi6Ç]zg", "रजिष्ट्रेशन"),
        ("/fli6Ço", "राष्ट्रिय"),
        ("a'lsè /2", "बुकिङ्ग रद्द"),
        (";Demf}tf eè", "सम्झौता भङ्ग"),
        ("cfögf] / cfög}", "आफ्नो र आफ्नै"),
        ("pNn»\\3g", "उल्लङ्घन"),
    ];

    for (raw, expected) in cases {
        let got = transcode(raw, LegacyFont::Preeti);
        assert_eq!(got, expected, "Failed legal conjunct for raw={raw:?}");
        let report = lint_unicode_confidence(&got);
        assert!(
            report.score >= 0.85,
            "Expected high confidence for {got:?}, got {:?}",
            report
        );
    }
}

#[test]
fn distinct_ru_vs_ruu_mappings_preserved() {
    assert_eq!(transcode("?", LegacyFont::Preeti), "रु");
    assert_eq!(transcode("¿", LegacyFont::Preeti), "रू");
    assert_ne!(
        transcode("?", LegacyFont::Preeti),
        transcode("¿", LegacyFont::Preeti)
    );
}

#[test]
fn mixed_legal_and_banking_clauses_preserve_english_byte_for_byte() {
    let supreme_court = "g]kfn ;jf]{Rr cbfnt Writ No. 079-WO-1024 pTk|]if0fo'St k/dfb]z";
    let sc_out = transcode_mixed(supreme_court, LegacyFont::Preeti);
    assert!(
        sc_out.contains("Writ No. 079-WO-1024"),
        "English Writ citation was mangled: {sc_out}"
    );
    assert!(
        sc_out.contains("उत्प्रेषणयुक्त परमादेश"),
        "Nepali conjunct was not transcoded: {sc_out}"
    );

    let nrb = "g]kfn /fi6« a}+s Core Capital / Tier-1 CAR: 8.50% lgb]{zg";
    let nrb_out = transcode_mixed(nrb, LegacyFont::Preeti);
    assert!(
        nrb_out.contains("Core Capital / Tier-1 CAR: 8.50%"),
        "English banking metric was mangled: {nrb_out}"
    );
    assert!(
        nrb_out.contains("नेपाल राष्ट्र बैंक"),
        "Nepali bank title was not transcoded: {nrb_out}"
    );

    let malpot = "hUufsf] If]qkmn 500.25 Sq. M. sfod u/L btf{";
    let malpot_out = transcode_mixed(malpot, LegacyFont::Preeti);
    assert!(
        malpot_out.contains("500.25 Sq. M."),
        "English area unit was mangled: {malpot_out}"
    );
    assert!(
        malpot_out.contains("दर्ता"),
        "Nepali deed clause was not transcoded: {malpot_out}"
    );
}

#[test]
fn obfuscated_font_span_preserves_pure_english_citations() {
    let citations = [
        "Writ No. 079-WO-1024",
        "Core Capital / Tier-1 CAR: 8.50%",
        "500.25 Sq. M.",
    ];
    for c in citations {
        let (out, res, _) = transcode_span(c, "F1", None, None);
        assert_eq!(out, c, "Pure English citation changed under F1: {res:?}");
        assert_eq!(res.font, LegacyFont::Latin);
    }
}

#[test]
fn community_regressions_jsonl_passes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/community_regressions.jsonl");
    let content = std::fs::read_to_string(&path).expect("read community_regressions.jsonl");
    let mut count = 0usize;
    for (idx, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let rec: RegressionRecord = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("invalid JSONL on line {}: {e}", idx + 1));
        let font = LegacyFont::from_label(&rec.font_name).unwrap_or(LegacyFont::Preeti);
        let actual = transcode(&rec.raw_text, font);
        assert_eq!(
            actual, rec.expected_unicode,
            "Community regression #{} failed for raw={:?}",
            idx + 1,
            rec.raw_text
        );
        count += 1;
    }
    assert!(count >= 5, "expected community regression records");
}

#[test]
fn issue23_siddhi_digit_row_and_numbering_markers() {
    // ASCII digits 0-9 map directly to Devanagari ०-९ under LegacyFont::Siddhi
    assert_eq!(transcode("2082", LegacyFont::Siddhi), "२०८२");
    assert_eq!(transcode("0123456789", LegacyFont::Siddhi), "०१२३४५६७८९");
    assert_eq!(transcode("2082.03.30", LegacyFont::Siddhi), "२०८२।०३।३०");

    // Parenthesized numbering markers `(1)`..`(99)` map to `(१)`..`(९९)` cleanly
    assert_eq!(
        transcode("(1) g]kfn (12) ;<sf<", LegacyFont::Siddhi),
        "(१) नेपाल (१२) सरकार"
    );

    // `<` -> `र` remains intact and Tier-1 ABCDEE+Siddhi spans transcode digits cleanly
    let (date_out, date_res, date_rep) =
        transcode_span("2082.03.30", "ABCDEE+Siddhi", None, None);
    assert_eq!(date_res.font, LegacyFont::Siddhi);
    assert_eq!(date_out, "२०८२।०३।३०");
    assert!(!date_rep.needs_review);

    let (text_out, text_res, _) = transcode_span("(1) g]kfn ;<sf<", "ABCDEE+Siddhi", None, None);
    assert_eq!(text_res.font, LegacyFont::Siddhi);
    assert_eq!(text_out, "(१) नेपाल सरकार");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn fuzz_transcode_invariants_never_panic_or_emit_invalid_sequences(
        input in "\\PC{0,120}",
        font_idx in 0usize..7usize,
    ) {
        let fonts = [
            LegacyFont::Preeti,
            LegacyFont::Kantipur,
            LegacyFont::FontasyHimaliTt,
            LegacyFont::Sagarmatha,
            LegacyFont::Kanchan,
            LegacyFont::PcsNepali,
            LegacyFont::Siddhi,
        ];
        let font = fonts[font_idx];
        let out = transcode(&input, font);

        // Invariant 1: Never emit adjacent duplicate halants
        prop_assert!(
            !out.contains("\u{094D}\u{094D}"),
            "Duplicate halant emitted for input={:?} -> out={:?}",
            input,
            out
        );

        // Invariant 2: Never leave leading orphaned U+093F (`ि`) at word starts
        for word in out.split_whitespace() {
            prop_assert!(
                !word.starts_with('\u{093F}'),
                "Orphaned leading short-i matra in word={:?} for input={:?}",
                word,
                input
            );
        }
    }

    #[test]
    fn fuzz_latin_span_preserved_byte_for_byte(
        docket_num in 100u32..9999u32,
        pct_whole in 1u32..99u32,
        pct_frac in 0u32..99u32,
    ) {
        let span = format!("Writ No. 079-WO-{docket_num} CAR: {pct_whole}.{pct_frac:02}%");
        let (out, _, _) = transcode_span(&span, "Helvetica", None, None);
        prop_assert_eq!(out, span.clone());

        let mixed = format!("g]kfn {span} ;/sf/");
        let mixed_out = transcode_mixed(&mixed, LegacyFont::Preeti);
        prop_assert!(
            mixed_out.contains(&span),
            "Latin span {:?} not preserved in {:?}",
            span,
            mixed_out
        );
    }

    #[test]
    fn prop_english_prose_with_smart_typography_preserved_in_unseen_fonts(
        words in proptest::collection::vec(
            proptest::sample::select(vec![
                "user's",
                "company's",
                "citizens'",
                "users'",
                "It\u{2019}s",
                "don\u{2019}t",
                "\u{201C}pdf\u{201D}",
                "\u{201C}pdfs\u{201D}",
                "'note'",
                "[1]",
                "report.pdf",
                "src/main.rs",
                "profit/loss",
                "km/h",
                "handful",
                "mindful",
                "grandfather",
                "wildfire",
                "landfill",
                "The",
                "Check",
                "See",
                "and",
                "the",
                "summary",
                "account",
                "details",
                "policy",
                "reference",
            ]),
            3..=8,
        ),
        font in proptest::sample::select(vec![
            "F1",
            "TT0",
            "Montserrat-Regular",
            "TrebuchetMS",
            "UnknownSerif",
        ]),
    ) {
        let sentence = words.join(" ");
        let (out, res, _) = transcode_span(&sentence, font, None, None);
        prop_assert_eq!(
            res.font,
            LegacyFont::Latin,
            "English sentence misclassified for font={}: {:?}",
            font,
            sentence
        );
        prop_assert_eq!(out, sentence);
    }

    #[test]
    fn prop_legacy_nepali_collision_vocab_never_vetoed_in_tier3(
        anchor in proptest::sample::select(vec![
            "g]kfn",
            ";/sf/",
            "k'/f",
            "/fd",
            ":yfgLo",
            "lg0f{o",
        ]),
        fillers in proptest::collection::vec(
            proptest::sample::select(vec![
                "of", "to", "xl/", "u/", "t/", "gu/", "Zofd", "s/n", "law",
            ]),
            1..=4,
        ),
        font in proptest::sample::select(vec!["F1", "TT0", "UnseenFont", "NepaliTranslator"]),
    ) {
        let mut parts = vec![anchor];
        parts.extend(fillers);
        let raw = parts.join(" ");
        let (_, res, _) = transcode_span(&raw, font, None, None);
        prop_assert!(
            res.font.is_legacy_nepali(),
            "Preeti phrase falsely vetoed as {:?} for font={}: {:?}",
            res.font,
            font,
            raw
        );
    }

    #[test]
    fn prop_font_name_disjointness_and_compound_non_capture(
        prefix in "[A-Z]{6}\\+",
        mid_word in proptest::sample::select(vec![
            "NepaliTranslator",
            "CustomSafira",
            "NepaliPrinter",
            "ArchiveLatinos",
            "FontVarimo",
        ]),
    ) {
        let compound = format!("{prefix}{mid_word}");
        let res = akshar_transcode::resolve_font(&compound, None, "g]kfn ;/sf/sf] lg0f{o", None);
        prop_assert_eq!(
            res.font,
            LegacyFont::Preeti,
            "Compound font {:?} was prematurely captured as {:?}",
            compound,
            res.font
        );
    }
}
