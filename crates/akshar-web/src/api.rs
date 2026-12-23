use akshar_transcode::SearchOptions;
use akshar_types::{
    AppConfigDto, ArenaVoteRequest, ArenaVoteResponse, BlockDto, DocumentDetail, DocumentSummary,
    DownloadLocalModelRequest, FetchModelsRequest, FetchModelsResponse, LlmActionResponse,
    LocalLlamaStatus, LocalModelInfo, PageSummary, RevisionDto, SearchHitDto, SettingsDto,
    StartLocalLlamaRequest, TestLlmResponse, UpdateBlockRequest, UpdateDocumentMetaRequest,
    UpdateSettingsRequest,
};
#[cfg(not(feature = "static-wasm"))]
use akshar_types::UpdatePageRequest;
#[cfg(not(feature = "static-wasm"))]
use gloo_net::http::Request;
use wasm_bindgen::JsCast;

pub const IS_STATIC_WASM: bool = cfg!(feature = "static-wasm");

/// Returns the active base path prefix without a trailing slash (e.g. `""` at root `/`
/// or `"/akshar"` when `<base href="/akshar/" />` is injected by Trunk `--public-url`).
pub fn app_base_path() -> String {
    if let Some(win) = web_sys::window()
        && let Some(doc) = win.document()
        && let Ok(Some(base_el)) = doc.query_selector("base[href]")
        && let Some(href) = base_el.get_attribute("href")
        && let Ok(origin) = win.location().origin()
        && let Ok(url) = web_sys::Url::new_with_base(&href, &origin)
    {
        let trimmed = url.pathname().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    String::new()
}

/// Prefix an internal SPA route (`"/"`, `"/scratchpad"`, `"/doc/<id>"`) with the active
/// `<base href>` path so `<A href=...>` and `use_navigate()` work identically at `/` and `/akshar/`.
pub fn app_route(path: &str) -> String {
    let base = app_base_path();
    let normalized = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    if base.is_empty() {
        normalized
    } else if normalized == "/" {
        format!("{base}/")
    } else {
        format!("{base}{normalized}")
    }
}

pub fn get_admin_token() -> Option<String> {
    let win = web_sys::window()?;
    let storage = win.local_storage().ok()??;
    storage
        .get_item("akshar_admin_token")
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
}

pub fn set_admin_token(token: &str) {
    if let Some(win) = web_sys::window()
        && let Ok(Some(storage)) = win.local_storage()
    {
        if token.trim().is_empty() {
            let _ = storage.remove_item("akshar_admin_token");
        } else {
            let _ = storage.set_item("akshar_admin_token", token.trim());
        }
    }
}

pub fn get_or_create_arena_session_token() -> String {
    if let Some(win) = web_sys::window()
        && let Ok(Some(storage)) = win.local_storage()
    {
        if let Ok(Some(existing)) = storage.get_item("akshar_arena_session")
            && !existing.is_empty()
        {
            return existing;
        }
        let rand_a = (js_sys::Math::random() * 1e16) as u64;
        let rand_b = (js_sys::Math::random() * 1e16) as u64;
        let token = format!("sess-{rand_a:016x}-{rand_b:016x}");
        let _ = storage.set_item("akshar_arena_session", &token);
        return token;
    }
    "sess-ephemeral".to_string()
}

#[cfg(not(feature = "static-wasm"))]
fn with_auth(req: gloo_net::http::RequestBuilder) -> gloo_net::http::RequestBuilder {
    if let Some(tok) = get_admin_token() {
        req.header("Authorization", &format!("Bearer {tok}"))
    } else {
        req
    }
}

pub async fn fetch_app_config() -> Result<AppConfigDto, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::fetch_app_config().await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = Request::get("/api/config")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<AppConfigDto>().await.map_err(|e| e.to_string())
    }
}

pub async fn fetch_documents(domain: Option<&str>) -> Result<Vec<DocumentSummary>, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::fetch_documents(domain).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let url = match domain {
            Some(d) if !d.is_empty() && d != "all" => format!("/api/documents?domain={d}"),
            _ => "/api/documents".to_string(),
        };
        let resp = Request::get(&url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<Vec<DocumentSummary>>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn upload_pdf(file: web_sys::File, domain_tag: &str) -> Result<DocumentSummary, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::upload_pdf(file, domain_tag).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let form = web_sys::FormData::new().map_err(|e| format!("{e:?}"))?;
        form.append_with_blob_and_filename("file", &file, &file.name())
            .map_err(|e| format!("{e:?}"))?;
        form.append_with_str("domain_tag", domain_tag)
            .map_err(|e| format!("{e:?}"))?;

        let req = with_auth(Request::post("/api/documents"))
            .body(form)
            .map_err(|e| e.to_string())?;
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.ok() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("Upload failed ({}): {body}", resp.status()));
        }
        resp.json::<DocumentSummary>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn fetch_document(id: &str) -> Result<DocumentDetail, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::fetch_document(id).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = Request::get(&format!("/api/documents/{id}"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<DocumentDetail>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn delete_document(id: &str) -> Result<(), String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::delete_document(id).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let _ = id;
        Err("Document deletion is only enabled in Local Browser Wasm mode.".to_string())
    }
}

pub async fn load_page_image_src(doc_id: &str, page_num: usize) -> Result<String, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::load_page_image_src(doc_id, page_num).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        Ok(format!("/api/documents/{doc_id}/pages/{page_num}/image"))
    }
}

pub async fn export_document(doc_id: &str, format: &str) -> Result<String, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::export_document(doc_id, format).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let _ = (doc_id, format);
        Err("Use direct export link in server mode.".to_string())
    }
}

pub async fn update_document_meta(
    id: &str,
    payload: &UpdateDocumentMetaRequest,
) -> Result<DocumentSummary, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::update_document_meta(id, payload).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::patch(&format!("/api/documents/{id}")))
            .json(payload)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<DocumentSummary>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn update_page_approved(
    doc_id: &str,
    page_num: usize,
    approved: bool,
) -> Result<PageSummary, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::update_page_approved(doc_id, page_num, approved).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let payload = UpdatePageRequest { approved };
        let resp = with_auth(Request::patch(&format!(
            "/api/documents/{doc_id}/pages/{page_num}"
        )))
        .json(&payload)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<PageSummary>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn update_block(
    block_id: &str,
    payload: &UpdateBlockRequest,
) -> Result<BlockDto, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::update_block(block_id, payload).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::patch(&format!("/api/blocks/{block_id}")))
            .json(payload)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Save failed ({}): {txt}", resp.status()));
        }
        resp.json::<BlockDto>().await.map_err(|e| e.to_string())
    }
}

pub async fn fetch_revisions(block_id: &str) -> Result<Vec<RevisionDto>, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::fetch_revisions(block_id).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = Request::get(&format!("/api/blocks/{block_id}/revisions"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<Vec<RevisionDto>>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn rollback_revision(block_id: &str, rev_id: &str) -> Result<BlockDto, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::rollback_revision(block_id, rev_id).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::post(&format!(
            "/api/blocks/{block_id}/rollback/{rev_id}"
        )))
        .send()
        .await
        .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<BlockDto>().await.map_err(|e| e.to_string())
    }
}

pub async fn run_llm_action(block_id: &str, action: &str) -> Result<LlmActionResponse, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::run_llm_action(block_id, action).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::post(&format!("/api/blocks/{block_id}/{action}")))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("LLM action failed ({}): {txt}", resp.status()));
        }
        resp.json::<LlmActionResponse>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn search_blocks(
    query: &str,
    opts: SearchOptions,
) -> Result<Vec<SearchHitDto>, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::search_blocks(query, opts).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let encoded = js_sys::encode_uri_component(query);
        let mut url = format!("/api/search?q={encoded}");
        if opts.fuzzy {
            url.push_str("&fuzzy=true");
        }
        if opts.regex {
            url.push_str("&regex=true");
        }
        if opts.case_sensitive {
            url.push_str("&case_sensitive=true");
        }
        if opts.whole_word {
            url.push_str("&whole_word=true");
        }
        let resp = Request::get(&url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body)
                && let Some(msg) = val.get("error").and_then(|v| v.as_str())
            {
                return Err(msg.to_string());
            }
            if !body.trim().is_empty() {
                return Err(body);
            }
            return Err(format!("HTTP {status}"));
        }
        resp.json::<Vec<SearchHitDto>>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn submit_arena_vote(payload: &ArenaVoteRequest) -> Result<ArenaVoteResponse, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::submit_arena_vote(payload).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = Request::post("/api/arena/vote")
            .json(payload)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Vote failed ({}): {txt}", resp.status()));
        }
        resp.json::<ArenaVoteResponse>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn fetch_settings() -> Result<SettingsDto, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::fetch_settings().await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::get("/api/settings"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<SettingsDto>().await.map_err(|e| e.to_string())
    }
}

pub async fn save_settings(payload: &UpdateSettingsRequest) -> Result<SettingsDto, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::save_settings(payload).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::put("/api/settings"))
            .json(payload)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Settings save failed ({}): {txt}", resp.status()));
        }
        resp.json::<SettingsDto>().await.map_err(|e| e.to_string())
    }
}

pub async fn test_settings() -> Result<TestLlmResponse, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::test_settings().await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::post("/api/settings/test"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Test failed ({}): {txt}", resp.status()));
        }
        resp.json::<TestLlmResponse>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn fetch_available_models(
    payload: &FetchModelsRequest,
) -> Result<FetchModelsResponse, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::fetch_available_models(payload).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::post("/api/settings/models"))
            .json(payload)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Fetch models failed ({}): {txt}", resp.status()));
        }
        resp.json::<FetchModelsResponse>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn fetch_local_models() -> Result<LocalLlamaStatus, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::fetch_local_models().await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::get("/api/local-models"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<LocalLlamaStatus>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn download_local_model(
    payload: &DownloadLocalModelRequest,
) -> Result<LocalModelInfo, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::download_local_model(payload).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::post("/api/local-models/download"))
            .json(payload)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Download failed ({}): {txt}", resp.status()));
        }
        resp.json::<LocalModelInfo>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn start_local_llama(
    payload: &StartLocalLlamaRequest,
) -> Result<LocalLlamaStatus, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::start_local_llama(payload).await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::post("/api/local-models/start"))
            .json(payload)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Start llama-server failed ({}): {txt}", resp.status()));
        }
        resp.json::<LocalLlamaStatus>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn stop_local_llama() -> Result<LocalLlamaStatus, String> {
    #[cfg(feature = "static-wasm")]
    {
        crate::local_backend::stop_local_llama().await
    }
    #[cfg(not(feature = "static-wasm"))]
    {
        let resp = with_auth(Request::post("/api/local-models/stop"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.ok() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<LocalLlamaStatus>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub fn copy_to_clipboard(text: &str) {
    if let Some(win) = web_sys::window() {
        let nav = win.navigator();
        if let Ok(clip_val) = js_sys::Reflect::get(&nav, &"clipboard".into())
            && !clip_val.is_undefined()
            && !clip_val.is_null()
        {
            let _ = nav.clipboard().write_text(text);
        }
    }
}

pub fn event_target_value(ev: &web_sys::Event) -> String {
    let Some(target) = ev.target() else {
        return String::new();
    };
    if let Ok(input) = target.clone().dyn_into::<web_sys::HtmlInputElement>() {
        return input.value();
    }
    if let Ok(ta) = target.clone().dyn_into::<web_sys::HtmlTextAreaElement>() {
        return ta.value();
    }
    if let Ok(sel) = target.dyn_into::<web_sys::HtmlSelectElement>() {
        return sel.value();
    }
    String::new()
}
