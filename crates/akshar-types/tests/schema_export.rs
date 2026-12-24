#![cfg(feature = "schema-export")]

use akshar_types::{
    ApiFormat, AppConfigDto, ArenaCandidateChoice, ArenaStatsDto, ArenaTaskDto, ArenaVoteRequest,
    ArenaVoteResponse, AutoCropMode, AvailableModelDto, BBox, BlockDto, BlockStyle, BsDateMention,
    CmapHealth, ConfidenceIssue, ConfidenceIssueKind, ConfidenceReport, CorpusManifest,
    CorpusManifestEntry, CropRect, DocumentDetail, DocumentFontInfo, DocumentSummary, DomainTag,
    DownloadLocalModelRequest, FailureTag, FetchModelsRequest, FetchModelsResponse, FontAuditEntry,
    FontEncodingKind, FontResolutionTier, HfPreferenceRecord, ImportUrlRequest, LegacyFont,
    LlmActionResponse, LocalLlamaStatus, LocalModelInfo, PageDetail, PageSummary,
    PortableBlockState, PortableDocumentState, PortablePageState, RegressionRecord, RevisionDto,
    SearchHitDto, SettingsDto, StartLocalLlamaRequest, TestLlmResponse, TextAlign,
    UpdateBlockRequest, UpdateDocumentMetaRequest, UpdatePageRequest, UpdateSettingsRequest,
    VerificationAction, VerificationState,
};
use schemars::JsonSchema;
use schemars::r#gen::SchemaGenerator;
use schemars::schema::RootSchema;
use std::path::PathBuf;

fn register<T: JsonSchema>(sg: &mut SchemaGenerator) {
    let _ = sg.subschema_for::<T>();
}

#[test]
fn export_akshar_types_json_schema() {
    let mut sg = SchemaGenerator::default();

    register::<CropRect>(&mut sg);
    register::<AutoCropMode>(&mut sg);
    register::<FontEncodingKind>(&mut sg);
    register::<LegacyFont>(&mut sg);
    register::<FontResolutionTier>(&mut sg);
    register::<ConfidenceIssueKind>(&mut sg);
    register::<ConfidenceIssue>(&mut sg);
    register::<ConfidenceReport>(&mut sg);
    register::<BBox>(&mut sg);
    register::<DomainTag>(&mut sg);
    register::<VerificationState>(&mut sg);
    register::<FailureTag>(&mut sg);
    register::<ArenaCandidateChoice>(&mut sg);
    register::<BsDateMention>(&mut sg);
    register::<CmapHealth>(&mut sg);
    register::<FontAuditEntry>(&mut sg);
    register::<DocumentFontInfo>(&mut sg);
    register::<DocumentSummary>(&mut sg);
    register::<PageSummary>(&mut sg);
    register::<TextAlign>(&mut sg);
    register::<BlockStyle>(&mut sg);
    register::<BlockDto>(&mut sg);
    register::<PageDetail>(&mut sg);
    register::<DocumentDetail>(&mut sg);
    register::<RevisionDto>(&mut sg);
    register::<VerificationAction>(&mut sg);
    register::<UpdateBlockRequest>(&mut sg);
    register::<UpdateDocumentMetaRequest>(&mut sg);
    register::<ImportUrlRequest>(&mut sg);
    register::<PortableDocumentState>(&mut sg);
    register::<PortablePageState>(&mut sg);
    register::<PortableBlockState>(&mut sg);
    register::<UpdatePageRequest>(&mut sg);
    register::<SearchHitDto>(&mut sg);
    register::<ArenaTaskDto>(&mut sg);
    register::<ArenaVoteRequest>(&mut sg);
    register::<ArenaVoteResponse>(&mut sg);
    register::<ArenaStatsDto>(&mut sg);
    register::<ApiFormat>(&mut sg);
    register::<AvailableModelDto>(&mut sg);
    register::<FetchModelsRequest>(&mut sg);
    register::<FetchModelsResponse>(&mut sg);
    register::<SettingsDto>(&mut sg);
    register::<UpdateSettingsRequest>(&mut sg);
    register::<TestLlmResponse>(&mut sg);
    register::<LocalModelInfo>(&mut sg);
    register::<LocalLlamaStatus>(&mut sg);
    register::<DownloadLocalModelRequest>(&mut sg);
    register::<StartLocalLlamaRequest>(&mut sg);
    register::<AppConfigDto>(&mut sg);
    register::<LlmActionResponse>(&mut sg);
    register::<CorpusManifest>(&mut sg);
    register::<CorpusManifestEntry>(&mut sg);
    register::<RegressionRecord>(&mut sg);
    register::<HfPreferenceRecord>(&mut sg);

    let root = RootSchema {
        meta_schema: Some("http://json-schema.org/draft-07/schema#".to_string()),
        schema: schemars::schema::SchemaObject {
            metadata: Some(Box::new(schemars::schema::Metadata {
                title: Some("akshar-types".to_string()),
                description: Some(
                    "Generated JSON Schema for akshar-types DTOs (single source of truth for Python SDK models)."
                        .to_string(),
                ),
                ..Default::default()
            })),
            ..Default::default()
        },
        definitions: sg.take_definitions(),
    };

    assert_eq!(
        root.definitions.len(),
        55,
        "expected 55 schema definitions (matching ts-rs), got {}",
        root.definitions.len()
    );

    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bindings/python/schema");
    std::fs::create_dir_all(&out_dir).expect("create bindings/python/schema dir");
    let out_path = out_dir.join("akshar_types.schema.json");
    let json = serde_json::to_string_pretty(&root).expect("serialize root JSON Schema");
    std::fs::write(&out_path, format!("{json}\n")).expect("write akshar_types.schema.json");
    assert!(out_path.exists());
}
