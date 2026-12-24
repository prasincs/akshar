use crate::api;
use akshar_transcode::{
    GrammarMode, GrammarSeverity, check_nepali_grammar, lint_unicode_confidence,
    romanized_to_devanagari, transcode, transcode_mixed,
};
use akshar_types::LegacyFont;
use leptos::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScratchpadMode {
    Romanized,
    Legacy,
}

#[component]
pub fn ScratchpadPage(toast: RwSignal<Option<String>>) -> impl IntoView {
    let mode = RwSignal::new(ScratchpadMode::Romanized);
    let romanized_input = RwSignal::new(
        "nepaal sarakaar — `Writ No. 079-WO-1024` — kaaryaalaya dartaa ra shartaharuu 2081/04/15."
            .to_string(),
    );
    let raw_input = RwSignal::new(
        "g]kfn ;/sf/ — Writ No. 079-WO-1024 — pTk|]if0fo'St k/dfb]z / /lhi6«]zg zt{x¿ sfof{Gjog"
            .to_string(),
    );
    let selected_font = RwSignal::new("Preeti".to_string());
    let preserve_english = RwSignal::new(true);

    let unicode_output = Memo::new(move |_| {
        match mode.get() {
            ScratchpadMode::Romanized => romanized_to_devanagari(&romanized_input.get()),
            ScratchpadMode::Legacy => {
                let input = raw_input.get();
                let font = LegacyFont::from_label(&selected_font.get()).unwrap_or(LegacyFont::Preeti);
                if preserve_english.get() {
                    transcode_mixed(&input, font)
                } else {
                    transcode(&input, font)
                }
            }
        }
    });

    let confidence = Memo::new(move |_| lint_unicode_confidence(&unicode_output.get()));
    let grammar_mode = RwSignal::new(GrammarMode::Editorial);
    let grammar_report = Memo::new(move |_| check_nepali_grammar(&unicode_output.get(), grammar_mode.get()));

    view! {
        <div class="container">
            <div class="row" style="justify-content: space-between; margin-bottom: 1rem;">
                <div>
                    <h1 style="margin: 0; font-size: 1.45rem;">"Live Wasm Scratchpad & Byte Debugger"</h1>
                    <p style="margin: 0.2rem 0 0; color: var(--ink-muted); font-size: 0.9rem;">
                        "100% offline client-side WebAssembly Romanized Nepali keyboard & Legacy TTF (Preeti/Kantipur) converter."
                    </p>
                </div>
                <div class="segmented" role="group" aria-label="Scratchpad conversion mode">
                    <button
                        type="button"
                        class=move || if mode.get() == ScratchpadMode::Romanized { "active" } else { "" }
                        aria-pressed=move || if mode.get() == ScratchpadMode::Romanized { "true" } else { "false" }
                        on:click=move |_| mode.set(ScratchpadMode::Romanized)
                    >
                        "Romanized Keyboard (a → अ)"
                    </button>
                    <button
                        type="button"
                        class=move || if mode.get() == ScratchpadMode::Legacy { "active" } else { "" }
                        aria-pressed=move || if mode.get() == ScratchpadMode::Legacy { "true" } else { "false" }
                        on:click=move |_| mode.set(ScratchpadMode::Legacy)
                    >
                        "Legacy TTF (Preeti / Kantipur)"
                    </button>
                </div>
            </div>

            <div class="card" style="margin-bottom: 1rem;">
                <div class="row" style="margin-bottom: 0.85rem;">
                    <Show when=move || mode.get() == ScratchpadMode::Legacy>
                        <label for="scratchpad-legacy-font" style="font-weight: 700;">"Legacy Font:"</label>
                        <select
                            id="scratchpad-legacy-font"
                            class="select"
                            style="width: auto;"
                            prop:value=move || selected_font.get()
                            on:change=move |ev| selected_font.set(api::event_target_value(&ev))
                        >
                            {LegacyFont::selectable_legacy_fonts().iter().map(|f| view! {
                                <option value=f.as_str()>{f.as_str()}</option>
                            }).collect_view()}
                        </select>

                        <label class="row" style="cursor: pointer; font-size: 0.88rem;">
                            <input
                                type="checkbox"
                                prop:checked=move || preserve_english.get()
                                on:change=move |_| preserve_english.update(|v| *v = !*v)
                            />
                            "Preserve inline English spans"
                        </label>
                    </Show>
                    <Show when=move || mode.get() == ScratchpadMode::Romanized>
                        <span style="font-size: 0.84rem; color: var(--ink-muted);">
                            "Type phonetically (nepaal → नेपाल, kaaryaalaya → कार्यालय, swiikRti → स्वीकृति) or wrap English in `backticks`."
                        </span>
                    </Show>

                    <div class="topbar-spacer"></div>
                    <button
                        type="button"
                        class="btn btn-primary btn-sm"
                        on:click=move |_| {
                            api::copy_to_clipboard(&unicode_output.get_untracked());
                            toast.set(Some("Copied Unicode output!".to_string()));
                        }
                    >
                        "Copy Unicode"
                    </button>
                </div>

                <div class="grid-2">
                    <div>
                        <label for="scratchpad-input" style="display: block; font-size: 0.82rem; font-weight: 700; margin-bottom: 0.35rem;">
                            {move || if mode.get() == ScratchpadMode::Romanized {
                                "Romanized Nepali Input (or paste Unicode):"
                            } else {
                                "Raw Legacy TTF Input (supports PUA U+F0xx):"
                            }}
                        </label>
                        <Show
                            when=move || mode.get() == ScratchpadMode::Romanized
                            fallback=move || view! {
                                <textarea
                                    id="scratchpad-input"
                                    class="textarea mono"
                                    style="min-height: 150px;"
                                    prop:value=move || raw_input.get()
                                    on:input=move |ev| raw_input.set(api::event_target_value(&ev))
                                />
                            }
                        >
                            <textarea
                                id="scratchpad-input"
                                class="textarea"
                                data-testid="scratchpad-romanized-input"
                                style="min-height: 150px;"
                                prop:value=move || romanized_input.get()
                                on:input=move |ev| romanized_input.set(api::event_target_value(&ev))
                            />
                        </Show>
                    </div>
                    <div>
                        <label for="scratchpad-output" style="display: block; font-size: 0.82rem; font-weight: 700; margin-bottom: 0.35rem;">
                            "Unicode Devanagari Output (HarfBuzz Shaped):"
                        </label>
                        <textarea
                            id="scratchpad-output"
                            class="textarea dev-text"
                            lang="ne"
                            data-testid="scratchpad-unicode-output"
                            style="min-height: 150px;"
                            readonly
                            prop:value=move || unicode_output.get()
                        />
                    </div>
                </div>
            </div>

            <div class="card">
                {move || {
                    let rep = confidence.get();
                    let out = unicode_output.get();
                    let chars: Vec<char> = out.chars().take(64).collect();
                    view! {
                        <div class="row" role="status" aria-live="polite" style="margin-bottom: 0.75rem;">
                            <strong>"Confidence Linter:"</strong>
                            <span class=if rep.needs_review { "badge badge-warn" } else { "badge badge-gold" }>
                                {format!("{:.0}%", rep.score * 100.0)}
                            </span>
                            {if rep.issues.is_empty() {
                                view! { <span style="color: var(--emerald); font-size: 0.85rem;">"No Devanagari structural defects detected."</span> }.into_any()
                            } else {
                                rep.issues.into_iter().map(|i| view! {
                                    <span class="badge badge-red">{i.message}</span>
                                }).collect_view().into_any()
                            }}
                        </div>

                        <div class="row" role="status" aria-live="polite" style="margin-bottom: 0.75rem;">
                            <strong>"Grammar Check:"</strong>
                            <select
                                aria-label="Grammar check mode"
                                data-testid="scratchpad-grammar-mode"
                                class="select"
                                style="width: auto;"
                                prop:value=move || grammar_mode.get().as_str()
                                on:change=move |ev| {
                                    if let Some(m) = GrammarMode::from_label(&api::event_target_value(&ev)) {
                                        grammar_mode.set(m);
                                    }
                                }
                            >
                                <option value="editorial">"Editorial (Legal-safe)"</option>
                                <option value="strict">"Strict"</option>
                                <option value="off">"Off"</option>
                            </select>
                            {move || {
                                let gr = grammar_report.get();
                                if gr.mode == GrammarMode::Off {
                                    view! { <span style="color: var(--ink-muted); font-size: 0.85rem;">"Disabled"</span> }.into_any()
                                } else if gr.clean {
                                    view! { <span class="badge badge-gold" data-testid="scratchpad-grammar-clean">"Clean"</span> }.into_any()
                                } else {
                                    gr.issues.into_iter().map(|i| {
                                        let cls = match i.severity {
                                            GrammarSeverity::Error => "badge badge-red",
                                            GrammarSeverity::Ambiguous => "badge badge-warn",
                                            GrammarSeverity::Variant => "badge badge-blue",
                                        };
                                        let sug = i.suggestion.as_deref().map(|s| format!(" → {s}")).unwrap_or_default();
                                        view! {
                                            <span class=cls title=i.message data-testid="scratchpad-grammar-issue">
                                                {format!("{}: {}{}", i.category, i.token, sug)}
                                            </span>
                                        }
                                    }).collect_view().into_any()
                                }
                            }}
                        </div>

                        <h2 style="margin: 0 0 0.4rem; font-size: 0.88rem; font-weight: 700;">
                            "UTF-8 Scalar & Byte Inspector (first 64 scalars):"
                        </h2>
                        <div class="row" style="gap: 0.35rem;">
                            {chars.into_iter().map(|ch| {
                                let mut buf = [0u8; 4];
                                let bytes = ch.encode_utf8(&mut buf).as_bytes();
                                let hex_bytes: String = bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
                                view! {
                                    <div style="border: 1px solid var(--border); border-radius: 6px; padding: 0.25rem 0.45rem; background: var(--surface-muted); text-align: center;">
                                        <div class="dev-text" lang="ne" style="font-size: 1rem;">{ch.to_string()}</div>
                                        <div class="mono" style="font-size: 0.7rem; color: var(--ink-muted);">{format!("U+{:04X}", ch as u32)}</div>
                                        <div class="mono" style="font-size: 0.65rem; color: var(--ink-muted);">{hex_bytes}</div>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    }
                }}
            </div>
        </div>
    }
}
