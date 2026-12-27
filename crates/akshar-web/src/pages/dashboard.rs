use crate::a11y;
use crate::api;
use crate::image_crop::ImageCropModal;
use crate::saved_forms;
use crate::share_state;
use crate::vim::{VimPrefixState, VimPrefixStep, goto_1based_index, step_index};
use akshar_transcode::{SearchOptions, resolve_font, romanized_to_devanagari};
use akshar_types::{
    AppConfigDto, CmapHealth, DocumentFontInfo, DocumentSummary, DomainTag, FontEncodingKind,
    PortableDocumentState, SearchHitDto, UpdateDocumentMetaRequest, clean_pdf_font_name,
};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::components::A;
use leptos_router::hooks::use_navigate;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

#[component]
pub fn DashboardPage(
    app_config: RwSignal<AppConfigDto>,
    toast: RwSignal<Option<String>>,
) -> impl IntoView {
    let documents = RwSignal::new(Vec::<DocumentSummary>::new());
    let saved_form_records = RwSignal::new(saved_forms::list_saved_forms());
    let loading = RwSignal::new(true);
    let domain_filter = RwSignal::new("all".to_string());
    let upload_domain = RwSignal::new("private".to_string());
    let dragging = RwSignal::new(false);
    let uploading = RwSignal::new(false);
    let pending_crop_image = RwSignal::new(Option::<(web_sys::File, String)>::None);
    let search_query = RwSignal::new(String::new());
    let search_input_ref = NodeRef::<leptos::html::Input>::new();
    let file_input_ref = NodeRef::<leptos::html::Input>::new();
    let search_case = RwSignal::new(false);
    let search_word = RwSignal::new(false);
    let search_regex = RwSignal::new(false);
    let search_fuzzy = RwSignal::new(false);
    let search_hits = RwSignal::new(Vec::<SearchHitDto>::new());
    let search_error = RwSignal::new(Option::<String>::None);
    let search_performed = RwSignal::new(false);
    let searching = RwSignal::new(false);
    let search_seq = StoredValue::new_local(0u64);
    let reload_docs_seq = StoredValue::new_local(0u64);
    let selected_doc_idx = RwSignal::new(0usize);
    let dash_vim_prefix = RwSignal::new(VimPrefixState::default());
    let dash_prefix_timer = StoredValue::new_local(Option::<TimeoutHandle>::None);
    let state_input_ref = NodeRef::<leptos::html::Input>::new();
    let url_input = RwSignal::new(String::new());
    let url_trigger_seq = StoredValue::new_local(0u64);
    let share_trigger = use_context::<RwSignal<Option<(u64, share_state::PdfShareTarget)>>>();
    let demo_signal = use_context::<crate::DemoTourSignal>();
    let script_mode = use_context::<crate::ScriptModeSignal>()
        .map(|s| s.mode)
        .unwrap_or_else(|| RwSignal::new(akshar_transcode::ScriptMode::Nepali));
    let navigate = use_navigate();

    // Dashboard Vim shortcuts: `/` = focus search, `[N]j`/`[N]k`/`[N]gg`/`[N]G` = step rows, `Enter`/`o` = open selected doc
    let nav_for_keys = navigate.clone();
    let dash_key_handle = window_event_listener(ev::keydown, move |ev| {
        if a11y::is_any_dialog_open() || ev.ctrl_key() || ev.meta_key() || ev.alt_key() {
            return;
        }
        if let Some(target) = ev.target()
            && let Ok(el) = target.dyn_into::<web_sys::HtmlElement>()
        {
            let tag = el.tag_name().to_ascii_uppercase();
            if tag == "INPUT" || tag == "TEXTAREA" || tag == "SELECT" || el.is_content_editable() {
                if ev.key() == "Escape" {
                    let _ = el.blur();
                }
                return;
            }
        }
        if ev.key() == "Enter" && a11y::is_interactive_target(&ev) {
            return;
        }
        let key = ev.key();
        let mut st = dash_vim_prefix.get_untracked();
        let step = st.feed_key(&key);
        dash_vim_prefix.set(st);

        if let Some(t) = dash_prefix_timer.get_value() {
            t.clear();
            dash_prefix_timer.set_value(None);
        }
        if st.is_active() {
            let timeout_ms = if st.pending_g { 800 } else { 1500 };
            if let Ok(h) = set_timeout_with_handle(
                move || dash_vim_prefix.set(VimPrefixState::default()),
                std::time::Duration::from_millis(timeout_ms),
            ) {
                dash_prefix_timer.set_value(Some(h));
            }
        }

        let docs = documents.get_untracked();
        let count_opt = match step {
            VimPrefixStep::Consumed => {
                if !matches!(
                    key.as_str(),
                    "Shift" | "Control" | "Alt" | "Meta" | "CapsLock" | "OS" | "AltGraph"
                ) {
                    ev.prevent_default();
                }
                return;
            }
            VimPrefixStep::Cleared | VimPrefixStep::DeferToGlobalChord => return,
            VimPrefixStep::GotoTopOrLine { count } => {
                if !docs.is_empty() {
                    ev.prevent_default();
                    let target = count
                        .and_then(|c| goto_1based_index(docs.len(), c))
                        .unwrap_or(0);
                    selected_doc_idx.set(target);
                }
                return;
            }
            VimPrefixStep::Execute { count } => count,
        };
        let n = count_opt.unwrap_or(1);

        match key.as_str() {
            "/" => {
                ev.prevent_default();
                if let Some(inp) = search_input_ref.get() {
                    let _ = inp.focus();
                }
            }
            "j" | "ArrowDown" => {
                if let Some(next) = step_index(
                    Some(selected_doc_idx.get_untracked().min(docs.len().saturating_sub(1))),
                    docs.len(),
                    n as isize,
                ) {
                    ev.prevent_default();
                    selected_doc_idx.set(next);
                }
            }
            "k" | "ArrowUp" => {
                if let Some(next) = step_index(
                    Some(selected_doc_idx.get_untracked().min(docs.len().saturating_sub(1))),
                    docs.len(),
                    -(n as isize),
                ) {
                    ev.prevent_default();
                    selected_doc_idx.set(next);
                }
            }
            "G" => {
                if !docs.is_empty() {
                    ev.prevent_default();
                    let target = count_opt
                        .and_then(|c| goto_1based_index(docs.len(), c))
                        .unwrap_or(docs.len() - 1);
                    selected_doc_idx.set(target);
                }
            }
            "Enter" | "o" => {
                let idx = selected_doc_idx.get_untracked().min(docs.len().saturating_sub(1));
                if let Some(doc) = docs.get(idx) {
                    ev.prevent_default();
                    nav_for_keys(
                        &api::app_route(&format!("/doc/{}", doc.id)),
                        NavigateOptions {
                            resolve: false,
                            ..Default::default()
                        },
                    );
                }
            }
            _ => {}
        }
    });
    on_cleanup(move || {
        dash_key_handle.remove();
        if let Some(t) = dash_prefix_timer.get_value() {
            t.clear();
            dash_prefix_timer.set_value(None);
        }
    });

    let reload_docs = move |domain: String| {
        let req_id = reload_docs_seq.get_value().wrapping_add(1);
        reload_docs_seq.set_value(req_id);
        loading.set(true);
        spawn_local(async move {
            let filter = if domain == "all" {
                None
            } else {
                Some(domain.as_str())
            };
            let res = api::fetch_documents(filter).await;
            if reload_docs_seq.get_value() != req_id {
                return;
            }
            match res {
                Ok(list) => documents.set(list),
                Err(e) => toast.set(Some(format!("Failed to load documents: {e}"))),
            }
            loading.set(false);
        });
    };

    Effect::new(move |_| {
        let d = domain_filter.get();
        reload_docs(d);
    });

    let nav_for_state = navigate.clone();
    let handle_file_upload = move |file: web_sys::File| {
        let lower_name = file.name().to_ascii_lowercase();
        let nav = nav_for_state.clone();
        if lower_name.ends_with(".akshar.json") || lower_name.ends_with(".json") {
            uploading.set(true);
            spawn_local(async move {
                let text_res = JsFuture::from(file.text())
                    .await
                    .ok()
                    .and_then(|v| v.as_string());
                match text_res {
                    Some(raw_json) => match serde_json::from_str::<PortableDocumentState>(&raw_json)
                    {
                        Ok(state) => match api::import_portable_state(&state, None).await {
                            Ok(doc) => {
                                toast.set(Some(if doc.has_pdf {
                                    format!(
                                        "Overlaid edited state onto {} (PDF preserved)",
                                        doc.filename
                                    )
                                } else {
                                    format!(
                                        "Loaded edited state for {} (attach matching PDF to view scan)",
                                        doc.filename
                                    )
                                }));
                                reload_docs(domain_filter.get_untracked());
                                nav(
                                    &api::app_route(&format!("/doc/{}", doc.id)),
                                    NavigateOptions {
                                        resolve: false,
                                        ..Default::default()
                                    },
                                );
                            }
                            Err(e) => toast.set(Some(format!("State import failed: {e}"))),
                        },
                        Err(e) => toast.set(Some(format!("Invalid .akshar.json file: {e}"))),
                    },
                    None => toast.set(Some("Could not read JSON file contents.".to_string())),
                }
                uploading.set(false);
            });
            return;
        }

        let domain = upload_domain.get_untracked();
        let lower_mime = file.type_().to_ascii_lowercase();
        let is_image = lower_name.ends_with(".jpg")
            || lower_name.ends_with(".jpeg")
            || lower_name.ends_with(".png")
            || lower_mime == "image/jpeg"
            || lower_mime == "image/png";
        if is_image {
            pending_crop_image.set(Some((file, domain)));
            return;
        }

        uploading.set(true);
        spawn_local(async move {
            match api::upload_pdf(file, &domain).await {
                Ok(doc) => {
                    toast.set(Some(format!(
                        "Ingested {} ({} page(s), {} block(s))",
                        doc.filename, doc.page_count, doc.total_blocks
                    )));
                    reload_docs(domain_filter.get_untracked());
                }
                Err(e) => toast.set(Some(e)),
            }
            uploading.set(false);
        });
    };

    let on_open_url_submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let raw = url_input.get_untracked();
        match share_state::validate_public_pdf_url(&raw) {
            Ok(valid_url) => {
                let hash = share_state::build_share_hash(&valid_url, None, None);
                if let Some(win) = web_sys::window() {
                    let current_hash = win.location().hash().unwrap_or_default();
                    if current_hash == hash {
                        if let Some(trig) = share_trigger {
                            let seq = url_trigger_seq.get_value().wrapping_add(1);
                            url_trigger_seq.set_value(seq);
                            trig.set(Some((
                                seq,
                                share_state::PdfShareTarget {
                                    pdf_url: valid_url,
                                    page: None,
                                    block: None,
                                },
                            )));
                        }
                    } else {
                        let _ = win.location().set_hash(&hash);
                    }
                } else if let Some(trig) = share_trigger {
                    let seq = url_trigger_seq.get_value().wrapping_add(1);
                    url_trigger_seq.set_value(seq);
                    trig.set(Some((
                        seq,
                        share_state::PdfShareTarget {
                            pdf_url: valid_url,
                            page: None,
                            block: None,
                        },
                    )));
                }
            }
            Err(e) => toast.set(Some(e)),
        }
    };

    let handle_file_for_input = handle_file_upload.clone();
    let on_file_input = move |ev: web_sys::Event| {
        if let Some(target) = ev.target()
            && let Ok(input) = target.dyn_into::<web_sys::HtmlInputElement>()
            && let Some(files) = input.files()
            && let Some(file) = files.get(0)
        {
            handle_file_for_input(file);
            input.set_value("");
        }
    };

    let handle_file_for_state = handle_file_upload.clone();
    let on_state_file_input = move |ev: web_sys::Event| {
        if let Some(target) = ev.target()
            && let Ok(input) = target.dyn_into::<web_sys::HtmlInputElement>()
            && let Some(files) = input.files()
            && let Some(file) = files.get(0)
        {
            handle_file_for_state(file);
            input.set_value("");
        }
    };

    let on_drop = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        dragging.set(false);
        if uploading.get_untracked() {
            return;
        }
        if let Some(dt) = ev.data_transfer()
            && let Some(files) = dt.files()
            && let Some(file) = files.get(0)
        {
            handle_file_upload(file);
        }
    };

    let run_search = move || {
        let q = search_query.get_untracked().trim().to_string();
        if q.is_empty() {
            search_hits.set(Vec::new());
            search_error.set(None);
            search_performed.set(false);
            searching.set(false);
            return;
        }
        let opts = SearchOptions {
            fuzzy: search_fuzzy.get_untracked(),
            regex: search_regex.get_untracked(),
            case_sensitive: search_case.get_untracked(),
            whole_word: search_word.get_untracked(),
        };
        let next_seq = search_seq.get_value().wrapping_add(1);
        search_seq.set_value(next_seq);
        searching.set(true);
        search_error.set(None);
        search_performed.set(true);
        spawn_local(async move {
            match api::search_blocks(&q, opts).await {
                Ok(hits) => {
                    if search_seq.get_value() == next_seq {
                        search_hits.set(hits);
                        search_error.set(None);
                    }
                }
                Err(e) => {
                    if search_seq.get_value() == next_seq {
                        search_hits.set(Vec::new());
                        search_error.set(Some(e));
                    }
                }
            }
            if search_seq.get_value() == next_seq {
                searching.set(false);
            }
        });
    };

    let on_search_submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        run_search();
    };

    view! {
        <div class="container">
            <div class="card hero-banner" data-testid="app-hero" style="margin-bottom: 1rem;">
                <div class="row" style="justify-content: space-between; align-items: flex-start; gap: 1rem;">
                    <div style="flex: 1; min-width: 260px;">
                        <h1 style="margin: 0; font-size: 1.4rem;">
                            {move || if script_mode.get() == akshar_transcode::ScriptMode::Bangla {
                                "অক্ষর akshar — Nepali PDF Converter & Bangla (Bijoy) Scratchpad"
                            } else {
                                "अक्षर akshar — Nepali PDF & Image Converter"
                            }}
                        </h1>
                        <p style="margin: 0.35rem 0 0; color: var(--ink-muted); font-size: 0.9rem; line-height: 1.55;">
                            {move || if script_mode.get() == akshar_transcode::ScriptMode::Bangla {
                                "Pure-Rust Bijoy / SutonnyMJ → Unicode Bengali transcoding (preserving precomposed ড়/ঢ়/য়) with mixed English/Unicode detection and unmapped byte scanning in the Wasm Scratchpad, Python SDK, and TypeScript/Wasm SDK. PDF layout extraction, Romanized IME, grammar linting, and BS↔AD date resolution remain Nepali-first."
                            } else if api::IS_STATIC_WASM {
                                "Convert legacy non-Unicode Nepali TTF PDFs (Preeti, Kantipur, Fontasy Himali, Sagarmatha, Kanchan) and archival JPG/PNG scans into searchable, editable Unicode Devanagari — with auto-crop & stamp muting, layout-preserving PDF exports, Romanized Highlight-and-Edit, Vim shortcuts, and fuzzy search. Everything runs 100% locally in your browser via WebAssembly + IndexedDB; your files never leave your device."
                            } else {
                                "Pure-Rust Nepali PDF and image converter (Preeti, Kantipur, Fontasy Himali, Sagarmatha, Kanchan TTF PDFs & archival JPG/PNG scans → Unicode Devanagari) with auto-crop, layout-preserving PDF export, FTS5 + fuzzy search, inline editing & BS↔AD date resolution."
                            }}
                        </p>
                    </div>
                    <div class="row" style="gap: 0.45rem; flex-shrink: 0; flex-wrap: wrap;">
                        <button
                            type="button"
                            class="btn btn-primary"
                            data-testid="hero-demo-btn"
                            on:click=move |_| {
                                if let Some(d) = demo_signal {
                                    d.step.set(0);
                                    d.open.set(true);
                                }
                            }
                        >
                            "Demo Tour"
                        </button>
                        <A href=api::app_route("/scratchpad") attr:class="btn">"Wasm Scratchpad"</A>
                        <a
                            href="https://github.com/prasincs/akshar"
                            target="_blank"
                            rel="noopener noreferrer"
                            class="btn"
                            data-testid="hero-github-link"
                        >
                            "GitHub Repo ↗"
                        </a>
                    </div>
                </div>
                <div class="hero-perf-strip" data-testid="hero-perf-strip">
                    <span class="perf-chip"><span aria-hidden="true">"⚡ "</span><strong>"57 MB/s"</strong>" Preeti → Unicode (11.7× SIMD)"</span>
                    <span class="perf-chip"><span aria-hidden="true">"🇧🇩 "</span><strong>"~49 MB/s"</strong>" Bijoy → Unicode (3.36× mixed)"</span>
                    <span class="perf-chip"><span aria-hidden="true">"🚀 "</span><strong>"Wasm SIMD128"</strong>" 4.72 MiB gzip"</span>
                    <span class="perf-chip"><span aria-hidden="true">"🔍 "</span><strong>"~5 ms"</strong>" Fuzzy search (8k blocks)"</span>
                    <span class="perf-chip"><span aria-hidden="true">"📄 "</span><strong>"0.57 ms/p"</strong>" Hayro render · 7.5× PDF export"</span>
                    <span class="perf-chip"><span aria-hidden="true">"🔒 "</span><strong>"100% Local"</strong>" Zero uploads · IndexedDB"</span>
                </div>
                <Show when=move || script_mode.get() == akshar_transcode::ScriptMode::Bangla>
                    <div
                        class="row script-mode-banner"
                        data-testid="dashboard-bangla-banner"
                    >
                        <span>
                            <strong>"Bangla (Bijoy / SutonnyMJ) Mode:"</strong>
                            " live conversion & unmapped byte debugging are ready in the Scratchpad (PDF library parsing, Romanized IME, grammar linting, and BS↔AD dates remain Nepali-only)."
                        </span>
                        <A href=api::app_route("/scratchpad") attr:class="btn btn-sm btn-primary">"Open Bijoy Scratchpad →"</A>
                    </div>
                </Show>
            </div>

            // Browser-local Saved Forms (only shown when user opts in via /fill "Save state to Library")
            <Show when=move || !saved_form_records.with(|r| r.is_empty())>
                <div class="card" data-testid="saved-forms-section" style="margin-bottom: 1rem;">
                    <div class="row" style="justify-content: space-between; align-items: center;">
                        <h2 style="margin: 0; font-size: 1.05rem;">"Saved Forms"</h2>
                        <span style="font-size: 0.8rem; color: var(--ink-muted);">"Stored locally in this browser"</span>
                    </div>
                    <div class="saved-forms-grid">
                        <For
                            each=move || saved_form_records.get()
                            key=|rec| format!("{}:{}:{}:{}", rec.meta.id, rec.meta.filled_count, rec.meta.total_count, rec.meta.filename)
                            children=move |rec| {
                                let meta = rec.meta;
                                let pct = meta.percent_filled();
                                let resume_id = meta.id.clone();
                                let delete_id = meta.id.clone();
                                let resume_href = api::app_route(&format!("/fill?saved={resume_id}"));
                                view! {
                                    <div class="saved-form-card" data-testid="saved-form-card">
                                        <div style="font-weight: 600; word-break: break-word;">{meta.filename.clone()}</div>
                                        <div class="saved-form-progress" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow=pct.to_string()>
                                            <div class="saved-form-progress-fill" style=format!("width: {pct}%;")></div>
                                        </div>
                                        <div class="saved-form-meta">
                                            <span>{format!("{pct}% filled")}</span>
                                            <span>{format!("{}/{} fields · {}p", meta.filled_count, meta.total_count, meta.page_count)}</span>
                                        </div>
                                        <div class="saved-form-actions">
                                            <A href=resume_href attr:class="btn btn-sm btn-primary" attr:data-testid="saved-form-resume">"Resume"</A>
                                            <button
                                                type="button"
                                                class="btn btn-sm"
                                                data-testid="saved-form-remove"
                                                on:click=move |_| {
                                                    let id = delete_id.clone();
                                                    spawn_local(async move {
                                                        // Delete IndexedDB PDF bytes first so sensitive files are never orphaned.
                                                        if let Err(err) = saved_forms::delete_pdf_bytes(&id).await {
                                                            let _ = toast.try_set(Some(format!(
                                                                "Could not remove stored PDF: {err}"
                                                            )));
                                                            return;
                                                        }
                                                        match saved_forms::delete_form_record(&id) {
                                                            Ok(()) => {
                                                                let _ = saved_form_records.try_set(saved_forms::list_saved_forms());
                                                            }
                                                            Err(err) => {
                                                                let _ = toast.try_set(Some(format!(
                                                                    "Could not remove saved form: {err}"
                                                                )));
                                                            }
                                                        }
                                                    });
                                                }
                                            >
                                                "Remove"
                                            </button>
                                        </div>
                                    </div>
                                }
                            }
                        />
                    </div>
                </div>
            </Show>

            // Instant Library Find Bar (Exact / Regex / Opt-in Fuzzy Nepali & Romanized)
            <div class="card" style="margin-bottom: 1rem;">
                <form on:submit=on_search_submit class="row" style="gap: 0.45rem;">
                    <input
                        node_ref=search_input_ref
                        type="text"
                        class="input"
                        data-testid="fts-search-input"
                        aria-label="Find text across all library documents"
                        style="flex: 1; min-width: 220px;"
                        placeholder=move || {
                            if search_regex.get() {
                                "Search library with Rust regex (e.g. दफा\\s+[०-९0-9]+, 591|५९१) — press / to focus..."
                            } else if search_fuzzy.get() {
                                "Fuzzy Nepali / Romanized search (samjhauta, bikri, karyalaya) — press / to focus..."
                            } else {
                                "Find across library (exact text, 591 / ५९१) — press / to focus..."
                            }
                        }
                        prop:value=move || search_query.get()
                        on:input=move |ev| search_query.set(api::event_target_value(&ev))
                    />
                    <div class="find-flags" role="group" aria-label="Library search options">
                        <button
                            type="button"
                            class=move || if search_case.get() { "find-flag-btn active" } else { "find-flag-btn" }
                            data-testid="fts-search-case"
                            aria-label="Match Case"
                            title="Match Case"
                            aria-pressed=move || if search_case.get() { "true" } else { "false" }
                            on:click=move |_| {
                                search_case.update(|v| *v = !*v);
                                if !search_query.get_untracked().trim().is_empty() {
                                    run_search();
                                }
                            }
                        >
                            "Aa"
                        </button>
                        <button
                            type="button"
                            class=move || if search_word.get() { "find-flag-btn active" } else { "find-flag-btn" }
                            data-testid="fts-search-word"
                            aria-label="Whole Word"
                            title="Whole Word"
                            aria-pressed=move || if search_word.get() { "true" } else { "false" }
                            on:click=move |_| {
                                search_word.update(|v| *v = !*v);
                                if !search_query.get_untracked().trim().is_empty() {
                                    run_search();
                                }
                            }
                        >
                            "\\b"
                        </button>
                        <button
                            type="button"
                            class=move || if search_regex.get() { "find-flag-btn active" } else { "find-flag-btn" }
                            data-testid="fts-search-regex"
                            aria-label="Use Regular Expression"
                            title="Use Regular Expression"
                            aria-pressed=move || if search_regex.get() { "true" } else { "false" }
                            on:click=move |_| {
                                let next = !search_regex.get_untracked();
                                search_regex.set(next);
                                if next {
                                    search_fuzzy.set(false);
                                }
                                if !search_query.get_untracked().trim().is_empty() {
                                    run_search();
                                }
                            }
                        >
                            ".*"
                        </button>
                        <button
                            type="button"
                            class=move || if search_fuzzy.get() { "find-flag-btn find-flag-fuzzy fuzzy-active" } else { "find-flag-btn find-flag-fuzzy" }
                            data-testid="fts-search-fuzzy"
                            aria-label="Fuzzy Nepali and Romanized Search"
                            title="Fuzzy Nepali & Romanized Search"
                            aria-pressed=move || if search_fuzzy.get() { "true" } else { "false" }
                            on:click=move |_| {
                                let next = !search_fuzzy.get_untracked();
                                search_fuzzy.set(next);
                                if next {
                                    search_regex.set(false);
                                }
                                if !search_query.get_untracked().trim().is_empty() {
                                    run_search();
                                }
                            }
                        >
                            "≈ Fuzzy"
                        </button>
                    </div>
                    <button type="submit" class="btn btn-primary" data-testid="fts-search-btn" disabled=move || searching.get()>
                        {move || if searching.get() { "Searching..." } else { "Search" }}
                    </button>
                    <Show when=move || search_performed.get() || !search_hits.get().is_empty() || search_error.get().is_some()>
                        <button
                            type="button"
                            class="btn"
                            on:click=move |_| {
                                search_query.set(String::new());
                                search_hits.set(Vec::new());
                                search_error.set(None);
                                search_performed.set(false);
                            }
                        >
                            "Clear"
                        </button>
                    </Show>
                </form>

                <Show when=move || {
                    let q = search_query.get();
                    search_fuzzy.get()
                        && !q.trim().is_empty()
                        && q.chars().any(|c| c.is_ascii_alphabetic())
                }>
                    <div style="margin-top: 0.4rem; font-size: 0.78rem; color: var(--ink-muted);">
                        "Fuzzy Nepali / Romanized · Preview: "
                        <span class="dev-text" style="font-size: 0.88rem; color: var(--emerald); font-weight: 600;">
                            {move || romanized_to_devanagari(&search_query.get())}
                        </span>
                    </div>
                </Show>

                <Show when=move || search_error.get().is_some()>
                    <div role="alert" class="search-error-banner" data-testid="fts-search-error" style="margin-top: 0.55rem;">
                        <strong>"Search error: "</strong>
                        <span>{move || search_error.get().unwrap_or_default()}</span>
                    </div>
                </Show>

                <Show when=move || search_performed.get() && !searching.get() && search_error.get().is_none() && search_hits.get().is_empty()>
                    <div role="status" aria-live="polite" data-testid="fts-empty" class="row" style="margin-top: 0.75rem; font-size: 0.86rem; color: var(--ink-muted); gap: 0.6rem;">
                        <span>"No matches found for that query."</span>
                        <Show when=move || {
                            let q = search_query.get();
                            !search_fuzzy.get()
                                && !search_regex.get()
                                && !q.trim().is_empty()
                                && q.chars().any(|c| c.is_ascii_alphabetic())
                        }>
                            <button
                                type="button"
                                class="try-fuzzy-btn"
                                data-testid="fts-try-fuzzy-btn"
                                on:click=move |_| {
                                    search_fuzzy.set(true);
                                    run_search();
                                }
                            >
                                "No exact matches — Try ≈ Fuzzy Nepali/Romanized"
                            </button>
                        </Show>
                    </div>
                </Show>

                <Show when=move || !search_hits.get().is_empty()>
                    <div data-testid="fts-results" style="margin-top: 0.85rem; border-top: 1px solid var(--border); padding-top: 0.75rem;">
                        <div role="status" aria-live="polite" style="font-size: 0.82rem; font-weight: 700; color: var(--ink-muted); margin-bottom: 0.5rem;">
                            {move || format!("{} match(es)", search_hits.get().len())}
                        </div>
                        <For
                            each=move || search_hits.get()
                            key=|h| h.block_id.clone()
                            children=move |hit| {
                                let href = api::app_route(&format!(
                                    "/doc/{}?page={}&block={}",
                                    hit.document_id, hit.page_number, hit.block_id
                                ));
                                view! {
                                    <div data-testid="fts-hit" style="padding: 0.5rem 0; border-bottom: 1px solid var(--border);">
                                        <div class="row" style="margin-bottom: 0.2rem;">
                                            <A href=href attr:data-testid="fts-hit-link" attr:style="font-weight: 700; color: var(--accent);">
                                                {hit.filename.clone()}
                                            </A>
                                            <span class="badge">{format!("Page {}", hit.page_number)}</span>
                                            <span class="badge badge-blue">{hit.domain_tag.as_str()}</span>
                                        </div>
                                        <div class="dev-text" lang="ne">{hit.snippet_nepali.clone()}</div>
                                        {hit.snippet_english.clone().map(|en| view! {
                                            <div style="font-size: 0.86rem; color: var(--ink-muted);">{en}</div>
                                        })}
                                    </div>
                                }
                            }
                        />
                    </div>
                </Show>
            </div>

            // Upload dropzone + Open PDF from URL + Import State JSON (Private mode) or Public Corpus lock notice
            {
                let on_file_input = on_file_input.clone();
                let on_state_file_input = on_state_file_input.clone();
                let on_drop = on_drop.clone();
                move || {
                let is_public = app_config.get().public_corpus;
                if is_public {
                    view! {
                        <div class="card" role="status" style="margin-bottom: 1rem; background: var(--amber-soft); border-color: #d97706;">
                            <div class="row" style="justify-content: space-between;">
                                <div>
                                    <strong>"Public Corpus Mode Active"</strong>
                                    <div style="font-size: 0.86rem; color: var(--ink-muted);">
                                        "Arbitrary public file uploads are disabled to protect citizen privacy. Open any public-domain document to browse or submit inline typo fixes."
                                    </div>
                                </div>
                            </div>
                        </div>
                    }.into_any()
                } else {
                    let on_file_input = on_file_input.clone();
                    let on_state_file_input = on_state_file_input.clone();
                    let on_drop = on_drop.clone();
                    view! {
                        <div class="intake-grid" data-testid="landing-intake-grid">
                            // Option 1: Drop or choose a local PDF / .akshar.json file
                            <div
                                class=move || if dragging.get() { "dropzone intake-dropzone dragging" } else { "dropzone intake-dropzone" }
                                role="button"
                                tabindex="0"
                                aria-label="Upload a Nepali PDF, JPG/PNG image scan, or .akshar.json state file"
                                data-testid="landing-file-dropzone"
                                on:dragover=move |ev: web_sys::DragEvent| {
                                    ev.prevent_default();
                                    dragging.set(true);
                                }
                                on:dragleave=move |_| dragging.set(false)
                                on:drop=on_drop
                                on:click=move |ev: web_sys::MouseEvent| {
                                    if uploading.get_untracked() {
                                        return;
                                    }
                                    if let Some(target) = ev.target()
                                        && let Ok(el) = target.dyn_into::<web_sys::Element>()
                                    {
                                        let tag = el.tag_name().to_ascii_uppercase();
                                        if matches!(tag.as_str(), "SELECT" | "OPTION" | "BUTTON" | "INPUT" | "LABEL") {
                                            return;
                                        }
                                    }
                                    if let Some(inp) = file_input_ref.get() {
                                        inp.click();
                                    }
                                }
                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                    if uploading.get_untracked() {
                                        return;
                                    }
                                    if let Some(target) = ev.target()
                                        && let Ok(el) = target.dyn_into::<web_sys::Element>()
                                        && el.get_attribute("data-testid").as_deref() != Some("landing-file-dropzone")
                                    {
                                        return;
                                    }
                                    if ev.key() == "Enter" || ev.key() == " " {
                                        ev.prevent_default();
                                        if let Some(inp) = file_input_ref.get() {
                                            inp.click();
                                        }
                                    }
                                }
                            >
                                <div role="status" aria-live="polite" style="font-weight: 700; font-size: 0.98rem; margin-bottom: 0.25rem;">
                                    {move || if uploading.get() {
                                        "Parsing PDF or image scan, fingerprinting fonts & transcoding Devanagari..."
                                    } else {
                                        "📄 Drop a PDF, JPG/PNG Scan, or .akshar.json"
                                    }}
                                </div>
                                <div style="font-size: 0.8rem; color: var(--ink-muted); margin-bottom: 0.7rem;">
                                    {if api::IS_STATIC_WASM {
                                        "Processed 100% locally in WebAssembly — your file never leaves your browser."
                                    } else {
                                        "Upload a Nepali legacy-TTF PDF, archival JPG/PNG scan, or restore an exported .akshar.json edit snapshot."
                                    }}
                                </div>
                                <div class="row" style="justify-content: center; gap: 0.45rem;">
                                    <select
                                        class="select"
                                        aria-label="Document domain for uploaded PDF or image"
                                        style="width: auto; font-size: 0.84rem; padding: 0.42rem 0.6rem;"
                                        prop:value=move || upload_domain.get()
                                        on:change=move |ev| upload_domain.set(api::event_target_value(&ev))
                                    >
                                        <option value="private">"Domain: Private"</option>
                                        <option value="rajpatra">"Domain: Nepal Rajpatra"</option>
                                        <option value="supreme_court_nkp">"Domain: Supreme Court (NKP)"</option>
                                        <option value="civil_code">"Domain: Civil Code (Samhita)"</option>
                                        <option value="nrb_directive">"Domain: NRB Directive"</option>
                                        <option value="malpot_template">"Domain: Malpot Template"</option>
                                    </select>
                                    <button
                                        type="button"
                                        class="btn btn-primary"
                                        data-testid="choose-pdf-btn"
                                        disabled=move || uploading.get()
                                        on:click=move |ev: web_sys::MouseEvent| {
                                            ev.stop_propagation();
                                            if let Some(inp) = file_input_ref.get() {
                                                inp.click();
                                            }
                                        }
                                    >
                                        "Choose PDF / Image"
                                    </button>
                                    <input
                                        node_ref=file_input_ref
                                        type="file"
                                        accept=".pdf,.jpg,.jpeg,.png,application/pdf,image/jpeg,image/png"
                                        aria-label="Choose PDF or image scan file"
                                        tabindex="-1"
                                        class="sr-only"
                                        disabled=move || uploading.get()
                                        on:change=on_file_input
                                    />
                                    <button
                                        type="button"
                                        class="btn"
                                        data-testid="import-state-btn"
                                        title="Import or overlay an exported .akshar.json state file"
                                        disabled=move || uploading.get()
                                        on:click=move |ev: web_sys::MouseEvent| {
                                            ev.stop_propagation();
                                            if let Some(inp) = state_input_ref.get() {
                                                inp.click();
                                            }
                                        }
                                    >
                                        "Import .akshar.json"
                                    </button>
                                    <input
                                        node_ref=state_input_ref
                                        type="file"
                                        accept=".json,.akshar.json,application/json"
                                        aria-label="Import .akshar.json state file"
                                        tabindex="-1"
                                        class="sr-only"
                                        disabled=move || uploading.get()
                                        on:change=on_state_file_input
                                    />
                                </div>
                            </div>

                            <div class="intake-or-divider" aria-hidden="true">
                                <span>"OR"</span>
                            </div>

                            // Option 2: Paste a public PDF URL (triggers CyberChef-style #pdf=... flow)
                            <div class="card intake-url-card" data-testid="landing-url-card">
                                <div style="font-weight: 700; font-size: 0.98rem; margin-bottom: 0.25rem;">
                                    "🔗 Open PDF from Public URL"
                                </div>
                                <div style="font-size: 0.8rem; color: var(--ink-muted); margin-bottom: 0.65rem; line-height: 1.45;">
                                    "Paste any public "
                                    <code>"https://...pdf"</code>
                                    " link — updates the address bar to "
                                    <code>"#pdf=..."</code>
                                    " so it is immediately shareable."
                                </div>

                                <form on:submit=on_open_url_submit>
                                    <div class="row" style="gap: 0.45rem; flex-wrap: nowrap;">
                                        <input
                                            type="url"
                                            class="input mono"
                                            style="flex: 1; min-width: 0; font-size: 0.82rem; padding: 0.45rem 0.65rem;"
                                            data-testid="import-url-input"
                                            aria-label="Public PDF URL"
                                            placeholder="https://www.moljpa.gov.np/public/uploads/...pdf"
                                            prop:value=move || url_input.get()
                                            on:input=move |ev| url_input.set(api::event_target_value(&ev))
                                        />
                                        <button
                                            type="submit"
                                            class="btn btn-primary"
                                            style="white-space: nowrap;"
                                            data-testid="import-url-btn"
                                            disabled=move || uploading.get() || url_input.get().trim().is_empty()
                                        >
                                            "Open URL →"
                                        </button>
                                    </div>

                                    {move || {
                                        let raw = url_input.get();
                                        if raw.trim().is_empty() {
                                            ().into_any()
                                        } else if let Ok(valid_url) = share_state::validate_public_pdf_url(&raw) {
                                            let full_share = share_state::build_share_url(
                                                &api::current_app_base_url(),
                                                &valid_url,
                                                None,
                                                None,
                                            );
                                            let copy_target = full_share.clone();
                                            view! {
                                                <div class="row" style="margin-top: 0.5rem; justify-content: space-between; gap: 0.4rem;">
                                                    <span
                                                        class="mono"
                                                        data-testid="landing-share-hash-preview"
                                                        style="font-size: 0.72rem; color: var(--emerald); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1;"
                                                        title=full_share.clone()
                                                    >
                                                        {share_state::build_share_hash(&valid_url, None, None)}
                                                    </span>
                                                    <button
                                                        type="button"
                                                        class="btn btn-sm"
                                                        data-testid="landing-copy-share-url-btn"
                                                        on:click=move |_| {
                                                            api::copy_to_clipboard(&copy_target);
                                                            toast.set(Some("Copied shareable #pdf= link to clipboard!".to_string()));
                                                        }
                                                    >
                                                        "Copy Share Link"
                                                    </button>
                                                </div>
                                            }.into_any()
                                        } else {
                                            view! {
                                                <div style="margin-top: 0.45rem; font-size: 0.74rem; color: var(--accent);">
                                                    "Enter a valid http:// or https:// PDF URL."
                                                </div>
                                            }.into_any()
                                        }
                                    }}
                                </form>
                            </div>
                        </div>
                    }.into_any()
                }
            }}

            // Filterable Document Table with inline editing
            <div class="card">
                <div class="row" style="justify-content: space-between; margin-bottom: 0.85rem;">
                    <div class="row">
                        <h2 style="margin: 0; font-size: 1rem; font-weight: 700;">"Documents"</h2>
                        <span class="badge">{move || documents.get().len()}</span>
                    </div>
                    <div class="row">
                        <label for="dashboard-domain-filter" style="font-size: 0.84rem; color: var(--ink-muted);">"Filter domain:"</label>
                        <select
                            id="dashboard-domain-filter"
                            class="select"
                            style="width: auto;"
                            prop:value=move || domain_filter.get()
                            on:change=move |ev| domain_filter.set(api::event_target_value(&ev))
                        >
                            <option value="all">"All Domains"</option>
                            <option value="rajpatra">"Nepal Rajpatra"</option>
                            <option value="supreme_court_nkp">"Supreme Court (NKP)"</option>
                            <option value="civil_code">"Civil Code"</option>
                            <option value="nrb_directive">"NRB Directive"</option>
                            <option value="malpot_template">"Malpot Template"</option>
                            <option value="private">"Private"</option>
                        </select>
                    </div>
                </div>

                <Show
                    when=move || !loading.get()
                    fallback=|| view! { <p style="color: var(--ink-muted);">"Loading library..."</p> }
                >
                    <Show
                        when=move || !documents.get().is_empty()
                        fallback=|| view! {
                            <p style="color: var(--ink-muted); padding: 1rem 0;">
                                {if api::IS_STATIC_WASM {
                                    "No documents in local browser storage yet. Drop or choose a Nepali PDF or archival JPG/PNG scan above — everything stays 100% on your device."
                                } else {
                                    "No documents yet. Upload a Nepali PDF or archival JPG/PNG scan above (or run `akshar fetch-corpus`) to get started."
                                }}
                            </p>
                        }
                    >
                        <div class="table-wrap">
                            <table class="doc-table">
                                <thead>
                                    <tr>
                                        <th>"Document / Tags & Notes"</th>
                                        <th>"Domain"</th>
                                        <th>"Fonts"</th>
                                        <th>"BS → AD Dates"</th>
                                        <th>"Review Progress"</th>
                                        <th>"Status"</th>
                                        <th><span class="sr-only">"Actions"</span></th>
                                    </tr>
                                </thead>
                                <tbody>
                                    <For
                                        each=move || documents.get()
                                        key=|d| d.id.clone()
                                        children=move |doc| {
                                            view! {
                                                <DocumentRow
                                                    doc=doc
                                                    documents=documents
                                                    selected_doc_idx=selected_doc_idx
                                                    app_config=app_config
                                                    toast=toast
                                                />
                                            }
                                        }
                                    />
                                </tbody>
                            </table>
                        </div>
                    </Show>
                </Show>
            </div>

            // Features & Capabilities Overview (Feature-Freeze Reference)
            <section class="card features-overview-card" data-testid="features-overview-card" aria-labelledby="features-overview-heading">
                <div class="row" style="justify-content: space-between; align-items: baseline; margin-bottom: 0.75rem; flex-wrap: wrap; gap: 0.5rem;">
                    <div>
                        <h2 id="features-overview-heading" style="margin: 0; font-size: 1.15rem;">
                            "Features & Capabilities"
                        </h2>
                        <p style="margin: 0.15rem 0 0; font-size: 0.84rem; color: var(--ink-muted);">
                            "100% pure-Rust library, CLI, server, and zero-backend browser Wasm toolkit."
                        </p>
                    </div>
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="features-launch-tour-btn"
                        on:click=move |_| {
                            if let Some(d) = demo_signal {
                                d.step.set(0);
                                d.open.set(true);
                            }
                        }
                    >
                        "Launch Interactive Tour →"
                    </button>
                </div>

                <div class="features-grid">
                    <div class="feature-card">
                        <div class="feature-card-head">
                            <strong>"Legacy TTF Transcoding"</strong>
                            <span class="badge badge-ok">"akshar-transcode"</span>
                        </div>
                        <p>"Preeti, Kantipur, Fontasy Himali TT, Sagarmatha, Kanchan & PCS NEPALI → Unicode Devanagari, PUA U+F0xx normalization, reverse Preeti export, and inline English preservation."</p>
                        <button
                            type="button"
                            class="feature-try-link"
                            data-testid="feature-try-legacy"
                            on:click=move |_| {
                                if let Some(d) = demo_signal {
                                    d.step.set(1);
                                    d.open.set(true);
                                }
                            }
                        >
                            "Try live demo →"
                        </button>
                    </div>

                    <div class="feature-card">
                        <div class="feature-card-head">
                            <strong>"Romanized IME & BS → AD Dates"</strong>
                            <span class="badge badge-ok">"nepdate"</span>
                        </div>
                        <p>"Phonetic Romanized Nepali typing ("<code>"kaaryaalaya"</code>" → "<code>"कार्यालय"</code>") and automatic Bikram Sambat to ISO Gregorian date extraction across Devanagari and ASCII numerals."</p>
                        <button
                            type="button"
                            class="feature-try-link"
                            data-testid="feature-try-romanized"
                            on:click=move |_| {
                                if let Some(d) = demo_signal {
                                    d.step.set(2);
                                    d.open.set(true);
                                }
                            }
                        >
                            "Try live demo →"
                        </button>
                    </div>

                    <div class="feature-card">
                        <div class="feature-card-head">
                            <strong>"PDF & Archival Image Engine"</strong>
                            <span class="badge">"akshar-pdf"</span>
                        </div>
                        <p>"Poisoned Kalimati CMap repair, ZWNJ & UTF-8/16 BOMs, 2 Tr / 6 Tr faux-bold & hybrid 3 Tr OCR layers, column-major reading order, hayro rendering, krilla + rustybuzz export, and archival scan crop/CV."</p>
                        <button
                            type="button"
                            class="feature-try-link"
                            on:click=move |_| {
                                if let Some(d) = demo_signal {
                                    d.step.set(3);
                                    d.open.set(true);
                                }
                            }
                        >
                            "Explore pipeline →"
                        </button>
                    </div>

                    <div class="feature-card">
                        <div class="feature-card-head">
                            <strong>"Grammar Check & Visual Verify"</strong>
                            <span class="badge badge-warn">"2-tier QA"</span>
                        </div>
                        <p>"Confidence Linter, legal-safe orthotactic grammar check (Editorial / Strict), optional "<code>"--features varnavinyas"</code>" (118× faster fork), and Patience-LIS + Hirschberg "<code>"verify-visual"</code>" with 9-bucket error taxonomy."</p>
                        <button
                            type="button"
                            class="feature-try-link"
                            data-testid="feature-try-grammar"
                            on:click=move |_| {
                                if let Some(d) = demo_signal {
                                    d.step.set(4);
                                    d.open.set(true);
                                }
                            }
                        >
                            "Try live checker →"
                        </button>
                    </div>

                    <div class="feature-card">
                        <div class="feature-card-head">
                            <strong>"Search, Vim & Accessibility"</strong>
                            <span class="badge">"WCAG 2.1 AA"</span>
                        </div>
                        <p>"Exact, regex, whole-word, and fuzzy orthographic search, pure-Rust CharBM25 retrieval, count-prefixed Vim motions ("<code>"5j"</code>", "<code>"12G"</code>", "<code>"gg"</code>", "<code>"/"</code>", "<code>"3n"</code>"), mobile/foldable focus mode, and focus-trapped modals."</p>
                        <button
                            type="button"
                            class="feature-try-link"
                            on:click=move |_| {
                                if let Some(d) = demo_signal {
                                    d.step.set(5);
                                    d.open.set(true);
                                }
                            }
                        >
                            "See shortcuts & UX →"
                        </button>
                    </div>

                    <div class="feature-card">
                        <div class="feature-card-head">
                            <strong>"CLI, Optional AI & WebMCP"</strong>
                            <span class="badge">"6 subcommands"</span>
                        </div>
                        <p><code>"serve"</code>", "<code>"convert"</code>", "<code>"check-grammar"</code>", "<code>"verify-visual"</code>", "<code>"fetch-corpus"</code>", and "<code>"export-feedback"</code>", plus SQLite-WAL leased job queue, BYOK OpenAI/Anthropic or local "<code>"llama.cpp"</code>", and "<code>"navigator.modelContext"</code>" bridge."</p>
                        <button
                            type="button"
                            class="feature-try-link"
                            on:click=move |_| {
                                if let Some(d) = demo_signal {
                                    d.step.set(6);
                                    d.open.set(true);
                                }
                            }
                        >
                            "CLI & AI summary →"
                        </button>
                    </div>
                </div>

                <div class="features-flag-strip">
                    <span class="features-flag-label">"Cargo features:"</span>
                    <code>"static-wasm"</code>
                    <code>"image-preprocess"</code>
                    <code>"varnavinyas"</code>
                    <code>"ts-export"</code>
                    <span class="features-flag-label" style="margin-left: auto;">"License: MIT OR Apache-2.0"</span>
                </div>
            </section>

            <Show when=move || pending_crop_image.get().is_some()>
                {
                    let nav_for_crop = navigate.clone();
                    move || {
                        let nav_inner = nav_for_crop.clone();
                        pending_crop_image.get().map(|(img_file, domain)| {
                            view! {
                                <ImageCropModal
                                    file=img_file
                                    domain_tag=domain
                                    toast=toast
                                    on_cancel=Callback::new(move |_| pending_crop_image.set(None))
                                    on_imported=Callback::new(move |doc: DocumentSummary| {
                                        pending_crop_image.set(None);
                                        toast.set(Some(format!(
                                            "Imported cropped scan {} ({} page)",
                                            doc.filename, doc.page_count
                                        )));
                                        reload_docs(domain_filter.get_untracked());
                                        nav_inner(
                                            &api::app_route(&format!("/doc/{}", doc.id)),
                                            NavigateOptions {
                                                resolve: false,
                                                ..Default::default()
                                            },
                                        );
                                    })
                                />
                            }
                        })
                    }
                }
            </Show>
        </div>
    }
}

#[component]
fn DocumentRow(
    doc: DocumentSummary,
    documents: RwSignal<Vec<DocumentSummary>>,
    selected_doc_idx: RwSignal<usize>,
    app_config: RwSignal<AppConfigDto>,
    toast: RwSignal<Option<String>>,
) -> impl IntoView {
    let doc_id_sv = StoredValue::new(doc.id.clone());
    let href = api::app_route(&format!("/doc/{}", doc.id));

    let name_val = RwSignal::new(doc.filename.clone());
    let editing_name = RwSignal::new(false);
    let domain_val = RwSignal::new(doc.domain_tag.as_str().to_string());
    let status_val = RwSignal::new(doc.status.clone());
    let notes_val = RwSignal::new(doc.notes.clone());
    let last_saved_note = RwSignal::new(doc.notes.clone());
    let editing_notes = RwSignal::new(false);
    let tags_val = RwSignal::new(doc.tags.clone());
    let new_tag = RwSignal::new(String::new());
    let show_tag_input = RwSignal::new(false);

    let can_edit = move || !app_config.get().public_corpus || api::get_admin_token().is_some();

    let replace_doc_in_list = move |updated: DocumentSummary| {
        documents.update(|list| {
            if let Some(slot) = list.iter_mut().find(|d| d.id == updated.id) {
                *slot = updated;
            }
        });
    };

    let patch_meta = move |req: UpdateDocumentMetaRequest, ok_msg: &'static str| {
        let id = doc_id_sv.get_value();
        spawn_local(async move {
            match api::update_document_meta(&id, &req).await {
                Ok(updated) => {
                    replace_doc_in_list(updated);
                    toast.set(Some(ok_msg.to_string()));
                }
                Err(e) => toast.set(Some(format!("Update failed: {e}"))),
            }
        });
    };

    let commit_name = move || {
        editing_name.set(false);
        let trimmed = name_val.get_untracked().trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        name_val.set(trimmed.clone());
        patch_meta(
            UpdateDocumentMetaRequest {
                filename: Some(trimmed),
                status: None,
                domain_tag: None,
                tags: None,
                notes: None,
                source_url: None,
            },
            "Document renamed",
        );
    };

    let commit_notes = move || {
        editing_notes.set(false);
        let note = notes_val.get_untracked();
        if note == last_saved_note.get_untracked() {
            return;
        }
        last_saved_note.set(note.clone());
        patch_meta(
            UpdateDocumentMetaRequest {
                filename: None,
                status: None,
                domain_tag: None,
                tags: None,
                notes: Some(note),
                source_url: None,
            },
            "Notes saved",
        );
    };

    let add_tag = move || {
        let t = new_tag.get_untracked().trim().to_string();
        new_tag.set(String::new());
        show_tag_input.set(false);
        if t.is_empty() {
            return;
        }
        let mut next = tags_val.get_untracked();
        if !next.contains(&t) {
            next.push(t);
            tags_val.set(next.clone());
            patch_meta(
                UpdateDocumentMetaRequest {
                    filename: None,
                    status: None,
                    domain_tag: None,
                    tags: Some(next),
                    notes: None,
                    source_url: None,
                },
                "Tag added",
            );
        }
    };

    let remove_tag = move |target: String| {
        let mut next = tags_val.get_untracked();
        next.retain(|x| x != &target);
        tags_val.set(next.clone());
        patch_meta(
            UpdateDocumentMetaRequest {
                filename: None,
                status: None,
                domain_tag: None,
                tags: Some(next),
                notes: None,
                source_url: None,
            },
            "Tag removed",
        );
    };

    let pct = (doc.verified_blocks * 100)
        .checked_div(doc.total_blocks)
        .unwrap_or(0);
    let sha_short: String = doc.sha256.chars().take(10).collect();

    let is_selected = move || {
        let id = doc_id_sv.get_value();
        let idx = selected_doc_idx.get();
        documents.with(|list| list.get(idx).is_some_and(|d| d.id == id))
    };

    view! {
        <tr style=move || if is_selected() { "background: rgba(185, 28, 28, 0.05);" } else { "" }>
            <td style="min-width: 260px;">
                <Show
                    when=move || editing_name.get()
                    fallback={
                        let href_link = href.clone();
                        move || view! {
                            <div class="row" style="gap: 0.35rem;">
                                <A href=href_link.clone() attr:style="font-weight: 700; color: var(--ink);">
                                    {move || name_val.get()}
                                </A>
                                <Show when=can_edit>
                                    <button
                                        type="button"
                                        class="inline-edit-trigger"
                                        aria-label=move || format!("Rename document {}", name_val.get())
                                        title="Rename document inline"
                                        on:click=move |_| editing_name.set(true)
                                    >
                                        <span class="inline-edit-icon" aria-hidden="true">"✎"</span>
                                    </button>
                                </Show>
                            </div>
                        }
                    }
                >
                    <div class="row" style="gap: 0.35rem;">
                        <input
                            type="text"
                            class="input"
                            aria-label="Document filename"
                            style="padding: 0.25rem 0.45rem; font-size: 0.9rem; width: 220px;"
                            prop:value=move || name_val.get()
                            on:input=move |ev| name_val.set(api::event_target_value(&ev))
                            on:keydown=move |ev: web_sys::KeyboardEvent| {
                                if ev.key() == "Enter" {
                                    ev.prevent_default();
                                    commit_name();
                                } else if ev.key() == "Escape" {
                                    editing_name.set(false);
                                }
                            }
                        />
                        <button type="button" class="btn btn-sm btn-primary" on:click=move |_| commit_name()>"Save"</button>
                        <button type="button" class="btn btn-sm" aria-label="Cancel rename" on:click=move |_| editing_name.set(false)><span aria-hidden="true">"✕"</span></button>
                    </div>
                </Show>

                <div class="row" style="gap: 0.35rem; font-size: 0.74rem; color: var(--ink-muted); margin-top: 0.15rem;">
                    <span>{format!("{} page(s) · sha256:{}", doc.page_count, sha_short)}</span>
                    {doc.source_url.as_ref().map(|u| view! {
                        <span class="badge badge-blue" title=u.clone()>"🔗 URL"</span>
                    })}
                    {(!doc.has_pdf).then(|| view! {
                        <span class="badge badge-warn" title="Loaded from .akshar.json — open to attach matching PDF">"State Only"</span>
                    })}
                </div>

                // Inline Tags & Notes row
                <div class="row" style="gap: 0.25rem; margin-top: 0.35rem;">
                    <For
                        each=move || tags_val.get()
                        key=|t| t.clone()
                        children=move |tag| {
                            let tag_rm = StoredValue::new(tag.clone());
                            view! {
                                <span class="tag-chip">
                                    {tag}
                                    <Show when=can_edit>
                                        <button type="button" aria-label=move || format!("Remove tag {}", tag_rm.get_value()) on:click=move |_| remove_tag(tag_rm.get_value())>
                                            <span aria-hidden="true">"×"</span>
                                        </button>
                                    </Show>
                                </span>
                            }
                        }
                    />
                    <Show when=can_edit>
                        <Show
                            when=move || show_tag_input.get()
                            fallback=move || view! {
                                <button
                                    type="button"
                                    class="inline-edit-trigger"
                                    style="font-size: 0.72rem; color: var(--ink-muted);"
                                    on:click=move |_| show_tag_input.set(true)
                                >
                                    "+ tag"
                                </button>
                            }
                        >
                            <input
                                type="text"
                                class="input"
                                aria-label="New tag name"
                                style="width: 100px; padding: 0.1rem 0.35rem; font-size: 0.76rem;"
                                placeholder="tag name..."
                                prop:value=move || new_tag.get()
                                on:input=move |ev| new_tag.set(api::event_target_value(&ev))
                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                    if ev.key() == "Enter" {
                                        ev.prevent_default();
                                        add_tag();
                                    } else if ev.key() == "Escape" {
                                        new_tag.set(String::new());
                                        show_tag_input.set(false);
                                    }
                                }
                                on:blur=move |_| {
                                    if show_tag_input.get_untracked() {
                                        add_tag();
                                    }
                                }
                            />
                        </Show>
                    </Show>
                </div>

                // Inline Note
                <div style="margin-top: 0.25rem;">
                    <Show
                        when=move || editing_notes.get()
                        fallback=move || view! {
                            <Show when=can_edit>
                                <button
                                    type="button"
                                    class="inline-edit-trigger"
                                    style="font-size: 0.76rem; color: var(--ink-muted);"
                                    on:click=move |_| editing_notes.set(true)
                                >
                                    {move || {
                                        let n = notes_val.get();
                                        if n.trim().is_empty() {
                                            "+ add note...".to_string()
                                        } else {
                                            format!("Note: {n} ✎")
                                        }
                                    }}
                                </button>
                            </Show>
                        }
                    >
                        <input
                            type="text"
                            class="input"
                            aria-label="Document notes"
                            style="padding: 0.18rem 0.4rem; font-size: 0.8rem;"
                            placeholder="Add document note (Enter to save)..."
                            prop:value=move || notes_val.get()
                            on:input=move |ev| notes_val.set(api::event_target_value(&ev))
                            on:keydown=move |ev: web_sys::KeyboardEvent| {
                                if ev.key() == "Enter" {
                                    ev.prevent_default();
                                    commit_notes();
                                } else if ev.key() == "Escape" {
                                    notes_val.set(last_saved_note.get_untracked());
                                    editing_notes.set(false);
                                }
                            }
                            on:blur=move |_| {
                                if editing_notes.get_untracked() {
                                    commit_notes();
                                }
                            }
                        />
                    </Show>
                </div>
            </td>

            <td>
                <Show
                    when=can_edit
                    fallback=move || view! { <span class="badge badge-blue">{move || domain_val.get()}</span> }
                >
                    <select
                        class="inline-select"
                        aria-label=move || format!("Domain for {}", name_val.get())
                        prop:value=move || domain_val.get()
                        on:change=move |ev| {
                            let d = api::event_target_value(&ev);
                            domain_val.set(d.clone());
                            patch_meta(
                                UpdateDocumentMetaRequest {
                                    filename: None,
                                    status: None,
                                    domain_tag: Some(DomainTag::from_str_lossy(&d)),
                                    tags: None,
                                    notes: None,
                                    source_url: None,
                                },
                                "Domain updated",
                            );
                        }
                    >
                        <option value="private">"private"</option>
                        <option value="rajpatra">"rajpatra"</option>
                        <option value="supreme_court_nkp">"supreme_court_nkp"</option>
                        <option value="civil_code">"civil_code"</option>
                        <option value="nrb_directive">"nrb_directive"</option>
                        <option value="malpot_template">"malpot_template"</option>
                    </select>
                </Show>
                {doc.is_gold_honeypot_doc.then(|| view! {
                    <span class="badge badge-gold" style="margin-left: 0.25rem;">"Gold"</span>
                })}
            </td>

            <td>
                <div class="row" style="gap: 0.28rem; flex-wrap: wrap;" data-testid="doc-fonts-cell">
                    {
                        let font_items: Vec<DocumentFontInfo> = if !doc.font_provenance.is_empty() {
                            doc.font_provenance.clone()
                        } else {
                            doc.fonts
                                .iter()
                                .map(|raw| {
                                    let res = resolve_font(raw, None, "", None);
                                    let clean = clean_pdf_font_name(raw);
                                    DocumentFontInfo {
                                        display_name: if clean.is_empty() {
                                            res.font.as_str().to_string()
                                        } else {
                                            clean.to_string()
                                        },
                                        raw_font_name: raw.clone(),
                                        resolved_font: res.font,
                                        encoding: res.font.encoding_kind(),
                                        tier: res.tier,
                                        cmap_health: CmapHealth::Ok,
                                        span_count: 0,
                                        recovered_cid_count: 0,
                                        unresolved_cid_count: 0,
                                    }
                                })
                                .collect()
                        };
                        let overflow_count = font_items.len().saturating_sub(3);
                        let overflow_tip = if overflow_count > 0 {
                            font_items
                                .iter()
                                .skip(3)
                                .map(|f| format!("{} ({})", f.badge_name(), f.provenance_tag()))
                                .collect::<Vec<_>>()
                                .join(", ")
                        } else {
                            String::new()
                        };
                        view! {
                            {font_items.into_iter().take(3).map(|fi| {
                                let cls = if fi.cmap_health == CmapHealth::UnresolvedCids {
                                    "font-prov-badge font-prov-warn"
                                } else {
                                    match fi.encoding {
                                        FontEncodingKind::Unicode => "font-prov-badge font-prov-unicode",
                                        FontEncodingKind::LegacyAscii => "font-prov-badge font-prov-ascii",
                                        FontEncodingKind::Latin => "font-prov-badge font-prov-latin",
                                        FontEncodingKind::Unknown => "font-prov-badge font-prov-unknown",
                                    }
                                };
                                let enc_attr = match fi.encoding {
                                    FontEncodingKind::Unicode => "unicode",
                                    FontEncodingKind::LegacyAscii => "legacy_ascii",
                                    FontEncodingKind::Latin => "latin",
                                    FontEncodingKind::Unknown => "unknown",
                                };
                                let name = fi.badge_name();
                                let name_attr = name.clone();
                                let tag = fi.provenance_tag();
                                let tip = fi.tooltip();
                                view! {
                                    <span
                                        class=cls
                                        title=tip
                                        data-testid="doc-font-badge"
                                        data-font-name=name_attr
                                        data-font-encoding=enc_attr
                                    >
                                        <span class="font-prov-name">{name}</span>
                                        <span class="font-prov-tag">{tag}</span>
                                    </span>
                                }
                            }).collect_view()}
                            {(overflow_count > 0).then(|| view! {
                                <span class="badge" title=overflow_tip>{format!("+{overflow_count}")}</span>
                            })}
                        }
                    }
                </div>
            </td>

            <td>
                <div class="row" style="gap: 0.25rem;">
                    {if doc.bs_dates.is_empty() {
                        view! { <span style="color: var(--ink-muted); font-size: 0.8rem;">"—"</span> }.into_any()
                    } else {
                        doc.bs_dates.iter().take(2).map(|d| view! {
                            <span class="badge badge-warn">{format!("{} → {}", d.raw_bs, d.ad_iso)}</span>
                        }).collect_view().into_any()
                    }}
                </div>
            </td>

            <td>
                <div class="row" style="gap: 0.45rem;">
                    <div
                        class="progress-bar"
                        role="progressbar"
                        aria-valuenow=pct.to_string()
                        aria-valuemin="0"
                        aria-valuemax="100"
                        aria-label=format!("Review progress: {} of {} blocks verified", doc.verified_blocks, doc.total_blocks)
                    >
                        <div class="progress-fill" style=format!("width: {pct}%;")></div>
                    </div>
                    <span style="font-size: 0.78rem; color: var(--ink-muted);">
                        {format!("{}/{}", doc.verified_blocks, doc.total_blocks)}
                    </span>
                </div>
            </td>

            <td>
                <Show
                    when=can_edit
                    fallback=move || view! { <span class="badge">{move || status_val.get()}</span> }
                >
                    <select
                        class="inline-select"
                        aria-label=move || format!("Status for {}", name_val.get())
                        prop:value=move || status_val.get()
                        on:change=move |ev| {
                            let st = api::event_target_value(&ev);
                            status_val.set(st.clone());
                            patch_meta(
                                UpdateDocumentMetaRequest {
                                    filename: None,
                                    status: Some(st),
                                    domain_tag: None,
                                    tags: None,
                                    notes: None,
                                    source_url: None,
                                },
                                "Status updated",
                            );
                        }
                    >
                        <option value="ingested">"ingested"</option>
                        <option value="in_review">"in_review"</option>
                        <option value="verified">"verified"</option>
                    </select>
                </Show>
            </td>

            <td>
                <div class="row" style="gap: 0.35rem; flex-wrap: nowrap;">
                    <A href=href attr:class="btn btn-sm btn-primary" attr:data-testid="open-doc-btn">"Open"</A>
                    <Show when=|| api::IS_STATIC_WASM>
                        <button
                            type="button"
                            class="btn btn-sm"
                            data-testid="delete-doc-btn"
                            aria-label=move || format!("Delete document {}", name_val.get())
                            title="Delete document from local browser storage"
                            on:click=move |_| {
                                let id = doc_id_sv.get_value();
                                spawn_local(async move {
                                    match api::delete_document(&id).await {
                                        Ok(()) => {
                                            documents.update(|list| list.retain(|d| d.id != id));
                                            toast.set(Some("Deleted document from browser storage".to_string()));
                                        }
                                        Err(e) => toast.set(Some(format!("Delete failed: {e}"))),
                                    }
                                });
                            }
                        >
                            <span aria-hidden="true">"🗑"</span>
                        </button>
                    </Show>
                </div>
            </td>
        </tr>
    }
}
