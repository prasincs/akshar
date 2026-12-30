//! Reusable Pure-Rust (Leptos 0.8 CSR Wasm) UI components and browser bridge modules for `akshar`.
//!
//! Public modules can be embedded directly in other Leptos/Rust applications:
//! - [`pages`] (`DashboardPage`, `WorkbenchPage`, `ScratchpadPage`)
//! - [`image_crop`] (`ImageCropModal`)
//! - [`demo_tour`] (`DemoTourModal`)
//! - [`issue_report`] (`IssueReportModal`, `CanvasImageState`, `DragState`, URL/Markdown builders)
//! - [`share_state`] (CyberChef `#pdf=<url>` deep-link & portable state helpers)
//! - [`api`] (dual-mode client switching between HTTP API and IndexedDB static-Wasm backend)
//! - [`webmcp`] (`navigator.modelContext` + `window.__aksharWebMcp` bridge)
//! - [`a11y`] and [`vim`] (focus trapping, ARIA helpers, count-prefixed Vim motions)

pub mod a11y;
pub mod api;
pub mod demo_tour;
pub mod form_schema;
pub mod image_crop;
pub mod issue_report;
#[cfg(feature = "static-wasm")]
pub mod local_backend;
pub mod pages;
pub mod saved_forms;
pub mod script_fonts;
pub mod share_state;
pub mod vim;
pub mod webmcp;

pub use demo_tour::DemoTourModal;
pub use image_crop::ImageCropModal;
pub use issue_report::IssueReportModal;
pub use pages::dashboard::DashboardPage;
pub use pages::pdf_fill::PdfFillPage;
pub use pages::scratchpad::ScratchpadPage;
pub use pages::workbench::WorkbenchPage;

use akshar_types::{
    ApiFormat, AppConfigDto, AvailableModelDto, DownloadLocalModelRequest, FetchModelsRequest,
    LocalLlamaStatus, StartLocalLlamaRequest, UpdateSettingsRequest,
};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::components::{A, Route, Router, Routes};
use leptos_router::hooks::use_navigate;
use leptos_router::path;
use wasm_bindgen::JsCast;
use serde_json::json;
use std::borrow::Cow;
use std::time::Duration;

/// Reactive context wrapper for the admin bearer token so child views update when saved/cleared.
#[derive(Clone, Copy)]
pub struct AdminTokenSignal(pub RwSignal<Option<String>>);

/// Reactive context wrapper allowing pages to launch the interactive `DemoTourModal` at any step.
#[derive(Clone, Copy)]
pub struct DemoTourSignal {
    pub open: RwSignal<bool>,
    pub step: RwSignal<usize>,
}

/// Reactive context wrapper coupling the active [`akshar_transcode::ScriptMode`]
/// with its [`ScriptModeSource`] provenance so UI/WebMCP updates never drift.
#[derive(Clone, Copy)]
pub struct ScriptModeSignal {
    pub mode: RwSignal<akshar_transcode::ScriptMode>,
    pub source: RwSignal<ScriptModeSource>,
}

impl ScriptModeSignal {
    pub fn set_persisted(self, mode: akshar_transcode::ScriptMode) {
        self.mode.set(mode);
        self.source.set(ScriptModeSource::Storage);
        save_script_mode(mode);
    }
}

fn script_mode_from_search(search: &str) -> Option<akshar_transcode::ScriptMode> {
    let qs = search.strip_prefix('?').unwrap_or(search);
    for pair in qs.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && matches!(k.to_ascii_lowercase().as_str(), "script" | "mode" | "lang")
            && let Some(mode) = akshar_transcode::ScriptMode::from_label(v)
        {
            return Some(mode);
        }
    }
    None
}

fn script_mode_from_locale(win: &web_sys::Window) -> Option<akshar_transcode::ScriptMode> {
    let nav = win.navigator();
    let langs = nav.languages();
    for i in 0..langs.length() {
        if let Some(tag) = langs.get(i).as_string() {
            let lower = tag.trim().to_ascii_lowercase();
            if lower.starts_with("bn") {
                return Some(akshar_transcode::ScriptMode::Bangla);
            }
            if lower.starts_with("kn") {
                return Some(akshar_transcode::ScriptMode::Kannada);
            }
            if lower.starts_with("ne") {
                return Some(akshar_transcode::ScriptMode::Nepali);
            }
        }
    }
    if let Some(lang) = nav.language() {
        let lower = lang.trim().to_ascii_lowercase();
        if lower.starts_with("bn") {
            return Some(akshar_transcode::ScriptMode::Bangla);
        }
        if lower.starts_with("kn") {
            return Some(akshar_transcode::ScriptMode::Kannada);
        }
        if lower.starts_with("ne") {
            return Some(akshar_transcode::ScriptMode::Nepali);
        }
    }
    None
}

/// Explicit provenance for how the active [`akshar_transcode::ScriptMode`] was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptModeSource {
    UrlParam,
    Storage,
    Locale,
    Default,
}

impl ScriptModeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UrlParam => "url_param",
            Self::Storage => "local_storage",
            Self::Locale => "browser_locale",
            Self::Default => "default",
        }
    }
}

fn resolve_script_mode() -> (akshar_transcode::ScriptMode, ScriptModeSource) {
    if let Some(win) = web_sys::window() {
        // 1. Explicit URL query param (`?script=bangla` / `?mode=bn` / `?lang=bn`)
        if let Ok(search) = win.location().search()
            && let Some(mode) = script_mode_from_search(&search)
        {
            return (mode, ScriptModeSource::UrlParam);
        }
        // 2. Persisted user preference
        if let Ok(Some(storage)) = win.local_storage()
            && let Ok(Some(val)) = storage.get_item("akshar_script_mode")
            && let Some(mode) = akshar_transcode::ScriptMode::from_label(&val)
        {
            return (mode, ScriptModeSource::Storage);
        }
        // 3. Browser locale auto-detection (`bn*` -> Bangla, `kn*` -> Kannada, `ne*` -> Nepali)
        if let Some(mode) = script_mode_from_locale(&win) {
            return (mode, ScriptModeSource::Locale);
        }
    }
    (akshar_transcode::ScriptMode::Nepali, ScriptModeSource::Default)
}

fn update_url_script_mode(win: &web_sys::Window, mode: akshar_transcode::ScriptMode) {
    let loc = win.location();
    let Ok(pathname) = loc.pathname() else {
        return;
    };
    let search = loc.search().unwrap_or_default();
    let hash = loc.hash().unwrap_or_default();
    let qs = search.strip_prefix('?').unwrap_or(&search);
    let mut kept: Vec<&str> = qs
        .split('&')
        .filter(|p| {
            !p.is_empty()
                && !p
                    .split_once('=')
                    .is_some_and(|(k, _)| matches!(k.to_ascii_lowercase().as_str(), "script" | "mode" | "lang"))
        })
        .collect();
    let param_owned;
    match mode {
        akshar_transcode::ScriptMode::Bangla => {
            param_owned = "script=bangla".to_string();
            kept.push(&param_owned);
        }
        akshar_transcode::ScriptMode::Kannada => {
            param_owned = "script=kannada".to_string();
            kept.push(&param_owned);
        }
        akshar_transcode::ScriptMode::Nepali => {}
    }
    let next_url = if kept.is_empty() {
        format!("{pathname}{hash}")
    } else {
        format!("{pathname}?{}{hash}", kept.join("&"))
    };
    if let Ok(history) = win.history() {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&next_url));
    }
}

pub(crate) fn save_script_mode(mode: akshar_transcode::ScriptMode) {
    if let Some(win) = web_sys::window() {
        if let Ok(Some(storage)) = win.local_storage() {
            let _ = storage.set_item("akshar_script_mode", mode.as_str());
        }
        update_url_script_mode(&win, mode);
    }
}

fn detect_router_base() -> Cow<'static, str> {
    let base = api::app_base_path();
    if base.is_empty() {
        Cow::Borrowed("")
    } else {
        Cow::Owned(base)
    }
}

#[component]
pub fn App() -> impl IntoView {
    let app_config = RwSignal::new(AppConfigDto {
        public_corpus: false,
        llm_configured: false,
        llm_format: None,
        llm_base_url: None,
        version: akshar_types::BUILD_VERSION.to_string(),
    });
    let toast = RwSignal::new(Option::<String>::None);
    let show_settings = RwSignal::new(false);
    let show_shortcuts = RwSignal::new(false);
    let show_demo = RwSignal::new(false);
    let demo_step = RwSignal::new(0usize);
    let settings_modal_ref = NodeRef::<leptos::html::Div>::new();
    let model_picker_ref = NodeRef::<leptos::html::Div>::new();
    let shortcuts_modal_ref = NodeRef::<leptos::html::Div>::new();
    let prev_focus_settings = StoredValue::new_local(Option::<web_sys::HtmlElement>::None);
    let prev_focus_picker = StoredValue::new_local(Option::<web_sys::HtmlElement>::None);
    let prev_focus_shortcuts = StoredValue::new_local(Option::<web_sys::HtmlElement>::None);
    let prev_focus_demo = StoredValue::new_local(Option::<web_sys::HtmlElement>::None);
    let admin_token = RwSignal::new(api::get_admin_token());
    let (initial_script_mode, initial_script_source) = resolve_script_mode();
    let script_mode = RwSignal::new(initial_script_mode);
    let script_mode_source = RwSignal::new(initial_script_source);
    let _storage_sync = window_event_listener(ev::storage, move |ev: web_sys::StorageEvent| {
        if ev.key().as_deref() == Some("akshar_script_mode")
            && let Some(raw) = ev.new_value()
            && let Some(mode) = akshar_transcode::ScriptMode::from_label(&raw)
        {
            script_mode.set(mode);
            script_mode_source.set(ScriptModeSource::Storage);
        }
    });
    provide_context(AdminTokenSignal(admin_token));
    provide_context(DemoTourSignal {
        open: show_demo,
        step: demo_step,
    });
    let script_ctx = ScriptModeSignal {
        mode: script_mode,
        source: script_mode_source,
    };
    provide_context(script_ctx);

    // Generalized AI Settings signals (no hardcoded vendor presets)
    let api_format = RwSignal::new(ApiFormat::OpenAiCompatible);
    let base_url = RwSignal::new(String::new());
    let api_key = RwSignal::new(String::new());
    let api_key_saved = RwSignal::new(false);
    let vision_model = RwSignal::new(String::new());
    let text_model = RwSignal::new(String::new());
    let admin_token_input = RwSignal::new(api::get_admin_token().unwrap_or_default());

    let pulled_models = RwSignal::new(Vec::<AvailableModelDto>::new());
    let pulling_models = RwSignal::new(false);
    let pull_note = RwSignal::new(Option::<String>::None);
    let vision_ac_open = RwSignal::new(false);
    let text_ac_open = RwSignal::new(false);
    let show_model_picker = RwSignal::new(false);
    let picker_search = RwSignal::new(String::new());
    let picker_filter = RwSignal::new("all".to_string());

    let testing_llm = RwSignal::new(false);
    let test_status = RwSignal::new(Option::<(bool, String)>::None);

    // Local llama.cpp model manager signals
    let local_status = RwSignal::new(Option::<LocalLlamaStatus>::None);
    let download_url = RwSignal::new(String::new());
    let download_filename = RwSignal::new(String::new());
    let downloading_model = RwSignal::new(false);
    let selected_local_model = RwSignal::new(String::new());
    let selected_local_mmproj = RwSignal::new(String::new());
    let local_busy = RwSignal::new(false);

    // Initialize WebMCP bridge & global tools once
    webmcp::init_bridge();
    webmcp::register_sync_tool(
        "akshar_get_app_state",
        "Inspect current akshar UI route, build/server version metadata, server config, settings modal visibility, script mode provenance, and toast state.",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            let cfg = app_config.get_untracked();
            let path = web_sys::window()
                .and_then(|w| w.location().pathname().ok())
                .unwrap_or_default();
            Ok(json!({
                "pathname": path,
                "public_corpus": cfg.public_corpus,
                "llm_configured": cfg.llm_configured,
                "llm_format": cfg.llm_format.map(|f| f.as_str()),
                "llm_base_url": cfg.llm_base_url,
                "build_version": akshar_types::BUILD_VERSION,
                "build_git_sha": akshar_types::BUILD_GIT_SHA,
                "server_version": cfg.version,
                "settings_open": show_settings.get_untracked(),
                "script_mode": script_mode.get_untracked().as_str(),
                "script_mode_source": script_mode_source.get_untracked().as_str(),
                "toast": toast.get_untracked(),
            }))
        },
    );
    webmcp::register_sync_tool(
        "akshar_set_script_mode",
        "Switch the global script mode between 'nepali' (Devanagari / Preeti), 'bangla' (Bengali / Bijoy), and 'kannada' (Kannada / Nudi).",
        json!({
            "type": "object",
            "properties": { "mode": { "type": "string", "enum": ["nepali", "bangla", "kannada"] } },
            "required": ["mode"]
        }),
        move |args| {
            let raw = args.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            let Some(m) = akshar_transcode::ScriptMode::from_label(raw) else {
                return Err(format!("Unknown script mode: {raw}"));
            };
            script_ctx.set_persisted(m);
            Ok(json!({ "script_mode": m.as_str() }))
        },
    );
    webmcp::register_sync_tool(
        "akshar_set_settings_modal",
        "Open or close the AI Settings & Local llama.cpp modal.",
        json!({
            "type": "object",
            "properties": { "open": { "type": "boolean" } },
            "required": ["open"]
        }),
        move |args| {
            let open = args.get("open").and_then(|v| v.as_bool()).unwrap_or(false);
            show_settings.set(open);
            Ok(json!({ "settings_open": open }))
        },
    );
    webmcp::register_sync_tool(
        "akshar_set_demo_modal",
        "Open or close the interactive feature walkthrough demo modal, optionally jumping to a 0-based step.",
        json!({
            "type": "object",
            "properties": {
                "open": { "type": "boolean" },
                "step": { "type": "integer", "minimum": 0, "maximum": demo_tour::DEMO_STEP_COUNT - 1 }
            },
            "required": ["open"]
        }),
        move |args| {
            let open = args.get("open").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(s) = args.get("step").and_then(|v| v.as_u64()) {
                demo_step.set((s as usize).min(demo_tour::DEMO_STEP_COUNT - 1));
            }
            show_demo.set(open);
            Ok(json!({ "demo_open": open, "demo_step": demo_step.get_untracked() }))
        },
    );
    webmcp::register_sync_tool(
        "akshar_dismiss_toast",
        "Clear any active toast banner.",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            toast.set(None);
            Ok(json!({ "cleared": true }))
        },
    );

    // Load initial config
    Effect::new(move |_| {
        spawn_local(async move {
            if let Ok(cfg) = api::fetch_app_config().await {
                app_config.set(cfg);
            }
        });
    });

    // Auto-dismiss toast after 4.5s
    let toast_timer = StoredValue::new_local(Option::<TimeoutHandle>::None);
    Effect::new(move |_| {
        if let Some(prev) = toast_timer.get_value() {
            prev.clear();
            toast_timer.set_value(None);
        }
        if toast.get().is_some()
            && let Ok(handle) = set_timeout_with_handle(
                move || {
                    toast.set(None);
                },
                Duration::from_millis(4500),
            )
        {
            toast_timer.set_value(Some(handle));
        }
    });

    let close_settings = move || {
        show_settings.set(false);
        let prev = prev_focus_settings.get_value();
        prev_focus_settings.set_value(None);
        a11y::restore_focus(prev);
    };

    let close_model_picker = move || {
        show_model_picker.set(false);
        let prev = prev_focus_picker.get_value();
        prev_focus_picker.set_value(None);
        a11y::restore_focus(prev);
    };

    let close_shortcuts = move || {
        show_shortcuts.set(false);
        let prev = prev_focus_shortcuts.get_value();
        prev_focus_shortcuts.set_value(None);
        a11y::restore_focus(prev);
    };

    let close_demo = move || {
        show_demo.set(false);
        let prev = prev_focus_demo.get_value();
        prev_focus_demo.set_value(None);
        a11y::restore_focus(prev);
    };

    // Auto-focus modal containers on open
    Effect::new(move |_| {
        if show_settings.get()
            && !show_model_picker.get()
            && let Some(el) = settings_modal_ref.get()
        {
            let _ = el.focus();
        }
    });
    Effect::new(move |_| {
        if show_model_picker.get()
            && let Some(el) = model_picker_ref.get()
        {
            let _ = el.focus();
        }
    });
    Effect::new(move |_| {
        if show_shortcuts.get()
            && let Some(el) = shortcuts_modal_ref.get()
        {
            let _ = el.focus();
        }
    });

    // Global `?` shortcuts cheat-sheet toggle & `Escape` modal dismissal
    let esc_handle = window_event_listener(ev::keydown, move |ev| {
        if ev.key() == "Escape" {
            if show_model_picker.get_untracked() {
                close_model_picker();
                return;
            }
            if show_demo.get_untracked() {
                close_demo();
                return;
            }
            if show_shortcuts.get_untracked() {
                close_shortcuts();
                return;
            }
            if show_settings.get_untracked() {
                close_settings();
                return;
            }
        }
        if ev.ctrl_key() || ev.meta_key() || ev.alt_key() {
            return;
        }
        if let Some(target) = ev.target()
            && let Ok(el) = target.dyn_into::<web_sys::HtmlElement>()
        {
            let tag = el.tag_name().to_ascii_uppercase();
            if tag == "INPUT" || tag == "TEXTAREA" || tag == "SELECT" || el.is_content_editable() {
                return;
            }
        }
        if ev.key() == "?" {
            ev.prevent_default();
            if show_demo.get_untracked() {
                close_demo();
                return;
            }
            if show_shortcuts.get_untracked() {
                close_shortcuts();
            } else {
                prev_focus_shortcuts.set_value(a11y::capture_active_element());
                show_shortcuts.set(true);
            }
        }
    });
    on_cleanup(move || esc_handle.remove());

    let refresh_local_models = move || {
        spawn_local(async move {
            match api::fetch_local_models().await {
                Ok(st) => {
                    if selected_local_model.get_untracked().is_empty()
                        && let Some(first) = st.models.iter().find(|m| !m.is_mmproj)
                    {
                        selected_local_model.set(first.filename.clone());
                    }
                    if selected_local_mmproj.get_untracked().is_empty()
                        && let Some(active_mm) = st.active_mmproj.clone()
                    {
                        selected_local_mmproj.set(active_mm);
                    }
                    local_status.set(Some(st));
                }
                Err(e) => {
                    local_busy.set(false);
                    if !api::IS_STATIC_WASM {
                        toast.set(Some(format!("Failed to load local models: {e}")));
                    }
                }
            }
        });
    };

    let open_settings = move |_| {
        prev_focus_settings.set_value(a11y::capture_active_element());
        show_settings.set(true);
        test_status.set(None);
        pull_note.set(None);
        spawn_local(async move {
            if let Ok(s) = api::fetch_settings().await {
                api_format.set(s.api_format);
                base_url.set(s.openai_base_url);
                api_key_saved.set(s.openai_api_key_set);
                vision_model.set(s.vision_model);
                text_model.set(s.text_model);
                api_key.set(String::new());
            }
        });
        refresh_local_models();
    };

    let pull_models_action = move || {
        pulling_models.set(true);
        pull_note.set(None);
        let req = FetchModelsRequest {
            api_format: Some(api_format.get_untracked()),
            base_url: {
                let u = base_url.get_untracked();
                if u.trim().is_empty() { None } else { Some(u) }
            },
            api_key: {
                let k = api_key.get_untracked();
                if k.trim().is_empty() { None } else { Some(k) }
            },
        };
        spawn_local(async move {
            match api::fetch_available_models(&req).await {
                Ok(resp) => {
                    let count = resp.models.len();
                    let vision_cnt = resp.models.iter().filter(|m| m.supports_vision).count();
                    let text_cnt = resp.models.iter().filter(|m| m.supports_text).count();
                    if vision_model.get_untracked().trim().is_empty()
                        && let Some(first_vis) = resp
                            .models
                            .iter()
                            .find(|m| m.supports_vision)
                            .or_else(|| resp.models.first())
                    {
                        vision_model.set(first_vis.id.clone());
                    }
                    if text_model.get_untracked().trim().is_empty()
                        && let Some(first_txt) = resp
                            .models
                            .iter()
                            .find(|m| m.supports_text)
                            .or_else(|| resp.models.first())
                    {
                        text_model.set(first_txt.id.clone());
                    }
                    pulled_models.set(resp.models);
                    pull_note.set(Some(format!(
                        "Pulled {count} model(s) · {vision_cnt} Vision-capable · {text_cnt} Text-capable"
                    )));
                }
                Err(e) => {
                    pull_note.set(Some(format!("Failed to pull models: {e}")));
                }
            }
            pulling_models.set(false);
        });
    };

    let build_settings_req = move || UpdateSettingsRequest {
        api_format: Some(api_format.get_untracked()),
        openai_base_url: Some(base_url.get_untracked()),
        openai_api_key: {
            let k = api_key.get_untracked();
            if k.trim().is_empty() { None } else { Some(k) }
        },
        vision_model: Some(vision_model.get_untracked()),
        text_model: Some(text_model.get_untracked()),
    };

    let save_settings_action = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let tok = admin_token_input.get_untracked();
        api::set_admin_token(&tok);
        admin_token.set(api::get_admin_token());
        let req = build_settings_req();
        spawn_local(async move {
            match api::save_settings(&req).await {
                Ok(saved) => {
                    api_key_saved.set(saved.openai_api_key_set);
                    api_key.set(String::new());
                    toast.set(Some(if api::IS_STATIC_WASM {
                        format!(
                            "Saved {} settings locally in browser storage.",
                            saved.api_format.display_name()
                        )
                    } else {
                        format!(
                            "Saved {} settings locally in SQLite.",
                            saved.api_format.display_name()
                        )
                    }));
                    if let Ok(cfg) = api::fetch_app_config().await {
                        app_config.set(cfg);
                    }
                }
                Err(e) => toast.set(Some(e)),
            }
        });
    };

    let run_connection_test = move |_| {
        testing_llm.set(true);
        test_status.set(None);
        let tok = admin_token_input.get_untracked();
        api::set_admin_token(&tok);
        admin_token.set(api::get_admin_token());
        let req = build_settings_req();
        spawn_local(async move {
            match api::save_settings(&req).await {
                Ok(saved) => {
                    api_key_saved.set(saved.openai_api_key_set);
                    api_key.set(String::new());
                    if let Ok(cfg) = api::fetch_app_config().await {
                        app_config.set(cfg);
                    }
                }
                Err(e) => {
                    test_status.set(Some((
                        false,
                        format!("Failed to save settings before connection test: {e}"),
                    )));
                    testing_llm.set(false);
                    return;
                }
            }
            match api::test_settings().await {
                Ok(res) => test_status.set(Some((res.ok, res.message))),
                Err(e) => test_status.set(Some((false, e))),
            }
            testing_llm.set(false);
        });
    };

    let download_local_action = move |_| {
        let url = download_url.get_untracked().trim().to_string();
        if url.is_empty() {
            toast.set(Some("Enter a GGUF download URL first.".to_string()));
            return;
        }
        let fname = download_filename.get_untracked().trim().to_string();
        downloading_model.set(true);
        spawn_local(async move {
            let req = DownloadLocalModelRequest {
                url,
                filename: if fname.is_empty() { None } else { Some(fname) },
            };
            match api::download_local_model(&req).await {
                Ok(info) => {
                    let mb = info.size_bytes as f64 / (1024.0 * 1024.0);
                    toast.set(Some(format!(
                        "Downloaded {} ({:.1} MB)",
                        info.filename, mb
                    )));
                    download_url.set(String::new());
                    download_filename.set(String::new());
                    if info.is_mmproj {
                        selected_local_mmproj.set(info.filename);
                    } else {
                        selected_local_model.set(info.filename);
                    }
                    refresh_local_models();
                }
                Err(e) => toast.set(Some(e)),
            }
            downloading_model.set(false);
        });
    };

    let start_local_action = move |_| {
        let model = selected_local_model.get_untracked();
        if model.trim().is_empty() {
            toast.set(Some("Select a downloaded .gguf model first.".to_string()));
            return;
        }
        let mmproj = selected_local_mmproj.get_untracked();
        local_busy.set(true);
        spawn_local(async move {
            let req = StartLocalLlamaRequest {
                model_filename: model,
                mmproj_filename: if mmproj.trim().is_empty() {
                    None
                } else {
                    Some(mmproj)
                },
                port: Some(8091),
            };
            match api::start_local_llama(&req).await {
                Ok(st) => {
                    if let Some(url) = st.base_url.clone() {
                        api_format.set(ApiFormat::OpenAiCompatible);
                        base_url.set(url);
                    }
                    local_status.set(Some(st));
                    toast.set(Some("Local llama-server started on http://127.0.0.1:8091/v1".to_string()));
                    pull_models_action();
                }
                Err(e) => toast.set(Some(e)),
            }
            local_busy.set(false);
        });
    };

    let stop_local_action = move |_| {
        local_busy.set(true);
        spawn_local(async move {
            match api::stop_local_llama().await {
                Ok(st) => {
                    local_status.set(Some(st));
                    toast.set(Some("Stopped local llama-server.".to_string()));
                }
                Err(e) => toast.set(Some(e)),
            }
            local_busy.set(false);
        });
    };

    let router_base = detect_router_base();
    let share_trigger = RwSignal::new(Option::<(u64, share_state::PdfShareTarget)>::None);
    provide_context(share_trigger);

    view! {
        <Router base=router_base>
            <a href="#main-content" class="skip-link" data-testid="skip-link">
                "Skip to main content"
            </a>

            <header class="topbar">
                <A
                    href=api::app_route("/")
                    attr:class="brand"
                    attr:data-testid="brand-link"
                    attr:title=format!("akshar {}", akshar_types::BUILD_LONG_VERSION)
                >
                    <span class="brand-mark" aria-hidden="true">"अ"</span>
                    <span>"akshar"</span>
                </A>

                <nav class="nav-links" aria-label="Primary navigation">
                    <A href=api::app_route("/") exact=true attr:class="nav-link" attr:data-testid="nav-library">"Library"</A>
                    <A href=api::app_route("/fill") attr:class="nav-link" attr:data-testid="nav-fill">"Fill PDF"</A>
                    <A href=api::app_route("/scratchpad") attr:class="nav-link" attr:data-testid="nav-scratchpad"><span class="label-long">"Wasm Scratchpad"</span><span class="label-short">"Scratchpad"</span></A>
                    <a
                        href="https://github.com/prasincs/akshar"
                        target="_blank"
                        rel="noopener noreferrer"
                        class="nav-link nav-github"
                        data-testid="nav-github"
                        title="View source on GitHub (prasincs/akshar)"
                    >
                        <svg width="15" height="15" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                            <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8z"/>
                        </svg>
                        <span class="label-long">"GitHub"</span>
                    </a>
                </nav>

                <div class="topbar-spacer"></div>

                <label for="global-script-mode" class="sr-only">"Script mode"</label>
                <select
                    id="global-script-mode"
                    data-testid="global-script-mode"
                    class="select topbar-select"
                    aria-label="Script mode"
                    title="Switch between Nepali (Devanagari / Preeti), Bangla (Bengali / Bijoy), and Kannada (Nudi / Baraha)"
                    prop:value=move || script_mode.get().as_str()
                    on:change=move |ev| {
                        if let Some(m) = akshar_transcode::ScriptMode::from_label(&api::event_target_value(&ev)) {
                            script_ctx.set_persisted(m);
                        }
                    }
                >
                    <option value="nepali">"Nepali"</option>
                    <option value="bangla">"Bangla (Bijoy)"</option>
                    <option value="kannada">"Kannada (Nudi)"</option>
                </select>

                <span
                    data-testid="app-mode-pill"
                    data-topbar-optional="true"
                    class=move || {
                        if api::IS_STATIC_WASM {
                            "mode-pill local-wasm"
                        } else if app_config.get().public_corpus {
                            "mode-pill public"
                        } else {
                            "mode-pill"
                        }
                    }
                >
                    {move || if api::IS_STATIC_WASM {
                        "Local Browser Wasm"
                    } else if app_config.get().public_corpus {
                        "Public Corpus & RLHF"
                    } else {
                        "Private Workbench"
                    }}
                </span>

                <span class="mode-pill" data-testid="ai-status-pill" data-topbar-optional="true">
                    {move || {
                        let cfg = app_config.get();
                        if cfg.llm_configured {
                            let fmt = cfg
                                .llm_format
                                .map(|f| match f {
                                    ApiFormat::OpenAiCompatible => "OpenAI API",
                                    ApiFormat::AnthropicMessages => "Anthropic API",
                                })
                                .unwrap_or("Connected");
                            format!("AI: {fmt}")
                        } else {
                            "AI: Offline Mode".to_string()
                        }
                    }}
                </span>

                <button
                    type="button"
                    class="btn btn-sm"
                    data-testid="open-demo-btn"
                    aria-label="Interactive feature tour"
                    aria-expanded=move || if show_demo.get() { "true" } else { "false" }
                    title="Interactive feature tour & live demos"
                    on:click=move |_| {
                        if show_demo.get_untracked() {
                            close_demo();
                        } else {
                            prev_focus_demo.set_value(a11y::capture_active_element());
                            demo_step.set(0);
                            show_demo.set(true);
                        }
                    }
                >
                    <span class="label-long">"Demo Tour"</span>
                    <span class="label-short">"Demo"</span>
                </button>

                <button
                    type="button"
                    class="btn btn-sm"
                    data-testid="open-shortcuts-btn"
                    aria-label="Keyboard shortcuts"
                    aria-expanded=move || if show_shortcuts.get() { "true" } else { "false" }
                    title="Vim & Keyboard Shortcuts (?)"
                    on:click=move |_| {
                        if show_demo.get_untracked() {
                close_demo();
                return;
            }
            if show_shortcuts.get_untracked() {
                            close_shortcuts();
                        } else {
                            prev_focus_shortcuts.set_value(a11y::capture_active_element());
                            show_shortcuts.set(true);
                        }
                    }
                >
                    <span aria-hidden="true">"⌨ ?"</span>
                </button>

                <Show when=move || !app_config.get().public_corpus || admin_token.get().is_some()>
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="open-settings-btn"
                        aria-expanded=move || if show_settings.get() { "true" } else { "false" }
                        on:click=open_settings
                    >
                        <span class="label-long">"AI & Local Models"</span>
                        <span class="label-short">"AI"</span>
                    </button>
                </Show>
            </header>

            <GlobalVimChords />
            <ShareHashHandler toast=toast trigger=share_trigger />

            <main id="main-content" tabindex="-1">
                <Routes fallback=|| view! {
                    <div class="container">
                        <div class="card">
                            <h1 style="margin: 0 0 0.5rem; font-size: 1.3rem;">"Page not found"</h1>
                            <p style="margin: 0; color: var(--ink-muted);">"The requested page does not exist."</p>
                        </div>
                    </div>
                }>
                    <Route path=path!("/") view=move || view! {
                        <DashboardPage app_config=app_config toast=toast />
                    } />
                    <Route path=path!("/doc/:id") view=move || view! {
                        <WorkbenchPage app_config=app_config toast=toast />
                    } />
                    <Route path=path!("/scratchpad") view=move || view! {
                        <ScratchpadPage toast=toast />
                    } />
                    <Route path=path!("/fill") view=move || view! {
                        <PdfFillPage />
                    } />
                </Routes>
            </main>

            <footer class="app-footer" data-testid="app-footer">
                <div class="container app-footer-inner">
                    <span class="footer-copy">
                        <strong>"अक्षर akshar"</strong>
                        " — 100% Pure-Rust Nepali PDF and image converter (Preeti, Kantipur, Himali, Sagarmatha, Kanchan TTF PDFs & archival JPG/PNG scans → Unicode Devanagari). Runs privately in your browser via WebAssembly."
                    </span>
                    <div class="footer-meta">
                        {move || {
                            let server_ver = app_config.get().version;
                            let has_skew = !api::IS_STATIC_WASM
                                && server_ver != akshar_types::BUILD_VERSION;
                            let server_short = server_ver
                                .split('+')
                                .next()
                                .unwrap_or(server_ver.as_str())
                                .trim_start_matches('v');
                            let visible_label = if has_skew {
                                format!("{} · server v{server_short}", akshar_types::BUILD_DISPLAY)
                            } else {
                                akshar_types::BUILD_DISPLAY.to_string()
                            };
                            let tooltip = if has_skew {
                                format!(
                                    "UI build: {} · Server: {server_ver}",
                                    akshar_types::BUILD_LONG_VERSION
                                )
                            } else {
                                format!("Build: {}", akshar_types::BUILD_LONG_VERSION)
                            };
                            if let Some(url) = akshar_types::build_commit_url() {
                                let aria = format!("{visible_label} — view commit on GitHub");
                                view! {
                                    <a
                                        href=url
                                        target="_blank"
                                        rel="noopener noreferrer"
                                        class="footer-build-badge"
                                        data-testid="app-build-version"
                                        aria-label=aria
                                        title=tooltip
                                    >
                                        {visible_label}
                                    </a>
                                }.into_any()
                            } else {
                                view! {
                                    <span
                                        class="footer-build-badge"
                                        data-testid="app-build-version"
                                        title=tooltip
                                    >
                                        {visible_label}
                                    </span>
                                }.into_any()
                            }
                        }}
                        <a
                            href="https://github.com/prasincs/akshar"
                            target="_blank"
                            rel="noopener noreferrer"
                            class="footer-repo-link"
                            data-testid="footer-github-link"
                        >
                            "github.com/prasincs/akshar ↗"
                        </a>
                    </div>
                </div>
            </footer>

            <DemoTourModal open=show_demo step=demo_step on_close=close_demo />

            // Generalized AI Endpoint & Local llama.cpp Modal (zero hardcoded vendor presets)
            <Show when=move || show_settings.get()>
                <div
                    class="modal-backdrop"
                    data-testid="settings-modal-backdrop"
                    on:click=move |_| close_settings()
                >
                    <div
                        node_ref=settings_modal_ref
                        class="modal-card"
                        role="dialog"
                        aria-modal="true"
                        aria-labelledby="settings-modal-title"
                        tabindex="-1"
                        data-testid="settings-modal"
                        style="max-width: 640px;"
                        on:click=move |ev: web_sys::MouseEvent| ev.stop_propagation()
                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                            if let Some(el) = settings_modal_ref.get() {
                                a11y::trap_dialog_tab_key(&ev, &el);
                            }
                        }
                    >
                        <div class="row" style="justify-content: space-between; margin-bottom: 0.75rem;">
                            <div>
                                <h2 id="settings-modal-title" style="margin: 0; font-size: 1.15rem;">
                                    {if api::IS_STATIC_WASM {
                                        "AI Endpoint Settings (Direct Browser BYOK)"
                                    } else {
                                        "AI Endpoint & Local llama.cpp Models"
                                    }}
                                </h2>
                                <div style="font-size: 0.78rem; color: var(--ink-muted);">
                                    {if api::IS_STATIC_WASM {
                                        "Optional BYOK AI: calls go directly from your browser to your OpenAI-compatible or Anthropic endpoint (stored only in browser localStorage)."
                                    } else {
                                        "Bring any OpenAI-compatible or Anthropic Messages endpoint, pull live models, or run GGUF models locally via llama.cpp."
                                    }}
                                </div>
                            </div>
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="close-settings-btn"
                                aria-label="Close AI settings"
                                on:click=move |_| close_settings()
                            >
                                <span aria-hidden="true">"✕"</span>
                            </button>
                        </div>

                        <form on:submit=save_settings_action>
                            <div class="grid-2" style="margin-bottom: 0.7rem;">
                                <div>
                                    <label for="settings-api-format-select" style="display: block; font-size: 0.82rem; font-weight: 700; margin-bottom: 0.25rem;">
                                        "API Format"
                                    </label>
                                    <select
                                        id="settings-api-format-select"
                                        class="select"
                                        data-testid="settings-api-format"
                                        prop:value=move || api_format.get().as_str()
                                        on:change=move |ev| {
                                            api_format.set(ApiFormat::from_str_lossy(&api::event_target_value(&ev)));
                                            test_status.set(None);
                                        }
                                    >
                                        <option value="openai_compatible">
                                            "OpenAI-Compatible (/v1/chat/completions)"
                                        </option>
                                        <option value="anthropic_messages">
                                            "Anthropic Messages (/v1/messages)"
                                        </option>
                                    </select>
                                </div>

                                <div>
                                    <label for="settings-base-url-input" style="display: block; font-size: 0.82rem; font-weight: 700; margin-bottom: 0.25rem;">
                                        "API Base URL"
                                    </label>
                                    <input
                                        id="settings-base-url-input"
                                        class="input mono"
                                        data-testid="settings-base-url"
                                        placeholder="https://api.openai.com/v1 or http://127.0.0.1:8091/v1"
                                        prop:value=move || base_url.get()
                                        on:input=move |ev| base_url.set(api::event_target_value(&ev))
                                    />
                                </div>
                            </div>

                            <div style="margin-bottom: 0.7rem;">
                                <div class="row" style="justify-content: space-between; margin-bottom: 0.2rem;">
                                    <label for="settings-api-key-input" style="font-size: 0.82rem; font-weight: 700;">
                                        "API Key (optional for local llama.cpp / Ollama / vLLM)"
                                    </label>
                                    <Show when=move || api_key_saved.get()>
                                        <span class="badge badge-gold">"Key saved ✓ (blank keeps existing)"</span>
                                    </Show>
                                </div>
                                <div class="row" style="gap: 0.45rem;">
                                    <input
                                        id="settings-api-key-input"
                                        type="password"
                                        class="input mono"
                                        style="flex: 1;"
                                        data-testid="settings-api-key"
                                        autocomplete="off"
                                        placeholder=move || if api::IS_STATIC_WASM {
                                            if api_key_saved.get() {
                                                "•••••••• (saved in browser localStorage — paste only to replace)"
                                            } else {
                                                "Paste API key (stored only in browser localStorage)..."
                                            }
                                        } else if api_key_saved.get() {
                                            "•••••••• (saved in local SQLite — paste only to replace)"
                                        } else {
                                            "Paste API key (stored only in local gitignored SQLite)..."
                                        }
                                        prop:value=move || api_key.get()
                                        on:input=move |ev| api_key.set(api::event_target_value(&ev))
                                    />
                                    <button
                                        type="button"
                                        class="btn"
                                        data-testid="pull-models-btn"
                                        disabled=move || pulling_models.get() || base_url.get().trim().is_empty()
                                        on:click=move |_| pull_models_action()
                                    >
                                        {move || if pulling_models.get() { "Pulling..." } else { "Pull Available Models" }}
                                    </button>
                                </div>
                            </div>

                            <div class="row" style="justify-content: space-between; margin-bottom: 0.65rem;">
                                {move || pull_note.get().map(|note| view! {
                                    <div
                                        role="status"
                                        aria-live="polite"
                                        data-testid="pull-models-note"
                                        style="font-size: 0.8rem; color: var(--ink-muted);"
                                    >
                                        {note}
                                    </div>
                                })}
                                <Show when=move || !pulled_models.get().is_empty()>
                                    <button
                                        type="button"
                                        class="btn btn-sm btn-primary"
                                        data-testid="open-model-picker-btn"
                                        on:click=move |_| {
                                            prev_focus_picker.set_value(a11y::capture_active_element());
                                            picker_search.set(String::new());
                                            picker_filter.set("all".to_string());
                                            show_model_picker.set(true);
                                        }
                                    >
                                        {move || format!("Browse All Models ({})", pulled_models.get().len())}
                                        <span aria-hidden="true">" ⌕"</span>
                                    </button>
                                </Show>
                            </div>

                            // Searchable Autocomplete Model Inputs (Vision & Text) with Live Capabilities & Cost
                            <div class="grid-2" style="margin-bottom: 0.7rem;">
                                <div class="ac-wrap">
                                    <div class="row" style="justify-content: space-between; margin-bottom: 0.2rem;">
                                        <label for="settings-vision-model-input" style="font-size: 0.82rem; font-weight: 700;">
                                            "Vision OCR Model ID"
                                        </label>
                                        {move || {
                                            let cur = vision_model.get();
                                            pulled_models.get().into_iter().find(|m| m.id == cur).map(|m| view! {
                                                <span class="row" style="gap: 0.25rem;">
                                                    <span class=if m.supports_vision { "badge badge-gold" } else { "badge badge-red" }>
                                                        {if m.supports_vision { "Vision" } else { "No Vision" }}
                                                    </span>
                                                    <span class="badge">{m.cost_label()}</span>
                                                </span>
                                            })
                                        }}
                                    </div>
                                    <input
                                        id="settings-vision-model-input"
                                        class="input mono"
                                        data-testid="settings-vision-model"
                                        autocomplete="off"
                                        placeholder="Type to search pulled vision models..."
                                        prop:value=move || vision_model.get()
                                        on:focus=move |_| vision_ac_open.set(true)
                                        on:blur=move |_| vision_ac_open.set(false)
                                        on:input=move |ev| {
                                            vision_model.set(api::event_target_value(&ev));
                                            vision_ac_open.set(true);
                                        }
                                    />
                                    <Show when=move || vision_ac_open.get() && !pulled_models.get().is_empty()>
                                        <div class="ac-menu" role="listbox" aria-label="Vision model suggestions" data-testid="vision-autocomplete-menu">
                                            {move || {
                                                let q = vision_model.get().trim().to_ascii_lowercase();
                                                let matches: Vec<AvailableModelDto> = pulled_models
                                                    .get()
                                                    .into_iter()
                                                    .filter(|m| {
                                                        q.is_empty()
                                                            || m.id.to_ascii_lowercase().contains(&q)
                                                            || m.owned_by.as_deref().unwrap_or("").to_ascii_lowercase().contains(&q)
                                                            || (q == "vision" && m.supports_vision)
                                                            || (q == "free" && (m.is_local || m.input_cost_per_mtok == Some(0.0)))
                                                    })
                                                    .take(12)
                                                    .collect();
                                                if matches.is_empty() {
                                                    view! { <div class="ac-empty">"No matching pulled models."</div> }.into_any()
                                                } else {
                                                    matches.into_iter().map(|m| {
                                                        let id_pick_md = m.id.clone();
                                                        let id_pick_clk = m.id.clone();
                                                        let cost = m.cost_label();
                                                        let ctx = m.context_label();
                                                        view! {
                                                            <button
                                                                type="button"
                                                                class="ac-item"
                                                                role="option"
                                                                data-testid="vision-ac-item"
                                                                on:mousedown=move |ev: web_sys::MouseEvent| {
                                                                    ev.prevent_default();
                                                                    vision_model.set(id_pick_md.clone());
                                                                    vision_ac_open.set(false);
                                                                }
                                                                on:click=move |_| {
                                                                    vision_model.set(id_pick_clk.clone());
                                                                    vision_ac_open.set(false);
                                                                }
                                                            >
                                                                <div class="mono" style="font-weight: 600; font-size: 0.78rem; word-break: break-all;">{m.id}</div>
                                                                <div class="row" style="gap: 0.25rem; margin-top: 0.2rem;">
                                                                    <span class=if m.supports_vision { "badge badge-gold" } else { "badge" }>
                                                                        {if m.supports_vision { "Vision" } else { "No Vision" }}
                                                                    </span>
                                                                    <span class=if m.supports_text { "badge badge-blue" } else { "badge" }>
                                                                        {if m.supports_text { "Text" } else { "Non-Text" }}
                                                                    </span>
                                                                    <span class=if m.is_local { "badge badge-gold" } else { "badge badge-warn" }>
                                                                        {cost}
                                                                    </span>
                                                                    {ctx.map(|c| view! { <span class="badge">{c}</span> })}
                                                                </div>
                                                            </button>
                                                        }
                                                    }).collect_view().into_any()
                                                }
                                            }}
                                        </div>
                                    </Show>
                                </div>

                                <div class="ac-wrap">
                                    <div class="row" style="justify-content: space-between; margin-bottom: 0.2rem;">
                                        <label for="settings-text-model-input" style="font-size: 0.82rem; font-weight: 700;">
                                            "Text Cleanup / Translation Model ID"
                                        </label>
                                        {move || {
                                            let cur = text_model.get();
                                            pulled_models.get().into_iter().find(|m| m.id == cur).map(|m| view! {
                                                <span class="row" style="gap: 0.25rem;">
                                                    <span class=if m.supports_text { "badge badge-blue" } else { "badge badge-red" }>
                                                        {if m.supports_text { "Text" } else { "Non-Text" }}
                                                    </span>
                                                    <span class="badge">{m.cost_label()}</span>
                                                </span>
                                            })
                                        }}
                                    </div>
                                    <input
                                        id="settings-text-model-input"
                                        class="input mono"
                                        data-testid="settings-text-model"
                                        autocomplete="off"
                                        placeholder="Type to search pulled text models..."
                                        prop:value=move || text_model.get()
                                        on:focus=move |_| text_ac_open.set(true)
                                        on:blur=move |_| text_ac_open.set(false)
                                        on:input=move |ev| {
                                            text_model.set(api::event_target_value(&ev));
                                            text_ac_open.set(true);
                                        }
                                    />
                                    <Show when=move || text_ac_open.get() && !pulled_models.get().is_empty()>
                                        <div class="ac-menu" role="listbox" aria-label="Text model suggestions" data-testid="text-autocomplete-menu">
                                            {move || {
                                                let q = text_model.get().trim().to_ascii_lowercase();
                                                let matches: Vec<AvailableModelDto> = pulled_models
                                                    .get()
                                                    .into_iter()
                                                    .filter(|m| {
                                                        q.is_empty()
                                                            || m.id.to_ascii_lowercase().contains(&q)
                                                            || m.owned_by.as_deref().unwrap_or("").to_ascii_lowercase().contains(&q)
                                                            || (q == "vision" && m.supports_vision)
                                                            || (q == "text" && m.supports_text)
                                                            || (q == "free" && (m.is_local || m.input_cost_per_mtok == Some(0.0)))
                                                    })
                                                    .take(12)
                                                    .collect();
                                                if matches.is_empty() {
                                                    view! { <div class="ac-empty">"No matching pulled models."</div> }.into_any()
                                                } else {
                                                    matches.into_iter().map(|m| {
                                                        let id_pick_md = m.id.clone();
                                                        let id_pick_clk = m.id.clone();
                                                        let cost = m.cost_label();
                                                        let ctx = m.context_label();
                                                        view! {
                                                            <button
                                                                type="button"
                                                                class="ac-item"
                                                                role="option"
                                                                data-testid="text-ac-item"
                                                                on:mousedown=move |ev: web_sys::MouseEvent| {
                                                                    ev.prevent_default();
                                                                    text_model.set(id_pick_md.clone());
                                                                    text_ac_open.set(false);
                                                                }
                                                                on:click=move |_| {
                                                                    text_model.set(id_pick_clk.clone());
                                                                    text_ac_open.set(false);
                                                                }
                                                            >
                                                                <div class="mono" style="font-weight: 600; font-size: 0.78rem; word-break: break-all;">{m.id}</div>
                                                                <div class="row" style="gap: 0.25rem; margin-top: 0.2rem;">
                                                                    <span class=if m.supports_vision { "badge badge-gold" } else { "badge" }>
                                                                        {if m.supports_vision { "Vision" } else { "No Vision" }}
                                                                    </span>
                                                                    <span class=if m.supports_text { "badge badge-blue" } else { "badge" }>
                                                                        {if m.supports_text { "Text" } else { "Non-Text" }}
                                                                    </span>
                                                                    <span class=if m.is_local { "badge badge-gold" } else { "badge badge-warn" }>
                                                                        {cost}
                                                                    </span>
                                                                    {ctx.map(|c| view! { <span class="badge">{c}</span> })}
                                                                </div>
                                                            </button>
                                                        }
                                                    }).collect_view().into_any()
                                                }
                                            }}
                                        </div>
                                    </Show>
                                </div>
                            </div>

                            <Show when=|| !api::IS_STATIC_WASM>
                                <div style="margin-bottom: 0.75rem;">
                                    <label for="settings-admin-token-input" style="display: block; font-size: 0.82rem; font-weight: 700;">
                                        "Admin Bearer Token (optional, for --public-corpus admin ops)"
                                    </label>
                                    <input
                                        id="settings-admin-token-input"
                                        type="password"
                                        class="input mono"
                                        prop:value=move || admin_token_input.get()
                                        on:input=move |ev| admin_token_input.set(api::event_target_value(&ev))
                                    />
                                </div>
                            </Show>

                            {move || test_status.get().map(|(ok, msg)| view! {
                                <div
                                    role=if ok { "status" } else { "alert" }
                                    aria-live=if ok { "polite" } else { "assertive" }
                                    data-testid="settings-test-status"
                                    style=if ok {
                                        "margin-bottom: 0.75rem; padding: 0.5rem 0.75rem; border-radius: 7px; background: var(--emerald-soft); color: var(--emerald); font-size: 0.84rem; font-weight: 600;"
                                    } else {
                                        "margin-bottom: 0.75rem; padding: 0.5rem 0.75rem; border-radius: 7px; background: var(--accent-soft); color: var(--accent); font-size: 0.84rem; font-weight: 600;"
                                    }
                                >
                                    {msg}
                                </div>
                            })}

                            <div class="row" style="justify-content: space-between; margin-bottom: 1rem;">
                                <button
                                    type="button"
                                    class="btn"
                                    data-testid="test-settings-btn"
                                    disabled=move || testing_llm.get()
                                    on:click=run_connection_test
                                >
                                    {move || if testing_llm.get() { "Testing..." } else { "Save & Test Connection" }}
                                </button>
                                <div class="row">
                                    <button type="button" class="btn" on:click=move |_| close_settings()>"Close"</button>
                                    <button type="submit" class="btn btn-primary" data-testid="save-settings-btn">"Save Settings"</button>
                                </div>
                            </div>
                        </form>

                        // Local llama.cpp GGUF Model Download & Server Controls (server mode) or CORS note (static-wasm)
                        <Show
                            when=|| !api::IS_STATIC_WASM
                            fallback=|| view! {
                                <div
                                    data-testid="local-llama-static-note"
                                    style="border-top: 1px solid var(--border); padding-top: 0.75rem; font-size: 0.8rem; color: var(--ink-muted);"
                                >
                                    <strong style="color: var(--ink);">"Local Models (llama.cpp / Ollama): "</strong>
                                    "Managed process controls require the native CLI (`akshar serve`). In Local Browser Wasm mode, you can still use a local `llama-server` or Ollama by entering its Base URL above (e.g. `http://127.0.0.1:8091/v1`) when started with CORS enabled."
                                </div>
                            }
                        >
                        <div
                            data-testid="local-llama-section"
                            style="border-top: 1px solid var(--border); padding-top: 0.85rem;"
                        >
                            <div class="row" style="justify-content: space-between; margin-bottom: 0.55rem;">
                                <div>
                                    <strong style="font-size: 0.92rem;">"Local Models (llama.cpp)"</strong>
                                    <div style="font-size: 0.76rem; color: var(--ink-muted);">
                                        {move || match local_status.get() {
                                            Some(st) if st.running => format!(
                                                "Running {} at {}",
                                                st.active_model.unwrap_or_default(),
                                                st.base_url.unwrap_or_default()
                                            ),
                                            Some(st) if st.llama_server_found => format!(
                                                "llama-server ready ({})",
                                                st.llama_server_path.unwrap_or_default()
                                            ),
                                            Some(_) => "llama-server binary not found on PATH (~/.local/bin/llama-server or brew install llama.cpp).".to_string(),
                                            None => "Checking local llama.cpp installation...".to_string(),
                                        }}
                                    </div>
                                </div>
                                <span class=move || {
                                    if local_status.get().is_some_and(|s| s.running) {
                                        "badge badge-gold"
                                    } else {
                                        "badge"
                                    }
                                }>
                                    {move || if local_status.get().is_some_and(|s| s.running) { "Running" } else { "Stopped" }}
                                </span>
                            </div>

                            // Download a GGUF model from URL
                            <div class="row" style="gap: 0.4rem; margin-bottom: 0.55rem;">
                                <input
                                    class="input mono"
                                    style="flex: 1; font-size: 0.8rem;"
                                    data-testid="local-download-url"
                                    aria-label="Direct GGUF model download URL"
                                    placeholder="Direct .gguf download URL (e.g. https://huggingface.co/.../model.gguf)"
                                    prop:value=move || download_url.get()
                                    on:input=move |ev| download_url.set(api::event_target_value(&ev))
                                />
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    data-testid="local-download-btn"
                                    disabled=move || downloading_model.get() || download_url.get().trim().is_empty()
                                    on:click=download_local_action
                                >
                                    {move || if downloading_model.get() { "Downloading..." } else { "Download GGUF" }}
                                </button>
                            </div>

                            // Start / Stop local llama-server with downloaded models
                            {move || {
                                let Some(st) = local_status.get() else {
                                    return view! { <div style="font-size: 0.78rem; color: var(--ink-muted);">"Loading local models..."</div> }.into_any();
                                };
                                let main_models: Vec<_> = st.models.iter().filter(|m| !m.is_mmproj).cloned().collect();
                                let mmproj_models: Vec<_> = st.models.iter().filter(|m| m.is_mmproj).cloned().collect();
                                let has_mmproj = !mmproj_models.is_empty();

                                view! {
                                    <div class="row" style="gap: 0.45rem; align-items: stretch;">
                                        <select
                                            class="select mono"
                                            style="flex: 1; font-size: 0.8rem;"
                                            data-testid="local-model-select"
                                            aria-label="Select local GGUF model"
                                            prop:value=move || selected_local_model.get()
                                            on:change=move |ev| selected_local_model.set(api::event_target_value(&ev))
                                        >
                                            <option value="">"-- select local .gguf model --"</option>
                                            {main_models.into_iter().map(|m| {
                                                let mb = m.size_bytes as f64 / (1024.0 * 1024.0);
                                                let label = format!("{} ({:.0} MB)", m.filename, mb);
                                                view! { <option value=m.filename>{label}</option> }
                                            }).collect_view()}
                                        </select>

                                        <Show when=move || has_mmproj>
                                            <select
                                                class="select mono"
                                                style="width: 190px; font-size: 0.8rem;"
                                                data-testid="local-mmproj-select"
                                                aria-label="Select local mmproj vision adapter"
                                                prop:value=move || selected_local_mmproj.get()
                                                on:change=move |ev| selected_local_mmproj.set(api::event_target_value(&ev))
                                            >
                                                <option value="">"No mmproj (text only)"</option>
                                                {mmproj_models.clone().into_iter().map(|m| {
                                                    let val = m.filename.clone();
                                                    let label = m.filename;
                                                    view! { <option value=val>{label}</option> }
                                                }).collect_view()}
                                            </select>
                                        </Show>

                                        <button
                                            type="button"
                                            class="btn btn-sm btn-emerald"
                                            data-testid="local-start-btn"
                                            disabled=move || local_busy.get() || !st.llama_server_found || selected_local_model.get().is_empty()
                                            on:click=start_local_action
                                        >
                                            {move || if local_busy.get() { "Starting..." } else { "Start & Use" }}
                                        </button>

                                        <Show when=move || local_status.get().is_some_and(|s| s.running)>
                                            <button
                                                type="button"
                                                class="btn btn-sm"
                                                data-testid="local-stop-btn"
                                                disabled=move || local_busy.get()
                                                on:click=stop_local_action
                                            >
                                                "Stop"
                                            </button>
                                        </Show>
                                    </div>
                                }.into_any()
                            }}
                        </div>
                        </Show>
                    </div>
                </div>
            </Show>

            // Full Searchable Model Picker Modal (Capabilities, Context & USD/1M Costs)
            <Show when=move || show_model_picker.get()>
                <div
                    class="modal-backdrop"
                    style="z-index: 95;"
                    data-testid="model-picker-backdrop"
                    on:click=move |_| close_model_picker()
                >
                    <div
                        node_ref=model_picker_ref
                        class="modal-card"
                        role="dialog"
                        aria-modal="true"
                        aria-labelledby="model-picker-title"
                        tabindex="-1"
                        data-testid="model-picker-modal"
                        style="max-width: 820px;"
                        on:click=move |ev: web_sys::MouseEvent| ev.stop_propagation()
                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                            if let Some(el) = model_picker_ref.get() {
                                a11y::trap_dialog_tab_key(&ev, &el);
                            }
                        }
                    >
                        <div class="row" style="justify-content: space-between; margin-bottom: 0.7rem;">
                            <div>
                                <h2 id="model-picker-title" style="margin: 0; font-size: 1.15rem;">"Model Picker — Vision, Text & Token Costs"</h2>
                                <div style="font-size: 0.78rem; color: var(--ink-muted);">
                                    "Live costs from endpoint (or ~ reference rates when omitted). Click Set Vision or Set Text to assign."
                                </div>
                            </div>
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="close-model-picker-btn"
                                aria-label="Close model picker"
                                on:click=move |_| close_model_picker()
                            >
                                <span aria-hidden="true">"✕"</span>
                            </button>
                        </div>

                        <div class="row" style="margin-bottom: 0.75rem; gap: 0.45rem;">
                            <input
                                type="text"
                                class="input"
                                style="flex: 1; min-width: 220px;"
                                data-testid="model-picker-search"
                                aria-label="Search models by ID, provider, or capability"
                                placeholder="Search by model ID, provider, vision, text, free..."
                                prop:value=move || picker_search.get()
                                on:input=move |ev| picker_search.set(api::event_target_value(&ev))
                            />
                            {[
                                ("all", "All"),
                                ("vision", "Vision"),
                                ("text", "Text"),
                                ("free", "Free / Local"),
                            ].into_iter().map(|(val, label)| {
                                view! {
                                    <button
                                        type="button"
                                        class=move || if picker_filter.get() == val { "pill-toggle selected" } else { "pill-toggle" }
                                        aria-pressed=move || if picker_filter.get() == val { "true" } else { "false" }
                                        on:click=move |_| picker_filter.set(val.to_string())
                                    >
                                        {label}
                                    </button>
                                }
                            }).collect_view()}
                        </div>

                        <div class="model-picker-list" data-testid="model-picker-list">
                            {move || {
                                let q = picker_search.get().trim().to_ascii_lowercase();
                                let filt = picker_filter.get();
                                let rows: Vec<AvailableModelDto> = pulled_models
                                    .get()
                                    .into_iter()
                                    .filter(|m| {
                                        let pass_filt = match filt.as_str() {
                                            "vision" => m.supports_vision,
                                            "text" => m.supports_text,
                                            "free" => m.is_local || m.input_cost_per_mtok == Some(0.0),
                                            _ => true,
                                        };
                                        if !pass_filt {
                                            return false;
                                        }
                                        if q.is_empty() {
                                            return true;
                                        }
                                        m.id.to_ascii_lowercase().contains(&q)
                                            || m.owned_by.as_deref().unwrap_or("").to_ascii_lowercase().contains(&q)
                                            || m.cost_label().to_ascii_lowercase().contains(&q)
                                            || m.capability_label().to_ascii_lowercase().contains(&q)
                                    })
                                    .collect();

                                if rows.is_empty() {
                                    return view! {
                                        <div style="padding: 1.5rem; text-align: center; color: var(--ink-muted);">
                                            "No models match your filter."
                                        </div>
                                    }.into_any();
                                }

                                view! {
                                    <table class="doc-table" style="font-size: 0.82rem;">
                                        <thead>
                                            <tr>
                                                <th>"Model / Context"</th>
                                                <th>"Capabilities"</th>
                                                <th>"Cost (in/out per 1M)"</th>
                                                <th>"Assign"</th>
                                            </tr>
                                        </thead>
                                        <tbody>
                                            {rows.into_iter().map(|m| {
                                                let id_vis = m.id.clone();
                                                let id_txt = m.id.clone();
                                                let id_chk_v = m.id.clone();
                                                let id_chk_t = m.id.clone();
                                                let cost = m.cost_label();
                                                let ctx = m.context_label();
                                                let is_est = m.pricing_estimated;
                                                view! {
                                                    <tr data-testid="model-picker-row">
                                                        <td>
                                                            <div class="mono" style="font-weight: 700; word-break: break-all;">{m.id}</div>
                                                            <div class="row" style="gap: 0.3rem; margin-top: 0.15rem;">
                                                                {m.owned_by.map(|o| view! { <span style="font-size: 0.72rem; color: var(--ink-muted);">{o}</span> })}
                                                                {ctx.map(|c| view! { <span class="badge">{c}</span> })}
                                                            </div>
                                                        </td>
                                                        <td>
                                                            <div class="row" style="gap: 0.25rem;">
                                                                <span class=if m.supports_vision { "badge badge-gold" } else { "badge" }>
                                                                    {if m.supports_vision { "👁 Vision" } else { "— No Vision" }}
                                                                </span>
                                                                <span class=if m.supports_text { "badge badge-blue" } else { "badge" }>
                                                                    {if m.supports_text { "✎ Text" } else { "— Non-Text" }}
                                                                </span>
                                                            </div>
                                                        </td>
                                                        <td>
                                                            <span
                                                                title=if m.is_local {
                                                                    "Running locally ($0 API cost)"
                                                                } else if is_est {
                                                                    "Estimated reference pricing (~USD per 1M input / output tokens)"
                                                                } else {
                                                                    "Live pricing reported by endpoint (USD per 1M input / output tokens)"
                                                                }
                                                                class=if m.is_local { "badge badge-gold" } else if is_est { "badge badge-warn" } else { "badge badge-blue" }
                                                            >
                                                                {cost}
                                                            </span>
                                                        </td>
                                                        <td>
                                                            <div class="row" style="gap: 0.3rem; flex-wrap: nowrap;">
                                                                <button
                                                                    type="button"
                                                                    class=move || if vision_model.get() == id_chk_v { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                                                    aria-pressed={
                                                                        let id_v = id_vis.clone();
                                                                        move || if vision_model.get() == id_v { "true" } else { "false" }
                                                                    }
                                                                    aria-label=format!("Assign {} as Vision OCR model", id_vis)
                                                                    disabled=!m.supports_vision
                                                                    title=if m.supports_vision { "Use for Vision OCR" } else { "Model does not advertise vision input" }
                                                                    on:click={
                                                                        let id_vis_clk = id_vis.clone();
                                                                        move |_| {
                                                                            vision_model.set(id_vis_clk.clone());
                                                                            toast.set(Some(format!("Vision model set to {id_vis_clk}")));
                                                                        }
                                                                    }
                                                                >
                                                                    <span aria-hidden="true">"👁 "</span>"Vision"
                                                                </button>
                                                                <button
                                                                    type="button"
                                                                    class=move || if text_model.get() == id_chk_t { "btn btn-sm btn-primary" } else { "btn btn-sm" }
                                                                    aria-pressed={
                                                                        let id_t = id_txt.clone();
                                                                        move || if text_model.get() == id_t { "true" } else { "false" }
                                                                    }
                                                                    aria-label=format!("Assign {} as Text Cleanup model", id_txt)
                                                                    disabled=!m.supports_text
                                                                    on:click={
                                                                        let id_txt_clk = id_txt.clone();
                                                                        move |_| {
                                                                            text_model.set(id_txt_clk.clone());
                                                                            toast.set(Some(format!("Text model set to {id_txt_clk}")));
                                                                        }
                                                                    }
                                                                >
                                                                    <span aria-hidden="true">"✎ "</span>"Text"
                                                                </button>
                                                            </div>
                                                        </td>
                                                    </tr>
                                                }
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                }.into_any()
                            }}
                        </div>
                    </div>
                </div>
            </Show>

            // Vim & Keyboard Shortcuts Cheat-Sheet Modal (`?`)
            <Show when=move || show_shortcuts.get()>
                <div
                    class="modal-backdrop"
                    data-testid="shortcuts-modal-backdrop"
                    on:click=move |_| close_shortcuts()
                >
                    <div
                        node_ref=shortcuts_modal_ref
                        class="modal-card"
                        role="dialog"
                        aria-modal="true"
                        aria-labelledby="shortcuts-modal-title"
                        tabindex="-1"
                        data-testid="shortcuts-modal"
                        style="max-width: 680px;"
                        on:click=move |ev: web_sys::MouseEvent| ev.stop_propagation()
                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                            if let Some(el) = shortcuts_modal_ref.get() {
                                a11y::trap_dialog_tab_key(&ev, &el);
                            }
                        }
                    >
                        <div class="row" style="justify-content: space-between; margin-bottom: 0.75rem;">
                            <div>
                                <h2 id="shortcuts-modal-title" style="margin: 0; font-size: 1.15rem;">"Vim Mode & Rapid Review Shortcuts"</h2>
                                <div style="font-size: 0.78rem; color: var(--ink-muted);">
                                    "Active whenever focus is outside text inputs. Press Esc inside any editor to return to Normal mode."
                                </div>
                            </div>
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="close-shortcuts-btn"
                                aria-label="Close keyboard shortcuts"
                                on:click=move |_| close_shortcuts()
                            >
                                <span aria-hidden="true">"✕"</span>
                            </button>
                        </div>

                        <div class="grid-2" style="gap: 1rem; font-size: 0.84rem;">
                            <div>
                                <h3 style="margin: 0 0 0.45rem; font-size: 0.88rem; color: var(--accent);">"Workbench Navigation"</h3>
                                <div class="shortcut-list">
                                    <div class="shortcut-row"><span><span class="kbd">"[N]j"</span>" / "<span class="kbd">"[N]k"</span></span><span>"Move down / up N blocks (e.g. 5j, 10k)"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"[N]gg"</span>" / "<span class="kbd">"[N]G"</span></span><span>"First / last block, or jump to block N (e.g. 12G)"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"[N]h"</span>" / "<span class="kbd">"[N]l"</span></span><span>"Prev / next N pages (e.g. 3h, 5l, also ◀/▶, [/])"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"[N]H"</span>" / "<span class="kbd">"[N]L"</span></span><span>"First / last page, or jump to page N (e.g. 15L)"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">":"</span></span><span>"Jump to page number"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"/"</span>" / "<span class="kbd">"⌘F"</span>" · "<span class="kbd">"[N]n"</span>" / "<span class="kbd">"[N]N"</span></span><span>"Find (Exact / Regex / ≈ Fuzzy) · jump N hits forward / back"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"[N]+"</span>" / "<span class="kbd">"[N]-"</span>" / "<span class="kbd">"z"</span></span><span>"Zoom PDF in / out (N steps) / reset 100%"</span></div>
                                </div>
                            </div>

                            <div>
                                <h3 style="margin: 0 0 0.45rem; font-size: 0.88rem; color: var(--accent);">"Rapid Review & Editing"</h3>
                                <div class="shortcut-list">
                                    <div class="shortcut-row"><span><span class="kbd">"i"</span>" / "<span class="kbd">"e"</span>" / "<span class="kbd">"↵"</span></span><span>"Edit active block (auto-focus)"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"a"</span></span><span>"Edit & focus Romanized bar"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"v"</span>" / "<span class="kbd">"Space"</span></span><span>"Verify block ✓ & advance to next"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"V"</span></span><span>"Toggle Approve current page"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"r"</span>" / "<span class="kbd">"o"</span>" / "<span class="kbd">"t"</span></span><span>"AI Fix Typos / Vision OCR / Translate"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"m"</span>" / "<span class="kbd">"f"</span>" / "<span class="kbd">"E"</span></span><span>"Romanized↔Unicode / Font Preview / EN"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"y"</span>" / "<span class="kbd">"Y"</span></span><span>"Yank (copy) active block / full page"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"⌘↵"</span>" / "<span class="kbd">"Esc"</span></span><span>"Save edit / return to Normal mode"</span></div>
                                </div>
                            </div>

                            <div>
                                <h3 style="margin: 0 0 0.45rem; font-size: 0.88rem; color: var(--accent);">"Dashboard & Global"</h3>
                                <div class="shortcut-list">
                                    <div class="shortcut-row"><span><span class="kbd">"/"</span></span><span>"Focus fuzzy search bar (Dashboard)"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"[N]j"</span>" / "<span class="kbd">"[N]k"</span>" / "<span class="kbd">"G"</span>" / "<span class="kbd">"↵"</span></span><span>"Select row (e.g. 5j, 10k, gg/G) & open doc"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"gl"</span>" / "<span class="kbd">"gs"</span></span><span>"Go to Library / Scratchpad"</span></div>
                                    <div class="shortcut-row"><span><span class="kbd">"?"</span></span><span>"Toggle this shortcuts sheet"</span></div>
                                </div>
                            </div>
                        </div>
                    </div>
                </div>
            </Show>

            // Auto-dismissing accessible toast notification
            {move || toast.get().map(|msg| view! {
                <div
                    class="toast"
                    role="status"
                    aria-live="polite"
                    data-testid="toast"
                >
                    <span>{msg}</span>
                    <button
                        type="button"
                        class="toast-dismiss"
                        aria-label="Dismiss notification"
                        on:click=move |_| toast.set(None)
                    >
                        <span aria-hidden="true">"✕"</span>
                    </button>
                </div>
            })}
        </Router>
    }
}

#[derive(Clone)]
enum ShareLoadUiState {
    Idle,
    Loading {
        url: String,
        host: String,
        page: Option<usize>,
        block: Option<usize>,
    },
    CorsFallback {
        url: String,
        host: String,
        detail: String,
        page: Option<usize>,
        block: Option<usize>,
    },
    Error {
        url: String,
        message: String,
    },
}

fn build_doc_nav_route(doc_id: &str, page: Option<usize>, block: Option<usize>) -> String {
    let mut query_parts = Vec::new();
    if let Some(p) = page
        && p >= 1
    {
        query_parts.push(format!("page={p}"));
    }
    if let Some(b) = block
        && b >= 1
    {
        query_parts.push(format!("block={b}"));
    }
    if query_parts.is_empty() {
        api::app_route(&format!("/doc/{doc_id}"))
    } else {
        api::app_route(&format!("/doc/{doc_id}?{}", query_parts.join("&")))
    }
}

fn clear_share_hash_from_url() {
    if let Some(win) = web_sys::window()
        && let Ok(hash) = win.location().hash()
        && share_state::parse_share_hash(&hash).is_some()
        && let Ok(history) = win.history()
    {
        let pathname = win.location().pathname().unwrap_or_else(|_| "/".to_string());
        let search = win.location().search().unwrap_or_default();
        let clean = format!("{pathname}{search}");
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&clean));
    }
}

#[component]
fn ShareHashHandler(
    toast: RwSignal<Option<String>>,
    trigger: RwSignal<Option<(u64, share_state::PdfShareTarget)>>,
) -> impl IntoView {
    let navigate = use_navigate();
    let ui_state = RwSignal::new(ShareLoadUiState::Idle);
    let cors_dragging = RwSignal::new(false);
    let cors_uploading = RwSignal::new(false);
    let active_req_id = StoredValue::new_local(0u64);

    let nav_for_import = navigate.clone();
    let start_import = move |target: share_state::PdfShareTarget| {
        let req_id = active_req_id.get_value().wrapping_add(1);
        active_req_id.set_value(req_id);
        let host = share_state::extract_url_host(&target.pdf_url)
            .unwrap_or_else(|| "remote host".to_string());
        let url_clone = target.pdf_url.clone();
        let page = target.page;
        let block = target.block;

        ui_state.set(ShareLoadUiState::Loading {
            url: url_clone.clone(),
            host: host.clone(),
            page,
            block,
        });

        let nav = nav_for_import.clone();
        spawn_local(async move {
            match api::import_pdf_from_url(&url_clone, None).await {
                Ok(api::RemotePdfImportOutcome::Loaded(doc)) => {
                    if active_req_id.get_value() != req_id {
                        return;
                    }
                    ui_state.set(ShareLoadUiState::Idle);
                    clear_share_hash_from_url();
                    toast.set(Some(format!("Opened shared PDF: {}", doc.filename)));
                    let dest = build_doc_nav_route(&doc.id, page, block);
                    nav(
                        &dest,
                        NavigateOptions {
                            resolve: false,
                            ..Default::default()
                        },
                    );
                }
                Ok(api::RemotePdfImportOutcome::CorsBlocked { url, host, detail }) => {
                    if active_req_id.get_value() != req_id {
                        return;
                    }
                    ui_state.set(ShareLoadUiState::CorsFallback {
                        url,
                        host,
                        detail,
                        page,
                        block,
                    });
                }
                Err(err) => {
                    if active_req_id.get_value() != req_id {
                        return;
                    }
                    ui_state.set(ShareLoadUiState::Error {
                        url: url_clone,
                        message: err,
                    });
                }
            }
        });
    };

    // Inspect initial URL hash on mount
    {
        let start_init = start_import.clone();
        Effect::new(move |_| {
            if let Some(win) = web_sys::window()
                && let Ok(hash) = win.location().hash()
                && let Some(target) = share_state::parse_share_hash(&hash)
            {
                start_init(target);
            }
        });
    }

    // React to programmatic "Open PDF from URL" triggers from Library/Dashboard
    {
        let start_trig = start_import.clone();
        let last_seen = StoredValue::new_local(0u64);
        Effect::new(move |_| {
            if let Some((seq, target)) = trigger.get()
                && seq != last_seen.get_value()
            {
                last_seen.set_value(seq);
                start_trig(target);
            }
        });
    }

    // Listen to browser hashchange events
    {
        let start_hash = start_import.clone();
        let hash_handle = window_event_listener(ev::hashchange, move |_| {
            if let Some(win) = web_sys::window()
                && let Ok(hash) = win.location().hash()
                && let Some(target) = share_state::parse_share_hash(&hash)
            {
                start_hash(target);
            }
        });
        on_cleanup(move || hash_handle.remove());
    }

    let handle_cors_file = move |file: web_sys::File,
                                 source_url: String,
                                 page: Option<usize>,
                                 block: Option<usize>| {
        cors_uploading.set(true);
        let nav = navigate.clone();
        spawn_local(async move {
            match api::upload_pdf_with_source(file, "private", Some(&source_url)).await {
                Ok(doc) => {
                    ui_state.set(ShareLoadUiState::Idle);
                    clear_share_hash_from_url();
                    toast.set(Some(format!(
                        "Loaded {} with shareable source URL attached",
                        doc.filename
                    )));
                    let dest = build_doc_nav_route(&doc.id, page, block);
                    nav(
                        &dest,
                        NavigateOptions {
                            resolve: false,
                            ..Default::default()
                        },
                    );
                }
                Err(e) => toast.set(Some(e)),
            }
            cors_uploading.set(false);
        });
    };

    view! {
        {move || match ui_state.get() {
            ShareLoadUiState::Idle => ().into_any(),
            ShareLoadUiState::Loading { url, host, page, block } => view! {
                <div class="container" style="padding-bottom: 0;">
                    <div class="card share-banner" data-testid="share-hash-loading">
                        <div class="row" style="justify-content: space-between; align-items: center;">
                            <div class="row" style="gap: 0.6rem;">
                                <span class="badge badge-blue">"🔗 Shared PDF"</span>
                                <strong>{format!("Loading shared PDF from {host}...")}</strong>
                                {page.map(|p| view! { <span class="badge">{format!("Page {p}")}</span> })}
                                {block.map(|b| view! { <span class="badge">{format!("Block #{b}")}</span> })}
                            </div>
                            <button
                                type="button"
                                class="btn btn-sm"
                                on:click=move |_| {
                                    active_req_id.set_value(active_req_id.get_value().wrapping_add(1));
                                    ui_state.set(ShareLoadUiState::Idle);
                                }
                            >
                                "Cancel"
                            </button>
                        </div>
                        <div class="mono" style="margin-top: 0.35rem; font-size: 0.76rem; color: var(--ink-muted); word-break: break-all;">
                            {url}
                        </div>
                    </div>
                </div>
            }.into_any(),
            ShareLoadUiState::CorsFallback { url, host, detail, page, block } => {
                let url_for_drop = url.clone();
                let url_for_pick = url.clone();
                let handle_drop_fn = handle_cors_file.clone();
                let handle_pick_fn = handle_cors_file.clone();
                view! {
                    <div class="container" style="padding-bottom: 0;">
                        <div class="card share-cors-card" data-testid="share-cors-fallback">
                            <div class="row" style="justify-content: space-between; align-items: flex-start; margin-bottom: 0.55rem;">
                                <div>
                                    <div class="row" style="gap: 0.45rem; margin-bottom: 0.25rem;">
                                        <span class="badge badge-warn">"Browser CORS Restriction"</span>
                                        <strong>{format!("Could not fetch PDF directly from {host}")}</strong>
                                    </div>
                                    <div style="font-size: 0.84rem; color: var(--ink-muted); line-height: 1.5;">
                                        {format!(
                                            "{host} does not send an Access-Control-Allow-Origin header, so your browser blocked direct in-browser download ({detail}). Download the file in one click and drop it below — akshar will tag it with the original source URL so sharing links still work."
                                        )}
                                    </div>
                                </div>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    data-testid="cors-dismiss-btn"
                                    on:click=move |_| {
                                        ui_state.set(ShareLoadUiState::Idle);
                                        clear_share_hash_from_url();
                                    }
                                >
                                    "✕"
                                </button>
                            </div>

                            <div class="row" style="gap: 0.55rem; margin-bottom: 0.65rem; flex-wrap: wrap;">
                                <a
                                    href=url.clone()
                                    target="_blank"
                                    rel="noopener noreferrer"
                                    class="btn btn-primary"
                                    data-testid="cors-download-source-btn"
                                >
                                    "1. Download PDF from Source ↗"
                                </a>
                                <label class="btn btn-emerald" style="cursor: pointer;" data-testid="cors-choose-pdf-btn">
                                    {move || if cors_uploading.get() { "Ingesting PDF..." } else { "2. Choose Downloaded PDF" }}
                                    <input
                                        type="file"
                                        accept=".pdf,application/pdf"
                                        style="display: none;"
                                        disabled=move || cors_uploading.get()
                                        on:change=move |ev: web_sys::Event| {
                                            if let Some(target) = ev.target()
                                                && let Ok(input) = target.dyn_into::<web_sys::HtmlInputElement>()
                                                && let Some(files) = input.files()
                                                && let Some(file) = files.get(0)
                                            {
                                                handle_pick_fn(file, url_for_pick.clone(), page, block);
                                                input.set_value("");
                                            }
                                        }
                                    />
                                </label>
                            </div>

                            <div
                                class=move || if cors_dragging.get() { "dropzone dragging" } else { "dropzone" }
                                style="padding: 0.85rem; font-size: 0.84rem;"
                                data-testid="cors-dropzone"
                                on:dragover=move |ev: web_sys::DragEvent| {
                                    ev.prevent_default();
                                    cors_dragging.set(true);
                                }
                                on:dragleave=move |_| cors_dragging.set(false)
                                on:drop=move |ev: web_sys::DragEvent| {
                                    ev.prevent_default();
                                    cors_dragging.set(false);
                                    if let Some(dt) = ev.data_transfer()
                                        && let Some(files) = dt.files()
                                        && let Some(file) = files.get(0)
                                    {
                                        handle_drop_fn(file, url_for_drop.clone(), page, block);
                                    }
                                }
                            >
                                "Drop the downloaded PDF here to open it directly at the shared page"
                            </div>

                            <div style="margin-top: 0.55rem; font-size: 0.78rem; color: var(--ink-muted);">
                                <strong>"Tip: "</strong>
                                "Running "
                                <code>"akshar serve"</code>
                                " locally fetches remote PDFs server-side without browser CORS limits."
                            </div>
                        </div>
                    </div>
                }.into_any()
            }
            ShareLoadUiState::Error { url, message } => view! {
                <div class="container" style="padding-bottom: 0;">
                    <div class="card share-error-card" data-testid="share-hash-error">
                        <div class="row" style="justify-content: space-between; align-items: center;">
                            <div>
                                <span class="badge badge-red" style="margin-right: 0.45rem;">"Shared PDF Error"</span>
                                <span style="font-size: 0.86rem; font-weight: 600;">{message}</span>
                            </div>
                            <div class="row" style="gap: 0.35rem;">
                                <a
                                    href=url
                                    target="_blank"
                                    rel="noopener noreferrer"
                                    class="btn btn-sm"
                                >
                                    "Open Source URL ↗"
                                </a>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    on:click=move |_| {
                                        ui_state.set(ShareLoadUiState::Idle);
                                        clear_share_hash_from_url();
                                    }
                                >
                                    "✕"
                                </button>
                            </div>
                        </div>
                    </div>
                </div>
            }.into_any(),
        }}
    }
}

#[component]
fn GlobalVimChords() -> impl IntoView {
    let navigate = use_navigate();
    let location = leptos_router::hooks::use_location();
    let pending_g = StoredValue::new_local(false);
    let timer = StoredValue::new_local(Option::<TimeoutHandle>::None);

    // Reset sequential focus navigation starting point to the top of the document on SPA route changes
    // (WCAG 2.4.3 Focus Order: pressing Tab after navigating always starts at the Skip Link).
    Effect::new(move |_| {
        let _path = location.pathname.get();
        if let Some(win) = web_sys::window() {
            win.scroll_to_with_x_and_y(0.0, 0.0);
            if let Some(doc) = win.document()
                && let Some(body) = doc.body()
            {
                let _ = body.set_attribute("tabindex", "-1");
                let _ = body.focus();
                let _ = body.remove_attribute("tabindex");
            }
        }
    });

    let handle = window_event_listener(ev::keydown, move |ev| {
        if a11y::is_any_dialog_open()
            || a11y::is_block_editor_open()
            || ev.ctrl_key()
            || ev.meta_key()
            || ev.alt_key()
        {
            return;
        }
        if let Some(target) = ev.target()
            && let Ok(el) = target.dyn_into::<web_sys::HtmlElement>()
        {
            let tag = el.tag_name().to_ascii_uppercase();
            if tag == "INPUT" || tag == "TEXTAREA" || tag == "SELECT" || el.is_content_editable() {
                return;
            }
        }
        let key = ev.key();
        if pending_g.get_value() {
            pending_g.set_value(false);
            if let Some(t) = timer.get_value() {
                t.clear();
                timer.set_value(None);
            }
            match key.as_str() {
                "l" => {
                    ev.prevent_default();
                    navigate(
                        &api::app_route("/"),
                        NavigateOptions {
                            resolve: false,
                            ..Default::default()
                        },
                    );
                }
                "s" => {
                    ev.prevent_default();
                    navigate(
                        &api::app_route("/scratchpad"),
                        NavigateOptions {
                            resolve: false,
                            ..Default::default()
                        },
                    );
                }
                _ => {}
            }
            return;
        }
        if key == "g" {
            pending_g.set_value(true);
            if let Some(t) = timer.get_value() {
                t.clear();
            }
            if let Ok(h) = set_timeout_with_handle(
                move || pending_g.set_value(false),
                Duration::from_millis(600),
            ) {
                timer.set_value(Some(h));
            }
        }
    });
    on_cleanup(move || handle.remove());
}

/// Mount the full `akshar` SPA onto `document.body`.
pub fn mount_app() {
    console_error_panic_hook::set_once();
    if let Some(el) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("akshar-nowasm-fallback"))
    {
        el.remove();
    }
    leptos::mount::mount_to_body(App);
}
