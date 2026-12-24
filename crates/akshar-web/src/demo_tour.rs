use crate::a11y;
use crate::api;
use akshar_transcode::{
    GrammarMode, GrammarSeverity, check_nepali_grammar, lint_unicode_confidence,
    romanized_to_devanagari, transcode, transcode_mixed,
};
use akshar_types::{LegacyFont, extract_bs_dates};
use leptos::prelude::*;
use leptos_router::components::A;

pub const DEMO_STEP_COUNT: usize = 7;

const DEFAULT_PREETI_SAMPLE: &str =
    "g]kfn ;/sf/ — Writ No. 079-WO-1024 — /lhi6«]zg zt{x¿ sfof{Gjog";
const DEFAULT_ROMANIZED_SAMPLE: &str =
    "nepaal sarakaar — kaaryaalaya dartaa ra shartaharuu 2081/04/15.";
const DEFAULT_GRAMMAR_SAMPLE: &str = "नेपाल सरकार\nअाज अिधकार पनेर्\nनेपालको संविधान, २०७२";

const STEP_TITLES: [&str; DEMO_STEP_COUNT] = [
    "Overview",
    "Legacy TTF",
    "Romanized IME",
    "PDF & Images",
    "Grammar & Lint",
    "Search & Vim",
    "CLI & AI",
];

#[component]
pub fn DemoTourModal(
    open: RwSignal<bool>,
    step: RwSignal<usize>,
    on_close: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let modal_ref = NodeRef::<leptos::html::Div>::new();

    // Interactive live Wasm demo state (100% synthetic, zero network calls)
    let preeti_input = RwSignal::new(DEFAULT_PREETI_SAMPLE.to_string());
    let preeti_font = RwSignal::new("Preeti".to_string());
    let preserve_english = RwSignal::new(true);

    let romanized_input = RwSignal::new(DEFAULT_ROMANIZED_SAMPLE.to_string());

    let grammar_input = RwSignal::new(DEFAULT_GRAMMAR_SAMPLE.to_string());
    let grammar_mode = RwSignal::new(GrammarMode::Editorial);

    let preeti_output = Memo::new(move |_| {
        let input = preeti_input.get();
        let font = LegacyFont::from_label(&preeti_font.get()).unwrap_or(LegacyFont::Preeti);
        if preserve_english.get() {
            transcode_mixed(&input, font)
        } else {
            transcode(&input, font)
        }
    });

    let romanized_output = Memo::new(move |_| romanized_to_devanagari(&romanized_input.get()));
    let bs_dates = Memo::new(move |_| extract_bs_dates(&romanized_output.get()));

    let lint_report = Memo::new(move |_| lint_unicode_confidence(&grammar_input.get()));
    let grammar_report =
        Memo::new(move |_| check_nepali_grammar(&grammar_input.get(), grammar_mode.get()));

    Effect::new(move |_| {
        if open.get()
            && let Some(el) = modal_ref.get()
        {
            let _ = el.focus();
        }
    });

    let go_prev = move || {
        step.update(|s| {
            if *s > 0 {
                *s -= 1;
            }
        });
    };

    let go_next = move || {
        step.update(|s| {
            if *s + 1 < DEMO_STEP_COUNT {
                *s += 1;
            }
        });
    };

    view! {
        <Show when=move || open.get()>
            <div
                class="modal-backdrop"
                data-testid="demo-modal-backdrop"
                on:click=move |_| on_close()
            >
                <div
                    node_ref=modal_ref
                    class="modal-card demo-modal-card"
                    role="dialog"
                    aria-modal="true"
                    aria-labelledby="demo-modal-title"
                    tabindex="-1"
                    data-testid="demo-modal"
                    on:click=move |ev: web_sys::MouseEvent| ev.stop_propagation()
                    on:keydown=move |ev: web_sys::KeyboardEvent| {
                        if let Some(el) = modal_ref.get() {
                            a11y::trap_dialog_tab_key(&ev, &el);
                        }
                        if ev.ctrl_key() || ev.meta_key() || ev.alt_key() {
                            return;
                        }
                        let is_field = ev
                            .target()
                            .and_then(|t| {
                                use wasm_bindgen::JsCast;
                                t.dyn_into::<web_sys::HtmlElement>().ok()
                            })
                            .is_some_and(|el| {
                                matches!(
                                    el.tag_name().to_ascii_uppercase().as_str(),
                                    "INPUT" | "TEXTAREA" | "SELECT"
                                )
                            });
                        if is_field {
                            return;
                        }
                        match ev.key().as_str() {
                            "ArrowLeft" => {
                                ev.prevent_default();
                                go_prev();
                            }
                            "ArrowRight" => {
                                ev.prevent_default();
                                go_next();
                            }
                            _ => {}
                        }
                    }
                >
                    // Header
                    <div class="demo-header">
                        <div>
                            <div class="demo-eyebrow">
                                {move || format!(
                                    "Interactive Feature Walkthrough · Step {} of {}",
                                    step.get().min(DEMO_STEP_COUNT - 1) + 1,
                                    DEMO_STEP_COUNT
                                )}
                            </div>
                            <h2 id="demo-modal-title" class="demo-title">
                                {move || match step.get() {
                                    0 => "Welcome to अक्षर akshar",
                                    1 => "Live Legacy TTF → Unicode Transcoder",
                                    2 => "Live Romanized Nepali IME & BS → AD Dates",
                                    3 => "Pure-Rust PDF & Archival Image Engine",
                                    4 => "Live Confidence Linter & Grammar Check",
                                    5 => "Fuzzy Search, Vim Motions & Accessibility",
                                    _ => "CLI Subcommands, Optional AI & WebMCP",
                                }}
                            </h2>
                        </div>
                        <button
                            type="button"
                            class="btn btn-sm"
                            data-testid="close-demo-btn"
                            aria-label="Close feature tour"
                            on:click=move |_| on_close()
                        >
                            <span aria-hidden="true">"✕"</span>
                        </button>
                    </div>

                    // Clickable step pills
                    <div class="demo-steps" role="tablist" aria-label="Walkthrough steps">
                        {STEP_TITLES.iter().enumerate().map(|(idx, label)| {
                            view! {
                                <button
                                    type="button"
                                    role="tab"
                                    class=move || if step.get() == idx { "demo-step-pill active" } else { "demo-step-pill" }
                                    aria-selected=move || if step.get() == idx { "true" } else { "false" }
                                    data-testid=format!("demo-step-{idx}")
                                    on:click=move |_| step.set(idx)
                                >
                                    <span class="demo-step-num">{idx + 1}</span>
                                    <span class="demo-step-label">{*label}</span>
                                </button>
                            }
                        }).collect_view()}
                    </div>

                    // Step content
                    <div class="demo-body" data-testid="demo-step-body">
                        {move || match step.get() {
                            0 => view! {
                                <div>
                                    <p class="demo-lead">
                                        <strong>"akshar"</strong>
                                        " is a 100% pure-Rust Nepali PDF and archival image converter ("
                                        <code>"edition = \"2024\""</code>
                                        ", dual-licensed "
                                        <code>"MIT OR Apache-2.0"</code>
                                        "). Zero Node.js, Poppler, MuPDF, Ghostscript, or Python in production."
                                    </p>
                                    <div class="demo-grid">
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Zero-Backend Browser Wasm"</div>
                                            <p>"Convert PDFs and JPG/PNG scans locally in your browser with IndexedDB storage — documents never leave your device."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Standalone Native CLI & Server"</div>
                                            <p>"Single binary embedding the Wasm UI, Noto Devanagari fonts, Axum API, and bundled SQLite FTS5 store."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Portable Share Links"</div>
                                            <p>"Drop PDFs/scans, load public PDFs via CyberChef-style "<code>"#pdf=<url>"</code>" links, or export/import JSON state."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Strict Privacy & Offline First"</div>
                                            <p>"Core extraction, transcoding, search, grammar checking, and PDF export all work 100% offline."</p>
                                        </div>
                                    </div>
                                    <div class="demo-mode-banner">
                                        {if api::IS_STATIC_WASM {
                                            "Running in Local Browser Wasm mode — every live converter in this tour executes right here in your browser."
                                        } else {
                                            "Running in Server-Backed Workbench mode — every live converter in this tour still executes 100% locally in WebAssembly."
                                        }}
                                    </div>
                                </div>
                            }.into_any(),

                            1 => view! {
                                <div>
                                    <p class="demo-lead">
                                        "Try editing legacy Nepali text below. "
                                        <code>"akshar-transcode"</code>
                                        " decodes Preeti, Kantipur, Fontasy Himali TT, Sagarmatha, Kanchan, and PCS NEPALI, normalizes PUA "
                                        <code>"U+F0xx"</code>
                                        " glyphs, and keeps inline English spans intact."
                                    </p>
                                    <div class="row" style="margin-bottom: 0.6rem; flex-wrap: wrap; gap: 0.6rem;">
                                        <label for="demo-preeti-font" style="font-weight: 700; font-size: 0.85rem;">"Font:"</label>
                                        <select
                                            id="demo-preeti-font"
                                            class="select"
                                            style="width: auto;"
                                            prop:value=move || preeti_font.get()
                                            on:change=move |ev| preeti_font.set(api::event_target_value(&ev))
                                        >
                                            {LegacyFont::selectable_legacy_fonts().iter().map(|f| view! {
                                                <option value=f.as_str()>{f.as_str()}</option>
                                            }).collect_view()}
                                        </select>
                                        <label class="row" style="cursor: pointer; font-size: 0.84rem; gap: 0.35rem;">
                                            <input
                                                type="checkbox"
                                                prop:checked=move || preserve_english.get()
                                                on:change=move |_| preserve_english.update(|v| *v = !*v)
                                            />
                                            "Preserve inline English spans"
                                        </label>
                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            on:click=move |_| preeti_input.set(DEFAULT_PREETI_SAMPLE.to_string())
                                        >
                                            "Reset sample"
                                        </button>
                                    </div>
                                    <div class="demo-split">
                                        <div>
                                            <label for="demo-preeti-input" class="demo-field-label">"Legacy TTF Input"</label>
                                            <textarea
                                                id="demo-preeti-input"
                                                class="textarea demo-textarea"
                                                data-testid="demo-preeti-input"
                                                prop:value=move || preeti_input.get()
                                                on:input=move |ev| preeti_input.set(api::event_target_value(&ev))
                                            ></textarea>
                                        </div>
                                        <div>
                                            <div class="demo-field-label">"Unicode Devanagari Output (Live Wasm)"</div>
                                            <div class="demo-output devanagari" data-testid="demo-preeti-output">
                                                {move || preeti_output.get()}
                                            </div>
                                        </div>
                                    </div>
                                </div>
                            }.into_any(),

                            2 => view! {
                                <div>
                                    <p class="demo-lead">
                                        "Type Romanized Nepali to convert instantly via "
                                        <code>"romanized_to_devanagari"</code>
                                        " — and automatically extract Bikram Sambat dates to ISO Gregorian AD via "
                                        <code>"nepdate"</code>
                                        "."
                                    </p>
                                    <div class="demo-split">
                                        <div>
                                            <label for="demo-romanized-input" class="demo-field-label">"Romanized Input (try `nepaal`, `kaaryaalaya`, `2082/01/01`)"</label>
                                            <textarea
                                                id="demo-romanized-input"
                                                class="textarea demo-textarea"
                                                data-testid="demo-romanized-input"
                                                prop:value=move || romanized_input.get()
                                                on:input=move |ev| romanized_input.set(api::event_target_value(&ev))
                                            ></textarea>
                                        </div>
                                        <div>
                                            <div class="demo-field-label">"Live Devanagari Output"</div>
                                            <div class="demo-output devanagari" data-testid="demo-romanized-output">
                                                {move || romanized_output.get()}
                                            </div>
                                        </div>
                                    </div>
                                    <div class="demo-date-strip" data-testid="demo-bs-dates">
                                        <span class="demo-field-label" style="margin: 0;">"Detected BS → AD Dates:"</span>
                                        {move || {
                                            let dates = bs_dates.get();
                                            if dates.is_empty() {
                                                view! { <span class="demo-muted">"No BS dates detected (try adding 2081/04/15)."</span> }.into_any()
                                            } else {
                                                dates.into_iter().map(|d| view! {
                                                    <span class="badge badge-ok">
                                                        {format!("{} BS → {} AD", d.raw_bs, d.ad_iso)}
                                                    </span>
                                                }).collect_view().into_any()
                                            }
                                        }}
                                    </div>
                                </div>
                            }.into_any(),

                            3 => view! {
                                <div>
                                    <p class="demo-lead">
                                        <code>"akshar-pdf"</code>
                                        " handles both born-digital Nepali legal PDFs and scanned archival JPG/PNG images entirely in pure Rust."
                                    </p>
                                    <div class="demo-grid">
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Poisoned CMap & PDF Spec Edge Cases"</div>
                                            <p>"Repairs poisoned Kalimati ToUnicode CMaps, respects ZWNJ, decodes UTF-8 / UTF-16BE / UTF-16LE BOMs, detects "<code>"2 Tr / 6 Tr"</code>" faux-bold, and drops duplicate hybrid "<code>"3 Tr"</code>" OCR overlays."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Rendering & Shaped PDF Export"</div>
                                            <p>"Rasterizes pages and block crops with "<code>"hayro"</code>" and exports searchable, layout-preserving Devanagari PDFs using "<code>"krilla"</code>" + "<code>"rustybuzz"</code>"."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Archival Image Crop & Preprocess"</div>
                                            <p>"Interactive cropper for JPG/PNG scans with optional "<code>"image-preprocess"</code>" deskew/contrast/stamp-muting — always keeping original bytes intact."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Visual Semantic Verification"</div>
                                            <p><code>"verify-visual"</code>" aligns extracted text against rendered PDFs using a Patience-LIS + Hirschberg aligner and 9-bucket Akshara error taxonomy."</p>
                                        </div>
                                    </div>
                                </div>
                            }.into_any(),

                            4 => view! {
                                <div>
                                    <p class="demo-lead">
                                        "Two layers verify converted Nepali text: "
                                        <code>"lint_unicode_confidence"</code>
                                        " catches broken glyph/CMap artifacts, and "
                                        <code>"check_nepali_grammar"</code>
                                        " flags orthotactic defects without false-flagging legal Nepali spellings."
                                    </p>
                                    <div class="row" style="justify-content: space-between; margin-bottom: 0.55rem; flex-wrap: wrap; gap: 0.5rem;">
                                        <div class="segmented" role="group" aria-label="Grammar strictness mode">
                                            <button
                                                type="button"
                                                class=move || if grammar_mode.get() == GrammarMode::Editorial { "active" } else { "" }
                                                on:click=move |_| grammar_mode.set(GrammarMode::Editorial)
                                            >
                                                "Editorial (Legal Safe)"
                                            </button>
                                            <button
                                                type="button"
                                                class=move || if grammar_mode.get() == GrammarMode::Strict { "active" } else { "" }
                                                on:click=move |_| grammar_mode.set(GrammarMode::Strict)
                                            >
                                                "Strict"
                                            </button>
                                        </div>
                                        <div class="row" style="gap: 0.45rem; font-size: 0.82rem;">
                                            {move || {
                                                let rep = lint_report.get();
                                                let cls = if rep.score >= 0.9 { "badge badge-ok" } else { "badge badge-warn" };
                                                view! { <span class=cls>{format!("Lint {:.0}%", rep.score * 100.0)}</span> }
                                            }}
                                            {move || {
                                                let g = grammar_report.get();
                                                let cls = if g.error_count > 0 { "badge badge-err" } else { "badge badge-ok" };
                                                view! {
                                                    <span class=cls>
                                                        {format!("{} errors · {} ambiguous · {} variants", g.error_count, g.ambiguous_count, g.variant_count)}
                                                    </span>
                                                }
                                            }}
                                        </div>
                                    </div>
                                    <textarea
                                        id="demo-grammar-input"
                                        class="textarea demo-textarea devanagari"
                                        style="min-height: 76px; margin-bottom: 0.65rem;"
                                        data-testid="demo-grammar-input"
                                        prop:value=move || grammar_input.get()
                                        on:input=move |ev| grammar_input.set(api::event_target_value(&ev))
                                    ></textarea>
                                    <div class="demo-issues" data-testid="demo-grammar-issues">
                                        {move || {
                                            let g = grammar_report.get();
                                            if g.issues.is_empty() {
                                                view! { <div class="demo-muted">"No orthotactic issues detected — text looks clean."</div> }.into_any()
                                            } else {
                                                g.issues.into_iter().take(6).map(|iss| {
                                                    let sev_cls = match iss.severity {
                                                        GrammarSeverity::Error => "badge badge-err",
                                                        GrammarSeverity::Ambiguous => "badge badge-warn",
                                                        GrammarSeverity::Variant => "badge",
                                                    };
                                                    view! {
                                                        <div class="demo-issue-row">
                                                            <span class=sev_cls>{iss.severity.as_str()}</span>
                                                            <span class="devanagari" style="font-weight: 700;">{iss.token}</span>
                                                            <span class="demo-muted">{iss.message}</span>
                                                        </div>
                                                    }
                                                }).collect_view().into_any()
                                            }
                                        }}
                                    </div>
                                    <p class="demo-footnote">
                                        "CLI bonus: build with "
                                        <code>"--features varnavinyas"</code>
                                        " and run "
                                        <code>"akshar check-grammar --engine both"</code>
                                        " to add Nepal Academy spelling rules (118× faster fork, 56k lines/s)."
                                    </p>
                                </div>
                            }.into_any(),

                            5 => view! {
                                <div>
                                    <p class="demo-lead">
                                        "Designed for fast review of long Nepali legal documents across desktop, mobile, and foldable devices."
                                    </p>
                                    <div class="demo-grid">
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Orthographic & Fuzzy Search"</div>
                                            <p>"Exact, case-sensitive, whole-word, regex, and typo-tolerant fuzzy search across Preeti/Unicode variants plus pure-Rust "<code>"CharBM25"</code>" retrieval."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Count-Prefixed Vim Motions"</div>
                                            <p>"Navigate blocks and documents with "<code>"5j"</code>", "<code>"10k"</code>", "<code>"gg"</code>", "<code>"12G"</code>", "<code>"/"</code>", "<code>"3n"</code>", and "<code>"?"</code>" shortcuts."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Mobile & Foldable Workbench"</div>
                                            <p>"Single-row mobile top bar, focus/full-screen mode, persistent prev/next page navigation, and scrolling reading view."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"WCAG 2.1 AA Accessibility"</div>
                                            <p>"Skip link, focus trapping, ARIA labels, keyboard-operable modals, and an automated headless Chrome WCAG audit in CI."</p>
                                        </div>
                                    </div>
                                </div>
                            }.into_any(),

                            _ => view! {
                                <div>
                                    <p class="demo-lead">
                                        "Every capability works from the command line, CI pipelines, and optional BYOK AI endpoints."
                                    </p>
                                    <div class="demo-cli-list">
                                        <div><code>"akshar serve"</code><span>"Local workbench or public RLHF Arena (SQLite FTS5 + leased job queue)"</span></div>
                                        <div><code>"akshar convert"</code><span>"Batch PDF/image → md, txt, json, or shaped Unicode pdf"</span></div>
                                        <div><code>"akshar check-grammar"</code><span>"Filter/flag defects (--engine orthotactics|varnavinyas|both)"</span></div>
                                        <div><code>"akshar verify-visual"</code><span>"Compare extracted text against rendered PDF (HTML/JSON diff)"</span></div>
                                        <div><code>"akshar fetch-corpus"</code><span>"SHA-256-verified public-domain Nepali legal corpus fetcher"</span></div>
                                        <div><code>"akshar export-feedback"</code><span>"Export verified edits as Rust tests or HF preference datasets"</span></div>
                                    </div>
                                    <div class="demo-grid" style="margin-top: 0.75rem;">
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"Optional BYOK AI & Local llama.cpp"</div>
                                            <p>"Plug in any OpenAI-compatible or Anthropic endpoint — or manage local GGUF models with zero hardcoded vendors."</p>
                                        </div>
                                        <div class="demo-tile">
                                            <div class="demo-tile-title">"WebMCP Agent Bridge"</div>
                                            <p>"Exposes "<code>"navigator.modelContext"</code>" and "<code>"window.__aksharWebMcp"</code>" tools for scriptable browser QA and agent workflows."</p>
                                        </div>
                                    </div>
                                </div>
                            }.into_any(),
                        }}
                    </div>

                    // Footer controls
                    <div class="demo-footer">
                        <div class="row" style="gap: 0.5rem;">
                            <A
                                href=api::app_route("/scratchpad")
                                attr:class="btn btn-sm"
                                attr:data-testid="demo-open-scratchpad"
                                on:click=move |_| on_close()
                            >
                                "Open Scratchpad"
                            </A>
                            <a
                                href="https://github.com/prasincs/akshar"
                                target="_blank"
                                rel="noopener noreferrer"
                                class="btn btn-sm"
                            >
                                "GitHub ↗"
                            </a>
                        </div>
                        <div class="row" style="gap: 0.5rem;">
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="demo-prev-btn"
                                disabled=move || step.get() == 0
                                on:click=move |_| go_prev()
                            >
                                "← Back"
                            </button>
                            {move || {
                                if step.get() + 1 < DEMO_STEP_COUNT {
                                    view! {
                                        <button
                                            type="button"
                                            class="btn btn-sm btn-primary"
                                            data-testid="demo-next-btn"
                                            on:click=move |_| go_next()
                                        >
                                            "Next →"
                                        </button>
                                    }.into_any()
                                } else {
                                    view! {
                                        <button
                                            type="button"
                                            class="btn btn-sm btn-primary"
                                            data-testid="demo-finish-btn"
                                            on:click=move |_| on_close()
                                        >
                                            "Finish Tour"
                                        </button>
                                    }.into_any()
                                }
                            }}
                        </div>
                    </div>
                </div>
            </div>
        </Show>
    }
}
