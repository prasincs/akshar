use crate::api;
use akshar_transcode::{
    GrammarMode, GrammarSeverity, KannadaFont, ScriptMode, check_nepali_grammar,
    convert_bijoy_mixed, convert_bijoy_to_unicode, convert_kannada_mixed,
    convert_kannada_to_unicode, lint_unicode_confidence, romanized_to_devanagari,
    scan_bijoy_unmapped, scan_kannada_unmapped, transcode, transcode_mixed,
};
use akshar_types::LegacyFont;
use leptos::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScratchpadMode {
    Romanized,
    Legacy,
}

/// Explicit tagged state replacing the implicit `ScriptMode × ScratchpadMode` product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveScratchpadInput {
    NepaliRomanized,
    NepaliLegacy,
    BanglaBijoy,
    KannadaLegacy,
}

impl ActiveScratchpadInput {
    fn from_state(script: ScriptMode, mode: ScratchpadMode) -> Self {
        match (script, mode) {
            (ScriptMode::Bangla, _) => Self::BanglaBijoy,
            (ScriptMode::Kannada, _) => Self::KannadaLegacy,
            (ScriptMode::Nepali, ScratchpadMode::Romanized) => Self::NepaliRomanized,
            (ScriptMode::Nepali, ScratchpadMode::Legacy) => Self::NepaliLegacy,
        }
    }
}

#[component]
pub fn ScratchpadPage(toast: RwSignal<Option<String>>) -> impl IntoView {
    let script_ctx = use_context::<crate::ScriptModeSignal>();
    let script_mode = script_ctx
        .map(|s| s.mode)
        .unwrap_or_else(|| RwSignal::new(ScriptMode::Nepali));
    let mode = RwSignal::new(ScratchpadMode::Romanized);
    let romanized_input = RwSignal::new(
        "nepaal sarakaar — `Writ No. 079-WO-1024` — kaaryaalaya dartaa ra shartaharuu 2081/04/15."
            .to_string(),
    );
    let raw_input = RwSignal::new(
        "g]kfn ;/sf/ — Writ No. 079-WO-1024 — pTk|]if0fo'St k/dfb]z / /lhi6«]zg zt{x¿ sfof{Gjog"
            .to_string(),
    );
    let bijoy_input = RwSignal::new(
        "Avgvi †mvbvi evsjv \u{00D1} Kg©KZ©vi ch©šÍ Kvh©µg me©¯Í‡i we¯ÍvwiZ".to_string(),
    );
    let kannada_input = RwSignal::new("GO No. 2026: ಕರ್ನಾಟಕ Ph\u{00F0}".to_string());
    let selected_font = RwSignal::new("Preeti".to_string());
    let selected_kannada_font = RwSignal::new("nudi".to_string());
    let preserve_english = RwSignal::new(true);

    let unicode_output = Memo::new(move |_| {
        match ActiveScratchpadInput::from_state(script_mode.get(), mode.get()) {
            ActiveScratchpadInput::BanglaBijoy => {
                let input = bijoy_input.get();
                if preserve_english.get() {
                    convert_bijoy_mixed(&input)
                } else {
                    convert_bijoy_to_unicode(&input)
                }
            }
            ActiveScratchpadInput::KannadaLegacy => {
                let input = kannada_input.get();
                let font =
                    KannadaFont::from_label(&selected_kannada_font.get()).unwrap_or(KannadaFont::Nudi);
                if preserve_english.get() {
                    convert_kannada_mixed(&input, font)
                } else {
                    convert_kannada_to_unicode(&input, font)
                }
            }
            ActiveScratchpadInput::NepaliRomanized => {
                romanized_to_devanagari(&romanized_input.get())
            }
            ActiveScratchpadInput::NepaliLegacy => {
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
    let bijoy_unmapped = Memo::new(move |_| scan_bijoy_unmapped(&unicode_output.get()));
    let kannada_unmapped = Memo::new(move |_| scan_kannada_unmapped(&unicode_output.get()));

    view! {
        <div class="container">
            <div class="row" style="justify-content: space-between; margin-bottom: 1rem;">
                <div>
                    <h1 style="margin: 0; font-size: 1.45rem;">"Live Wasm Scratchpad & Byte Debugger"</h1>
                    <p style="margin: 0.2rem 0 0; color: var(--ink-muted); font-size: 0.9rem;">
                        "100% offline client-side WebAssembly converter for Nepali (Romanized / Preeti / Kantipur), Bangla (Bijoy / SutonnyMJ), & Kannada (Nudi / Baraha / Kuvempu)."
                    </p>
                </div>
                <div class="row" style="gap: 0.65rem;">
                    <label for="scratchpad-script-mode" style="font-size: 0.85rem; font-weight: 700;">"Script Mode:"</label>
                    <select
                        id="scratchpad-script-mode"
                        data-testid="scratchpad-script-mode"
                        class="select"
                        style="width: auto;"
                        prop:value=move || script_mode.get().as_str()
                        on:change=move |ev| {
                            if let Some(m) = ScriptMode::from_label(&api::event_target_value(&ev)) {
                                if let Some(ctx) = script_ctx {
                                    ctx.set_persisted(m);
                                } else {
                                    script_mode.set(m);
                                    crate::save_script_mode(m);
                                }
                            }
                        }
                    >
                        <option value="nepali">{ScriptMode::Nepali.label()}</option>
                        <option value="bangla">{ScriptMode::Bangla.label()}</option>
                        <option value="kannada">{ScriptMode::Kannada.label()}</option>
                    </select>
                </div>
                <Show when=move || script_mode.get() == ScriptMode::Nepali>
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
                </Show>
            </div>

            <div class="card" style="margin-bottom: 1rem;">
                <div class="row" style="margin-bottom: 0.85rem;">
                    <Show when=move || script_mode.get() == ScriptMode::Bangla>
                        <span style="font-weight: 700;">"Font: Bijoy / SutonnyMJ"</span>
                        <label class="row" style="cursor: pointer; font-size: 0.88rem;">
                            <input
                                type="checkbox"
                                prop:checked=move || preserve_english.get()
                                on:change=move |_| preserve_english.update(|v| *v = !*v)
                            />
                            "Skip plain English / Unicode Bangla"
                        </label>
                        <span style="font-size: 0.8rem; color: var(--ink-muted);">
                            "MIT-attributed to JehadurRE/Bijoy2Unicode"
                        </span>
                    </Show>
                    <Show when=move || script_mode.get() == ScriptMode::Kannada>
                        <label for="scratchpad-kannada-font" style="font-weight: 700;">"Font:"</label>
                        <select
                            id="scratchpad-kannada-font"
                            data-testid="scratchpad-kannada-font"
                            class="select"
                            style="width: auto;"
                            prop:value=move || selected_kannada_font.get()
                            on:change=move |ev| selected_kannada_font.set(api::event_target_value(&ev))
                        >
                            <option value="nudi">"Nudi"</option>
                            <option value="baraha">"Baraha"</option>
                            <option value="kuvempu">"Kuvempu"</option>
                            <option value="unicode">"Unicode"</option>
                        </select>
                        <label class="row" style="cursor: pointer; font-size: 0.88rem;">
                            <input
                                type="checkbox"
                                prop:checked=move || preserve_english.get()
                                on:change=move |_| preserve_english.update(|v| *v = !*v)
                            />
                            "Skip plain English / Unicode Kannada"
                        </label>
                    </Show>
                    <Show when=move || script_mode.get() == ScriptMode::Nepali && mode.get() == ScratchpadMode::Legacy>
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
                    <Show when=move || script_mode.get() == ScriptMode::Nepali && mode.get() == ScratchpadMode::Romanized>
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
                            {move || match script_mode.get() {
                                ScriptMode::Bangla => "Raw Bijoy / SutonnyMJ Input:",
                                ScriptMode::Kannada => "Raw Kannada Legacy Input (Nudi / Baraha / Kuvempu):",
                                ScriptMode::Nepali => if mode.get() == ScratchpadMode::Romanized {
                                    "Romanized Nepali Input (or paste Unicode):"
                                } else {
                                    "Raw Legacy TTF Input (supports PUA U+F0xx):"
                                },
                            }}
                        </label>
                        <Show
                            when=move || script_mode.get() == ScriptMode::Bangla
                            fallback=move || view! {
                                <Show
                                    when=move || script_mode.get() == ScriptMode::Kannada
                                    fallback=move || view! {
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
                                    }
                                >
                                    <textarea
                                        id="scratchpad-input"
                                        class="textarea mono"
                                        data-testid="scratchpad-kannada-input"
                                        style="min-height: 150px;"
                                        prop:value=move || kannada_input.get()
                                        on:input=move |ev| kannada_input.set(api::event_target_value(&ev))
                                    />
                                </Show>
                            }
                        >
                            <textarea
                                id="scratchpad-input"
                                class="textarea mono"
                                data-testid="scratchpad-bijoy-input"
                                style="min-height: 150px;"
                                prop:value=move || bijoy_input.get()
                                on:input=move |ev| bijoy_input.set(api::event_target_value(&ev))
                            />
                        </Show>
                    </div>
                    <div>
                        <label for="scratchpad-output" style="display: block; font-size: 0.82rem; font-weight: 700; margin-bottom: 0.35rem;">
                            {move || match script_mode.get() {
                                ScriptMode::Bangla => "Unicode Bengali Output (precomposed ড়/ঢ়/য় preserved):",
                                ScriptMode::Kannada => "Unicode Kannada Output (arkavattu reordered):",
                                ScriptMode::Nepali => "Unicode Devanagari Output (HarfBuzz Shaped):",
                            }}
                        </label>
                        <textarea
                            id="scratchpad-output"
                            class="textarea dev-text"
                            lang=move || match script_mode.get() {
                                ScriptMode::Bangla => "bn",
                                ScriptMode::Kannada => "kn",
                                ScriptMode::Nepali => "ne",
                            }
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
                    let out = unicode_output.get();
                    let chars: Vec<char> = out.chars().take(64).collect();
                    view! {
                        <Show when=move || script_mode.get() == ScriptMode::Bangla>
                            <div class="row" role="status" aria-live="polite" style="margin-bottom: 0.75rem;">
                                <strong>"Unmapped Bijoy Scanner:"</strong>
                                {move || {
                                    let um = bijoy_unmapped.get();
                                    if um.is_empty() {
                                        view! { <span class="badge badge-gold" data-testid="scratchpad-bijoy-clean">"Clean — 0 unmapped bytes"</span> }.into_any()
                                    } else {
                                        um.into_iter().map(|(ch, count)| view! {
                                            <span class="badge badge-warn">{format!("U+{:04X} ({ch}) ×{count}", ch as u32)}</span>
                                        }).collect_view().into_any()
                                    }
                                }}
                            </div>
                        </Show>

                        <Show when=move || script_mode.get() == ScriptMode::Kannada>
                            <div class="row" role="status" aria-live="polite" style="margin-bottom: 0.75rem;">
                                <strong>"Unmapped Kannada Scanner:"</strong>
                                {move || {
                                    let um = kannada_unmapped.get();
                                    if um.is_empty() {
                                        view! { <span class="badge badge-gold" data-testid="scratchpad-kannada-clean">"Clean — 0 unmapped bytes"</span> }.into_any()
                                    } else {
                                        um.into_iter().map(|(ch, count)| view! {
                                            <span class="badge badge-warn">{format!("U+{:04X} ({ch}) ×{count}", ch as u32)}</span>
                                        }).collect_view().into_any()
                                    }
                                }}
                            </div>
                        </Show>

                        <Show when=move || script_mode.get() == ScriptMode::Nepali>
                        {move || {
                            let rep = confidence.get();
                            view! {
                                <div class="row" role="status" aria-live="polite" style="margin-bottom: 0.75rem;">
                                    <strong>"Confidence Linter:"</strong>
                                    <span class=if rep.needs_review { "badge badge-warn" } else { "badge badge-gold" }>
                                        {format!("{:.0}%", rep.score * 100.0)}
                                    </span>
                                    {if rep.issues.is_empty() {
                                        view! { <span style="color: var(--emerald); font-size: 0.85rem;">"No Devanagari structural defects detected."</span> }.into_any()
                                    } else {
                                        rep.issues.iter().map(|i| view! {
                                            <span class="badge badge-red">{i.message.clone()}</span>
                                        }).collect_view().into_any()
                                    }}
                                </div>
                            }
                        }}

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
                        </Show>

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
                                        <div
                                            class="dev-text"
                                            lang=move || match script_mode.get() {
                                                ScriptMode::Bangla => "bn",
                                                ScriptMode::Kannada => "kn",
                                                ScriptMode::Nepali => "ne",
                                            }
                                            style="font-size: 1rem;"
                                        >{ch.to_string()}</div>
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
