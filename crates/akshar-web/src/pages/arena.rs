use crate::api;
use akshar_transcode::romanized_to_devanagari;
use akshar_types::{
    ArenaCandidateChoice, ArenaStatsDto, ArenaTaskDto, ArenaVoteRequest, FailureTag,
};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;

#[component]
pub fn ArenaPage(toast: RwSignal<Option<String>>) -> impl IntoView {
    let session_token = StoredValue::new(api::get_or_create_arena_session_token());
    let task = RwSignal::new(Option::<ArenaTaskDto>::None);
    let stats = RwSignal::new(Option::<ArenaStatsDto>::None);
    let trust_score = RwSignal::new(1.0f32);
    let loading = RwSignal::new(true);
    let submitting = RwSignal::new(false);
    let custom_text = RwSignal::new(String::new());
    let romanized_edit = RwSignal::new(false);
    let romanized_draft = RwSignal::new(String::new());
    let selected_tags = RwSignal::new(Vec::<FailureTag>::new());
    let edit_mode = RwSignal::new(false);
    let edit_textarea_ref = NodeRef::<leptos::html::Textarea>::new();
    let romanized_input_ref = NodeRef::<leptos::html::Input>::new();

    let load_next = move || {
        let sess = session_token.get_value();
        loading.set(true);
        edit_mode.set(false);
        romanized_draft.set(String::new());
        selected_tags.set(Vec::new());
        spawn_local(async move {
            if let Ok(s) = api::fetch_arena_stats().await {
                stats.set(Some(s));
            }
            match api::fetch_arena_next(&sess).await {
                Ok(maybe_task) => {
                    if let Some(ref t) = maybe_task {
                        custom_text.set(t.current_unicode_text.clone());
                    }
                    task.set(maybe_task);
                }
                Err(e) => toast.set(Some(format!("Arena queue error: {e}"))),
            }
            loading.set(false);
        });
    };

    Effect::new(move |_| {
        load_next();
    });

    let cast_vote = move |choice: ArenaCandidateChoice, proposed: String| {
        let Some(cur) = task.get_untracked() else {
            return;
        };
        let sess = session_token.get_value();
        let tags = selected_tags.get_untracked();
        submitting.set(true);
        spawn_local(async move {
            let req = ArenaVoteRequest {
                block_id: cur.block_id,
                session_token: sess,
                candidate_chosen: choice,
                proposed_text: proposed,
                font_override: None,
                failure_tags: tags,
            };
            match api::submit_arena_vote(&req).await {
                Ok(resp) => {
                    trust_score.set(resp.session_trust_score);
                    let msg = if resp.promoted_to_gold {
                        format!(
                            "Verified Gold! Consensus reached ({} votes). Trust: {:.0}%",
                            resp.agreement_count,
                            resp.session_trust_score * 100.0
                        )
                    } else {
                        format!(
                            "Vote recorded ({:?}). Session trust: {:.0}%",
                            resp.new_verification_state,
                            resp.session_trust_score * 100.0
                        )
                    };
                    toast.set(Some(msg));
                    load_next();
                }
                Err(e) => toast.set(Some(e)),
            }
            submitting.set(false);
        });
    };

    // Global Vim & keyboard hotkeys:
    //   1/h = Pick A, 2/l = Pick B, i/e = Edit & focus textarea, r = Romanized mode, s/j = Skip
    let key_handle = window_event_listener(ev::keydown, move |ev| {
        if ev.ctrl_key() || ev.meta_key() || ev.alt_key() || loading.get_untracked() || submitting.get_untracked() {
            return;
        }
        if let Some(target) = ev.target()
            && let Ok(el) = target.dyn_into::<web_sys::HtmlElement>()
        {
            let tag = el.tag_name().to_ascii_uppercase();
            if tag == "TEXTAREA" || tag == "INPUT" || tag == "SELECT" || el.is_content_editable() {
                if ev.key() == "Escape" {
                    let _ = el.blur();
                }
                return;
            }
        }
        let Some(cur) = task.get_untracked() else {
            return;
        };
        match ev.key().as_str() {
            "1" | "h" => {
                ev.prevent_default();
                cast_vote(ArenaCandidateChoice::Transcode, cur.candidate_a_transcode);
            }
            "2" | "l" => {
                if let Some(b) = cur.candidate_b_vision_ocr {
                    ev.prevent_default();
                    cast_vote(ArenaCandidateChoice::VisionOcr, b);
                }
            }
            "e" | "E" | "i" => {
                ev.prevent_default();
                edit_mode.set(true);
                if let Some(ta) = edit_textarea_ref.get() {
                    let _ = ta.focus();
                }
            }
            "r" => {
                ev.prevent_default();
                romanized_edit.update(|v| *v = !*v);
                if let Some(inp) = romanized_input_ref.get() {
                    let _ = inp.focus();
                }
            }
            "s" | "S" | "j" => {
                ev.prevent_default();
                load_next();
            }
            _ => {}
        }
    });
    on_cleanup(move || key_handle.remove());

    let toggle_tag = move |tag: FailureTag| {
        selected_tags.update(|list| {
            if let Some(pos) = list.iter().position(|t| *t == tag) {
                list.remove(pos);
            } else {
                list.push(tag);
            }
        });
    };

    view! {
        <div class="container arena-shell">
            <div class="row" style="justify-content: space-between; margin-bottom: 1rem;">
                <div>
                    <h1 style="margin: 0; font-size: 1.45rem;">"Crowd-Verification & RLHF Arena"</h1>
                    <p style="margin: 0.2rem 0 0; color: var(--ink-muted); font-size: 0.88rem;">
                        "Compare deterministic font transcoding against Vision OCR on 300-DPI PDF crops. Consensus promotes blocks to verified_gold."
                    </p>
                </div>
                <div class="row">
                    <span class="badge badge-gold">
                        {move || format!("Session Trust: {:.0}%", trust_score.get() * 100.0)}
                    </span>
                    {move || stats.get().map(|s| view! {
                        <span class="badge badge-warn">{format!("Queue: {}", s.needs_arena)}</span>
                        <span class="badge badge-gold">{format!("Gold: {}", s.verified_gold)}</span>
                        <span class="badge">{format!("Votes: {}", s.total_votes)}</span>
                    })}
                </div>
            </div>

            <Show
                when=move || !loading.get()
                fallback=|| view! { <div class="card">"Loading next verification card..."</div> }
            >
                {move || match task.get() {
                    None => view! {
                        <div class="card" style="text-align: center; padding: 2.5rem;">
                            <h2 style="margin-top: 0;">"All caught up!"</h2>
                            <p style="color: var(--ink-muted);">
                                "No pending blocks in the Arena queue. Upload documents or ingest the public Nepali corpus to generate verification cards."
                            </p>
                            <button class="btn btn-primary" on:click=move |_| load_next()>"Refresh Queue"</button>
                        </div>
                    }.into_any(),
                    Some(cur) => {
                        let cand_a_sv = StoredValue::new(cur.candidate_a_transcode.clone());
                        let cand_b_sv = StoredValue::new(cur.candidate_b_vision_ocr.clone());

                        view! {
                            <div class="card">
                                <div class="row" style="justify-content: space-between; margin-bottom: 0.75rem;">
                                    <div class="row">
                                        <strong>{cur.document_filename.clone()}</strong>
                                        <span class="badge badge-blue">{cur.domain_tag.as_str()}</span>
                                        <span class="badge">{format!("Page {}", cur.page_number)}</span>
                                        <span class="badge">{format!("Font: {}", cur.font_name)}</span>
                                        <span class="badge badge-warn">{format!("Conf {:.0}%", cur.confidence_score * 100.0)}</span>
                                    </div>
                                    <div class="row" style="font-size: 0.8rem; color: var(--ink-muted);">
                                        <span class="kbd">"1/h"</span> " Pick A "
                                        <span class="kbd">"2/l"</span> " Pick B "
                                        <span class="kbd">"i/e"</span> " Edit "
                                        <span class="kbd">"s/j"</span> " Skip"
                                    </div>
                                </div>

                                <div class="crop-frame">
                                    <img src=cur.crop_url.clone() alt="Cropped PDF line strip (300 DPI)" />
                                </div>

                                <div class="candidates-grid">
                                    <div
                                        class="candidate-card"
                                        role="button"
                                        tabindex="0"
                                        aria-label="Choose Candidate A Deterministic Font Transcoding"
                                        on:click=move |_| cast_vote(ArenaCandidateChoice::Transcode, cand_a_sv.get_value())
                                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                                            if ev.key() == "Enter" || ev.key() == " " {
                                                ev.prevent_default();
                                                cast_vote(ArenaCandidateChoice::Transcode, cand_a_sv.get_value());
                                            }
                                        }
                                    >
                                        <div class="row" style="justify-content: space-between; margin-bottom: 0.45rem;">
                                            <strong>"Candidate A · Deterministic Font/Heuristic"</strong>
                                            <span class="kbd">"1"</span>
                                        </div>
                                        <div class="dev-text" lang="ne">{cand_a_sv.get_value()}</div>
                                    </div>

                                    <div
                                        class="candidate-card"
                                        role="button"
                                        tabindex="0"
                                        aria-label="Choose Candidate B Vision OCR"
                                        on:click=move |_| {
                                            if let Some(b_text) = cand_b_sv.get_value() {
                                                cast_vote(ArenaCandidateChoice::VisionOcr, b_text);
                                            }
                                        }
                                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                                            if ev.key() == "Enter" || ev.key() == " " {
                                                ev.prevent_default();
                                                if let Some(b_text) = cand_b_sv.get_value() {
                                                    cast_vote(ArenaCandidateChoice::VisionOcr, b_text);
                                                }
                                            }
                                        }
                                    >
                                        <div class="row" style="justify-content: space-between; margin-bottom: 0.45rem;">
                                            <strong>"Candidate B · Vision OCR"</strong>
                                            <span class="kbd">"2"</span>
                                        </div>
                                        <div class="dev-text" lang="ne">
                                            {cand_b_sv.get_value().unwrap_or_else(|| "(Vision OCR not run for this block yet — pick A or press E to edit)".to_string())}
                                        </div>
                                    </div>
                                </div>

                                <div style="margin-bottom: 0.85rem;">
                                    <div style="font-size: 0.82rem; font-weight: 700; color: var(--ink-muted); margin-bottom: 0.4rem;">
                                        "Optional Failure Tags (for Rust regression & HF DPO/GRPO export):"
                                    </div>
                                    <div class="row">
                                        {FailureTag::all().iter().copied().map(|tag| {
                                            view! {
                                                <button
                                                    type="button"
                                                    class=move || {
                                                        if selected_tags.get().contains(&tag) {
                                                            "pill-toggle selected"
                                                        } else {
                                                            "pill-toggle"
                                                        }
                                                    }
                                                    aria-pressed=move || if selected_tags.get().contains(&tag) { "true" } else { "false" }
                                                    on:click=move |_| toggle_tag(tag)
                                                >
                                                    {tag.display_label()}
                                                </button>
                                            }
                                        }).collect_view()}
                                    </div>
                                </div>

                                <div style="margin-bottom: 0.85rem;">
                                    <div class="row" style="justify-content: space-between; margin-bottom: 0.35rem;">
                                        <label for="arena-edit-textarea" style="font-size: 0.84rem; font-weight: 700;">
                                            "Quick-Edit Unicode Devanagari:"
                                        </label>
                                        <div class="segmented" role="group" aria-label="Quick edit input mode">
                                            <button
                                                type="button"
                                                class=move || if !romanized_edit.get() { "active" } else { "" }
                                                aria-pressed=move || if !romanized_edit.get() { "true" } else { "false" }
                                                on:click=move |_| romanized_edit.set(false)
                                            >
                                                "Unicode (ने)"
                                            </button>
                                            <button
                                                type="button"
                                                class=move || if romanized_edit.get() { "active" } else { "" }
                                                aria-pressed=move || if romanized_edit.get() { "true" } else { "false" }
                                                on:click=move |_| romanized_edit.set(true)
                                            >
                                                "Romanized (a → अ)"
                                            </button>
                                        </div>
                                    </div>
                                    <Show when=move || romanized_edit.get()>
                                        <div class="row" style="margin-bottom: 0.45rem; gap: 0.45rem;">
                                            <input
                                                node_ref=romanized_input_ref
                                                type="text"
                                                class="input"
                                                aria-label="Romanized Nepali quick-edit input"
                                                style="flex: 1; padding: 0.35rem 0.55rem;"
                                                placeholder="Type Romanized (e.g. kaaryaalaya) & press Enter to append/replace..."
                                                prop:value=move || romanized_draft.get()
                                                on:input=move |ev| romanized_draft.set(api::event_target_value(&ev))
                                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                    if ev.key() == "Enter" {
                                                        ev.prevent_default();
                                                        let dev = romanized_to_devanagari(&romanized_draft.get_untracked());
                                                        if !dev.trim().is_empty() {
                                                            custom_text.set(dev.trim().to_string());
                                                            romanized_draft.set(String::new());
                                                        }
                                                    }
                                                }
                                            />
                                            <Show when=move || !romanized_draft.get().trim().is_empty()>
                                                <span class="romanized-preview">
                                                    {move || romanized_to_devanagari(&romanized_draft.get())}
                                                </span>
                                            </Show>
                                        </div>
                                    </Show>
                                    <textarea
                                        id="arena-edit-textarea"
                                        node_ref=edit_textarea_ref
                                        class="textarea dev-text"
                                        data-testid="arena-edit-textarea"
                                        lang="ne"
                                        prop:value=move || custom_text.get()
                                        on:input=move |ev| {
                                            edit_mode.set(true);
                                            custom_text.set(api::event_target_value(&ev));
                                        }
                                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                                            if (ev.meta_key() || ev.ctrl_key()) && ev.key() == "Enter" {
                                                ev.prevent_default();
                                                cast_vote(ArenaCandidateChoice::CustomEdit, custom_text.get_untracked());
                                            }
                                        }
                                    />
                                </div>

                                <div class="row" style="justify-content: space-between;">
                                    <div class="row">
                                        <button
                                            type="button"
                                            class="btn btn-primary"
                                            data-testid="arena-submit-btn"
                                            disabled=move || submitting.get()
                                            on:click=move |_| cast_vote(ArenaCandidateChoice::CustomEdit, custom_text.get_untracked())
                                        >
                                            "Submit Edited Gold Text"
                                        </button>
                                        <button
                                            type="button"
                                            class="btn"
                                            data-testid="arena-skip-btn"
                                            disabled=move || submitting.get()
                                            on:click=move |_| load_next()
                                        >
                                            "Skip (S)"
                                        </button>
                                    </div>
                                    <span class="mono" style="color: var(--ink-muted);">
                                        {format!("Raw: {}", cur.raw_text)}
                                    </span>
                                </div>
                            </div>
                        }.into_any()
                    }
                }}
            </Show>
        </div>
    }
}
