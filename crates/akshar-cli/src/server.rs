use crate::assets::{FontAssets, WebAssets, embedded_extra_script_fonts, embedded_font_bytes};
use crate::db::Database;
use crate::jobs::{
    DEFAULT_BACKOFF_SECS, DEFAULT_LEASE_SECS, EnqueueJobRequest, JobError, JobQueue, JobStats,
    OcrJob,
};
use crate::local_llama::LocalLlamaManager;
use akshar_llm::AksharLlmClient;
use akshar_pdf::{
    ExportPdfBlock, ExportPdfMode, FORM_SCHEMA_VERSION, FormSchema, FormSchemaSummary,
    VISION_OCR_MAX_PNG_BYTES, export_original_ttf_pdf, export_unicode_pdf_with_scripts,
    extract_document_from_bytes, render_block_crop, render_block_crop_bounded, render_page_png,
};
use akshar_transcode::{CompiledSearchQuery, SearchOptions};
use akshar_types::{
    AppConfigDto, ArenaStatsDto, ArenaTaskDto, ArenaVoteRequest, ArenaVoteResponse, BlockDto,
    DocumentDetail, DocumentSummary, DomainTag, DownloadLocalModelRequest, FetchModelsRequest,
    FetchModelsResponse, ImportUrlRequest, LlmActionResponse, LocalLlamaStatus, LocalModelInfo,
    PORTABLE_STATE_SCHEMA_VERSION, PageSummary, PortableDocumentState, RevisionDto, SearchHitDto,
    SettingsDto, StartLocalLlamaRequest, TestLlmResponse, UpdateBlockRequest,
    UpdateDocumentMetaRequest, UpdatePageRequest, UpdateSettingsRequest,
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
    pub jobs: JobQueue,
    pub llama: LocalLlamaManager,
    pub data_dir: PathBuf,
    pub public_corpus: bool,
    pub admin_token: Option<String>,
}

impl AppState {
    pub fn new(data_dir: PathBuf, public_corpus: bool, admin_token: Option<String>) -> anyhow::Result<Self> {
        let admin_token = admin_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if !public_corpus && admin_token.is_some() {
            eprintln!(
                "[warn] AKSHAR_ADMIN_TOKEN is set while --public-corpus is false; bearer token checks are ignored in private mode."
            );
        }
        std::fs::create_dir_all(data_dir.join("pdfs"))?;
        std::fs::create_dir_all(data_dir.join("cache"))?;
        let db_path = data_dir.join("akshar.sqlite");
        let db = Database::open(&db_path)?;
        let jobs = JobQueue::open(&db_path)?;
        let llama = LocalLlamaManager::new(&data_dir)?;
        Ok(Self {
            db,
            jobs,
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
        let a = Sha256::digest(token.as_bytes());
        let b = Sha256::digest(expected.as_bytes());
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        if diff == 0 {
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
        self.ingest_pdf_bytes_with_source(filename, bytes, domain_tag, is_gold_honeypot_doc, None)
    }

    pub fn ingest_pdf_bytes_with_source(
        &self,
        filename: &str,
        bytes: &[u8],
        domain_tag: DomainTag,
        is_gold_honeypot_doc: bool,
        source_url: Option<&str>,
    ) -> anyhow::Result<DocumentSummary> {
        let (sha256, pdf_path) = self.store_pdf_file(bytes)?;

        // If a state-only document with the same SHA-256 already exists, attach the PDF cleanly
        // so all imported edits and page approvals are preserved.
        if let Some(existing) = self.db.find_document_by_sha256(&sha256)?
            && !existing.has_pdf
            && let Some(attached) = self.db.attach_pdf_to_document(
                &existing.id,
                pdf_path.to_string_lossy().as_ref(),
                &sha256,
                source_url,
            )?
        {
            return Ok(attached);
        }

        let learned_fps = self.db.load_verified_fingerprints().unwrap_or_default();
        let extracted = extract_document_from_bytes(
            bytes,
            if learned_fps.is_empty() {
                None
            } else {
                Some(&learned_fps)
            },
        )?;

        self.db.insert_extracted_document_with_source(
            filename,
            &sha256,
            domain_tag,
            is_gold_honeypot_doc,
            pdf_path.to_string_lossy().as_ref(),
            source_url,
            &extracted,
        )
    }

    pub fn store_pdf_file(&self, bytes: &[u8]) -> anyhow::Result<(String, PathBuf)> {
        let sha256 = hex::encode(Sha256::digest(bytes));
        let pdf_filename = format!("{}-{}.pdf", Uuid::new_v4(), &sha256[..12]);
        let pdf_path = self.data_dir.join("pdfs").join(&pdf_filename);
        std::fs::write(&pdf_path, bytes)?;
        Ok((sha256, pdf_path))
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let is_public = state.public_corpus;
    let router = Router::new()
        .route("/api/config", get(get_config))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/settings/test", post(test_settings))
        .route("/api/settings/models", post(fetch_available_models))
        .route("/api/local-models", get(get_local_models))
        .route("/api/local-models/download", post(download_local_model))
        .route("/api/local-models/start", post(start_local_llama))
        .route("/api/local-models/stop", post(stop_local_llama))
        .route("/api/documents", get(list_documents).post(upload_document))
        .route("/api/documents/import-url", post(import_document_from_url))
        .route("/api/documents/import-state", post(import_document_state))
        .route("/api/documents/{id}", get(get_document).patch(patch_document))
        .route("/api/documents/{id}/state.json", get(export_document_state))
        .route("/api/documents/{id}/attach-pdf", post(attach_document_pdf))
        .route(
            "/api/documents/{id}/attach-pdf-url",
            post(attach_document_pdf_url),
        )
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
        .route("/api/jobs", post(jobs_enqueue))
        .route("/api/jobs/lease", post(jobs_lease))
        .route("/api/jobs/stats", get(jobs_stats))
        .route("/api/jobs/{id}/complete", post(jobs_complete))
        .route("/api/jobs/{id}/fail", post(jobs_fail))
        .route("/api/form-schemas", get(list_form_schemas))
        .route(
            "/api/form-schemas/{sha256}",
            get(get_form_schema)
                .put(put_form_schema)
                .delete(delete_form_schema),
        )
        .route("/assets/fonts/{*path}", get(serve_embedded_font))
        .fallback(serve_spa_asset)
        .layer(axum::extract::DefaultBodyLimit::max(MAX_REMOTE_PDF_BYTES))
        .layer(CompressionLayer::new())
        .with_state(state);
    if is_public {
        router.layer(
            CorsLayer::new()
                .allow_origin(tower_http::cors::Any)
                .allow_methods([
                    axum::http::Method::GET,
                    axum::http::Method::HEAD,
                    axum::http::Method::OPTIONS,
                ]),
        )
    } else {
        router
    }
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
        version: akshar_types::BUILD_VERSION.to_string(),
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
    let status = state.llama.status().await.map_err(internal_err)?;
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
    let (status, stopped_url) = state.llama.stop_server().await.map_err(internal_err)?;
    if let Some(stopped) = stopped_url
        && let Ok(cfg) = state.db.load_llm_config()
        && cfg.base_url.trim().trim_end_matches('/') == stopped.trim_end_matches('/')
    {
        let _ = state.db.update_llm_settings(&UpdateSettingsRequest {
            api_format: None,
            openai_base_url: Some(String::new()),
            openai_api_key: None,
            vision_model: Some(String::new()),
            text_model: Some(String::new()),
        });
    }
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
    let mut upload_bytes: Option<Vec<u8>> = None;
    let mut domain_tag = DomainTag::Private;
    let mut source_url: Option<String> = None;
    let mut auto_crop_mode: Option<akshar_types::AutoCropMode> =
        Some(akshar_types::AutoCropMode::Sheet);

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("multipart error: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                if let Some(fname) = field.file_name() {
                    filename = fname.to_string();
                }
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, format!("failed to read upload: {e}")))?;
                upload_bytes = Some(data.to_vec());
            }
            "domain_tag" => {
                if let Ok(val) = field.text().await {
                    domain_tag = DomainTag::from_str_lossy(&val);
                }
            }
            "source_url" => {
                if let Ok(val) = field.text().await {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        source_url = Some(trimmed.to_string());
                    }
                }
            }
            "auto_crop" => {
                if let Ok(val) = field.text().await {
                    auto_crop_mode = match akshar_types::AutoCropMode::from_str_opt(&val) {
                        Some(akshar_types::AutoCropMode::Full) => None,
                        Some(m) => Some(m),
                        None => Some(akshar_types::AutoCropMode::Sheet),
                    };
                }
            }
            _ => {}
        }
    }

    let raw_bytes = upload_bytes
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "missing `file` multipart field".to_string()))?;

    let pdf_bytes = if raw_bytes.starts_with(b"%PDF-") {
        raw_bytes
    } else if akshar_pdf::is_supported_image_bytes(&raw_bytes) {
        let (wrapped, _crop) =
            akshar_pdf::image_to_single_page_pdf(&raw_bytes, auto_crop_mode, None, 0)
                .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid image upload: {e}")))?;
        wrapped
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            "uploaded file is not a valid PDF, JPEG, or PNG".to_string(),
        ));
    };

    let summary = state
        .ingest_pdf_bytes_with_source(
            &filename,
            &pdf_bytes,
            domain_tag,
            false,
            source_url.as_deref(),
        )
        .map_err(internal_err)?;
    Ok((StatusCode::CREATED, Json(summary)))
}

const MAX_REMOTE_PDF_BYTES: usize = 50 * 1024 * 1024;
const MAX_REMOTE_REDIRECTS: usize = 5;

fn is_blocked_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            let is_cgnat = o[0] == 100 && (o[1] & 0b1100_0000) == 64;
            let is_reserved = o[0] >= 240;
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || is_cgnat
                || is_reserved
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(std::net::IpAddr::V4(v4));
            }
            let segs = v6.segments();
            let is_unique_local = (segs[0] & 0xfe00) == 0xfc00;
            let is_unicast_link_local = (segs[0] & 0xffc0) == 0xfe80;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_unique_local
                || is_unicast_link_local
        }
    }
}

fn derive_filename_from_remote_url(url: &reqwest::Url) -> String {
    if let Some(segments) = url.path_segments()
        && let Some(last) = segments.rev().find(|s| !s.trim().is_empty())
    {
        let cleaned: String = last
            .chars()
            .filter(|&c| !c.is_control() && !matches!(c, '/' | '\\' | '\0'))
            .collect();
        let trimmed = cleaned.trim().trim_matches('.');
        if !trimmed.is_empty() {
            return if trimmed.to_ascii_lowercase().ends_with(".pdf") {
                trimmed.to_string()
            } else {
                format!("{trimmed}.pdf")
            };
        }
    }
    "document.pdf".to_string()
}

/// Download a remote PDF over `http://` or `https://` with SSRF protection (blocking private,
/// loopback, link-local, CGNAT, and reserved IP ranges on every hop), redirect cap, 50 MB size
/// limit, and `%PDF-` magic header validation.
async fn fetch_remote_pdf_ssrf_safe(raw_url: &str) -> Result<(String, Vec<u8>, String), (StatusCode, String)> {
    let mut current_url = reqwest::Url::parse(raw_url.trim())
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid URL: {e}")))?;

    for _hop in 0..=MAX_REMOTE_REDIRECTS {
        let scheme = current_url.scheme();
        if scheme != "http" && scheme != "https" {
            return Err((
                StatusCode::BAD_REQUEST,
                "Only http:// and https:// URLs are allowed.".to_string(),
            ));
        }
        if !current_url.username().is_empty() || current_url.password().is_some() {
            return Err((
                StatusCode::BAD_REQUEST,
                "URLs with embedded credentials are not allowed.".to_string(),
            ));
        }
        let host = current_url
            .host_str()
            .ok_or_else(|| (StatusCode::BAD_REQUEST, "URL is missing a host.".to_string()))?
            .to_string();
        let port = current_url
            .port_or_known_default()
            .ok_or_else(|| (StatusCode::BAD_REQUEST, "URL is missing a port.".to_string()))?;

        // Resolve DNS and block any private/loopback/link-local addresses (SSRF protection)
        let resolved: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("Failed to resolve host `{host}`: {e}"),
                )
            })?
            .collect();

        if resolved.is_empty() {
            return Err((
                StatusCode::BAD_GATEWAY,
                format!("Host `{host}` resolved to no IP addresses."),
            ));
        }
        for addr in &resolved {
            if is_blocked_ip(addr.ip()) {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "Blocked remote URL: host `{host}` resolves to private/loopback/link-local address."
                    ),
                ));
            }
        }
        let pinned_addr = resolved[0];

        let client = reqwest::Client::builder()
            .user_agent("akshar/0.1 (pure-rust nepali pdf workbench)")
            .timeout(std::time::Duration::from_secs(45))
            .redirect(reqwest::redirect::Policy::none())
            .resolve(&host, pinned_addr)
            .build()
            .map_err(internal_err)?;

        let mut resp = client
            .get(current_url.clone())
            .send()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("Failed to fetch remote PDF: {e}")))?;

        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    (
                        StatusCode::BAD_GATEWAY,
                        "Remote server returned redirect without Location header.".to_string(),
                    )
                })?;
            current_url = current_url
                .join(loc)
                .map_err(|e| (StatusCode::BAD_GATEWAY, format!("Invalid redirect URL: {e}")))?;
            continue;
        }

        if !resp.status().is_success() {
            return Err((
                StatusCode::BAD_GATEWAY,
                format!(
                    "Remote server returned HTTP {} for {}",
                    resp.status(),
                    current_url
                ),
            ));
        }

        if let Some(len) = resp.content_length()
            && len as usize > MAX_REMOTE_PDF_BYTES
        {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "Remote PDF exceeds maximum allowed size of {} MB.",
                    MAX_REMOTE_PDF_BYTES / (1024 * 1024)
                ),
            ));
        }

        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("Failed reading remote PDF stream: {e}")))?
        {
            if bytes.len() + chunk.len() > MAX_REMOTE_PDF_BYTES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "Remote PDF exceeds maximum allowed size of {} MB.",
                        MAX_REMOTE_PDF_BYTES / (1024 * 1024)
                    ),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }

        if !bytes.starts_with(b"%PDF-") {
            return Err((
                StatusCode::BAD_REQUEST,
                "Remote URL did not return a valid PDF (%PDF- header missing).".to_string(),
            ));
        }

        let filename = derive_filename_from_remote_url(&current_url);
        return Ok((filename, bytes, current_url.to_string()));
    }

    Err((
        StatusCode::BAD_GATEWAY,
        "Too many redirects while fetching remote PDF.".to_string(),
    ))
}

async fn import_document_from_url(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ImportUrlRequest>,
) -> Result<(StatusCode, Json<DocumentSummary>), (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;

    let trimmed_url = req.url.trim();
    if let Some(existing) = state
        .db
        .find_document_by_source_url(trimmed_url)
        .map_err(internal_err)?
        && existing.has_pdf
    {
        return Ok((StatusCode::OK, Json(existing)));
    }

    let (filename, bytes, final_url) = fetch_remote_pdf_ssrf_safe(trimmed_url).await?;
    let sha256 = hex::encode(Sha256::digest(&bytes));

    if let Some(existing) = state
        .db
        .find_document_by_sha256(&sha256)
        .map_err(internal_err)?
    {
        if !existing.has_pdf {
            let (_, pdf_path) = state.store_pdf_file(&bytes).map_err(internal_err)?;
            let updated = state
                .db
                .attach_pdf_to_document(
                    &existing.id,
                    pdf_path.to_string_lossy().as_ref(),
                    &sha256,
                    Some(&final_url),
                )
                .map_err(internal_err)?
                .unwrap_or(existing);
            return Ok((StatusCode::OK, Json(updated)));
        }
        if existing.source_url.is_none()
            && let Some(updated) = state
                .db
                .set_document_source_url(&existing.id, Some(&final_url))
                .map_err(internal_err)?
        {
            return Ok((StatusCode::OK, Json(updated)));
        }
        return Ok((StatusCode::OK, Json(existing)));
    }

    let domain = req.domain_tag.unwrap_or(DomainTag::Private);
    let summary = state
        .ingest_pdf_bytes_with_source(&filename, &bytes, domain, false, Some(&final_url))
        .map_err(internal_err)?;
    Ok((StatusCode::CREATED, Json(summary)))
}

async fn export_document_state(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, (StatusCode, String)> {
    let portable = state
        .db
        .export_portable_state(&id)
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "document not found".to_string()))?;

    let base_name = portable
        .filename
        .trim_end_matches(".pdf")
        .trim_end_matches(".PDF");
    let body = serde_json::to_string_pretty(&portable).map_err(internal_err)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/json; charset=utf-8".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                safe_content_disposition(base_name, ".akshar.json"),
            ),
        ],
        body,
    )
        .into_response())
}

#[derive(Deserialize)]
struct ImportStateQuery {
    target_doc_id: Option<String>,
}

async fn import_document_state(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ImportStateQuery>,
    Json(payload): Json<PortableDocumentState>,
) -> Result<(StatusCode, Json<DocumentSummary>), (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    if payload.schema_version == 0 || payload.schema_version > PORTABLE_STATE_SCHEMA_VERSION {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "Unsupported schema_version {} (expected 1)",
                payload.schema_version
            ),
        ));
    }
    let summary = state
        .db
        .import_portable_state(&payload, q.target_doc_id.as_deref())
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("not found") {
                (StatusCode::NOT_FOUND, msg)
            } else {
                (StatusCode::BAD_REQUEST, msg)
            }
        })?;
    Ok((StatusCode::OK, Json(summary)))
}

async fn attach_document_pdf(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    mut multipart: Multipart,
) -> Result<Json<DocumentSummary>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let mut pdf_bytes: Option<Vec<u8>> = None;
    let mut source_url: Option<String> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("multipart error: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, format!("failed to read upload: {e}")))?;
                pdf_bytes = Some(data.to_vec());
            }
            "source_url" => {
                if let Ok(val) = field.text().await {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        source_url = Some(trimmed.to_string());
                    }
                }
            }
            _ => {}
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

    let (sha256, pdf_path) = state.store_pdf_file(&bytes).map_err(internal_err)?;
    let updated = state
        .db
        .attach_pdf_to_document(
            &id,
            pdf_path.to_string_lossy().as_ref(),
            &sha256,
            source_url.as_deref(),
        )
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "document not found".to_string()))?;
    Ok(Json(updated))
}

async fn attach_document_pdf_url(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ImportUrlRequest>,
) -> Result<Json<DocumentSummary>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let (_filename, bytes, final_url) = fetch_remote_pdf_ssrf_safe(req.url.trim()).await?;
    let (sha256, pdf_path) = state.store_pdf_file(&bytes).map_err(internal_err)?;
    let updated = state
        .db
        .attach_pdf_to_document(
            &id,
            pdf_path.to_string_lossy().as_ref(),
            &sha256,
            Some(&final_url),
        )
        .map_err(internal_err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "document not found".to_string()))?;
    Ok(Json(updated))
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

fn write_cache_file_atomic(cache_path: &std::path::Path, bytes: &[u8]) {
    let tmp = cache_path.with_extension(format!("{}.part", Uuid::new_v4()));
    if std::fs::write(&tmp, bytes).is_ok()
        && std::fs::rename(&tmp, cache_path).is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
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
    if pdf_path.trim().is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            "source PDF not attached yet".to_string(),
        ));
    }

    let pdf_bytes = std::fs::read(&pdf_path).map_err(internal_err)?;
    let png = tokio::task::spawn_blocking(move || render_page_png(&pdf_bytes, page_num, 150.0))
        .await
        .map_err(internal_err)?
        .map_err(internal_err)?;

    write_cache_file_atomic(&cache_path, &png);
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
    if pdf_path.trim().is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            "source PDF not attached yet".to_string(),
        ));
    }

    let pdf_bytes = std::fs::read(&pdf_path).map_err(internal_err)?;
    let png = tokio::task::spawn_blocking(move || {
        render_block_crop(&pdf_bytes, page_num, bbox, 0.015, 300.0)
    })
    .await
    .map_err(internal_err)?
    .map_err(internal_err)?;

    write_cache_file_atomic(&cache_path, &png);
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
            if pdf_path.trim().is_empty() {
                return Err((
                    StatusCode::NOT_FOUND,
                    "source PDF not attached yet — attach the original PDF first".to_string(),
                ));
            }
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
            let extra = embedded_extra_script_fonts().map_err(internal_err)?;
            let pdf_bytes = tokio::task::spawn_blocking(move || {
                export_unicode_pdf_with_scripts(&title, &blocks, mode, &fonts, &extra)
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
    if pdf_path.trim().is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            "source PDF not attached yet".to_string(),
        ));
    }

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
        let _ = state.db.set_block_english_text(&block_id, &res.text);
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

#[derive(Deserialize)]
struct LeaseJobPayload {
    worker_id: String,
    #[serde(default = "default_lease_secs")]
    lease_secs: i64,
}

fn default_lease_secs() -> i64 {
    DEFAULT_LEASE_SECS
}

#[derive(Deserialize)]
struct CompleteJobPayload {
    worker_id: String,
    result_text: String,
}

#[derive(Deserialize)]
struct FailJobPayload {
    worker_id: String,
    error: String,
    #[serde(default = "default_backoff_secs")]
    backoff_secs: i64,
}

fn default_backoff_secs() -> i64 {
    DEFAULT_BACKOFF_SECS
}

fn now_epoch_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn map_job_err(err: JobError) -> (StatusCode, String) {
    let status = match err {
        JobError::NotFound(_) => StatusCode::NOT_FOUND,
        JobError::WorkerMismatch { .. }
        | JobError::LeaseExpired { .. }
        | JobError::InvalidState { .. } => StatusCode::CONFLICT,
        JobError::InvalidInput(_) => StatusCode::BAD_REQUEST,
        JobError::Db(_) | JobError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, err.to_string())
}

async fn jobs_enqueue(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<EnqueueJobRequest>,
) -> Result<(StatusCode, Json<OcrJob>), (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let job = state
        .jobs
        .enqueue_job(&req, now_epoch_secs())
        .map_err(map_job_err)?;
    Ok((StatusCode::CREATED, Json(job)))
}

async fn jobs_lease(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LeaseJobPayload>,
) -> Result<Json<Option<OcrJob>>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let job = state
        .jobs
        .lease_next_job(&req.worker_id, req.lease_secs, now_epoch_secs())
        .map_err(map_job_err)?;
    Ok(Json(job))
}

async fn jobs_complete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CompleteJobPayload>,
) -> Result<Json<OcrJob>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let job = state
        .jobs
        .complete_job(&id, &req.worker_id, &req.result_text, now_epoch_secs())
        .map_err(map_job_err)?;
    Ok(Json(job))
}

async fn jobs_fail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<FailJobPayload>,
) -> Result<Json<OcrJob>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let job = state
        .jobs
        .fail_job(
            &id,
            &req.worker_id,
            &req.error,
            req.backoff_secs,
            now_epoch_secs(),
        )
        .map_err(map_job_err)?;
    Ok(Json(job))
}

async fn jobs_stats(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<JobStats>, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let stats = state.jobs.stats().map_err(map_job_err)?;
    Ok(Json(stats))
}

const MAX_FORM_SCHEMA_BYTES: usize = 256 * 1024;

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn list_form_schemas(
    State(state): State<Arc<AppState>>,
) -> Result<
    ([(header::HeaderName, &'static str); 1], Json<Vec<FormSchemaSummary>>),
    (StatusCode, String),
> {
    let schemas = state.db.list_form_schemas().map_err(internal_err)?;
    Ok(([(header::CACHE_CONTROL, "no-cache")], Json(schemas)))
}

async fn get_form_schema(
    State(state): State<Arc<AppState>>,
    AxumPath(sha256): AxumPath<String>,
) -> Result<([(header::HeaderName, &'static str); 1], Json<FormSchema>), (StatusCode, String)> {
    let sha256 = sha256.trim();
    if !is_valid_sha256_hex(sha256) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid pdf_sha256: expected 64 hexadecimal characters".to_string(),
        ));
    }
    match state.db.get_form_schema(sha256).map_err(internal_err)? {
        Some(schema) => Ok(([(header::CACHE_CONTROL, "no-cache")], Json(schema))),
        None => Err((
            StatusCode::NOT_FOUND,
            format!("No form schema registered for {sha256}"),
        )),
    }
}

async fn put_form_schema(
    State(state): State<Arc<AppState>>,
    AxumPath(sha256): AxumPath<String>,
    req: axum::extract::Request,
) -> Result<Json<FormSchemaSummary>, (StatusCode, String)> {
    // Check auth and path digest BEFORE buffering or parsing the request body.
    state.require_private_or_admin(req.headers())?;
    let path_sha = sha256.trim();
    if !is_valid_sha256_hex(path_sha) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid path sha256: expected 64 hexadecimal characters".to_string(),
        ));
    }
    let bytes = axum::body::to_bytes(req.into_body(), MAX_FORM_SCHEMA_BYTES)
        .await
        .map_err(|_| {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                "Form schema exceeds 256 KiB limit".to_string(),
            )
        })?;
    let schema: FormSchema = serde_json::from_slice(&bytes).map_err(|e| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Invalid FormSchema JSON: {e}"),
        )
    })?;
    if schema.schema_version != FORM_SCHEMA_VERSION {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "Unsupported schema_version {} (expected {FORM_SCHEMA_VERSION})",
                schema.schema_version
            ),
        ));
    }
    let body_sha = schema.pdf_sha256.trim();
    if !is_valid_sha256_hex(body_sha) || !body_sha.eq_ignore_ascii_case(path_sha) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Payload pdf_sha256 must be a valid 64-hex digest matching the path parameter"
                .to_string(),
        ));
    }
    schema
        .validate()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let summary = state.db.upsert_form_schema(&schema).map_err(internal_err)?;
    Ok(Json(summary))
}

async fn delete_form_schema(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(sha256): AxumPath<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    state.require_private_or_admin(&headers)?;
    let path_sha = sha256.trim();
    if !is_valid_sha256_hex(path_sha) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid path sha256: expected 64 hexadecimal characters".to_string(),
        ));
    }
    if state.db.delete_form_schema(path_sha).map_err(internal_err)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            format!("No form schema registered for {path_sha}"),
        ))
    }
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

    let html_response = |data: Vec<u8>| {
        let mut resp = (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()),
                (
                    header::CACHE_CONTROL,
                    "no-store, no-cache, must-revalidate".to_string(),
                ),
            ],
            data,
        )
            .into_response();
        let headers = resp.headers_mut();
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            header::HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::X_FRAME_OPTIONS,
            header::HeaderValue::from_static("SAMEORIGIN"),
        );
        headers.insert(
            header::REFERRER_POLICY,
            header::HeaderValue::from_static("no-referrer"),
        );
        resp
    };

    let lower_path = path.to_ascii_lowercase();
    if !path.is_empty()
        && let Some(asset) = WebAssets::get(path)
    {
        if lower_path.ends_with(".html") {
            return html_response(asset.data.into_owned());
        }
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        return (
            [
                (header::CONTENT_TYPE, mime.as_ref().to_string()),
                (
                    header::CACHE_CONTROL,
                    "public, max-age=31536000, immutable".to_string(),
                ),
            ],
            asset.data.into_owned(),
        )
            .into_response();
    }

    // Never serve index.html for missing static assets (.js/.wasm/.css/.html)
    if lower_path.ends_with(".js")
        || lower_path.ends_with(".wasm")
        || lower_path.ends_with(".css")
        || lower_path.ends_with(".html")
    {
        return StatusCode::NOT_FOUND.into_response();
    }

    match WebAssets::get("index.html") {
        Some(index) => html_response(index.data.into_owned()),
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
    tracing::error!("internal server error: {err}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal server error".to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn jobs_routes_enforce_admin_auth_and_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(
                dir.path().to_path_buf(),
                true,
                Some("secret-token".to_string()),
            )
            .unwrap(),
        );
        let app = build_router(state);

        // Unauthenticated request in --public-corpus mode must be rejected with 403.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/jobs/stats")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Enqueue with valid admin bearer token.
        let enq_body = serde_json::json!({
            "document_id": "doc-http-1",
            "page_number": 1,
            "backend": "tesseract",
            "license_tag": "synthetic",
            "max_attempts": 2
        });
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/jobs")
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(enq_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let created: OcrJob = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(created.status, crate::jobs::JobStatus::Pending);

        // Lease the job.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/jobs/lease")
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"worker_id": "w-http", "lease_secs": 60}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let leased: Option<OcrJob> = serde_json::from_slice(&bytes).unwrap();
        let leased = leased.expect("expected leased job");
        assert_eq!(leased.id, created.id);

        // Wrong worker completion returns 409 Conflict.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/jobs/{}/complete", leased.id))
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"worker_id": "other-worker", "result_text": "bad"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CONFLICT);

        // Correct worker completion succeeds.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/jobs/{}/complete", leased.id))
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({"worker_id": "w-http", "result_text": "नेपाल"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // Stats reflect completed job.
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/jobs/stats")
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let stats: JobStats = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(stats.done, 1);
        assert_eq!(stats.total, 1);
    }

    #[tokio::test]
    async fn form_schemas_routes_enforce_auth_validation_and_crud() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(
                dir.path().to_path_buf(),
                true,
                Some("secret-token".to_string()),
            )
            .unwrap(),
        );
        let app = build_router(state);

        let sha_lower = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sha_upper = sha_lower.to_ascii_uppercase();

        let schema_json = serde_json::json!({
            "schema_version": FORM_SCHEMA_VERSION,
            "pdf_sha256": sha_upper,
            "title": "Sample Permit Form",
            "page_count": 1,
            "fields": [{
                "id": "applicant_name",
                "page_number": 1,
                "label": "Applicant Name",
                "rect": { "x": 40.0, "y": 80.0, "width": 180.0, "height": 20.0 },
                "field_type": "text",
                "required": true,
                "font_size_pt": 10.0,
                "color": "#0033CC"
            }]
        });

        // GET list is public even in --public-corpus mode.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/form-schemas")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let list: Vec<FormSchemaSummary> = serde_json::from_slice(&bytes).unwrap();
        assert!(list.is_empty());

        // GET unknown returns 404.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/form-schemas/{sha_lower}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // PUT without admin bearer token returns 403.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha_lower}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(schema_json.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // PUT with invalid path sha256 returns 400.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/form-schemas/not-a-sha")
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(schema_json.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        // PUT with wrong schema_version returns 400.
        let mut bad_ver = schema_json.clone();
        bad_ver["schema_version"] = serde_json::json!(99);
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha_lower}"))
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bad_ver.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        // PUT with mismatched payload sha256 returns 400.
        let mut mismatched = schema_json.clone();
        mismatched["pdf_sha256"] =
            serde_json::json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha_lower}"))
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(mismatched.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        // Valid PUT succeeds with case-insensitive sha256 matching.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha_lower}"))
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(schema_json.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let summary: FormSchemaSummary = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(summary.pdf_sha256, sha_lower);
        assert_eq!(summary.field_count, 1);

        // Public GET list and GET by uppercase SHA both succeed.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/form-schemas")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let list: Vec<FormSchemaSummary> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].pdf_sha256, sha_lower);

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/form-schemas/{sha_upper}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let fetched: FormSchema = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fetched.pdf_sha256, sha_lower);
        assert_eq!(fetched.title, "Sample Permit Form");

        // DELETE without admin bearer token returns 403.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/form-schemas/{sha_lower}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // DELETE with valid token deletes and second DELETE returns 404.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/form-schemas/{sha_upper}"))
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);

        let res = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/form-schemas/{sha_lower}"))
                    .header(header::AUTHORIZATION, "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn form_schemas_redteam_hardening_and_sqlite_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let sha = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

        // 1. Public-corpus mode: pre-auth 403 even on oversized body, 413 when authenticated
        let state_pub = Arc::new(
            AppState::new(dir.path().to_path_buf(), true, Some("  admin-pw\n".into())).unwrap(),
        );
        let app_pub = build_router(state_pub);
        let big = vec![b'a'; MAX_FORM_SCHEMA_BYTES + 1024];

        let res = app_pub
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(big.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        let res = app_pub
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha}"))
                    .header(header::AUTHORIZATION, "Bearer admin-pw")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(big))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);

        // 2. Reject invalid page_count == 0 and bad color via FormSchema::validate()
        let bad_body = serde_json::json!({
            "schema_version": FORM_SCHEMA_VERSION,
            "pdf_sha256": sha,
            "title": "Bad",
            "page_count": 0,
            "fields": []
        })
        .to_string();
        let res = app_pub
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha}"))
                    .header(header::AUTHORIZATION, "Bearer admin-pw")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bad_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        // 3. Valid PUT persists across reopen + GET sends Cache-Control: no-cache
        let valid_body = serde_json::json!({
            "schema_version": FORM_SCHEMA_VERSION,
            "pdf_sha256": sha,
            "title": "Demo Form",
            "page_count": 1,
            "fields": [{
                "id": "f1",
                "page_number": 1,
                "label": "Name",
                "rect": { "x": 10.0, "y": 20.0, "width": 100.0, "height": 18.0 },
                "color": "#0033CC",
                "font_size_pt": 10.0
            }]
        })
        .to_string();
        let res = app_pub
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/form-schemas/{sha}"))
                    .header(header::AUTHORIZATION, "Bearer admin-pw")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(valid_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        drop(app_pub);

        // 4. Reopen DB in private mode: data persisted, no wildcard CORS header
        let state_priv = Arc::new(AppState::new(dir.path().to_path_buf(), false, None).unwrap());
        let app_priv = build_router(state_priv);
        let res = app_priv
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/form-schemas/{sha}"))
                    .header(header::ORIGIN, "https://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );
        assert!(
            res.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none()
        );
    }
}
