use akshar_pdf::{
    EmbeddedFontBytes, ExportPdfBlock, ExportPdfMode, VISION_OCR_MAX_PNG_BYTES,
    export_original_ttf_pdf, export_unicode_pdf_with_scripts, extract_document_from_bytes,
    render_block_crop_bounded,
};
use akshar_transcode::{CompiledSearchQuery, SearchOptions, unicode_to_preeti};
use akshar_types::{
    ApiFormat, AppConfigDto, ArenaVoteRequest, ArenaVoteResponse, AvailableModelDto, BlockDto,
    DocumentDetail, DocumentSummary, DomainTag, DownloadLocalModelRequest, FetchModelsRequest,
    FetchModelsResponse, LlmActionResponse, LocalLlamaStatus, LocalModelInfo,
    PORTABLE_STATE_SCHEMA_VERSION, PageDetail, PageSummary, PortableDocumentState, RevisionDto,
    SearchHitDto, SettingsDto, StartLocalLlamaRequest, TestLlmResponse, UpdateBlockRequest,
    UpdateDocumentMetaRequest, VerificationState, aggregate_document_fonts, extract_bs_dates,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use gloo_net::http::Request;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf as HayroPdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, BlobPropertyBag, HtmlAnchorElement, IdbDatabase, IdbObjectStore, IdbRequest,
    IdbTransaction, IdbTransactionMode, Url,
};

const DB_NAME: &str = "akshar_local_v1";
const DB_VERSION: u32 = 1;
const STORE_DOCUMENTS: &str = "documents";
const STORE_PDFS: &str = "pdfs";
const STORE_REVISIONS: &str = "revisions";
const STORE_BLOCK_DOC_MAP: &str = "block_doc_map";
const LLM_SETTINGS_STORAGE_KEY: &str = "akshar_static_llm_settings";

const VISION_SYSTEM_PROMPT: &str = "You are a verbatim Devanagari & English legal document transcriber for Nepali government gazettes, Supreme Court rulings, and land deeds. Transcribe every Devanagari word and inline English span EXACTLY as printed. NEVER modernize archaic legal spellings (e.g. preserve शर्तहरू, रजिष्ट्रेशन, कानून). NEVER alter or convert between Devanagari numerals (०-९) and Arabic numerals (0-9). Output ONLY the transcribed UTF-8 text with no commentary or markdown fences.";

const TYPO_CLEANUP_SYSTEM_PROMPT: &str = "You fix Devanagari OCR/scan typos in Nepali legal and regulatory documents (such as विकि -> बिक्री, कायालय -> कार्यालय). STRICT RULES: (1) Lock ALL digits (Devanagari ०-९ and Arabic 0-9), dates, currency amounts, land area units (रोपनी, आना, पैसा, दाम, Sq. M.), docket numbers, and proper nouns verbatim. (2) Do NOT paraphrase or modernize archaic legal vocabulary. (3) Return ONLY the cleaned text.";

const TRANSLATE_SYSTEM_PROMPT: &str = "You are a certified Nepali-to-English legal and regulatory translator. Produce a faithful, formal English translation of the provided Nepali clause. Preserve all statutory references, Bikram Sambat dates, docket numbers, currency amounts, and land area measurements accurately. Output ONLY the English translation.";

struct CachedActivePdf {
    doc_id: String,
    pdf_bytes: Arc<Vec<u8>>,
    pdf: Arc<HayroPdf>,
}

thread_local! {
    static DB_CACHE: RefCell<Option<IdbDatabase>> = const { RefCell::new(None) };
    static DB_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static DOC_IMAGE_GENERATIONS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
    static DELETED_DOC_IDS: RefCell<std::collections::HashSet<String>> = RefCell::new(std::collections::HashSet::new());
    static DOC_MUTATION_LOCKS: RefCell<HashMap<String, DocLockState>> = RefCell::new(HashMap::new());
    static PAGE_IMAGE_CACHE: RefCell<HashMap<(String, usize), String>> = RefCell::new(HashMap::new());
    static ACTIVE_PDF_CACHE: RefCell<Option<CachedActivePdf>> = const { RefCell::new(None) };
    static FONT_CACHE: RefCell<Option<EmbeddedFontBytes>> = const { RefCell::new(None) };
}

struct DocLockState {
    held: bool,
    waiters: std::collections::VecDeque<std::task::Waker>,
}

struct DocLockGuard {
    doc_id: String,
}

impl Drop for DocLockGuard {
    fn drop(&mut self) {
        let next_waker = DOC_MUTATION_LOCKS.with(|map| {
            let mut m = map.borrow_mut();
            if let Some(st) = m.get_mut(&self.doc_id) {
                st.held = false;
                if let Some(w) = st.waiters.pop_front() {
                    st.held = true;
                    return Some(w);
                }
                m.remove(&self.doc_id);
            }
            None
        });
        if let Some(w) = next_waker {
            w.wake();
        }
    }
}

/// Per-`doc_id` single-threaded async FIFO queue serializing IndexedDB document mutations.
async fn lock_document_mutations(doc_id: &str) -> DocLockGuard {
    struct AcquireDocLock {
        doc_id: String,
        queued: bool,
    }
    impl std::future::Future for AcquireDocLock {
        type Output = DocLockGuard;
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            let acquired = DOC_MUTATION_LOCKS.with(|map| {
                let mut m = map.borrow_mut();
                let st = m.entry(self.doc_id.clone()).or_insert_with(|| DocLockState {
                    held: false,
                    waiters: std::collections::VecDeque::new(),
                });
                if self.queued && st.held {
                    // Woken up directly with ownership transferred from Drop.
                    return true;
                }
                if !st.held {
                    st.held = true;
                    return true;
                }
                st.waiters.push_back(cx.waker().clone());
                false
            });
            if acquired {
                std::task::Poll::Ready(DocLockGuard {
                    doc_id: self.doc_id.clone(),
                })
            } else {
                self.queued = true;
                std::task::Poll::Pending
            }
        }
    }
    AcquireDocLock {
        doc_id: doc_id.to_string(),
        queued: false,
    }
    .await
}

fn current_doc_image_gen(doc_id: &str) -> u64 {
    DOC_IMAGE_GENERATIONS.with(|m| m.borrow().get(doc_id).copied().unwrap_or(0))
}

fn bump_and_revoke_doc_images(doc_id: &str, mark_deleted: bool) {
    DOC_IMAGE_GENERATIONS.with(|m| {
        let mut map = m.borrow_mut();
        let next = map.get(doc_id).copied().unwrap_or(0).saturating_add(1);
        map.insert(doc_id.to_string(), next);
    });
    if mark_deleted {
        DELETED_DOC_IDS.with(|s| {
            s.borrow_mut().insert(doc_id.to_string());
        });
    }
    PAGE_IMAGE_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        let keys: Vec<(String, usize)> = map
            .keys()
            .filter(|(did, _)| did == doc_id)
            .cloned()
            .collect();
        for k in keys {
            if let Some(url) = map.remove(&k) {
                let _ = Url::revoke_object_url(&url);
            }
        }
    });
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LocalLlmSettings {
    #[serde(default)]
    api_format: ApiFormat,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    vision_model: String,
    #[serde(default)]
    text_model: String,
}

impl LocalLlmSettings {
    fn is_configured(&self) -> bool {
        !self.base_url.trim().is_empty() || !self.api_key.trim().is_empty()
    }

    fn effective_base_url(&self) -> String {
        let trimmed = self.base_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            if self.api_format == ApiFormat::OpenAiCompatible
                && let Some(after_scheme) = trimmed
                    .strip_prefix("https://")
                    .or_else(|| trimmed.strip_prefix("http://"))
                && !after_scheme.contains('/')
            {
                return format!("{trimmed}/v1");
            }
            return trimmed.to_string();
        }
        match self.api_format {
            ApiFormat::AnthropicMessages => "https://api.anthropic.com".to_string(),
            ApiFormat::OpenAiCompatible => "https://api.openai.com/v1".to_string(),
        }
    }

    fn to_dto(&self) -> SettingsDto {
        SettingsDto {
            api_format: self.api_format,
            openai_base_url: self.base_url.clone(),
            openai_api_key_set: !self.api_key.trim().is_empty(),
            vision_model: self.vision_model.clone(),
            text_model: self.text_model.clone(),
        }
    }
}

fn load_llm_settings() -> LocalLlmSettings {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(LLM_SETTINGS_STORAGE_KEY).ok().flatten())
        .and_then(|json| serde_json::from_str::<LocalLlmSettings>(&json).ok())
        .unwrap_or_default()
}

fn store_llm_settings(cfg: &LocalLlmSettings) -> Result<(), String> {
    let win = web_sys::window().ok_or_else(|| "Browser window unavailable".to_string())?;
    let storage = win
        .local_storage()
        .map_err(js_err)?
        .ok_or_else(|| "localStorage unavailable".to_string())?;
    let json = serde_json::to_string(cfg).map_err(|e| e.to_string())?;
    storage
        .set_item(LLM_SETTINGS_STORAGE_KEY, &json)
        .map_err(js_err)
}

fn js_err(err: JsValue) -> String {
    if let Some(s) = err.as_string() {
        return s;
    }
    if let Ok(dom) = err.clone().dyn_into::<web_sys::DomException>() {
        return format!("{}: {}", dom.name(), dom.message());
    }
    if let Ok(msg) = js_sys::Reflect::get(&err, &JsValue::from_str("message"))
        && let Some(s) = msg.as_string()
    {
        return s;
    }
    format!("{err:?}")
}

fn new_uuid() -> String {
    if let Some(win) = web_sys::window()
        && let Ok(crypto) = js_sys::Reflect::get(&win, &JsValue::from_str("crypto"))
        && !crypto.is_undefined()
        && !crypto.is_null()
        && let Ok(fn_val) = js_sys::Reflect::get(&crypto, &JsValue::from_str("randomUUID"))
        && let Ok(func) = fn_val.dyn_into::<js_sys::Function>()
        && let Ok(res) = func.call0(&crypto)
        && let Some(s) = res.as_string()
    {
        return s;
    }
    let a = (js_sys::Math::random() * (u32::MAX as f64)) as u32;
    let b = (js_sys::Math::random() * (u16::MAX as f64)) as u16;
    let c = ((js_sys::Math::random() * 4096.0) as u16) | 0x4000;
    let d = ((js_sys::Math::random() * 16384.0) as u16) | 0x8000;
    let e1 = (js_sys::Math::random() * (u32::MAX as f64)) as u32;
    let e2 = (js_sys::Math::random() * (u16::MAX as f64)) as u16;
    format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e1:08x}{e2:04x}")
}

fn now_iso() -> String {
    js_sys::Date::new_0()
        .to_iso_string()
        .as_string()
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

fn resolve_asset_url(rel_path: &str) -> String {
    let clean = rel_path.trim_start_matches('/');
    if let Some(win) = web_sys::window()
        && let Some(doc) = win.document()
    {
        if let Ok(Some(base_el)) = doc.query_selector("base[href]")
            && let Some(href) = base_el.get_attribute("href")
            && let Ok(origin) = win.location().origin()
            && let Ok(url) = Url::new_with_base(&href, &origin)
        {
            let mut p = url.pathname();
            if !p.ends_with('/') {
                p.push('/');
            }
            return format!("{p}{clean}");
        }
        if let Ok(base_uri) = doc.base_uri()
            && let Some(uri) = base_uri
            && let Ok(url) = Url::new_with_base(clean, &uri)
        {
            return url.href();
        }
    }
    format!("/{clean}")
}

// ---------------------------------------------------------------------------
// IndexedDB Layer
// ---------------------------------------------------------------------------

fn invalidate_db_cache() {
    // Bump generation and drop the cached handle reference WITHOUT calling `db.close()` mid-flight
    // so concurrent IndexedDB transactions finish cleanly instead of aborting.
    DB_GENERATION.with(|g| g.set(g.get().saturating_add(1)));
    DB_CACHE.with(|c| {
        let _ = c.borrow_mut().take();
    });
}

async fn open_db() -> Result<IdbDatabase, String> {
    if let Some(db) = DB_CACHE.with(|c| c.borrow().clone()) {
        return Ok(db);
    }
    let open_gen = DB_GENERATION.with(|g| g.get());

    let win = web_sys::window().ok_or_else(|| "Browser window unavailable".to_string())?;
    let factory = win
        .indexed_db()
        .map_err(js_err)?
        .ok_or_else(|| "IndexedDB is unavailable in this browser context".to_string())?;

    let open_req = factory
        .open_with_u32(DB_NAME, DB_VERSION)
        .map_err(js_err)?;

    let req_upgrade = open_req.clone();
    let on_upgrade = Closure::once(move |_: web_sys::IdbVersionChangeEvent| {
        if let Ok(val) = req_upgrade.result()
            && let Ok(db) = val.dyn_into::<IdbDatabase>()
        {
            let existing = db.object_store_names();
            for store_name in [
                STORE_DOCUMENTS,
                STORE_PDFS,
                STORE_REVISIONS,
                STORE_BLOCK_DOC_MAP,
            ] {
                if !existing.contains(store_name) {
                    let _ = db.create_object_store(store_name);
                }
            }
        }
    });
    open_req.set_onupgradeneeded(Some(on_upgrade.as_ref().unchecked_ref()));

    let req_ok = open_req.clone();
    let req_err = open_req.clone();
    let mut on_success_slot: Option<Closure<dyn FnMut(web_sys::Event)>> = None;
    let mut on_error_slot: Option<Closure<dyn FnMut(web_sys::Event)>> = None;
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        let r_ok = req_ok.clone();
        let reject_ok = reject.clone();
        let on_success = Closure::once(move |_: web_sys::Event| match r_ok.result() {
            Ok(val) => {
                let _ = resolve.call1(&JsValue::NULL, &val);
            }
            Err(e) => {
                let _ = reject_ok.call1(&JsValue::NULL, &e);
            }
        });
        let r_err = req_err.clone();
        let on_error = Closure::once(move |_: web_sys::Event| {
            let err = r_err
                .error()
                .ok()
                .flatten()
                .map(JsValue::from)
                .unwrap_or_else(|| JsValue::from_str("Failed to open IndexedDB"));
            let _ = reject.call1(&JsValue::NULL, &err);
        });
        req_ok.set_onsuccess(Some(on_success.as_ref().unchecked_ref()));
        req_ok.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_success_slot = Some(on_success);
        on_error_slot = Some(on_error);
    });

    let res = JsFuture::from(promise).await.map_err(js_err);
    open_req.set_onupgradeneeded(None);
    open_req.set_onsuccess(None);
    open_req.set_onerror(None);
    drop(on_upgrade);
    drop(on_success_slot);
    drop(on_error_slot);

    let db = res?.dyn_into::<IdbDatabase>().map_err(js_err)?;

    let cached = DB_CACHE.with(|c| {
        let mut slot = c.borrow_mut();
        if DB_GENERATION.with(|g| g.get()) != open_gen {
            return db.clone();
        }
        if let Some(existing) = slot.as_ref() {
            db.close();
            return existing.clone();
        }
        let db_for_ver = db.clone();
        let on_versionchange = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            DB_CACHE.with(|cache| {
                *cache.borrow_mut() = None;
            });
            db_for_ver.close();
        });
        db.set_onversionchange(Some(on_versionchange.as_ref().unchecked_ref()));
        on_versionchange.forget();

        let on_close = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            DB_CACHE.with(|cache| {
                *cache.borrow_mut() = None;
            });
        });
        db.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        on_close.forget();

        *slot = Some(db.clone());
        db
    });

    Ok(cached)
}

async fn begin_tx(stores: &[&str], mode: IdbTransactionMode) -> Result<IdbTransaction, String> {
    let create = |db: &IdbDatabase| -> Result<IdbTransaction, JsValue> {
        if stores.len() == 1 {
            db.transaction_with_str_and_mode(stores[0], mode)
        } else {
            db.transaction_with_str_sequence_and_mode(&store_names_array(stores), mode)
        }
    };

    let db = open_db().await?;
    match create(&db) {
        Ok(tx) => Ok(tx),
        Err(_) => {
            invalidate_db_cache();
            let fresh = open_db().await?;
            create(&fresh).map_err(js_err)
        }
    }
}

async fn idb_request_result(req: &IdbRequest) -> Result<JsValue, String> {
    let req_ok = req.clone();
    let req_err = req.clone();
    let mut on_success_slot: Option<Closure<dyn FnMut(web_sys::Event)>> = None;
    let mut on_error_slot: Option<Closure<dyn FnMut(web_sys::Event)>> = None;
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        let r_ok = req_ok.clone();
        let reject_ok = reject.clone();
        let on_success = Closure::once(move |_: web_sys::Event| match r_ok.result() {
            Ok(val) => {
                let _ = resolve.call1(&JsValue::NULL, &val);
            }
            Err(e) => {
                let _ = reject_ok.call1(&JsValue::NULL, &e);
            }
        });
        let r_err = req_err.clone();
        let on_error = Closure::once(move |_: web_sys::Event| {
            let err = r_err
                .error()
                .ok()
                .flatten()
                .map(JsValue::from)
                .unwrap_or_else(|| JsValue::from_str("IndexedDB request failed"));
            let _ = reject.call1(&JsValue::NULL, &err);
        });
        req_ok.set_onsuccess(Some(on_success.as_ref().unchecked_ref()));
        req_ok.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_success_slot = Some(on_success);
        on_error_slot = Some(on_error);
    });
    let res = JsFuture::from(promise).await.map_err(js_err);
    req.set_onsuccess(None);
    req.set_onerror(None);
    drop(on_success_slot);
    drop(on_error_slot);
    res
}

struct TxWatcher {
    tx: IdbTransaction,
    promise: js_sys::Promise,
    _on_complete: Option<Closure<dyn FnMut(web_sys::Event)>>,
    _on_error: Option<Closure<dyn FnMut(web_sys::Event)>>,
    _on_abort: Option<Closure<dyn FnMut(web_sys::Event)>>,
}

impl TxWatcher {
    fn new(tx: &IdbTransaction) -> Self {
        let tx_ok = tx.clone();
        let tx_err = tx.clone();
        let tx_abort = tx.clone();
        let mut on_complete_slot: Option<Closure<dyn FnMut(web_sys::Event)>> = None;
        let mut on_error_slot: Option<Closure<dyn FnMut(web_sys::Event)>> = None;
        let mut on_abort_slot: Option<Closure<dyn FnMut(web_sys::Event)>> = None;
        let promise = js_sys::Promise::new(&mut |resolve, reject| {
            let on_complete = Closure::once(move |_: web_sys::Event| {
                let _ = resolve.call1(&JsValue::NULL, &JsValue::UNDEFINED);
            });
            let reject_err = reject.clone();
            let t_err = tx_err.clone();
            let on_error = Closure::once(move |_: web_sys::Event| {
                let err = t_err
                    .error()
                    .map(JsValue::from)
                    .unwrap_or_else(|| JsValue::from_str("IndexedDB transaction error"));
                let _ = reject_err.call1(&JsValue::NULL, &err);
            });
            let t_abort = tx_abort.clone();
            let on_abort = Closure::once(move |_: web_sys::Event| {
                let err = t_abort
                    .error()
                    .map(JsValue::from)
                    .unwrap_or_else(|| JsValue::from_str("IndexedDB transaction aborted"));
                let _ = reject.call1(&JsValue::NULL, &err);
            });
            tx_ok.set_oncomplete(Some(on_complete.as_ref().unchecked_ref()));
            tx_ok.set_onerror(Some(on_error.as_ref().unchecked_ref()));
            tx_ok.set_onabort(Some(on_abort.as_ref().unchecked_ref()));
            on_complete_slot = Some(on_complete);
            on_error_slot = Some(on_error);
            on_abort_slot = Some(on_abort);
        });
        Self {
            tx: tx.clone(),
            promise,
            _on_complete: on_complete_slot,
            _on_error: on_error_slot,
            _on_abort: on_abort_slot,
        }
    }

    async fn wait(self) -> Result<(), String> {
        let res = JsFuture::from(self.promise).await.map_err(js_err);
        self.tx.set_oncomplete(None);
        self.tx.set_onerror(None);
        self.tx.set_onabort(None);
        res.map(|_| ())
    }
}

fn store_names_array(stores: &[&str]) -> js_sys::Array {
    let arr = js_sys::Array::new();
    for s in stores {
        arr.push(&JsValue::from_str(s));
    }
    arr
}

async fn idb_get(store_name: &str, key: &str) -> Result<Option<JsValue>, String> {
    let tx = begin_tx(&[store_name], IdbTransactionMode::Readonly).await?;
    let store: IdbObjectStore = tx.object_store(store_name).map_err(js_err)?;
    let req = store.get(&JsValue::from_str(key)).map_err(js_err)?;
    let val = idb_request_result(&req).await?;
    if val.is_undefined() || val.is_null() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

async fn idb_get_all_values(store_name: &str) -> Result<Vec<JsValue>, String> {
    let tx = begin_tx(&[store_name], IdbTransactionMode::Readonly).await?;
    let store: IdbObjectStore = tx.object_store(store_name).map_err(js_err)?;
    let req = store.get_all().map_err(js_err)?;
    let val = idb_request_result(&req).await?;
    let arr: js_sys::Array = val.dyn_into().map_err(js_err)?;
    let mut out = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        out.push(arr.get(i));
    }
    Ok(out)
}

fn ensure_font_provenance(detail: &mut DocumentDetail) {
    if !detail.document.font_provenance.is_empty() {
        return;
    }
    let provenance = aggregate_document_fonts(
        detail
            .pages
            .iter()
            .flat_map(|p| p.page.font_audit.iter()),
    );
    if !provenance.is_empty() {
        let mut seen: HashSet<&str> = HashSet::new();
        detail.document.fonts = provenance
            .iter()
            .filter(|fp| seen.insert(fp.display_name.as_str()))
            .map(|fp| fp.display_name.clone())
            .take(6)
            .collect();
        detail.document.font_provenance = provenance;
    }
}

async fn load_all_document_details() -> Result<Vec<DocumentDetail>, String> {
    let vals = idb_get_all_values(STORE_DOCUMENTS).await?;
    let mut docs = Vec::with_capacity(vals.len());
    for v in vals {
        if let Some(json_str) = v.as_string()
            && let Ok(mut detail) = serde_json::from_str::<DocumentDetail>(&json_str)
        {
            ensure_font_provenance(&mut detail);
            docs.push(detail);
        }
    }
    Ok(docs)
}

async fn load_document_detail(id: &str) -> Result<Option<DocumentDetail>, String> {
    let Some(val) = idb_get(STORE_DOCUMENTS, id).await? else {
        return Ok(None);
    };
    let json_str = val
        .as_string()
        .ok_or_else(|| "Corrupt document entry in IndexedDB".to_string())?;
    let mut detail =
        serde_json::from_str::<DocumentDetail>(&json_str).map_err(|e| e.to_string())?;
    ensure_font_provenance(&mut detail);
    Ok(Some(detail))
}

async fn save_document_detail(detail: &DocumentDetail) -> Result<(), String> {
    let tx = begin_tx(&[STORE_DOCUMENTS], IdbTransactionMode::Readwrite).await?;
    let done = TxWatcher::new(&tx);
    let store = tx.object_store(STORE_DOCUMENTS).map_err(js_err)?;
    let json_str = serde_json::to_string(detail).map_err(|e| e.to_string())?;
    store
        .put_with_key(
            &JsValue::from_str(&json_str),
            &JsValue::from_str(&detail.document.id),
        )
        .map_err(js_err)?;
    done.wait().await
}

async fn load_pdf_bytes(doc_id: &str) -> Result<Vec<u8>, String> {
    let val = idb_get(STORE_PDFS, doc_id)
        .await?
        .ok_or_else(|| "Source PDF bytes not found in browser IndexedDB".to_string())?;
    let arr = js_sys::Uint8Array::new(&val);
    Ok(arr.to_vec())
}

async fn load_pdf_bytes_cached(doc_id: &str) -> Result<Arc<Vec<u8>>, String> {
    if let Some(bytes) = ACTIVE_PDF_CACHE.with(|c| {
        c.borrow()
            .as_ref()
            .filter(|entry| entry.doc_id == doc_id)
            .map(|entry| Arc::clone(&entry.pdf_bytes))
    }) {
        return Ok(bytes);
    }
    Ok(Arc::new(load_pdf_bytes(doc_id).await?))
}

async fn ensure_active_pdf_cached(doc_id: &str) -> Result<(), String> {
    let already_cached = ACTIVE_PDF_CACHE.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|entry| entry.doc_id == doc_id)
    });
    if already_cached {
        return Ok(());
    }
    let pdf_bytes = Arc::new(load_pdf_bytes(doc_id).await?);
    let pdf = Arc::new(
        HayroPdf::new(Arc::clone(&pdf_bytes))
            .map_err(|e| format!("In-browser PDF parse failed: {e:?}"))?,
    );
    ACTIVE_PDF_CACHE.with(|c| {
        *c.borrow_mut() = Some(CachedActivePdf {
            doc_id: doc_id.to_string(),
            pdf_bytes,
            pdf,
        });
    });
    Ok(())
}

async fn find_doc_id_for_block(block_id: &str) -> Result<Option<String>, String> {
    if let Some(val) = idb_get(STORE_BLOCK_DOC_MAP, block_id).await?
        && let Some(doc_id) = val.as_string()
    {
        return Ok(Some(doc_id));
    }
    // Fallback scan if index entry is missing
    for doc in load_all_document_details().await? {
        if doc
            .pages
            .iter()
            .flat_map(|p| &p.blocks)
            .any(|b| b.id == block_id)
        {
            return Ok(Some(doc.document.id));
        }
    }
    Ok(None)
}

fn recompute_document_stats(detail: &mut DocumentDetail) {
    let mut total_blocks = 0usize;
    let mut verified_blocks = 0usize;
    let mut all_text = String::new();
    for p in &detail.pages {
        for b in &p.blocks {
            total_blocks += 1;
            if b.verification_state == VerificationState::VerifiedGold {
                verified_blocks += 1;
            }
            all_text.push_str(&b.current_unicode_text);
            all_text.push('\n');
        }
    }
    detail.document.total_blocks = total_blocks;
    detail.document.verified_blocks = verified_blocks;
    detail.document.bs_dates = extract_bs_dates(&all_text);
    detail.document.updated_at = now_iso();
}

// ---------------------------------------------------------------------------
// Public API Implementations (Static Wasm Mode)
// ---------------------------------------------------------------------------

pub async fn fetch_app_config() -> Result<AppConfigDto, String> {
    let cfg = load_llm_settings();
    let llm_configured = cfg.is_configured();
    let (llm_format, llm_base_url) = if llm_configured {
        (Some(cfg.api_format), Some(cfg.effective_base_url()))
    } else {
        (None, None)
    };
    Ok(AppConfigDto {
        public_corpus: false,
        llm_configured,
        llm_format,
        llm_base_url,
        version: akshar_types::BUILD_VERSION.to_string(),
    })
}

#[derive(serde::Deserialize)]
struct StoredDocumentHeader {
    document: DocumentSummary,
}

pub async fn fetch_documents(domain: Option<&str>) -> Result<Vec<DocumentSummary>, String> {
    let vals = idb_get_all_values(STORE_DOCUMENTS).await?;
    let mut docs = Vec::with_capacity(vals.len());
    for v in vals {
        let Some(json_str) = v.as_string() else {
            continue;
        };
        let Ok(header) = serde_json::from_str::<StoredDocumentHeader>(&json_str) else {
            continue;
        };
        let summary = if header.document.font_provenance.is_empty() && !header.document.fonts.is_empty() {
            // Legacy record written before `font_provenance` existed: hydrate once from full detail.
            let Ok(mut detail) = serde_json::from_str::<DocumentDetail>(&json_str) else {
                continue;
            };
            ensure_font_provenance(&mut detail);
            detail.document
        } else {
            header.document
        };
        let matches = match domain {
            Some(f) if !f.is_empty() && f != "all" => summary.domain_tag.as_str() == f,
            _ => true,
        };
        if matches {
            docs.push(summary);
        }
    }
    docs.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(docs)
}

pub async fn upload_pdf_with_source(
    file: web_sys::File,
    domain_tag: &str,
    source_url: Option<&str>,
) -> Result<DocumentSummary, String> {
    let filename = {
        let n = file.name();
        if n.trim().is_empty() {
            "document.pdf".to_string()
        } else {
            n
        }
    };
    let ab = JsFuture::from(file.array_buffer()).await.map_err(js_err)?;
    let bytes = js_sys::Uint8Array::new(&ab).to_vec();
    ingest_pdf_bytes_local(filename, bytes, domain_tag, source_url).await
}

pub async fn ingest_cropped_image_bytes(
    filename: String,
    jpeg_bytes: Vec<u8>,
    domain_tag: &str,
) -> Result<DocumentSummary, String> {
    let (pdf_bytes, _crop) =
        akshar_pdf::image_to_single_page_pdf(&jpeg_bytes, None, None, 0)
            .map_err(|e| format!("Failed to wrap cropped image as PDF: {e}"))?;
    ingest_pdf_bytes_local(filename, pdf_bytes, domain_tag, None).await
}

async fn ingest_pdf_bytes_local(
    filename: String,
    bytes: Vec<u8>,
    domain_tag: &str,
    source_url: Option<&str>,
) -> Result<DocumentSummary, String> {
    if !bytes.starts_with(b"%PDF-") {
        return Err("File is not a valid PDF (%PDF- header missing).".to_string());
    }

    let sha256 = hex::encode(Sha256::digest(&bytes));
    let clean_source = source_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    // If a state-only document with the same SHA-256 already exists, attach the PDF cleanly
    // so all imported edits remain intact!
    if let Ok(all_docs) = load_all_document_details().await
        && let Some(existing) = all_docs
            .into_iter()
            .find(|d| !d.document.has_pdf && d.document.sha256 == sha256)
    {
        return attach_pdf_bytes_to_document(&existing.document.id, bytes, clean_source.as_deref())
            .await;
    }

    let extracted = extract_document_from_bytes(&bytes, None)
        .map_err(|e| format!("In-browser PDF extraction failed: {e}"))?;

    let doc_id = new_uuid();
    let now = now_iso();
    let mut pages = Vec::with_capacity(extracted.pages.len());
    let mut block_ids = Vec::new();

    for ep in extracted.pages {
        let page_id = new_uuid();
        let mut blocks = Vec::with_capacity(ep.blocks.len());
        for blk in ep.blocks {
            let block_id = new_uuid();
            block_ids.push(block_id.clone());
            let verification_state = if blk.confidence.needs_review {
                VerificationState::NeedsArena
            } else {
                VerificationState::Unverified
            };
            blocks.push(BlockDto {
                id: block_id,
                page_id: page_id.clone(),
                block_order: blk.block_order,
                bbox: blk.bbox,
                raw_text: blk.raw_text,
                font_name: blk.font_name,
                font_fingerprint: blk.font_fingerprint,
                transcoded_text: blk.transcoded_text.clone(),
                vision_ocr_text: None,
                current_unicode_text: blk.transcoded_text,
                english_text: None,
                confidence_score: blk.confidence.score,
                verification_state,
                is_honeypot: false,
                style: blk.style,
            });
        }
        pages.push(PageDetail {
            page: PageSummary {
                id: page_id,
                document_id: doc_id.clone(),
                page_number: ep.page_number,
                width_pt: ep.width_pt,
                height_pt: ep.height_pt,
                extraction_mode: ep.extraction_mode,
                font_audit: ep.font_audit,
                approved: false,
            },
            blocks,
        });
    }

    let font_provenance = aggregate_document_fonts(
        pages.iter().flat_map(|p| p.page.font_audit.iter()),
    );
    let mut seen_fonts: HashSet<&str> = HashSet::new();
    let font_names: Vec<String> = font_provenance
        .iter()
        .filter(|fp| seen_fonts.insert(fp.display_name.as_str()))
        .map(|fp| fp.display_name.clone())
        .take(6)
        .collect();

    let total_blocks = block_ids.len();
    let summary = DocumentSummary {
        id: doc_id.clone(),
        filename,
        sha256,
        source_url: clean_source,
        has_pdf: true,
        domain_tag: DomainTag::from_str_lossy(domain_tag),
        is_gold_honeypot_doc: false,
        page_count: extracted.page_count,
        status: "ingested".to_string(),
        bs_dates: extracted.bs_dates,
        tags: Vec::new(),
        fonts: font_names,
        font_provenance,
        notes: String::new(),
        total_blocks,
        verified_blocks: 0,
        created_at: now.clone(),
        updated_at: now,
    };

    let detail = DocumentDetail {
        document: summary.clone(),
        pages,
    };

    let doc_json = serde_json::to_string(&detail).map_err(|e| e.to_string())?;
    let tx = begin_tx(
        &[STORE_DOCUMENTS, STORE_PDFS, STORE_BLOCK_DOC_MAP],
        IdbTransactionMode::Readwrite,
    )
    .await?;
    let done = TxWatcher::new(&tx);

    let docs_store = tx.object_store(STORE_DOCUMENTS).map_err(js_err)?;
    docs_store
        .put_with_key(&JsValue::from_str(&doc_json), &JsValue::from_str(&doc_id))
        .map_err(js_err)?;

    let pdf_store = tx.object_store(STORE_PDFS).map_err(js_err)?;
    let pdf_u8 = js_sys::Uint8Array::from(bytes.as_slice());
    pdf_store
        .put_with_key(&pdf_u8.into(), &JsValue::from_str(&doc_id))
        .map_err(js_err)?;

    let map_store = tx.object_store(STORE_BLOCK_DOC_MAP).map_err(js_err)?;
    let doc_id_js = JsValue::from_str(&doc_id);
    for bid in &block_ids {
        map_store
            .put_with_key(&doc_id_js, &JsValue::from_str(bid))
            .map_err(js_err)?;
    }

    done.wait().await?;

    Ok(summary)
}

pub async fn import_pdf_from_url(
    url: &str,
    domain_tag: Option<&str>,
) -> Result<crate::api::RemotePdfImportOutcome, String> {
    let valid_url = crate::share_state::validate_public_pdf_url(url)?;
    let host = crate::share_state::extract_url_host(&valid_url)
        .unwrap_or_else(|| "remote server".to_string());

    // Fast path: already cached in browser IndexedDB with matching source_url
    if let Ok(all_docs) = load_all_document_details().await
        && let Some(existing) = all_docs
            .into_iter()
            .find(|d| d.document.has_pdf && d.document.source_url.as_deref() == Some(valid_url.as_str()))
    {
        return Ok(crate::api::RemotePdfImportOutcome::Loaded(Box::new(
            existing.document,
        )));
    }

    let resp = match Request::get(&valid_url).send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(crate::api::RemotePdfImportOutcome::CorsBlocked {
                url: valid_url,
                host,
                detail: e.to_string(),
            });
        }
    };

    if !resp.ok() {
        return Err(format!(
            "Remote server returned HTTP {} for {}",
            resp.status(),
            valid_url
        ));
    }

    let bytes = resp
        .binary()
        .await
        .map_err(|e| format!("Failed reading remote PDF bytes: {e}"))?;
    if !bytes.starts_with(b"%PDF-") {
        return Err("Remote URL did not return a valid PDF (%PDF- header missing).".to_string());
    }

    let sha256 = hex::encode(Sha256::digest(&bytes));
    if let Ok(all_docs) = load_all_document_details().await
        && let Some(mut existing) = all_docs.into_iter().find(|d| d.document.sha256 == sha256)
    {
        if !existing.document.has_pdf {
            let updated =
                attach_pdf_bytes_to_document(&existing.document.id, bytes, Some(&valid_url))
                    .await?;
            return Ok(crate::api::RemotePdfImportOutcome::Loaded(Box::new(updated)));
        }
        if existing.document.source_url.is_none() {
            existing.document.source_url = Some(valid_url);
            existing.document.updated_at = now_iso();
            save_document_detail(&existing).await?;
        }
        return Ok(crate::api::RemotePdfImportOutcome::Loaded(Box::new(
            existing.document,
        )));
    }

    let filename = crate::share_state::derive_filename_from_url(&valid_url);
    let summary = ingest_pdf_bytes_local(
        filename,
        bytes,
        domain_tag.unwrap_or("private"),
        Some(&valid_url),
    )
    .await?;
    Ok(crate::api::RemotePdfImportOutcome::Loaded(Box::new(summary)))
}

pub async fn attach_pdf_file_to_document(
    doc_id: &str,
    file: web_sys::File,
) -> Result<DocumentSummary, String> {
    let ab = JsFuture::from(file.array_buffer()).await.map_err(js_err)?;
    let bytes = js_sys::Uint8Array::new(&ab).to_vec();
    attach_pdf_bytes_to_document(doc_id, bytes, None).await
}

pub async fn attach_pdf_url_to_document(
    doc_id: &str,
    url: &str,
) -> Result<crate::api::RemotePdfImportOutcome, String> {
    let valid_url = crate::share_state::validate_public_pdf_url(url)?;
    let host = crate::share_state::extract_url_host(&valid_url)
        .unwrap_or_else(|| "remote server".to_string());

    let resp = match Request::get(&valid_url).send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(crate::api::RemotePdfImportOutcome::CorsBlocked {
                url: valid_url,
                host,
                detail: e.to_string(),
            });
        }
    };
    if !resp.ok() {
        return Err(format!(
            "Remote server returned HTTP {} for {}",
            resp.status(),
            valid_url
        ));
    }
    let bytes = resp
        .binary()
        .await
        .map_err(|e| format!("Failed reading remote PDF bytes: {e}"))?;
    let updated = attach_pdf_bytes_to_document(doc_id, bytes, Some(&valid_url)).await?;
    Ok(crate::api::RemotePdfImportOutcome::Loaded(Box::new(updated)))
}

async fn attach_pdf_bytes_to_document(
    doc_id: &str,
    bytes: Vec<u8>,
    source_url: Option<&str>,
) -> Result<DocumentSummary, String> {
    if !bytes.starts_with(b"%PDF-") {
        return Err("Attached file is not a valid PDF (%PDF- header missing).".to_string());
    }
    let mut detail = fetch_document(doc_id).await?;
    let sha256 = hex::encode(Sha256::digest(&bytes));
    if detail.document.sha256.trim().is_empty() {
        detail.document.sha256 = sha256;
    }
    if let Some(src) = source_url.map(str::trim).filter(|s| !s.is_empty()) {
        detail.document.source_url = Some(src.to_string());
    }
    detail.document.has_pdf = true;
    detail.document.updated_at = now_iso();

    let doc_json = serde_json::to_string(&detail).map_err(|e| e.to_string())?;
    let tx = begin_tx(
        &[STORE_DOCUMENTS, STORE_PDFS],
        IdbTransactionMode::Readwrite,
    )
    .await?;
    let done = TxWatcher::new(&tx);

    tx.object_store(STORE_DOCUMENTS)
        .map_err(js_err)?
        .put_with_key(&JsValue::from_str(&doc_json), &JsValue::from_str(doc_id))
        .map_err(js_err)?;

    let pdf_u8 = js_sys::Uint8Array::from(bytes.as_slice());
    tx.object_store(STORE_PDFS)
        .map_err(js_err)?
        .put_with_key(&pdf_u8.into(), &JsValue::from_str(doc_id))
        .map_err(js_err)?;

    done.wait().await?;

    // Evict stale caches so hayro renders the newly attached PDF immediately
    ACTIVE_PDF_CACHE.with(|cache| {
        let mut slot = cache.borrow_mut();
        if slot.as_ref().is_some_and(|entry| entry.doc_id == doc_id) {
            *slot = None;
        }
    });
    bump_and_revoke_doc_images(doc_id, false);

    Ok(detail.document)
}

pub async fn export_portable_state(doc_id: &str) -> Result<String, String> {
    let detail = fetch_document(doc_id).await?;
    let base_name = detail
        .document
        .filename
        .trim_end_matches(".pdf")
        .trim_end_matches(".PDF");
    let portable = PortableDocumentState::from_detail(&detail, now_iso());
    let body = serde_json::to_string_pretty(&portable).map_err(|e| e.to_string())?;
    let download_name = format!("{base_name}.akshar.json");
    trigger_blob_download(
        body.as_bytes(),
        "application/json; charset=utf-8",
        &download_name,
    )?;
    Ok(download_name)
}

pub async fn import_document_state(
    state: &PortableDocumentState,
    target_doc_id: Option<&str>,
) -> Result<DocumentSummary, String> {
    if state.schema_version == 0 || state.schema_version > PORTABLE_STATE_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported portable state schema_version {} (supported: 1..={})",
            state.schema_version, PORTABLE_STATE_SCHEMA_VERSION
        ));
    }

    let now = now_iso();
    let existing = if let Some(tid) = target_doc_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(fetch_document(tid).await?)
    } else if !state.sha256.trim().is_empty() {
        load_all_document_details()
            .await?
            .into_iter()
            .find(|d| d.document.sha256 == state.sha256.trim())
    } else {
        None
    };

    if let Some(mut detail) = existing {
        // Overlay edits, styles, approvals, notes, tags, status & source_url onto existing doc
        detail.document.domain_tag = DomainTag::from_str_lossy(&state.domain_tag);
        if !state.status.trim().is_empty() {
            detail.document.status = state.status.trim().to_string();
        }
        detail.document.tags = state.tags.clone();
        detail.document.notes = state.notes.clone();
        if let Some(src) = state
            .source_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            detail.document.source_url = Some(src.to_string());
        }

        let mut pending_revs: Vec<(String, RevisionDto)> = Vec::new();
        for p_state in &state.pages {
            if let Some(page_detail) = detail
                .pages
                .iter_mut()
                .find(|p| p.page.page_number == p_state.page_number)
            {
                page_detail.page.approved = p_state.approved;
                for b_state in &p_state.blocks {
                    if let Some(blk) = page_detail
                        .blocks
                        .iter_mut()
                        .find(|b| b.block_order == b_state.block_order)
                    {
                        if blk.current_unicode_text != b_state.current_unicode_text {
                            pending_revs.push((
                                blk.id.clone(),
                                RevisionDto {
                                    id: new_uuid(),
                                    block_id: blk.id.clone(),
                                    previous_text: blk.current_unicode_text.clone(),
                                    new_text: b_state.current_unicode_text.clone(),
                                    font_override: None,
                                    reason: "import_state_json".to_string(),
                                    created_at: now.clone(),
                                },
                            ));
                        }
                        blk.current_unicode_text = b_state.current_unicode_text.clone();
                        blk.english_text = b_state.english_text.clone();
                        blk.style = b_state.style.clone();
                        blk.verification_state = b_state.verification_state;
                    }
                }
            }
        }

        recompute_document_stats(&mut detail);
        save_document_detail(&detail).await?;

        for (bid, rev) in pending_revs {
            let mut revs = fetch_revisions(&bid).await.unwrap_or_default();
            revs.insert(0, rev);
            let revs_json = serde_json::to_string(&revs).map_err(|e| e.to_string())?;
            let tx = begin_tx(&[STORE_REVISIONS], IdbTransactionMode::Readwrite).await?;
            let done = TxWatcher::new(&tx);
            tx.object_store(STORE_REVISIONS)
                .map_err(js_err)?
                .put_with_key(&JsValue::from_str(&revs_json), &JsValue::from_str(&bid))
                .map_err(js_err)?;
            done.wait().await?;
        }

        return Ok(detail.document);
    }

    // Create a new state-only editable document (has_pdf = false)
    let doc_id = new_uuid();
    let filename = if state.filename.trim().is_empty() {
        "imported-state.pdf".to_string()
    } else {
        state.filename.trim().to_string()
    };
    let clean_source = state
        .source_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut font_names: Vec<String> = Vec::new();
    let mut seen_fonts: HashSet<String> = HashSet::new();
    let mut pages = Vec::with_capacity(state.pages.len());
    let mut block_ids = Vec::new();

    for p_state in &state.pages {
        let page_id = new_uuid();
        let mut blocks = Vec::with_capacity(p_state.blocks.len());
        for b_state in &p_state.blocks {
            if !b_state.font_name.trim().is_empty()
                && seen_fonts.insert(b_state.font_name.clone())
            {
                font_names.push(b_state.font_name.clone());
            }
            let block_id = new_uuid();
            block_ids.push(block_id.clone());
            let transcoded = if b_state.transcoded_text.is_empty() {
                b_state.current_unicode_text.clone()
            } else {
                b_state.transcoded_text.clone()
            };
            blocks.push(BlockDto {
                id: block_id,
                page_id: page_id.clone(),
                block_order: b_state.block_order,
                bbox: b_state.bbox,
                raw_text: b_state.raw_text.clone(),
                font_name: b_state.font_name.clone(),
                font_fingerprint: b_state.font_fingerprint.clone(),
                transcoded_text: transcoded,
                vision_ocr_text: None,
                current_unicode_text: b_state.current_unicode_text.clone(),
                english_text: b_state.english_text.clone(),
                confidence_score: b_state.confidence,
                verification_state: b_state.verification_state,
                is_honeypot: false,
                style: b_state.style.clone(),
            });
        }
        pages.push(PageDetail {
            page: PageSummary {
                id: page_id,
                document_id: doc_id.clone(),
                page_number: p_state.page_number,
                width_pt: p_state.width_pt,
                height_pt: p_state.height_pt,
                extraction_mode: if p_state.extraction_mode.trim().is_empty() {
                    "portable_state_json".to_string()
                } else {
                    p_state.extraction_mode.clone()
                },
                font_audit: p_state.font_audit.clone(),
                approved: p_state.approved,
            },
            blocks,
        });
    }

    let summary = DocumentSummary {
        id: doc_id.clone(),
        filename,
        sha256: state.sha256.trim().to_string(),
        source_url: clean_source,
        has_pdf: false,
        domain_tag: DomainTag::from_str_lossy(&state.domain_tag),
        is_gold_honeypot_doc: false,
        page_count: pages.len(),
        status: if state.status.trim().is_empty() {
            "ingested".to_string()
        } else {
            state.status.trim().to_string()
        },
        bs_dates: Vec::new(),
        tags: state.tags.clone(),
        fonts: font_names,
        font_provenance: aggregate_document_fonts(
            pages.iter().flat_map(|p| p.page.font_audit.iter()),
        ),
        notes: state.notes.clone(),
        total_blocks: block_ids.len(),
        verified_blocks: 0,
        created_at: now.clone(),
        updated_at: now,
    };

    let mut detail = DocumentDetail {
        document: summary,
        pages,
    };
    recompute_document_stats(&mut detail);

    let doc_json = serde_json::to_string(&detail).map_err(|e| e.to_string())?;
    let tx = begin_tx(
        &[STORE_DOCUMENTS, STORE_BLOCK_DOC_MAP],
        IdbTransactionMode::Readwrite,
    )
    .await?;
    let done = TxWatcher::new(&tx);

    tx.object_store(STORE_DOCUMENTS)
        .map_err(js_err)?
        .put_with_key(&JsValue::from_str(&doc_json), &JsValue::from_str(&doc_id))
        .map_err(js_err)?;

    let map_store = tx.object_store(STORE_BLOCK_DOC_MAP).map_err(js_err)?;
    let doc_id_js = JsValue::from_str(&doc_id);
    for bid in &block_ids {
        map_store
            .put_with_key(&doc_id_js, &JsValue::from_str(bid))
            .map_err(js_err)?;
    }

    done.wait().await?;
    Ok(detail.document)
}

pub async fn fetch_document(id: &str) -> Result<DocumentDetail, String> {
    load_document_detail(id)
        .await?
        .ok_or_else(|| "Document not found in browser IndexedDB".to_string())
}

pub async fn delete_document(id: &str) -> Result<(), String> {
    let existing = load_document_detail(id).await?;
    let block_ids: Vec<String> = existing
        .map(|d| {
            d.pages
                .into_iter()
                .flat_map(|p| p.blocks.into_iter().map(|b| b.id))
                .collect()
        })
        .unwrap_or_default();

    let tx = begin_tx(
        &[
            STORE_DOCUMENTS,
            STORE_PDFS,
            STORE_BLOCK_DOC_MAP,
            STORE_REVISIONS,
        ],
        IdbTransactionMode::Readwrite,
    )
    .await?;
    let done = TxWatcher::new(&tx);

    let key = JsValue::from_str(id);
    tx.object_store(STORE_DOCUMENTS)
        .map_err(js_err)?
        .delete(&key)
        .map_err(js_err)?;
    tx.object_store(STORE_PDFS)
        .map_err(js_err)?
        .delete(&key)
        .map_err(js_err)?;

    let map_store = tx.object_store(STORE_BLOCK_DOC_MAP).map_err(js_err)?;
    let rev_store = tx.object_store(STORE_REVISIONS).map_err(js_err)?;
    for bid in &block_ids {
        let bk = JsValue::from_str(bid);
        map_store.delete(&bk).map_err(js_err)?;
        rev_store.delete(&bk).map_err(js_err)?;
    }

    done.wait().await?;

    // Evict parsed active PDF cache if this document was active
    ACTIVE_PDF_CACHE.with(|cache| {
        let mut slot = cache.borrow_mut();
        if slot.as_ref().is_some_and(|entry| entry.doc_id == id) {
            *slot = None;
        }
    });

    // Evict & revoke any cached page image blob URLs for this document and mark deleted
    bump_and_revoke_doc_images(id, true);

    Ok(())
}

pub async fn update_document_meta(
    id: &str,
    payload: &UpdateDocumentMetaRequest,
) -> Result<DocumentSummary, String> {
    let mut detail = fetch_document(id).await?;
    if let Some(ref name) = payload.filename {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            detail.document.filename = trimmed.to_string();
        }
    }
    if let Some(ref st) = payload.status {
        detail.document.status = st.clone();
    }
    if let Some(dom) = payload.domain_tag {
        detail.document.domain_tag = dom;
    }
    if let Some(ref tags) = payload.tags {
        detail.document.tags = tags.clone();
    }
    if let Some(ref notes) = payload.notes {
        detail.document.notes = notes.clone();
    }
    if let Some(ref src) = payload.source_url {
        let trimmed = src.trim();
        detail.document.source_url = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    detail.document.updated_at = now_iso();
    save_document_detail(&detail).await?;
    Ok(detail.document)
}

pub async fn update_page_approved(
    doc_id: &str,
    page_num: usize,
    approved: bool,
) -> Result<PageSummary, String> {
    let mut detail = fetch_document(doc_id).await?;
    let page = detail
        .pages
        .iter_mut()
        .find(|p| p.page.page_number == page_num)
        .ok_or_else(|| format!("Page {page_num} not found"))?;
    page.page.approved = approved;
    let updated = page.page.clone();
    detail.document.updated_at = now_iso();
    save_document_detail(&detail).await?;
    Ok(updated)
}

pub async fn update_block(
    block_id: &str,
    payload: &UpdateBlockRequest,
) -> Result<BlockDto, String> {
    let doc_id = find_doc_id_for_block(block_id)
        .await?
        .ok_or_else(|| "Block not found in browser IndexedDB".to_string())?;
    let _guard = lock_document_mutations(&doc_id).await;
    let mut detail = fetch_document(&doc_id).await?;

    let mut prev_text = String::new();
    let mut updated_block: Option<BlockDto> = None;

    for p in &mut detail.pages {
        if let Some(b) = p.blocks.iter_mut().find(|b| b.id == block_id) {
            prev_text = b.current_unicode_text.clone();
            b.current_unicode_text = payload.current_unicode_text.clone();
            if let Some(ref en) = payload.english_text {
                b.english_text = Some(en.clone());
            }
            if let Some(ref font_ov) = payload.font_override
                && !font_ov.trim().is_empty()
            {
                b.font_name = font_ov.trim().to_string();
            }
            if let Some(ref st) = payload.style {
                b.style = st.clone();
            }
            match payload.resolved_verification_action() {
                akshar_types::VerificationAction::MarkVerified => {
                    b.verification_state = VerificationState::VerifiedGold;
                }
                akshar_types::VerificationAction::DemoteToUnverified => {
                    b.verification_state = VerificationState::Unverified;
                }
                akshar_types::VerificationAction::Preserve => {}
            }
            updated_block = Some(b.clone());
            break;
        }
    }

    let updated = updated_block.ok_or_else(|| "Block missing from document".to_string())?;
    recompute_document_stats(&mut detail);

    let mut revs = fetch_revisions(block_id).await.unwrap_or_default();
    let rev = RevisionDto {
        id: new_uuid(),
        block_id: block_id.to_string(),
        previous_text: prev_text,
        new_text: payload.current_unicode_text.clone(),
        font_override: payload.font_override.clone(),
        reason: payload
            .reason
            .clone()
            .unwrap_or_else(|| "workbench_edit".to_string()),
        created_at: now_iso(),
    };
    revs.insert(0, rev);

    let doc_json = serde_json::to_string(&detail).map_err(|e| e.to_string())?;
    let revs_json = serde_json::to_string(&revs).map_err(|e| e.to_string())?;

    let tx = begin_tx(
        &[STORE_DOCUMENTS, STORE_REVISIONS],
        IdbTransactionMode::Readwrite,
    )
    .await?;
    let done = TxWatcher::new(&tx);

    tx.object_store(STORE_DOCUMENTS)
        .map_err(js_err)?
        .put_with_key(&JsValue::from_str(&doc_json), &JsValue::from_str(&doc_id))
        .map_err(js_err)?;
    tx.object_store(STORE_REVISIONS)
        .map_err(js_err)?
        .put_with_key(
            &JsValue::from_str(&revs_json),
            &JsValue::from_str(block_id),
        )
        .map_err(js_err)?;

    done.wait().await?;

    Ok(updated)
}

pub async fn fetch_revisions(block_id: &str) -> Result<Vec<RevisionDto>, String> {
    let Some(val) = idb_get(STORE_REVISIONS, block_id).await? else {
        return Ok(Vec::new());
    };
    let Some(json_str) = val.as_string() else {
        return Ok(Vec::new());
    };
    serde_json::from_str::<Vec<RevisionDto>>(&json_str).map_err(|e| e.to_string())
}

pub async fn rollback_revision(block_id: &str, rev_id: &str) -> Result<BlockDto, String> {
    let revs = fetch_revisions(block_id).await?;
    let target = revs
        .into_iter()
        .find(|r| r.id == rev_id)
        .ok_or_else(|| "Revision not found".to_string())?;
    update_block(
        block_id,
        &UpdateBlockRequest {
            current_unicode_text: target.previous_text,
            english_text: None,
            font_override: None,
            reason: Some(format!("rollback:{rev_id}")),
            mark_verified: None,
            verification_action: Some(akshar_types::VerificationAction::DemoteToUnverified),
            style: None,
        },
    )
    .await
}

pub async fn search_blocks(
    query: &str,
    opts: SearchOptions,
) -> Result<Vec<SearchHitDto>, String> {
    let Some(compiled) = CompiledSearchQuery::compile(query, opts)? else {
        return Ok(Vec::new());
    };
    let docs = load_all_document_details().await?;
    let mut scored: Vec<(f32, SearchHitDto)> = Vec::new();
    for doc in docs {
        for p in &doc.pages {
            for b in &p.blocks {
                if let Some(m) =
                    compiled.match_block(&b.current_unicode_text, b.english_text.as_deref())
                {
                    scored.push((
                        m.score,
                        SearchHitDto {
                            document_id: doc.document.id.clone(),
                            filename: doc.document.filename.clone(),
                            domain_tag: doc.document.domain_tag,
                            page_number: p.page.page_number,
                            block_id: b.id.clone(),
                            snippet_nepali: b.current_unicode_text.clone(),
                            snippet_english: b.english_text.clone(),
                            bbox: Some(b.bbox),
                        },
                    ));
                }
            }
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(scored.into_iter().take(40).map(|(_, h)| h).collect())
}

pub async fn submit_arena_vote(_payload: &ArenaVoteRequest) -> Result<ArenaVoteResponse, String> {
    Err("Crowd Arena is disabled in Local Browser Wasm mode.".to_string())
}

// ---------------------------------------------------------------------------
// In-Browser PDF Page Rendering & Exports
// ---------------------------------------------------------------------------

pub async fn load_page_image_src(doc_id: &str, page_num: usize) -> Result<String, String> {
    if page_num == 0 {
        return Err("Page number must be >= 1".to_string());
    }
    let key = (doc_id.to_string(), page_num);
    if DELETED_DOC_IDS.with(|s| s.borrow().contains(doc_id)) {
        return Err("Document was deleted".to_string());
    }
    if let Some(cached) = PAGE_IMAGE_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Ok(cached);
    }
    let gen_before = current_doc_image_gen(doc_id);

    ensure_active_pdf_cached(doc_id).await?;
    let png = ACTIVE_PDF_CACHE.with(|cache| -> Result<Vec<u8>, String> {
        let borrow = cache.borrow();
        let active = borrow
            .as_ref()
            .filter(|entry| entry.doc_id == doc_id)
            .ok_or_else(|| "Active PDF cache unexpectedly empty".to_string())?;
        let pages = active.pdf.pages();
        let page = pages.get(page_num - 1).ok_or_else(|| {
            format!("Page {page_num} out of range (total {})", pages.len())
        })?;
        let scale = (150.0_f32 / 72.0).clamp(0.5, 6.0);
        let render_cache = RenderCache::new();
        let pixmap = hayro::render(
            page,
            &render_cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        pixmap
            .into_png()
            .map_err(|e| format!("In-browser page PNG encoding failed: {e}"))
    })?;

    let blob_url = bytes_to_blob_url(&png, "image/png")?;
    let still_valid = !DELETED_DOC_IDS.with(|s| s.borrow().contains(doc_id))
        && current_doc_image_gen(doc_id) == gen_before;
    if !still_valid {
        let _ = Url::revoke_object_url(&blob_url);
        return Err("Document changed or was deleted during page render".to_string());
    }
    PAGE_IMAGE_CACHE.with(|c| {
        if let Some(displaced) = c.borrow_mut().insert(key, blob_url.clone())
            && displaced != blob_url
        {
            let _ = Url::revoke_object_url(&displaced);
        }
    });
    Ok(blob_url)
}

async fn fetch_font_bytes(rel_path: &str) -> Result<Arc<Vec<u8>>, String> {
    let url = resolve_asset_url(rel_path);
    let resp = Request::get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch font {url}: {e}"))?;
    if !resp.ok() {
        return Err(format!("Font asset {url} returned HTTP {}", resp.status()));
    }
    let bytes = resp
        .binary()
        .await
        .map_err(|e| format!("Failed reading font bytes from {url}: {e}"))?;
    Ok(Arc::new(bytes))
}

async fn load_embedded_fonts() -> Result<EmbeddedFontBytes, String> {
    if let Some(cached) = FONT_CACHE.with(|c| c.borrow().clone()) {
        return Ok(cached);
    }
    let devanagari_regular =
        fetch_font_bytes("assets/fonts/NotoSansDevanagari-Regular.ttf").await?;
    let devanagari_bold = fetch_font_bytes("assets/fonts/NotoSansDevanagari-Bold.ttf").await?;
    let latin_regular = fetch_font_bytes("assets/fonts/NotoSans-Regular.ttf").await?;
    let latin_bold = fetch_font_bytes("assets/fonts/NotoSans-Bold.ttf").await?;

    let bundle = EmbeddedFontBytes {
        devanagari_regular,
        devanagari_bold,
        latin_regular,
        latin_bold,
    };
    FONT_CACHE.with(|c| {
        *c.borrow_mut() = Some(bundle.clone());
    });
    Ok(bundle)
}

pub async fn export_document(doc_id: &str, format: &str) -> Result<String, String> {
    let detail = fetch_document(doc_id).await?;
    let fmt = format.trim().to_ascii_lowercase();
    let base_name = detail
        .document
        .filename
        .trim_end_matches(".pdf")
        .trim_end_matches(".PDF");

    let (bytes, mime, download_name): (Vec<u8>, &'static str, String) = match fmt.as_str() {
        "txt" => {
            let mut out = String::new();
            for p in &detail.pages {
                for b in &p.blocks {
                    out.push_str(&b.current_unicode_text);
                    out.push('\n');
                }
                out.push('\n');
            }
            (
                out.into_bytes(),
                "text/plain; charset=utf-8",
                format!("{base_name}.txt"),
            )
        }
        "json" => {
            let body = serde_json::to_string_pretty(&detail).map_err(|e| e.to_string())?;
            (
                body.into_bytes(),
                "application/json; charset=utf-8",
                format!("{base_name}.json"),
            )
        }
        "state-json" => {
            let portable = PortableDocumentState::from_detail(&detail, now_iso());
            let body = serde_json::to_string_pretty(&portable).map_err(|e| e.to_string())?;
            (
                body.into_bytes(),
                "application/json; charset=utf-8",
                format!("{base_name}.akshar.json"),
            )
        }
        "preeti-txt" => {
            let mut out = String::new();
            for p in &detail.pages {
                for b in &p.blocks {
                    out.push_str(&unicode_to_preeti(&b.current_unicode_text));
                    out.push('\n');
                }
                out.push('\n');
            }
            (
                out.into_bytes(),
                "text/plain; charset=utf-8",
                format!("{base_name}-preeti.txt"),
            )
        }
        "original-ttf-pdf" => {
            let source_pdf_bytes = load_pdf_bytes_cached(doc_id).await?;
            let fonts = load_embedded_fonts().await?;
            let blocks = build_export_blocks(&detail);
            let pdf_bytes =
                export_original_ttf_pdf(&source_pdf_bytes, &detail.document.filename, &blocks, &fonts)
                    .map_err(|e| format!("Original-TTF PDF export failed: {e}"))?;
            (
                pdf_bytes,
                "application/pdf",
                format!("{base_name}-original-ttf.pdf"),
            )
        }
        "pdf" | "bilingual-pdf" | "english-pdf" => {
            let mode = match fmt.as_str() {
                "bilingual-pdf" => ExportPdfMode::Bilingual,
                "english-pdf" => ExportPdfMode::English,
                _ => ExportPdfMode::Nepali,
            };
            let suffix = match fmt.as_str() {
                "bilingual-pdf" => "-bilingual.pdf",
                "english-pdf" => "-english.pdf",
                _ => "-unicode.pdf",
            };
            let fonts = load_embedded_fonts().await?;
            let blocks = build_export_blocks(&detail);
            let extra = crate::script_fonts::ensure_for(
                blocks
                    .iter()
                    .flat_map(|b| [Some(b.nepali.as_str()), b.english.as_deref()])
                    .flatten(),
                true,
            )
            .await?;
            let pdf_bytes = export_unicode_pdf_with_scripts(
                &detail.document.filename,
                &blocks,
                mode,
                &fonts,
                &extra,
            )
            .map_err(|e| format!("Unicode PDF export failed: {e}"))?;
            (pdf_bytes, "application/pdf", format!("{base_name}{suffix}"))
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
            (
                md.into_bytes(),
                "text/markdown; charset=utf-8",
                format!("{base_name}.md"),
            )
        }
    };

    trigger_blob_download(&bytes, mime, &download_name)?;
    Ok(download_name)
}

fn build_export_blocks(detail: &DocumentDetail) -> Vec<ExportPdfBlock> {
    detail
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
        .collect()
}

fn bytes_to_blob_url(bytes: &[u8], mime: &str) -> Result<String, String> {
    let u8_arr = js_sys::Uint8Array::from(bytes);
    let parts = js_sys::Array::new();
    parts.push(&u8_arr);
    let opts = BlobPropertyBag::new();
    opts.set_type(mime);
    let blob = Blob::new_with_u8_array_sequence_and_options(&parts, &opts).map_err(js_err)?;
    Url::create_object_url_with_blob(&blob).map_err(js_err)
}

fn trigger_blob_download(bytes: &[u8], mime: &str, filename: &str) -> Result<(), String> {
    let win = web_sys::window().ok_or_else(|| "Browser window unavailable".to_string())?;
    let doc = win
        .document()
        .ok_or_else(|| "Browser document unavailable".to_string())?;
    let blob_url = bytes_to_blob_url(bytes, mime)?;
    let anchor: HtmlAnchorElement = doc
        .create_element("a")
        .map_err(js_err)?
        .dyn_into::<HtmlAnchorElement>()
        .map_err(|e| js_err(e.into()))?;
    anchor.set_href(&blob_url);
    anchor.set_download(filename);
    let _ = anchor.set_attribute("style", "display: none;");
    if let Some(body) = doc.body() {
        let _ = body.append_child(&anchor);
        anchor.click();
        let _ = body.remove_child(&anchor);
    } else {
        anchor.click();
    }

    let url_to_revoke = blob_url;
    let revoke_cb = Closure::once(move || {
        let _ = Url::revoke_object_url(&url_to_revoke);
    });
    let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(
        revoke_cb.as_ref().unchecked_ref(),
        15_000,
    );
    revoke_cb.forget();
    Ok(())
}

// ---------------------------------------------------------------------------
// Direct Browser BYOK AI (OpenAI-Compatible & Anthropic Direct Browser Access)
// ---------------------------------------------------------------------------

pub async fn fetch_settings() -> Result<SettingsDto, String> {
    Ok(load_llm_settings().to_dto())
}

pub async fn save_settings(payload: &akshar_types::UpdateSettingsRequest) -> Result<SettingsDto, String> {
    let mut cfg = load_llm_settings();
    if let Some(fmt) = payload.api_format {
        cfg.api_format = fmt;
    }
    if let Some(ref base) = payload.openai_base_url {
        cfg.base_url = base.clone();
    }
    if let Some(ref key) = payload.openai_api_key {
        cfg.api_key = key.clone();
    }
    if let Some(ref vm) = payload.vision_model {
        cfg.vision_model = vm.clone();
    }
    if let Some(ref tm) = payload.text_model {
        cfg.text_model = tm.clone();
    }
    store_llm_settings(&cfg)?;
    Ok(cfg.to_dto())
}

pub async fn fetch_available_models(
    payload: &FetchModelsRequest,
) -> Result<FetchModelsResponse, String> {
    let mut cfg = load_llm_settings();
    if let Some(fmt) = payload.api_format {
        cfg.api_format = fmt;
    }
    if let Some(ref base) = payload.base_url
        && !base.trim().is_empty()
    {
        cfg.base_url = base.clone();
    }
    if let Some(ref key) = payload.api_key
        && !key.trim().is_empty()
    {
        cfg.api_key = key.clone();
    }

    let base = cfg.effective_base_url();
    if base.is_empty() {
        return Err("Base URL is required to pull available models.".to_string());
    }

    let (url, req) = match cfg.api_format {
        ApiFormat::AnthropicMessages => {
            let u = if base.ends_with("/v1/models") {
                base
            } else if base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1/models")
            };
            let r = Request::get(&u)
                .header("x-api-key", cfg.api_key.trim())
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-dangerous-direct-browser-access", "true");
            (u, r)
        }
        ApiFormat::OpenAiCompatible => {
            let u = if base.ends_with("/models") {
                base
            } else {
                format!("{base}/models")
            };
            let mut r = Request::get(&u);
            if !cfg.api_key.trim().is_empty() {
                r = r.header("Authorization", &format!("Bearer {}", cfg.api_key.trim()));
            }
            (u, r)
        }
    };

    let resp = req.send().await.map_err(|e| format_browser_fetch_err(&url, &e))?;
    if !resp.ok() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("GET {url} returned HTTP {}: {body}", resp.status()));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid JSON from {url}: {e}"))?;
    let mut models = parse_models_json(&val, &url);
    models.sort_by(|a, b| {
        b.supports_vision
            .cmp(&a.supports_vision)
            .then_with(|| b.supports_text.cmp(&a.supports_text))
            .then_with(|| a.id.cmp(&b.id))
    });
    models.dedup_by(|a, b| a.id == b.id);
    Ok(FetchModelsResponse {
        note: Some(format!("Pulled {} available model(s)", models.len())),
        models,
    })
}

pub async fn test_settings() -> Result<TestLlmResponse, String> {
    let cfg = load_llm_settings();
    let api_format = cfg.api_format;
    if !cfg.is_configured() {
        return Ok(TestLlmResponse {
            ok: false,
            api_format,
            message: "AI endpoint not configured yet (set a Base URL or API key).".to_string(),
        });
    }

    let model = if !cfg.text_model.trim().is_empty() {
        cfg.text_model.clone()
    } else if !cfg.vision_model.trim().is_empty() {
        cfg.vision_model.clone()
    } else {
        let pulled = fetch_available_models(&FetchModelsRequest {
            api_format: Some(cfg.api_format),
            base_url: Some(cfg.base_url.clone()),
            api_key: Some(cfg.api_key.clone()),
        })
        .await;
        match pulled {
            Ok(resp) => match resp.models.into_iter().next() {
                Some(m) => m.id,
                None => {
                    return Ok(TestLlmResponse {
                        ok: false,
                        api_format,
                        message: "No model selected and endpoint returned 0 models.".to_string(),
                    });
                }
            },
            Err(e) => {
                return Ok(TestLlmResponse {
                    ok: false,
                    api_format,
                    message: e,
                });
            }
        }
    };

    match complete_text_direct(&cfg, "Reply with exactly: OK", "Ping", &model, 0.0).await {
        Ok(reply) => Ok(TestLlmResponse {
            ok: true,
            api_format,
            message: format!(
                "Connected to {} ({}): {}",
                cfg.effective_base_url(),
                model,
                reply.chars().take(60).collect::<String>()
            ),
        }),
        Err(e) => Ok(TestLlmResponse {
            ok: false,
            api_format,
            message: e,
        }),
    }
}

pub async fn run_llm_action(block_id: &str, action: &str) -> Result<LlmActionResponse, String> {
    let cfg = load_llm_settings();
    let doc_id = find_doc_id_for_block(block_id)
        .await?
        .ok_or_else(|| "Block not found in browser IndexedDB".to_string())?;
    let detail = fetch_document(&doc_id).await?;
    let (page_num, block) = detail
        .pages
        .iter()
        .find_map(|p| {
            p.blocks
                .iter()
                .find(|b| b.id == block_id)
                .map(|b| (p.page.page_number, b.clone()))
        })
        .ok_or_else(|| "Block not found".to_string())?;

    if !cfg.is_configured() {
        let fallback_text = if action == "clean-typos" {
            block.current_unicode_text
        } else {
            String::new()
        };
        return Ok(LlmActionResponse {
            block_id: block_id.to_string(),
            text: fallback_text,
            used_llm: false,
            note: Some(
                "AI endpoint not configured (offline browser mode). Open AI Settings to set a Base URL, API format, and model."
                    .to_string(),
            ),
        });
    }

    match action {
        "clean-typos" => {
            let model = resolve_text_model(&cfg)?;
            let cleaned = complete_text_direct(
                &cfg,
                TYPO_CLEANUP_SYSTEM_PROMPT,
                &block.current_unicode_text,
                &model,
                0.0,
            )
            .await?;
            let text = if cleaned.is_empty() {
                block.current_unicode_text
            } else {
                cleaned
            };
            Ok(LlmActionResponse {
                block_id: block_id.to_string(),
                text,
                used_llm: true,
                note: None,
            })
        }
        "translate" => {
            let model = resolve_text_model(&cfg)?;
            let translated = complete_text_direct(
                &cfg,
                TRANSLATE_SYSTEM_PROMPT,
                &block.current_unicode_text,
                &model,
                0.1,
            )
            .await?;
            if !translated.is_empty() {
                // Re-read fresh document under per-doc lock so concurrent Nepali edits are preserved.
                let _guard = lock_document_mutations(&doc_id).await;
                if let Ok(mut fresh) = fetch_document(&doc_id).await {
                    let mut changed = false;
                    for p in &mut fresh.pages {
                        if let Some(b) = p.blocks.iter_mut().find(|b| b.id == block_id) {
                            b.english_text = Some(translated.clone());
                            changed = true;
                            break;
                        }
                    }
                    if changed {
                        fresh.document.updated_at = now_iso();
                        let _ = save_document_detail(&fresh).await;
                    }
                }
            }
            Ok(LlmActionResponse {
                block_id: block_id.to_string(),
                text: translated,
                used_llm: true,
                note: None,
            })
        }
        "vision-ocr" => {
            let model = resolve_vision_model(&cfg)?;
            let pdf_bytes = load_pdf_bytes_cached(&doc_id).await?;
            let crop_png = render_block_crop_bounded(
                &pdf_bytes,
                page_num,
                block.bbox,
                0.015,
                300.0,
                VISION_OCR_MAX_PNG_BYTES,
            )
            .map_err(|e| format!("Failed to render block crop for Vision OCR: {e}"))?;
            let text = vision_ocr_direct(&cfg, &model, &crop_png).await?;
            if !text.is_empty() {
                // Re-read fresh document under per-doc lock AFTER async Vision OCR HTTP call so
                // edits/verifications/approvals made during OCR are never overwritten.
                let _guard = lock_document_mutations(&doc_id).await;
                if let Ok(mut fresh) = fetch_document(&doc_id).await {
                    let mut changed = false;
                    for p in &mut fresh.pages {
                        if let Some(b) = p.blocks.iter_mut().find(|b| b.id == block_id) {
                            b.vision_ocr_text = Some(text.clone());
                            changed = true;
                            break;
                        }
                    }
                    if changed {
                        fresh.document.updated_at = now_iso();
                        let _ = save_document_detail(&fresh).await;
                    }
                }
            }
            Ok(LlmActionResponse {
                block_id: block_id.to_string(),
                text,
                used_llm: true,
                note: None,
            })
        }
        other => Err(format!("Unsupported AI action: {other}")),
    }
}

pub async fn fetch_local_models() -> Result<LocalLlamaStatus, String> {
    Ok(LocalLlamaStatus {
        llama_server_found: false,
        llama_server_path: None,
        running: false,
        base_url: None,
        active_model: None,
        active_mmproj: None,
        models: Vec::new(),
    })
}

pub async fn download_local_model(
    _payload: &DownloadLocalModelRequest,
) -> Result<LocalModelInfo, String> {
    Err("Downloading GGUF models is only available in the native `akshar serve` binary.".to_string())
}

pub async fn start_local_llama(
    _payload: &StartLocalLlamaRequest,
) -> Result<LocalLlamaStatus, String> {
    Err(
        "Local llama-server process control requires `akshar serve`. You can still connect to an already-running llama-server with CORS enabled via API Base URL above."
            .to_string(),
    )
}

pub async fn stop_local_llama() -> Result<LocalLlamaStatus, String> {
    fetch_local_models().await
}

fn resolve_vision_model(cfg: &LocalLlmSettings) -> Result<String, String> {
    if !cfg.vision_model.trim().is_empty() {
        return Ok(cfg.vision_model.trim().to_string());
    }
    if !cfg.text_model.trim().is_empty() {
        return Ok(cfg.text_model.trim().to_string());
    }
    Err("No Vision OCR model selected — open AI Settings and enter or pull a model.".to_string())
}

fn resolve_text_model(cfg: &LocalLlmSettings) -> Result<String, String> {
    if !cfg.text_model.trim().is_empty() {
        return Ok(cfg.text_model.trim().to_string());
    }
    if !cfg.vision_model.trim().is_empty() {
        return Ok(cfg.vision_model.trim().to_string());
    }
    Err("No Text model selected — open AI Settings and enter or pull a model.".to_string())
}

async fn complete_text_direct(
    cfg: &LocalLlmSettings,
    system_prompt: &str,
    user_text: &str,
    model: &str,
    temperature: f32,
) -> Result<String, String> {
    match cfg.api_format {
        ApiFormat::AnthropicMessages => {
            let payload = json!({
                "model": model,
                "max_tokens": 2048,
                "temperature": temperature,
                "system": system_prompt,
                "messages": [
                    { "role": "user", "content": user_text }
                ]
            });
            call_anthropic_browser(cfg, &payload).await
        }
        ApiFormat::OpenAiCompatible => {
            let payload = json!({
                "model": model,
                "temperature": temperature,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_text }
                ]
            });
            call_openai_browser(cfg, &payload).await
        }
    }
}

async fn vision_ocr_direct(
    cfg: &LocalLlmSettings,
    model: &str,
    png_bytes: &[u8],
) -> Result<String, String> {
    let b64 = BASE64.encode(png_bytes);
    match cfg.api_format {
        ApiFormat::AnthropicMessages => {
            let payload = json!({
                "model": model,
                "max_tokens": 2048,
                "temperature": 0.0,
                "system": VISION_SYSTEM_PROMPT,
                "messages": [{
                    "role": "user",
                    "content": [
                        {
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/png",
                                "data": b64
                            }
                        },
                        {
                            "type": "text",
                            "text": "Transcribe the text in this cropped Nepali/English PDF image verbatim."
                        }
                    ]
                }]
            });
            call_anthropic_browser(cfg, &payload).await
        }
        ApiFormat::OpenAiCompatible => {
            let data_url = format!("data:image/png;base64,{b64}");
            let payload = json!({
                "model": model,
                "temperature": 0.0,
                "messages": [
                    { "role": "system", "content": VISION_SYSTEM_PROMPT },
                    {
                        "role": "user",
                        "content": [
                            {
                                "type": "text",
                                "text": "Transcribe the text in this cropped Nepali/English PDF image verbatim."
                            },
                            {
                                "type": "image_url",
                                "image_url": {
                                    "url": data_url,
                                    "detail": "high"
                                }
                            }
                        ]
                    }
                ]
            });
            call_openai_browser(cfg, &payload).await
        }
    }
}

async fn call_openai_browser(cfg: &LocalLlmSettings, payload: &Value) -> Result<String, String> {
    let base = cfg.effective_base_url();
    let url = if base.ends_with("/chat/completions") {
        base
    } else {
        format!("{base}/chat/completions")
    };
    let mut builder = Request::post(&url).header("content-type", "application/json");
    if !cfg.api_key.trim().is_empty() {
        builder = builder.header("Authorization", &format!("Bearer {}", cfg.api_key.trim()));
    }
    let req = builder.json(payload).map_err(|e| e.to_string())?;
    let resp = req.send().await.map_err(|e| format_browser_fetch_err(&url, &e))?;
    if !resp.ok() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("POST {url} returned HTTP {}: {body}", resp.status()));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid JSON from {url}: {e}"))?;
    let content = val
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|t| t.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(content)
}

async fn call_anthropic_browser(cfg: &LocalLlmSettings, payload: &Value) -> Result<String, String> {
    let base = cfg.effective_base_url();
    let url = if base.ends_with("/v1/messages") {
        base
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    };
    let req = Request::post(&url)
        .header("x-api-key", cfg.api_key.trim())
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-dangerous-direct-browser-access", "true")
        .header("content-type", "application/json")
        .json(payload)
        .map_err(|e| e.to_string())?;
    let resp = req.send().await.map_err(|e| format_browser_fetch_err(&url, &e))?;
    if !resp.ok() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "Anthropic API returned HTTP {}: {body}",
            resp.status()
        ));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid Anthropic JSON from {url}: {e}"))?;
    let text = val
        .get("content")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(text)
}

fn format_browser_fetch_err(url: &str, err: &gloo_net::Error) -> String {
    format!(
        "Direct browser request to {url} failed ({err}). If offline or blocked by CORS, verify the endpoint allows browser CORS requests (Anthropic direct-browser header is sent automatically; local llama-server requires CORS headers)."
    )
}

fn parse_models_json(val: &Value, endpoint_url: &str) -> Vec<AvailableModelDto> {
    let lower_url = endpoint_url.to_ascii_lowercase();
    let url_is_local = lower_url.contains("://127.0.0.1")
        || lower_url.contains("://localhost")
        || lower_url.contains("://[::1]");

    let items = if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else {
        &[]
    };

    items
        .iter()
        .filter_map(|item| {
            let id = item
                .get("id")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("model"))
                .and_then(|v| v.as_str())?
                .trim()
                .to_string();
            if id.is_empty() {
                return None;
            }
            let owned_by = item
                .get("owned_by")
                .or_else(|| item.get("organization"))
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let id_lower = id.to_ascii_lowercase();
            let is_local = url_is_local
                || owned_by.as_deref().is_some_and(|o| {
                    let l = o.to_ascii_lowercase();
                    l.contains("llamacpp") || l.contains("ollama") || l == "local"
                });

            let explicit_vision = item
                .get("architecture")
                .and_then(|a| a.get("input_modalities"))
                .and_then(|m| m.as_array())
                .map(|mods| {
                    mods.iter().any(|m| {
                        m.as_str().is_some_and(|s| {
                            s.eq_ignore_ascii_case("image") || s.eq_ignore_ascii_case("vision")
                        })
                    })
                });
            let inferred_vision = id_lower.contains("vision")
                || id_lower.contains("vl")
                || id_lower.contains("gpt-4o")
                || id_lower.contains("gpt-4.1")
                || id_lower.contains("gpt-5")
                || id_lower.contains("claude-3")
                || id_lower.contains("claude-sonnet-4")
                || id_lower.contains("claude-opus-4")
                || id_lower.contains("claude-haiku-4")
                || id_lower.contains("gemini")
                || id_lower.contains("pixtral")
                || id_lower.contains("gemma-3");
            let supports_vision = explicit_vision.unwrap_or(inferred_vision);

            let is_non_chat = item
                .get("type")
                .and_then(|v| v.as_str())
                .is_some_and(|t| {
                    matches!(
                        t.to_ascii_lowercase().as_str(),
                        "embedding" | "rerank" | "image" | "audio" | "moderation" | "video"
                    )
                });
            let supports_text = !is_non_chat && !id_lower.contains("embed");

            let context_length = item
                .get("context_length")
                .or_else(|| item.get("context_window"))
                .or_else(|| item.get("max_model_len"))
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok());

            Some(AvailableModelDto {
                id,
                owned_by,
                supports_vision,
                supports_text,
                is_local,
                input_cost_per_mtok: if is_local { Some(0.0) } else { None },
                output_cost_per_mtok: if is_local { Some(0.0) } else { None },
                pricing_estimated: false,
                context_length,
            })
        })
        .collect()
}
