use akshar_cli::export_feedback::{FeedbackTarget, export_feedback};
use akshar_cli::server::{AppState, build_router};
use akshar_pdf::extract_document_from_bytes;
use akshar_types::{
    ArenaCandidateChoice, ArenaVoteRequest, ArenaVoteResponse, DocumentDetail, DocumentSummary,
    DomainTag, FailureTag, FontEncodingKind, HfPreferenceRecord, ImportUrlRequest, LegacyFont,
    PORTABLE_STATE_SCHEMA_VERSION, PageSummary, PortableDocumentState, RegressionRecord,
    RevisionDto, SearchHitDto, UpdateBlockRequest, UpdateDocumentMetaRequest, UpdatePageRequest,
    VerificationState,
};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::sync::Arc;
use tower::ServiceExt;

fn build_synthetic_pdf_with_preeti_and_english() -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let preeti_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "ABCDEF+Preeti",
        "Encoding" => "WinAnsiEncoding",
        "FirstChar" => 32,
        "LastChar" => 34,
        "Widths" => vec![500.into(), 550.into(), 600.into()],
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

    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("g]kfn ;/sf/")]),
            Operation::new("Tf", vec!["F2".into(), 12.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 210.into(), 720.into()],
            ),
            Operation::new("Tj", vec![Object::string_literal("Writ No. 079-WO-1024")]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 670.into()],
            ),
            Operation::new(
                "Tj",
                vec![Object::String(
                    b"pTk|]if0fo'St k/dfb]z / /lhi6\xab]zg".to_vec(),
                    lopdf::StringFormat::Literal,
                )],
            ),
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
    doc.save_to(&mut out).unwrap();
    out
}

fn multipart_pdf_body(boundary: &str, filename: &str, domain: &str, pdf_bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"domain_tag\"\r\n\r\n{domain}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/pdf\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(pdf_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[tokio::test]
async fn e2e_private_workbench_edit_fts5_and_krilla_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::new(tmp.path().to_path_buf(), false, None).unwrap());
    let app = build_router(state);

    let pdf = build_synthetic_pdf_with_preeti_and_english();
    let boundary = "AKSHARBOUNDARY123";
    let body = multipart_pdf_body(boundary, "supreme_court_sample.pdf", "supreme_court_nkp", &pdf);

    // 1. Upload PDF in private mode
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let summary: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(summary.page_count, 1);
    assert!(summary.total_blocks >= 2);

    // 1b. Inline-edit document metadata (name, domain, status, tags, notes) & page approval
    let meta_req = UpdateDocumentMetaRequest {
        filename: Some("नेपाल सर्वोच्च अदालत — Writ 079-WO-1024".to_string()),
        status: Some("in_review".to_string()),
        domain_tag: Some(DomainTag::SupremeCourtNkp),
        tags: Some(vec!["writ".to_string(), "2081".to_string()]),
        notes: Some("Verified bench citation".to_string()),
        source_url: None,
    };
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/documents/{}", summary.id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&meta_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let renamed: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(renamed.filename, "नेपाल सर्वोच्च अदालत — Writ 079-WO-1024");
    assert_eq!(renamed.status, "in_review");
    assert_eq!(renamed.tags, vec!["writ", "2081"]);
    assert_eq!(renamed.notes, "Verified bench citation");

    let page_req = UpdatePageRequest { approved: true };
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/documents/{}/pages/1", summary.id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&page_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let page_sum: PageSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(page_sum.approved);

    // 2. Fetch document detail & inspect blocks
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}", summary.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let detail: DocumentDetail =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let block0 = &detail.pages[0].blocks[0];
    assert!(block0.current_unicode_text.contains("नेपाल सरकार"));
    assert!(block0.current_unicode_text.contains("Writ No. 079-WO-1024"));

    // 3. Render page PNG via hayro endpoint
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}/pages/1/image", summary.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let png_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']));

    // 4. Inline edit block -> verify revision + FTS5 Devanagari search
    let edited_text = "नेपाल सरकार सर्वोच्च अदालत Writ No. 079-WO-1024 संशोधित";
    let patch_req = UpdateBlockRequest {
        current_unicode_text: edited_text.to_string(),
        english_text: Some("Supreme Court of Nepal Amended Ruling".to_string()),
        font_override: None,
        reason: Some("e2e_inline_edit".to_string()),
        mark_verified: Some(true),
        verification_action: None,
        style: Some(akshar_types::BlockStyle {
            font_size_pt: 12.0,
            bold: true,
            italic: false,
            underline: true,
            align: akshar_types::TextAlign::Center,
            indent_pt: 0.0,
            line_spacing: 1.35,
        }),
    };
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/blocks/{}", block0.id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&patch_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Search FTS5 for newly edited Devanagari word "संशोधित"
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=%E0%A4%B8%E0%A4%82%E0%A4%B6%E0%A5%8B%E0%A4%A7%E0%A4%BF%E0%A4%A4")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<SearchHitDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        hits.iter().any(|h| h.block_id == block0.id),
        "FTS5 search did not return edited Devanagari block: {hits:?}"
    );

    // 5b. Export Original-TTF PDF -> verify valid PDF bytes emitted
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/documents/{}/export?format=original-ttf-pdf",
                    summary.id
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let orig_ttf_pdf = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(orig_ttf_pdf.starts_with(b"%PDF-"));

    // 5. Export shaped Unicode PDF via krilla -> re-parse in akshar-pdf asserting searchable UTF-8
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}/export?format=pdf", summary.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let exported_pdf = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(exported_pdf.starts_with(b"%PDF-"));

    let reparsed = extract_document_from_bytes(&exported_pdf, None).unwrap();
    let combined: String = reparsed
        .pages
        .iter()
        .flat_map(|p| p.blocks.iter())
        .map(|b| b.transcoded_text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined.contains("नेपाल") && combined.contains("उत्प्रेषणयुक्त"),
        "Reparsed krilla PDF missing searchable UTF-8 Devanagari: {combined:?}"
    );
}

#[tokio::test]
async fn e2e_public_corpus_auth_guard_honeypot_k2_consensus_and_feedback_export() {
    let tmp = tempfile::tempdir().unwrap();
    let admin_secret = "test-admin-secret-2081";
    let state = Arc::new(
        AppState::new(
            tmp.path().to_path_buf(),
            true,
            Some(admin_secret.to_string()),
        )
        .unwrap(),
    );
    let app = build_router(state.clone());

    let pdf = build_synthetic_pdf_with_preeti_and_english();
    let boundary = "PUBBOUNDARY456";
    let body = multipart_pdf_body(boundary, "rajpatra_public.pdf", "rajpatra", &pdf);

    // 1. Unauthorized POST /api/documents in --public-corpus mode MUST return 403 Forbidden
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Unauthorized PUT /api/settings MUST also return 403 Forbidden
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"text_model":"malicious"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 2. Authorized upload with Bearer token succeeds
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents")
                .header(header::AUTHORIZATION, format!("Bearer {admin_secret}"))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let summary: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let detail = state.db.get_document_detail(&summary.id).unwrap().unwrap();
    let honeypot_block_id = detail.pages[0].blocks[0].id.clone();
    let target_block_id = detail.pages[0].blocks[1].id.clone();

    // Configure block 0 as Constitution of Nepal 2072 honey-pot gold truth
    let gold_honeypot = "नेपाल स्वतन्त्र, अविभाज्य, सार्वभौमसत्तासम्पन्न, धर्मनिरपेक्ष राज्य हो।";
    state
        .db
        .set_block_honeypot(&honeypot_block_id, gold_honeypot)
        .unwrap();
    // Simulate Vision OCR disagreement on block 1
    state
        .db
        .set_block_vision_ocr(&target_block_id, "उत्प्रेषणयुक्त परमादेश र रजिस्ट्रेशन")
        .unwrap();

    // 3. Spammer fails honey-pot -> trust score drops below 0.65
    let spam_hp = ArenaVoteRequest {
        block_id: honeypot_block_id.clone(),
        session_token: "spam-bot-session".to_string(),
        candidate_chosen: ArenaCandidateChoice::CustomEdit,
        proposed_text: "garbage spam text".to_string(),
        font_override: None,
        failure_tags: vec![],
    };
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/arena/vote")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&spam_hp).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let spam_hp_res: ArenaVoteResponse =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        spam_hp_res.session_trust_score < 0.65,
        "expected penalized trust score < 0.65, got {}",
        spam_hp_res.session_trust_score
    );

    // Two honest annotators pass the honey-pot
    for sess in ["trusted-annotator-1", "trusted-annotator-2"] {
        let hp_vote = ArenaVoteRequest {
            block_id: honeypot_block_id.clone(),
            session_token: sess.to_string(),
            candidate_chosen: ArenaCandidateChoice::CustomEdit,
            proposed_text: gold_honeypot.to_string(),
            font_override: None,
            failure_tags: vec![],
        };
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/arena/vote")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&hp_vote).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let vr: ArenaVoteResponse =
            serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(vr.session_trust_score >= 0.85);
    }

    let consensus_gold = "उत्प्रेषणयुक्त परमादेश र रजिष्ट्रेशन";

    // Spammer voting on target block does NOT count toward trusted consensus
    let spam_target = ArenaVoteRequest {
        block_id: target_block_id.clone(),
        session_token: "spam-bot-session".to_string(),
        candidate_chosen: ArenaCandidateChoice::CustomEdit,
        proposed_text: consensus_gold.to_string(),
        font_override: None,
        failure_tags: vec![],
    };
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/arena/vote")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&spam_target).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let vr0: ArenaVoteResponse =
        serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!vr0.promoted_to_gold);
    assert_eq!(vr0.agreement_count, 0);

    // Trusted annotator #1 votes -> Proposed (agreement = 1)
    let vote1 = ArenaVoteRequest {
        block_id: target_block_id.clone(),
        session_token: "trusted-annotator-1".to_string(),
        candidate_chosen: ArenaCandidateChoice::Transcode,
        proposed_text: consensus_gold.to_string(),
        font_override: Some("Preeti".to_string()),
        failure_tags: vec![FailureTag::BrokenConjunct, FailureTag::OcrTypo],
    };
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/arena/vote")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&vote1).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let vr1: ArenaVoteResponse =
        serde_json::from_slice(&r1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!vr1.promoted_to_gold);
    assert_eq!(vr1.agreement_count, 1);
    assert_eq!(vr1.new_verification_state, VerificationState::Proposed);

    // Trusted annotator #2 votes identical UTF-8 -> Promoted to verified_gold (K=2)!
    let vote2 = ArenaVoteRequest {
        block_id: target_block_id.clone(),
        session_token: "trusted-annotator-2".to_string(),
        candidate_chosen: ArenaCandidateChoice::Transcode,
        proposed_text: consensus_gold.to_string(),
        font_override: Some("Preeti".to_string()),
        failure_tags: vec![FailureTag::BrokenConjunct],
    };
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/arena/vote")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&vote2).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let vr2: ArenaVoteResponse =
        serde_json::from_slice(&r2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(vr2.promoted_to_gold);
    assert_eq!(vr2.agreement_count, 2);
    assert_eq!(vr2.new_verification_state, VerificationState::VerifiedGold);

    // 4. Verify export-feedback --target rust-tests
    let rust_out = tmp.path().join("export-rust-tests");
    let rust_sum = export_feedback(&state.db, FeedbackTarget::RustTests, &rust_out).unwrap();
    assert_eq!(rust_sum.record_count, 1);
    assert_eq!(rust_sum.fingerprint_count, 1);
    let reg_jsonl = std::fs::read_to_string(rust_out.join("community_regressions.jsonl")).unwrap();
    let rec: RegressionRecord = serde_json::from_str(reg_jsonl.trim()).unwrap();
    assert_eq!(rec.expected_unicode, consensus_gold);
    assert_eq!(rec.font_name, "Preeti");
    assert!(rust_out.join("fingerprints.json").exists());

    // 5. Verify export-feedback --target hf-preference
    let hf_out = tmp.path().join("export-hf-preference");
    let hf_sum = export_feedback(&state.db, FeedbackTarget::HfPreference, &hf_out).unwrap();
    assert_eq!(hf_sum.record_count, 1);
    assert_eq!(hf_sum.crop_count, 1);
    let meta_jsonl = std::fs::read_to_string(hf_out.join("metadata.jsonl")).unwrap();
    let hf_rec: HfPreferenceRecord = serde_json::from_str(meta_jsonl.trim()).unwrap();
    assert_eq!(hf_rec.chosen_text, consensus_gold);
    assert_eq!(hf_rec.annotator_agreement, 2);
    let crop_bytes = std::fs::read(hf_out.join(&hf_rec.image_path)).unwrap();
    let decoded = image::load_from_memory(&crop_bytes).unwrap();
    assert!(decoded.width() > 10 && decoded.height() > 5);
}

#[test]
fn cli_verify_visual_rejects_out_of_range_pages_and_blank_pdf_while_passing_positive_control() {
    use akshar_cli::assets::embedded_font_bytes;
    use akshar_pdf::{ExportPdfBlock, ExportPdfMode, export_unicode_pdf};
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let fonts = embedded_font_bytes().unwrap();

    // Positive 1-page control PDF
    let pos_pdf_bytes = export_unicode_pdf(
        "positive-control",
        &[ExportPdfBlock::simple(
            1,
            "नेपाल सरकार — सार्वजनिक प्रशासन तथा कानून मन्त्रालय".to_string(),
            None,
        )],
        ExportPdfMode::Nepali,
        &fonts,
    )
    .unwrap();
    let pos_path = tmp.path().join("positive_1p.pdf");
    std::fs::write(&pos_path, &pos_pdf_bytes).unwrap();

    // Blank 1-page PDF (0 text blocks)
    let mut blank_doc = Document::with_version("1.4");
    let pages_id = blank_doc.new_object_id();
    let content_id = blank_doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
    let page_id = blank_doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    blank_doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = blank_doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    blank_doc.trailer.set("Root", catalog_id);
    let mut blank_bytes = Vec::new();
    blank_doc.save_to(&mut blank_bytes).unwrap();
    let blank_path = tmp.path().join("blank_1p.pdf");
    std::fs::write(&blank_path, &blank_bytes).unwrap();

    let bin = env!("CARGO_BIN_EXE_akshar");

    // 1. Positive control (--pages 1) exits 0 and prints status=pass
    let out_ok = Command::new(bin)
        .args(["verify-visual", pos_path.to_str().unwrap(), "--pages", "1"])
        .output()
        .unwrap();
    assert!(
        out_ok.status.success(),
        "expected exit 0 on positive control: stdout={} stderr={}",
        String::from_utf8_lossy(&out_ok.stdout),
        String::from_utf8_lossy(&out_ok.stderr)
    );
    assert!(String::from_utf8_lossy(&out_ok.stdout).contains("status=pass"));

    // 2. Out-of-range --pages 2 on 1-page PDF must exit non-zero
    let out_oob = Command::new(bin)
        .args(["verify-visual", pos_path.to_str().unwrap(), "--pages", "2"])
        .output()
        .unwrap();
    assert!(
        !out_oob.status.success(),
        "--pages 2 on 1-page PDF must NOT exit 0"
    );
    assert!(String::from_utf8_lossy(&out_oob.stderr).contains("out of range"));

    // 3. Mixed --pages 1,2 on 1-page PDF must ALSO exit non-zero
    let out_mixed = Command::new(bin)
        .args([
            "verify-visual",
            pos_path.to_str().unwrap(),
            "--pages",
            "1,2",
        ])
        .output()
        .unwrap();
    assert!(
        !out_mixed.status.success(),
        "--pages 1,2 on 1-page PDF must NOT exit 0"
    );
    assert!(String::from_utf8_lossy(&out_mixed.stderr).contains("out of range"));

    // 4. Blank 1-page PDF must report not_evaluated (not 1.0) and exit non-zero
    let out_blank = Command::new(bin)
        .args(["verify-visual", blank_path.to_str().unwrap()])
        .output()
        .unwrap();
    let blank_stdout = String::from_utf8_lossy(&out_blank.stdout);
    let blank_stderr = String::from_utf8_lossy(&out_blank.stderr);
    assert!(
        !out_blank.status.success(),
        "blank PDF must NOT exit 0: stdout={blank_stdout} stderr={blank_stderr}"
    );
    assert!(
        blank_stdout.contains("status=not_evaluated") && blank_stdout.contains("mean=n/a"),
        "expected status=not_evaluated & mean=n/a, got: {blank_stdout}"
    );
    assert!(
        !blank_stdout.contains("mean=1.000"),
        "blank PDF must never print mean=1.000: {blank_stdout}"
    );
}

fn build_synthetic_pdf_with_kalimati_unicode_and_latin() -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let to_unicode_cmap = b"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Adobe-Identity-UCS def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
9 beginbfchar
<0003> <0020>
<001F> <093E>
<0028> <0947>
<004B> <0928>
<004C> <092A>
<0052> <0930>
<0053> <0932>
<0057> <0938>
<0038> <0915>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end
";
    let to_unicode_id = doc.add_object(Stream::new(Dictionary::new(), to_unicode_cmap.to_vec()));

    let cid_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "ZYXWVU+Kalimati",
        "CIDToGIDMap" => "Identity",
        "DW" => 600,
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
    });
    let kalimati_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "ZYXWVU+Kalimati",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_font_id.into()],
        "ToUnicode" => to_unicode_id,
    });
    let times_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "TimesNewRomanPSMT",
        "Encoding" => "WinAnsiEncoding",
    });

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => kalimati_font_id,
            "F2" => times_font_id,
        },
    });

    // "नेपाल सरकार" in CIDs: न(004B) े(0028) प(004C) ा(001F) ल(0053) ' '(0003) स(0057) र(0052) क(0038) ा(001F) र(0052)
    let nepal_sarkar_hex = vec![
        0x00, 0x4B, 0x00, 0x28, 0x00, 0x4C, 0x00, 0x1F, 0x00, 0x53, 0x00, 0x03, 0x00, 0x57, 0x00,
        0x52, 0x00, 0x38, 0x00, 0x1F, 0x00, 0x52,
    ];
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 720.into()],
            ),
            Operation::new(
                "Tj",
                vec![Object::String(
                    nepal_sarkar_hex,
                    lopdf::StringFormat::Hexadecimal,
                )],
            ),
            Operation::new("Tf", vec!["F2".into(), 11.into()]),
            Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), 72.into(), 690.into()],
            ),
            Operation::new(
                "Tj",
                vec![Object::string_literal("Budget Act 2082")],
            ),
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
    doc.save_to(&mut out).unwrap();
    out
}

#[tokio::test]
async fn e2e_font_provenance_api_distinguishes_kalimati_unicode_preeti_ascii_and_latin() {
    let tmp = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::new(tmp.path().to_path_buf(), false, None).unwrap());
    let app = build_router(state);

    // Upload a Preeti (legacy ASCII) + Helvetica (Latin) PDF
    let preeti_pdf = build_synthetic_pdf_with_preeti_and_english();
    let b1 = "akshar-prov-preeti";
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={b1}"),
                )
                .body(Body::from(multipart_pdf_body(
                    b1,
                    "preeti_sample.pdf",
                    "rajpatra",
                    &preeti_pdf,
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::CREATED);
    let preeti_doc: DocumentSummary =
        serde_json::from_slice(&resp1.into_body().collect().await.unwrap().to_bytes()).unwrap();

    // Upload a Kalimati (native Unicode Type0) + TimesNewRomanPSMT (Latin) PDF
    let kalimati_pdf = build_synthetic_pdf_with_kalimati_unicode_and_latin();
    let b2 = "akshar-prov-kalimati";
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={b2}"),
                )
                .body(Body::from(multipart_pdf_body(
                    b2,
                    "kalimati_sample.pdf",
                    "civil_code",
                    &kalimati_pdf,
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::CREATED);
    let kalimati_doc: DocumentSummary =
        serde_json::from_slice(&resp2.into_body().collect().await.unwrap().to_bytes()).unwrap();

    // Assert Preeti PDF provenance: exact font Preeti = ASCII, Helvetica = Latin
    assert!(preeti_doc.fonts.contains(&"Preeti".to_string()));
    assert!(preeti_doc.fonts.contains(&"Helvetica".to_string()));
    let preeti_info = preeti_doc
        .font_provenance
        .iter()
        .find(|f| f.display_name == "Preeti")
        .expect("Preeti provenance missing");
    assert_eq!(preeti_info.resolved_font, LegacyFont::Preeti);
    assert_eq!(preeti_info.encoding, FontEncodingKind::LegacyAscii);
    assert_eq!(preeti_info.provenance_tag(), "ASCII");

    let helv_info = preeti_doc
        .font_provenance
        .iter()
        .find(|f| f.display_name == "Helvetica")
        .expect("Helvetica provenance missing");
    assert_eq!(helv_info.encoding, FontEncodingKind::Latin);
    assert_eq!(helv_info.provenance_tag(), "Latin");

    // Assert Kalimati PDF provenance: exact font Kalimati = Unicode (never Preeti/ASCII!)
    assert!(kalimati_doc.fonts.contains(&"Kalimati".to_string()));
    assert!(!kalimati_doc.fonts.contains(&"Preeti".to_string()));
    let kalimati_info = kalimati_doc
        .font_provenance
        .iter()
        .find(|f| f.display_name == "Kalimati")
        .expect("Kalimati provenance missing");
    assert_eq!(kalimati_info.raw_font_name, "ZYXWVU+Kalimati");
    assert_eq!(kalimati_info.resolved_font, LegacyFont::Unicode);
    assert_eq!(kalimati_info.encoding, FontEncodingKind::Unicode);
    assert_eq!(kalimati_info.provenance_tag(), "Unicode");

    let times_info = kalimati_doc
        .font_provenance
        .iter()
        .find(|f| f.display_name == "TimesNewRomanPSMT")
        .expect("TimesNewRomanPSMT provenance missing");
    assert_eq!(times_info.encoding, FontEncodingKind::Latin);
    assert_eq!(times_info.provenance_tag(), "Latin");

    // Verify GET /api/documents and GET /api/documents/:id expose the same provenance
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/documents")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let listed: Vec<DocumentSummary> =
        serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(listed.len(), 2);
    let listed_kal = listed.iter().find(|d| d.id == kalimati_doc.id).unwrap();
    assert_eq!(listed_kal.font_provenance, kalimati_doc.font_provenance);

    let detail_resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/documents/{}", kalimati_doc.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail: DocumentDetail =
        serde_json::from_slice(&detail_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(detail.document.font_provenance, kalimati_doc.font_provenance);
    assert!(detail.pages[0]
        .blocks
        .iter()
        .any(|b| b.current_unicode_text.contains("नेपाल सरकार")));
}

#[tokio::test]
async fn api_search_supports_standard_exact_regex_flags_and_opt_in_fuzzy() {
    let tmp = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::new(tmp.path().to_path_buf(), false, None).unwrap());
    let app = build_router(state.clone());

    let pdf_bytes = build_synthetic_pdf_with_preeti_and_english();
    let summary = state
        .ingest_pdf_bytes("search_flags.pdf", &pdf_bytes, DomainTag::Rajpatra, false)
        .unwrap();
    let detail = state.db.get_document_detail(&summary.id).unwrap().unwrap();
    let block0_id = detail.pages[0].blocks[0].id.clone();

    // Update block text to cover Devanagari numerals, mixed case Latin, and Devanagari prose
    state
        .db
        .update_block(
            &block0_id,
            &UpdateBlockRequest {
                current_unicode_text: "दफा ५९१ बमोजिम सम्झौता Nepal Rajpatra ५९२".to_string(),
                english_text: None,
                font_override: None,
                reason: Some("search_test".to_string()),
                mark_verified: None,
                verification_action: None,
                style: None,
            },
        )
        .unwrap();

    // 1. Default exact mode: `591` matches `५९१`, while `samjhauta` returns 0 hits
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/api/search?q=591").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<SearchHitDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(hits.iter().any(|h| h.block_id == block0_id));

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=samjhauta")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<SearchHitDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(hits.is_empty());

    // 2. Opt-in fuzzy=true matches Romanized `samjhauta` -> `सम्झौता`, but `593` never fuzzy-matches `५९१`/`५९२`
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=samjhauta&fuzzy=true")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<SearchHitDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(hits.iter().any(|h| h.block_id == block0_id));

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=593&fuzzy=true")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<SearchHitDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(hits.is_empty());

    // 3. Case-sensitive & whole_word flags
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=nepal&case_sensitive=true")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<SearchHitDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(hits.is_empty());

    // 4. Regex mode: valid regex returns 200; invalid regex returns HTTP 400 JSON error
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=591%7C%E0%A5%AB%E0%A5%AF%E0%A5%A7&regex=true")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits: Vec<SearchHitDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(hits.iter().any(|h| h.block_id == block0_id));

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/search?q=%5Bunclosed&regex=true")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(err_json.get("error").and_then(|v| v.as_str()).is_some());
}

#[tokio::test]
async fn e2e_portable_state_json_export_overlay_reload_and_ssrf_guard() {
    let pdf = build_synthetic_pdf_with_preeti_and_english();
    let boundary = "STATEBOUNDARY789";
    let body = multipart_pdf_body(boundary, "rajpatra_act_2081.pdf", "rajpatra", &pdf);
    let source_pdf_url =
        "https://www.moljpa.gov.np/public/uploads/d869b9f2-3bca-429a-a795-478b4fc02d2c.pdf";

    // Instance A: upload PDF, attach source_url, edit block 0, approve page 1, export .akshar.json
    let tmp_a = tempfile::tempdir().unwrap();
    let state_a = Arc::new(AppState::new(tmp_a.path().to_path_buf(), false, None).unwrap());
    let app_a = build_router(state_a);

    let resp = app_a
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let doc_a: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(doc_a.has_pdf);

    // Save metadata including source_url
    let meta_req = UpdateDocumentMetaRequest {
        filename: None,
        status: Some("in_review".to_string()),
        domain_tag: Some(DomainTag::Rajpatra),
        tags: Some(vec!["gazette".to_string(), "reviewed".to_string()]),
        notes: Some("Edited by Reviewer A".to_string()),
        source_url: Some(source_pdf_url.to_string()),
    };
    let resp = app_a
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/documents/{}", doc_a.id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&meta_req).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let updated_meta: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(updated_meta.source_url.as_deref(), Some(source_pdf_url));

    // Approve page 1 and edit block 0
    let resp = app_a
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/documents/{}/pages/1", doc_a.id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&UpdatePageRequest { approved: true }).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app_a
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}", doc_a.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let detail_a: DocumentDetail =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let blk0 = &detail_a.pages[0].blocks[0];
    let edited_text = "नेपाल सरकार राजपत्र संशोधित पाठ २०८१";
    let custom_style = akshar_types::BlockStyle {
        font_size_pt: 13.0,
        bold: true,
        italic: true,
        underline: false,
        align: akshar_types::TextAlign::Center,
        indent_pt: 6.0,
        line_spacing: 1.45,
    };
    let resp = app_a
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/blocks/{}", blk0.id))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&UpdateBlockRequest {
                        current_unicode_text: edited_text.to_string(),
                        english_text: Some("Government of Nepal Amended Gazette 2081".to_string()),
                        font_override: None,
                        reason: Some("reviewer_a_edit".to_string()),
                        mark_verified: Some(true),
                        verification_action: None,
                        style: Some(custom_style.clone()),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Export GET /api/documents/{id}/state.json
    let resp = app_a
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}/state.json", doc_a.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let disp = resp
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        disp.contains(".akshar.json"),
        "expected .akshar.json Content-Disposition, got {disp}"
    );
    let exported_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let portable: PortableDocumentState = serde_json::from_slice(&exported_bytes).unwrap();
    assert_eq!(portable.schema_version, PORTABLE_STATE_SCHEMA_VERSION);
    assert_eq!(portable.sha256, doc_a.sha256);
    assert_eq!(portable.source_url.as_deref(), Some(source_pdf_url));
    assert_eq!(portable.status, "in_review");
    assert_eq!(portable.tags, vec!["gazette", "reviewed"]);
    assert_eq!(portable.notes, "Edited by Reviewer A");
    assert!(portable.pages[0].approved);
    assert!(portable.pages[0].blocks[0].edited);
    assert_eq!(portable.pages[0].blocks[0].current_unicode_text, edited_text);
    assert_eq!(portable.pages[0].blocks[0].style, custom_style);

    // Instance B (no PDF yet): POST /api/documents/import-state creates state-only doc (has_pdf = false)
    let tmp_b = tempfile::tempdir().unwrap();
    let state_b = Arc::new(AppState::new(tmp_b.path().to_path_buf(), false, None).unwrap());
    let app_b = build_router(state_b);

    let resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents/import-state")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(exported_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let doc_b: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!doc_b.has_pdf);
    assert_eq!(doc_b.source_url.as_deref(), Some(source_pdf_url));
    assert_eq!(doc_b.notes, "Edited by Reviewer A");

    // Requesting page image before attaching PDF returns clean 404 (not 500)
    let resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}/pages/1/image", doc_b.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Attach matching PDF to state-only doc -> restores hayro rendering while preserving edits!
    let resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/documents/{}/attach-pdf", doc_b.id))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let attached_b: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(attached_b.has_pdf);

    let resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}/pages/1/image", doc_b.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let png_b = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(png_b.starts_with(&[0x89, b'P', b'N', b'G']));

    // Instance C (matching PDF ALREADY uploaded locally): POST /api/documents/import-state OVERLAYS
    // edits, styles, approvals & metadata onto existing doc and records undoable revisions!
    let tmp_c = tempfile::tempdir().unwrap();
    let state_c = Arc::new(AppState::new(tmp_c.path().to_path_buf(), false, None).unwrap());
    let app_c = build_router(state_c);

    let resp = app_c
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let orig_c: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();

    let resp = app_c
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/documents/import-state")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(exported_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let overlaid_c: DocumentSummary =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    // Must overlay onto the SAME document ID and preserve its PDF!
    assert_eq!(overlaid_c.id, orig_c.id);
    assert!(overlaid_c.has_pdf);
    assert_eq!(overlaid_c.source_url.as_deref(), Some(source_pdf_url));
    assert_eq!(overlaid_c.tags, vec!["gazette", "reviewed"]);
    assert_eq!(overlaid_c.notes, "Edited by Reviewer A");
    assert_eq!(overlaid_c.status, "in_review");

    let resp = app_c
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/documents/{}", orig_c.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let detail_c: DocumentDetail =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(detail_c.pages[0].page.approved);
    let overlaid_blk0 = &detail_c.pages[0].blocks[0];
    assert_eq!(overlaid_blk0.current_unicode_text, edited_text);
    assert_eq!(
        overlaid_blk0.english_text.as_deref(),
        Some("Government of Nepal Amended Gazette 2081")
    );
    assert_eq!(overlaid_blk0.style, custom_style);
    assert_eq!(
        overlaid_blk0.verification_state,
        VerificationState::VerifiedGold
    );

    // Confirm an undoable revision was recorded on block 0
    let resp = app_c
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/blocks/{}/revisions", overlaid_blk0.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let revs: Vec<RevisionDto> =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        revs.iter().any(|r| r.reason == "import_state_json" && r.new_text == edited_text),
        "expected import_state_json revision, got {revs:?}"
    );

    // SSRF guard checks on POST /api/documents/import-url
    for (bad_url, expected_status) in [
        ("http://127.0.0.1:8080/internal.pdf", StatusCode::FORBIDDEN),
        ("http://169.254.169.254/latest/meta-data/", StatusCode::FORBIDDEN),
        ("file:///etc/passwd", StatusCode::BAD_REQUEST),
    ] {
        let req_body = serde_json::to_vec(&ImportUrlRequest {
            url: bad_url.to_string(),
            domain_tag: None,
        })
        .unwrap();
        let resp = app_c
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/documents/import-url")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(req_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            expected_status,
            "expected {expected_status} for SSRF URL `{bad_url}`"
        );
    }
}
