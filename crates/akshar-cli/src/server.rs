use crate::assets::{FontAssets, WebAssets, embedded_font_bytes};
use crate::db::Database;
use crate::local_llama::LocalLlamaManager;
use akshar_llm::AksharLlmClient;
use akshar_pdf::{
    ExportPdfBlock, ExportPdfMode, VISION_OCR_MAX_PNG_BYTES, export_original_ttf_pdf,
    export_unicode_pdf, extract_document_from_bytes, render_block_crop, render_block_crop_bounded,
    render_page_png,
};
use akshar_transcode::{CompiledSearchQuery, SearchOptions};
use akshar_types::{
    AppConfigDto, ArenaStatsDto, ArenaTaskDto, ArenaVoteRequest, ArenaVoteResponse, BlockDto,
    DocumentDetail, DocumentSummary, DomainTag, DownloadLocalModelRequest, FetchModelsRequest,
    FetchModelsResponse, LlmActionResponse, LocalLlamaStatus, LocalModelInfo, PageSummary,
    RevisionDto, SearchHitDto, SettingsDto, StartLocalLlamaRequest, TestLlmResponse,
    UpdateBlockRequest, UpdateDocumentMetaRequest, UpdatePageRequest, UpdateSettingsRequest,
};
use axum::extract::{Multipart, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use uuid::Uuid;

pub struct AppState {
    pub db: Database,
    pub llama: LocalLlamaManager,
    pub data_dir: PathBuf,
    pub public_corpus: bool,
    pub admin_token: Option<String>,
}

impl AppState {
    pub fn new(data_dir: PathBuf, public_corpus: bool, admin_token: Option<String>) -> anyhow::Result<Self> {
        std::fs::create_dir_all(data_dir.join("pdfs"))?;
        std::fs::create_dir_all(data_dir.join("cache"))?;
        let db = Database::open(&data_dir.join("akshar.sqlite"))?;
        let llama = LocalLlamaManager::new(&data_dir)?;
        Ok(Self {
            db,
            llama,
            data_dir,
            public_corpus,
            admin_token,
        })
    }

    pub fn require_private_or_admin(&self, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
        if !self.public_corpus {
            return Ok(());
        }
        let Some(expected) = self.admin_token.as_deref().filter(|s| !s.is_empty()) else {
            return Err((
                StatusCode::FORBIDDEN,
                "Forbidden in --public-corpus mode (admin token not configured)".to_string(),
            ));
        };
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let token = auth.strip_prefix("Bearer ").unwrap_or("");
        if token == expected {
            Ok(())
        } else {
            Err((
                StatusCode::FORBIDDEN,
                "Forbidden in --public-corpus mode: valid Authorization: Bearer <AKSHAR_ADMIN_TOKEN> required".to_string(),
            ))
        }
    }

    pub fn ingest_pdf_bytes(
        &self,
        filename: &str,
        bytes: &[u8],
        domain_tag: DomainTag,
        is_gold_honeypot_doc: bool,
    ) -> anyhow::Result<DocumentSummary> {
        let sha256 = hex::encode(Sha256::digest(bytes));
        let pdf_filename = format!("{}-{}.pdf", Uuid::new_v4(), &sha256[..12]);
        let pdf_path = self.data_dir.join("pdfs").join(&pdf_filename);
        std::fs::write(&pdf_path, bytes)?;

        let learned_fps = self.db.load_verified_fingerprints().unwrap_or_default();
        let extracted = extract_document_from_bytes(
            bytes,
            if learned_fps.is_empty() {
                None
            } else {
                Some(&learned_fps)
            },
        )?;

        self.db.insert_extracted_document(
            filename,
            &sha256,
            domain_tag,
            is_gold_honeypot_doc,
            pdf_path.to_string_lossy().as_ref(),
            &extracted,
        )
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/config", get(get_config))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/settings/test", post(test_settings))
        .route("/api/settings/models", post(fetch_available_models))
        .route("/api/local-models", get(get_local_models))
        .route("/api/local-models/download", post(download_local_model))
        .route("/api/local-models/start", post(start_local_llama))
        .route("/api/local-models/stop", post(stop_local_llama))
        .route("/api/documents", get(list_documents).post(upload_document))
        .route("/api/documents/{id}", get(get_document).patch(patch_document))
        .route("/api/documents/{id}/pages/{page_num}", patch(patch_page))
        .route("/api/documents/{id}/pages/{page_num}/image", get(get_page_image))
        .route("/api/documents/{id}/export", get(export_document))
        .route("/api/blocks/{id}", patch(patch_block))
        .route("/api/blocks/{id}/crop.png", get(get_block_crop))
        .route("/api/blocks/{id}/revisions", get(list_revisions))
        .route("/api/blocks/{id}/rollback/{rev_id}", post(rollback_revision))
        .route("/api/blocks/{id}/vision-ocr", post(block_vision_ocr))
        .route("/api/blocks/{id}/clean-typos", post(block_clean_typos))
        .route("/api/blocks/{id}/translate", post(block_translate))
        .route("/api/search", get(search_blocks))
        .route("/api/arena/next", get(arena_next))
        .route("/api/arena/vote", post(arena_vote))
        .route("/api/arena/stats", get(arena_stats))
        .route("/assets/fonts/{*path}", get(serve_embedded_font))
        .fallback(serve_spa_asset)
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn get_config(State(state): State<Arc<AppState>>) -> Json<AppConfigDto> {
    let cfg = state.db.load_llm_config().ok();
    let llm_configured = cfg.as_ref().is_some_and(|c| c.is_configured());
    let (llm_format, llm_base_url) = if llm_configured {
        (
            cfg.as_ref().map(|c| c.api_format),
            cfg.as_ref().map(|c| c.effective_base_url()),
        )
    } else {
        (None, None)
    };
    Json(AppConfigDto {
        public_corpus: state.public_corpus,
        llm_configured,
        llm_format,
        llm_base_url,
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

async fn get_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<SettingsDto>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let cfg = state.db.load_llm_config().map_err(internal_err)?;
    Ok(Json(cfg.to_settings_dto()))
}

async fn put_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpdateSettingsRequest>,
) -> Result<Json<SettingsDto>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let cfg = state.db.update_llm_settings(&req).map_err(internal_err)?;
    Ok(Json(cfg.to_settings_dto()))
}

async fn test_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<TestLlmResponse>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let cfg = state.db.load_llm_config().map_err(internal_err)?;
    let api_format = cfg.api_format;
    let client = AksharLlmClient::new(cfg);
    match client.test_connection().await {
        Ok(msg) => Ok(Json(TestLlmResponse {
            ok: true,
            api_format,
            message: msg,
        })),
        Err(e) => Ok(Json(TestLlmResponse {
            ok: false,
            api_format,
            message: format!("{e:#}"),
        })),
    }
}

async fn fetch_available_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<FetchModelsRequest>,
) -> Result<Json<FetchModelsResponse>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let mut cfg = state.db.load_llm_config().map_err(internal_err)?;
    if let Some(fmt) = req.api_format {
        cfg.api_format = fmt;
    }
    if let Some(base) = req.base_url.filter(|s| !s.trim().is_empty()) {
        cfg.base_url = base;
    }
    if let Some(key) = req.api_key.filter(|s| !s.trim().is_empty()) {
        cfg.api_key = key;
    }
    let client = AksharLlmClient::new(cfg);
    match client.list_models().await {
        Ok(models) => Ok(Json(FetchModelsResponse {
            note: Some(format!("Pulled {} available model(s)", models.len())),
            models,
        })),
        Err(e) => Err((StatusCode::BAD_GATEWAY, format!("{e:#}"))),
    }
}

async fn get_local_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<LocalLlamaStatus>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let status = state.llama.status().map_err(internal_err)?;
    Ok(Json(status))
}

async fn download_local_model(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DownloadLocalModelRequest>,
) -> Result<Json<LocalModelInfo>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let info = state.llama.download_model(&req).await.map_err(internal_err)?;
    Ok(Json(info))
}

async fn start_local_llama(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<StartLocalLlamaRequest>,
) -> Result<Json<LocalLlamaStatus>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let status = state.llama.start_server(&req).await.map_err(internal_err)?;
    if let Some(ref base_url) = status.base_url {
        let _ = state.db.update_llm_settings(&UpdateSettingsRequest {
            api_format: Some(akshar_types::ApiFormat::OpenAiCompatible),
            openai_base_url: Some(base_url.clone()),
            openai_api_key: None,
            vision_model: status.active_model.clone(),
            text_model: status.active_model.clone(),
        });
    }
    Ok(Json(status))
}

async fn stop_local_llama(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<LocalLlamaStatus>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let status = state.llama.stop_server().map_err(internal_err)?;
    Ok(Json(status))
}

#[derive(Deserialize)]
struct ListDocsQuery {
    domain: Option<String>,
}

async fn list_documents(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ListDocsQuery>,
) -> Result<Json<Vec<DocumentSummary>>, (StatusCode, String)> {
    let filter = q.domain.as_deref().filter(|s| !s.is_empty() && *s != "all");
    let docs = state.db.list_documents(filter).map_err(internal_err)?;
    Ok(Json(docs))
}

async fn upload_document(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<DocumentSummary>), (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;

    let mut filename = "document.pdf".to_string();
    let mut pdf_bytes: Option<Vec<u8>> = None;
    let mut domain_tag = DomainTag::Private;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("multipart error: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            if let Some(fname) = field.file_name() {
                filename = fname.to_string();
            }
            let data = field
                .bytes()
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, format!("failed to read upload: {e}")))?;
            pdf_bytes = Some(data.to_vec());
        } else if name == "domain_tag"
            && let Ok(val) = field.text().await
        {
            domain_tag = DomainTag::from_str_lossy(&val);
        }
    }

    let bytes = pdf_bytes
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "missing `file` multipart field".to_string()))?;
    if !bytes.starts_with(b"%PDF-") {
        return Err((
            StatusCode::BAD_REQUEST,
            "uploaded file is not a valid PDF".to_string(),
        ));
    }

    let summary = state
        .ingest_pdf_bytes(&filename, &bytes, domain_tag, false)
        .map_err(internal_err)?;
    Ok((StatusCode::CREATED, Json(summary)))
}

async fn get_document(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<DocumentDetail>, (StatusCode, String)> {
    let detail = state
        .db
        .get_document_detail(&id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "document not found".to_string()))?;
    Ok(Json(detail))
}

async fn patch_document(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateDocumentMetaRequest>,
) -> Result<Json<DocumentSummary>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let updated = state
        .db
        .update_document_meta(&id, &req)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "document not found".to_string()))?;
    Ok(Json(updated))
}

async fn patch_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((id, page_num)): AxumPath<(String, usize)>,
    Json(req): Json<UpdatePageRequest>,
) -> Result<Json<PageSummary>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let updated = state
        .db
        .update_page_approved(&id, page_num, req.approved)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "page not found".to_string()))?;
    Ok(Json(updated))
}

async fn get_page_image(
    State(state): State<Arc<AppState>>,
    AxumPath((id, page_num)): AxumPath<(String, usize)>,
) -> Result<Response, (StatusCode, String)> {
    let cache_path = state
        .data_dir
        .join("cache")
        .join(format!("{id}-p{page_num}-150.png"));

    if let Ok(cached) = std::fs::read(&cache_path) {
        return Ok(([(header::CONTENT_TYPE, "image/png")], cached).into_response());
    }

    let pdf_path = state
        .db
        .get_document_pdf_path(&id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "document not found".to_string()))?;

    let pdf_bytes = std::fs::read(&pdf_path).map_err(internal_err)?;
    let png = tokio::task::spawn_blocking(move || render_page_png(&pdf_bytes, page_num, 150.0))
        .await
        .map_err(internal_err)?
        .map_err(internal_err)?;

    let _ = std::fs::write(&cache_path, &png);
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

async fn get_block_crop(
    State(state): State<Arc<AppState>>,
    AxumPath(block_id): AxumPath<String>,
) -> Result<Response, (StatusCode, String)> {
    let cache_path = state
        .data_dir
        .join("cache")
        .join(format!("crop-{block_id}-300.png"));

    if let Ok(cached) = std::fs::read(&cache_path) {
        return Ok(([(header::CONTENT_TYPE, "image/png")], cached).into_response());
    }

    let (pdf_path, page_num, bbox) = state
        .db
        .get_block_crop_context(&block_id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "block not found".to_string()))?;

    let pdf_bytes = std::fs::read(&pdf_path).map_err(internal_err)?;
    let png = tokio::task::spawn_blocking(move || {
        render_block_crop(&pdf_bytes, page_num, bbox, 0.015, 300.0)
    })
    .await
    .map_err(internal_err)?
    .map_err(internal_err)?;

    let _ = std::fs::write(&cache_path, &png);
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

async fn export_document(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, (StatusCode, String)> {
    let detail = state
        .db
        .get_document_detail(&id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "document not found".to_string()))?;

    let fmt = q.format.as_deref().unwrap_or("md").to_ascii_lowercase();
    let base_name = detail
        .document
        .filename
        .trim_end_matches(".pdf")
        .trim_end_matches(".PDF");

    match fmt.as_str() {
        "txt" => {
            let mut out = String::new();
            for p in &detail.pages {
                for b in &p.blocks {
                    out.push_str(&b.current_unicode_text);
                    out.push('\n');
                }
                out.push('\n');
            }
            Ok((
                [
                    (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        safe_content_disposition(base_name, ".txt"),
                    ),
                ],
                out,
            )
                .into_response())
        }
        "json" => {
            let body = serde_json::to_string_pretty(&detail).map_err(internal_err)?;
            Ok((
                [
                    (header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        safe_content_disposition(base_name, ".json"),
                    ),
                ],
                body,
            )
                .into_response())
        }
        "preeti-txt" => {
            let mut out = String::new();
            for p in &detail.pages {
                for b in &p.blocks {
                    out.push_str(&akshar_transcode::unicode_to_preeti(&b.current_unicode_text));
                    out.push('\n');
                }
                out.push('\n');
            }
            Ok((
                [
                    (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        safe_content_disposition(base_name, "-preeti.txt"),
                    ),
                ],
                out,
            )
                .into_response())
        }
        "original-ttf-pdf" => {
            let pdf_path = state
                .db
                .get_document_pdf_path(&id)
                .map_err(internal_err)?
                .ok_or_else(|| (StatusCode::NOT_FOUND, "source PDF not found".to_string()))?;
            let source_pdf_bytes = std::fs::read(&pdf_path).map_err(internal_err)?;
            let blocks: Vec<ExportPdfBlock> = detail
                .pages
                .iter()
                .flat_map(|p| {
                    let pw = p.page.width_pt;
                    let ph = p.page.height_pt;
                    p.blocks.iter().map(move |b| ExportPdfBlock {
                        page_number: p.page.page_number,
                        nepali: b.current_unicode_text.clone(),
                        english: b.english_text.clone(),
                        bbox: Some(b.bbox),
                        page_width_pt: Some(pw),
                        page_height_pt: Some(ph),
                        style: Some(b.style.clone()),
                    })
                })
                .collect();
            let title = detail.document.filename.clone();
            let fonts = embedded_font_bytes().map_err(internal_err)?;
            let pdf_bytes = tokio::task::spawn_blocking(move || {
                export_original_ttf_pdf(&source_pdf_bytes, &title, &blocks, &fonts)
            })
            .await
            .map_err(internal_err)?
            .map_err(internal_err)?;

            Ok((
                [
                    (header::CONTENT_TYPE, "application/pdf".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        safe_content_disposition(base_name, "-original-ttf.pdf"),
                    ),
                ],
                pdf_bytes,
            )
                .into_response())
        }
        "pdf" | "bilingual-pdf" | "english-pdf" => {
            let mode = match fmt.as_str() {
                "bilingual-pdf" => ExportPdfMode::Bilingual,
                "english-pdf" => ExportPdfMode::English,
                _ => ExportPdfMode::Nepali,
            };
            let blocks: Vec<ExportPdfBlock> = detail
                .pages
                .iter()
                .flat_map(|p| {
                    let pw = p.page.width_pt;
                    let ph = p.page.height_pt;
                    p.blocks.iter().map(move |b| ExportPdfBlock {
                        page_number: p.page.page_number,
                        nepali: b.current_unicode_text.clone(),
                        english: b.english_text.clone(),
                        bbox: Some(b.bbox),
                        page_width_pt: Some(pw),
                        page_height_pt: Some(ph),
                        style: Some(b.style.clone()),
                    })
                })
                .collect();
            let title = detail.document.filename.clone();
            let fonts = embedded_font_bytes().map_err(internal_err)?;
            let pdf_bytes = tokio::task::spawn_blocking(move || {
                export_unicode_pdf(&title, &blocks, mode, &fonts)
            })
            .await
            .map_err(internal_err)?
            .map_err(internal_err)?;

            Ok((
                [
                    (header::CONTENT_TYPE, "application/pdf".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        safe_content_disposition(base_name, "-unicode.pdf"),
                    ),
                ],
                pdf_bytes,
            )
                .into_response())
        }
        _ => {
            let mut md = format!("# {}\n\n", detail.document.filename);
            for p in &detail.pages {
                md.push_str(&format!("## Page {}\n\n", p.page.page_number));
                for b in &p.blocks {
                    md.push_str(&b.current_unicode_text);
                    md.push_str("\n\n");
                    if let Some(ref en) = b.english_text
                        && !en.trim().is_empty()
                    {
                        md.push_str(&format!("> {en}\n\n"));
                    }
                }
            }
            Ok((
                [
                    (header::CONTENT_TYPE, "text/markdown; charset=utf-8".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        safe_content_disposition(base_name, ".md"),
                    ),
                ],
                md,
            )
                .into_response())
        }
    }
}

async fn patch_block(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(block_id): AxumPath<String>,
    Json(req): Json<UpdateBlockRequest>,
) -> Result<Json<BlockDto>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let updated = state
        .db
        .update_block(&block_id, &req)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "block not found".to_string()))?;
    Ok(Json(updated))
}

async fn list_revisions(
    State(state): State<Arc<AppState>>,
    AxumPath(block_id): AxumPath<String>,
) -> Result<Json<Vec<RevisionDto>>, (StatusCode, String)> {
    let revs = state.db.list_revisions(&block_id).map_err(internal_err)?;
    Ok(Json(revs))
}

async fn rollback_revision(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((block_id, rev_id)): AxumPath<(String, String)>,
) -> Result<Json<BlockDto>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let updated = state
        .db
        .rollback_revision(&block_id, &rev_id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "revision not found".to_string()))?;
    Ok(Json(updated))
}

async fn block_vision_ocr(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(block_id): AxumPath<String>,
) -> Result<Json<LlmActionResponse>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let cfg = state.db.load_llm_config().map_err(internal_err)?;
    let client = AksharLlmClient::new(cfg);

    let (pdf_path, page_num, bbox) = state
        .db
        .get_block_crop_context(&block_id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "block not found".to_string()))?;

    let pdf_bytes = std::fs::read(&pdf_path).map_err(internal_err)?;
    let crop_png = tokio::task::spawn_blocking(move || {
        render_block_crop_bounded(
            &pdf_bytes,
            page_num,
            bbox,
            0.015,
            300.0,
            VISION_OCR_MAX_PNG_BYTES,
        )
    })
    .await
    .map_err(internal_err)?
    .map_err(internal_err)?;

    let res = client
        .vision_ocr_crop_or_page(&crop_png)
        .await
        .map_err(internal_err)?;
    if res.used_llm && !res.text.is_empty() {
        state
            .db
            .set_block_vision_ocr(&block_id, &res.text)
            .map_err(internal_err)?;
    }
    Ok(Json(LlmActionResponse {
        block_id,
        text: res.text,
        used_llm: res.used_llm,
        note: res.note,
    }))
}

async fn block_clean_typos(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(block_id): AxumPath<String>,
) -> Result<Json<LlmActionResponse>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let block = state
        .db
        .get_block(&block_id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "block not found".to_string()))?;
    let cfg = state.db.load_llm_config().map_err(internal_err)?;
    let client = AksharLlmClient::new(cfg);
    let res = client
        .clean_ocr_typos(&block.current_unicode_text)
        .await
        .map_err(internal_err)?;

    Ok(Json(LlmActionResponse {
        block_id,
        text: res.text,
        used_llm: res.used_llm,
        note: res.note,
    }))
}

async fn block_translate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(block_id): AxumPath<String>,
) -> Result<Json<LlmActionResponse>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let block = state
        .db
        .get_block(&block_id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "block not found".to_string()))?;
    let cfg = state.db.load_llm_config().map_err(internal_err)?;
    let client = AksharLlmClient::new(cfg);
    let res = client
        .translate_to_english(&block.current_unicode_text)
        .await
        .map_err(internal_err)?;

    if res.used_llm && !res.text.is_empty() {
        let _ = state.db.update_block(
            &block_id,
            &UpdateBlockRequest {
                current_unicode_text: block.current_unicode_text,
                english_text: Some(res.text.clone()),
                font_override: None,
                reason: Some("llm_translation".to_string()),
                mark_verified: None,
                style: None,
            },
        );
    }

    Ok(Json(LlmActionResponse {
        block_id,
        text: res.text,
        used_llm: res.used_llm,
        note: res.note,
    }))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    limit: Option<usize>,
    #[serde(default)]
    fuzzy: Option<bool>,
    #[serde(default)]
    regex: Option<bool>,
    #[serde(default)]
    case_sensitive: Option<bool>,
    #[serde(default)]
    whole_word: Option<bool>,
}

async fn search_blocks(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Vec<SearchHitDto>>, Response> {
    let opts = SearchOptions {
        fuzzy: query.fuzzy.unwrap_or(false),
        regex: query.regex.unwrap_or(false),
        case_sensitive: query.case_sensitive.unwrap_or(false),
        whole_word: query.whole_word.unwrap_or(false),
    };
    let Some(compiled) = CompiledSearchQuery::compile(&query.q, opts).map_err(|msg| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response()
    })?
    else {
        return Ok(Json(Vec::new()));
    };
    let hits = state
        .db
        .search_blocks_compiled(&query.q, &compiled, opts, query.limit.unwrap_or(40))
        .map_err(|e| internal_err(e).into_response())?;
    Ok(Json(hits))
}

#[derive(Deserialize)]
struct ArenaNextQuery {
    session: Option<String>,
}

async fn arena_next(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ArenaNextQuery>,
) -> Result<Json<Option<ArenaTaskDto>>, (StatusCode, String)> {
    let sess = q.session.as_deref().unwrap_or("anonymous-session");
    let task = state.db.next_arena_task(sess).map_err(internal_err)?;
    Ok(Json(task))
}

async fn arena_vote(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ArenaVoteRequest>,
) -> Result<Json<ArenaVoteResponse>, (StatusCode, String)> {
    let resp = state.db.record_arena_vote(&req).map_err(internal_err)?;
    Ok(Json(resp))
}

async fn arena_stats(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ArenaStatsDto>, (StatusCode, String)> {
    let stats = state.db.arena_stats().map_err(internal_err)?;
    Ok(Json(stats))
}

async fn serve_embedded_font(AxumPath(path): AxumPath<String>) -> Response {
    let clean = path.trim_start_matches('/');
    match FontAssets::get(clean) {
        Some(asset) => {
            let mime = mime_guess::from_path(clean).first_or_octet_stream();
            (
                [
                    (header::CONTENT_TYPE, mime.as_ref().to_string()),
                    (header::CACHE_CONTROL, "public, max-age=31536000, immutable".to_string()),
                ],
                asset.data.into_owned(),
            )
                .into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn serve_spa_asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") {
        return StatusCode::NOT_FOUND.into_response();
    }

    if !path.is_empty()
        && let Some(asset) = WebAssets::get(path)
    {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        let cache = if path == "index.html" {
            "no-store, no-cache, must-revalidate"
        } else {
            "public, max-age=31536000, immutable"
        };
        return (
            [
                (header::CONTENT_TYPE, mime.as_ref().to_string()),
                (header::CACHE_CONTROL, cache.to_string()),
            ],
            asset.data.into_owned(),
        )
            .into_response();
    }

    // Never serve index.html for missing static assets (.js/.wasm/.css) from a stale tab
    if path.ends_with(".js") || path.ends_with(".wasm") || path.ends_with(".css") {
        return StatusCode::NOT_FOUND.into_response();
    }

    match WebAssets::get("index.html") {
        Some(index) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()),
                (
                    header::CACHE_CONTROL,
                    "no-store, no-cache, must-revalidate".to_string(),
                ),
            ],
            index.data.into_owned(),
        )
            .into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Frontend Wasm bundle not built yet. Run `cargo xtask build-release`.",
        )
            .into_response(),
    }
}

fn safe_content_disposition(base_name: &str, suffix: &str) -> String {
    let ascii_fallback: String = base_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    let fallback = if ascii_fallback.is_empty() {
        "akshar-document"
    } else {
        &ascii_fallback
    };
    let mut encoded = String::new();
    for &b in format!("{base_name}{suffix}").as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(b));
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}{suffix}\"; filename*=UTF-8''{encoded}")
}

fn internal_err<E: std::fmt::Display>(err: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}
