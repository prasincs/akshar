use crate::a11y;
use crate::api;
use crate::issue_report::IssueReportModal;
use crate::share_state;
use crate::vim::{VimPrefixState, VimPrefixStep, goto_1based_index, step_index, step_wrapped};
use crate::webmcp;
use akshar_transcode::{
    CompiledSearchQuery, FuzzyMatchKind, SearchOptions, resolve_font, romanized_to_devanagari,
    transcode,
};
use akshar_types::{
    AppConfigDto, ArenaCandidateChoice, ArenaVoteRequest, BlockDto, BlockStyle, CmapHealth,
    DocumentDetail, DocumentFontInfo, DomainTag, FailureTag, FontEncodingKind, LegacyFont,
    PortableDocumentState, RevisionDto, TextAlign, UpdateBlockRequest, UpdateDocumentMetaRequest,
    VerificationState, aggregate_document_fonts, clean_pdf_font_name,
};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use leptos_router::hooks::{use_params_map, use_query_map};
use serde_json::json;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Romanized,
    Unicode,
}

impl InputMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Romanized => "romanized",
            Self::Unicode => "unicode",
        }
    }
}

fn load_input_mode() -> InputMode {
    if let Some(win) = web_sys::window()
        && let Ok(Some(storage)) = win.local_storage()
        && let Ok(Some(val)) = storage.get_item("akshar_input_mode")
        && val == "unicode"
    {
        return InputMode::Unicode;
    }
    InputMode::Romanized
}

fn save_input_mode(mode: InputMode) {
    if let Some(win) = web_sys::window()
        && let Ok(Some(storage)) = win.local_storage()
    {
        let _ = storage.set_item("akshar_input_mode", mode.as_str());
    }
}

fn font_provenance_badge_class(fi: &DocumentFontInfo) -> &'static str {
    if fi.cmap_health == CmapHealth::UnresolvedCids {
        "font-prov-badge font-prov-warn"
    } else {
        match fi.encoding {
            FontEncodingKind::Unicode => "font-prov-badge font-prov-unicode",
            FontEncodingKind::LegacyAscii => "font-prov-badge font-prov-ascii",
            FontEncodingKind::Latin => "font-prov-badge font-prov-latin",
            FontEncodingKind::Unknown => "font-prov-badge font-prov-unknown",
        }
    }
}

fn font_encoding_attr(enc: FontEncodingKind) -> &'static str {
    match enc {
        FontEncodingKind::Unicode => "unicode",
        FontEncodingKind::LegacyAscii => "legacy_ascii",
        FontEncodingKind::Latin => "latin",
        FontEncodingKind::Unknown => "unknown",
    }
}

fn resolve_block_font_info(
    detail: &Option<DocumentDetail>,
    page_id: &str,
    font_name: &str,
    font_fp: &str,
    raw_text: &str,
) -> DocumentFontInfo {
    if let Some(doc) = detail
        && let Some(pd) = doc.pages.iter().find(|p| p.page.id == page_id)
        && let Some(entry) = pd
            .page
            .font_audit
            .iter()
            .find(|e| {
                e.raw_font_name == font_name
                    && (font_fp.is_empty() || e.font_fingerprint == font_fp)
            })
            .or_else(|| pd.page.font_audit.iter().find(|e| e.raw_font_name == font_name))
    {
        return DocumentFontInfo::from_audit_entry(entry);
    }

    let fp_opt = (!font_fp.is_empty()).then_some(font_fp);
    let res = resolve_font(font_name, fp_opt, raw_text, None);
    let cleaned = clean_pdf_font_name(font_name);
    DocumentFontInfo {
        display_name: if cleaned.is_empty() {
            res.font.as_str().to_string()
        } else {
            cleaned.to_string()
        },
        raw_font_name: font_name.to_string(),
        resolved_font: res.font,
        encoding: res.font.encoding_kind(),
        tier: res.tier,
        cmap_health: CmapHealth::Ok,
        span_count: 0,
        recovered_cid_count: 0,
        unresolved_cid_count: 0,
    }
}

fn is_block_modified(b: &BlockDto) -> bool {
    b.current_unicode_text.trim() != b.transcoded_text.trim()
}

/// Active text highlight inside a specific block with exact UTF-8 byte offsets.
#[derive(Clone, PartialEq, Eq)]
struct HighlightSelection {
    block_id: String,
    selected_text: String,
    start_byte: usize,
    end_byte: usize,
}

/// Returns true if `c` is a Devanagari combining mark (matra, halant, chandrabindu, anusvara, visarga, nukta).
fn is_devanagari_combining(c: char) -> bool {
    matches!(
        c,
        '\u{0900}'..='\u{0903}'
            | '\u{093A}'..='\u{094F}'
            | '\u{0951}'..='\u{0957}'
            | '\u{0962}'..='\u{0963}'
            | '\u{200C}'
            | '\u{200D}'
    )
}

/// Convert a UTF-16 code-unit offset (from DOM `Range`) into a safe UTF-8 byte offset inside `s`.
fn utf16_offset_to_utf8_byte(s: &str, utf16_target: usize) -> usize {
    let mut u16_acc = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_acc >= utf16_target {
            return byte_idx;
        }
        u16_acc += ch.len_utf16();
    }
    s.len()
}

/// Snap `(start_byte, end_byte)` outward so we never split a Devanagari combining sequence.
fn snap_byte_range_for_devanagari(s: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    start = start.min(s.len());
    end = end.min(s.len()).max(start);
    while start > 0 {
        let Some(ch) = s[start..].chars().next() else {
            break;
        };
        if is_devanagari_combining(ch) {
            if let Some((prev_idx, _)) = s[..start].char_indices().next_back() {
                start = prev_idx;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    while end < s.len() {
        let Some(ch) = s[end..].chars().next() else {
            break;
        };
        if is_devanagari_combining(ch) {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    (start, end)
}

/// Compute exact `(start_byte, end_byte)` for a DOM `Selection` inside `container`.
fn selection_byte_range_in_container(
    sel: &web_sys::Selection,
    container: &web_sys::Node,
    full_text: &str,
) -> Option<(usize, usize)> {
    if sel.range_count() == 0 {
        return None;
    }
    let range = sel.get_range_at(0).ok()?;
    let doc = web_sys::window()?.document()?;
    let pre = doc.create_range().ok()?;
    pre.select_node_contents(container).ok()?;
    pre.set_end(&range.start_container().ok()?, range.start_offset().ok()?)
        .ok()?;
    let start_utf16 = pre
        .to_string()
        .as_string()
        .map(|s| s.encode_utf16().count())
        .unwrap_or(0);
    let sel_utf16 = range
        .to_string()
        .as_string()
        .map(|s| s.encode_utf16().count())
        .unwrap_or(0);
    if sel_utf16 == 0 {
        return None;
    }
    let raw_start = utf16_offset_to_utf8_byte(full_text, start_utf16);
    let raw_end = utf16_offset_to_utf8_byte(full_text, start_utf16 + sel_utf16);
    if raw_end <= raw_start {
        return None;
    }
    Some(snap_byte_range_for_devanagari(full_text, raw_start, raw_end))
}

#[derive(Clone, PartialEq)]
struct DocSearchHit {
    page_number: usize,
    block_id: String,
    snippet: String,
    score: f32,
    kind: FuzzyMatchKind,
}

#[component]
pub fn WorkbenchPage(
    app_config: RwSignal<AppConfigDto>,
    toast: RwSignal<Option<String>>,
) -> impl IntoView {
    let params = use_params_map();
    let query = use_query_map();
    let doc_id = move || params.read().get("id").unwrap_or_default();
    let script_mode = use_context::<crate::ScriptModeSignal>()
        .map(|s| s.0)
        .unwrap_or_else(|| RwSignal::new(akshar_transcode::ScriptMode::Nepali));

    let detail = RwSignal::new(Option::<DocumentDetail>::None);
    let loading = RwSignal::new(true);
    let current_page = RwSignal::new(1usize);
    let page_jump_input = RwSignal::new("1".to_string());
    let page_jump_ref = NodeRef::<leptos::html::Input>::new();
    let active_block_id = RwSignal::new(Option::<String>::None);
    let editing_block_id = RwSignal::new(Option::<String>::None);
    let highlight_sel = RwSignal::new(Option::<HighlightSelection>::None);
    let input_mode = RwSignal::new(load_input_mode());
    let block_cmd = RwSignal::new(Option::<(u64, String, &'static str)>::None);
    let cmd_seq = StoredValue::new_local(0u64);
    let load_doc_seq = StoredValue::new_local(0u64);
    let page_img_seq = StoredValue::new_local(0u64);
    let vim_prefix = RwSignal::new(VimPrefixState::default());
    let prefix_timer = StoredValue::new_local(Option::<TimeoutHandle>::None);

    let zoom_pct = RwSignal::new(100u32);
    let page_img_src = RwSignal::new(String::new());
    let page_img_loading = RwSignal::new(false);
    let exporting = RwSignal::new(false);
    let show_english = RwSignal::new(false);
    let show_details = RwSignal::new(false);
    let show_export_menu = RwSignal::new(false);
    let show_share_popover = RwSignal::new(false);
    let share_url_input = RwSignal::new(String::new());
    let share_include_page = RwSignal::new(true);
    let share_include_block = RwSignal::new(false);
    let importing_state = RwSignal::new(false);
    let attaching_pdf = RwSignal::new(false);
    let attach_cors_url = RwSignal::new(Option::<(String, String)>::None);
    let show_search = RwSignal::new(false);
    let mobile_pane = RwSignal::new("both");
    let focus_mode = RwSignal::new(false);

    // Focus / full-screen mode: hide global chrome via `<html data-focus-mode>` and request
    // native browser fullscreen when available (Android Chrome, desktop). iOS Safari ignores
    // the Fullscreen API on non-video elements, so the CSS focus layout still applies there.
    Effect::new(move |_| {
        let on = focus_mode.get();
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let Some(root) = doc.document_element() else {
            return;
        };
        if on {
            let _ = root.set_attribute("data-focus-mode", "true");
            if doc.fullscreen_element().is_none() {
                let _ = root.request_fullscreen();
            }
        } else {
            let _ = root.remove_attribute("data-focus-mode");
            if doc.fullscreen_element().is_some() {
                doc.exit_fullscreen();
            }
        }
    });
    on_cleanup(move || {
        if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
            if let Some(root) = doc.document_element() {
                let _ = root.remove_attribute("data-focus-mode");
            }
            if doc.fullscreen_element().is_some() {
                doc.exit_fullscreen();
            }
        }
    });
    let show_issue_report = RwSignal::new(false);
    let issue_report_block_id = RwSignal::new(Option::<String>::None);
    let doc_search_query = RwSignal::new(String::new());
    let doc_search_idx = RwSignal::new(0usize);
    let search_case = RwSignal::new(false);
    let search_word = RwSignal::new(false);
    let search_regex = RwSignal::new(false);
    let search_fuzzy = RwSignal::new(false);
    let doc_search_ref = NodeRef::<leptos::html::Input>::new();
    let focus_search_pending = RwSignal::new(false);

    // Inline-editable document metadata signals
    let doc_title = RwSignal::new(String::new());
    let editing_title = RwSignal::new(false);
    let doc_domain = RwSignal::new("private".to_string());
    let doc_status = RwSignal::new("ingested".to_string());
    let doc_tags = RwSignal::new(Vec::<String>::new());
    let new_tag = RwSignal::new(String::new());
    let doc_notes = RwSignal::new(String::new());
    let last_saved_notes = RwSignal::new(String::new());

    let admin_token_ctx = use_context::<crate::AdminTokenSignal>();
    let can_edit = move || {
        !app_config.get().public_corpus
            || admin_token_ctx
                .map(|sig| sig.0.get().is_some())
                .unwrap_or_else(|| api::get_admin_token().is_some())
    };

    // Sync jump-to-page input whenever current_page changes
    Effect::new(move |_| {
        page_jump_input.set(current_page.get().to_string());
    });

    // Focus the in-document fuzzy search input when opened via `/` or button (no loop!)
    Effect::new(move |_| {
        if show_search.get()
            && focus_search_pending.get()
            && let Some(el) = doc_search_ref.get()
        {
            let _ = el.focus();
            el.select();
            focus_search_pending.set(false);
        }
    });

    // Live client-side Wasm search across ALL pages of the open document (compiled once per query/options)
    let doc_search_result = Memo::new(move |_| {
        let q = doc_search_query.get();
        let opts = SearchOptions {
            fuzzy: search_fuzzy.get(),
            regex: search_regex.get(),
            case_sensitive: search_case.get(),
            whole_word: search_word.get(),
        };
        let compiled = match CompiledSearchQuery::compile(&q, opts) {
            Ok(Some(c)) => c,
            Ok(None) => return (Vec::<DocSearchHit>::new(), Option::<String>::None),
            Err(err) => return (Vec::<DocSearchHit>::new(), Some(err)),
        };
        let mut hits: Vec<DocSearchHit> = detail.with(|maybe| {
            let Some(doc) = maybe.as_ref() else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for p in &doc.pages {
                for b in &p.blocks {
                    if let Some(m) =
                        compiled.match_block(&b.current_unicode_text, b.english_text.as_deref())
                    {
                        out.push(DocSearchHit {
                            page_number: p.page.page_number,
                            block_id: b.id.clone(),
                            snippet: b.current_unicode_text.clone(),
                            score: m.score,
                            kind: m.kind,
                        });
                    }
                }
            }
            out
        });
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.page_number.cmp(&b.page_number))
        });
        (hits, None)
    });

    let doc_search_hits = Memo::new(move |_| doc_search_result.get().0);
    let doc_search_error = Memo::new(move |_| doc_search_result.get().1);

    let matched_block_ids = Memo::new(move |_| {
        doc_search_hits
            .get()
            .into_iter()
            .map(|h| h.block_id)
            .collect::<std::collections::HashSet<String>>()
    });

    // Prominent Modified-Blocks tracking across the entire document
    let show_modified_highlights = RwSignal::new(true);

    let modified_blocks = Memo::new(move |_| {
        detail.with(|d| {
            let mut out: Vec<(usize, String, String, String)> = Vec::new();
            let Some(doc) = d.as_ref() else {
                return out;
            };
            for p in &doc.pages {
                for b in &p.blocks {
                    if is_block_modified(b) {
                        out.push((
                            p.page.page_number,
                            b.id.clone(),
                            b.transcoded_text.clone(),
                            b.current_unicode_text.clone(),
                        ));
                    }
                }
            }
            out
        })
    });

    let modified_block_ids = Memo::new(move |_| {
        modified_blocks
            .get()
            .into_iter()
            .map(|(_, id, _, _)| id)
            .collect::<std::collections::HashSet<String>>()
    });

    let modified_by_page = Memo::new(move |_| {
        let mut counts: Vec<(usize, usize)> = Vec::new();
        for (pnum, _, _, _) in modified_blocks.get() {
            if let Some(last) = counts.last_mut()
                && last.0 == pnum
            {
                last.1 += 1;
            } else {
                counts.push((pnum, 1));
            }
        }
        counts
    });

    let jump_to_modified_target = move |page_num: usize, block_id: String, open_editor: bool| {
        highlight_sel.set(None);
        current_page.set(page_num);
        active_block_id.set(Some(block_id.clone()));
        if open_editor {
            editing_block_id.set(Some(block_id.clone()));
        } else {
            editing_block_id.set(None);
        }
        let bid = block_id;
        let _ = set_timeout_with_handle(
            move || {
                if let Some(doc_dom) = web_sys::window().and_then(|w| w.document())
                    && let Ok(Some(el)) =
                        doc_dom.query_selector(&format!("[data-block-id=\"{bid}\"]"))
                {
                    el.scroll_into_view();
                }
            },
            std::time::Duration::from_millis(45),
        );
    };

    let step_modified_block = move |delta: isize| {
        let mods = modified_blocks.get_untracked();
        if mods.is_empty() {
            toast.set(Some("No modified blocks in this document yet".to_string()));
            return;
        }
        let cur_id = active_block_id.get_untracked();
        let cur_idx = cur_id
            .as_deref()
            .and_then(|cid| mods.iter().position(|(_, id, _, _)| id == cid));
        let len = mods.len() as isize;
        let next_idx = match cur_idx {
            Some(i) => (i as isize + delta).rem_euclid(len) as usize,
            None => {
                if delta >= 0 {
                    0
                } else {
                    mods.len() - 1
                }
            }
        };
        let (pnum, bid, _, _) = mods[next_idx].clone();
        jump_to_modified_target(pnum, bid, false);
    };

    let jump_to_search_hit = move |idx: usize| {
        let hits = doc_search_hits.get_untracked();
        if hits.is_empty() {
            return;
        }
        let wrapped = idx % hits.len();
        doc_search_idx.set(wrapped);
        let target = &hits[wrapped];
        highlight_sel.set(None);
        editing_block_id.set(None);
        current_page.set(target.page_number);
        active_block_id.set(Some(target.block_id.clone()));
        let bid = target.block_id.clone();
        // Scroll matching block into view after page renders
        let _ = set_timeout_with_handle(
            move || {
                if let Some(doc_dom) = web_sys::window().and_then(|w| w.document())
                    && let Ok(Some(el)) =
                        doc_dom.query_selector(&format!("[data-block-id=\"{bid}\"]"))
                {
                    el.scroll_into_view();
                }
            },
            std::time::Duration::from_millis(40),
        );
    };

    // Helper to navigate to a page cleanly
    let go_to_page = move |target: usize| {
        let max_pages = detail
            .with_untracked(|d| d.as_ref().map(|doc| doc.document.page_count.max(1)))
            .unwrap_or(1);
        let clamped = target.clamp(1, max_pages);
        highlight_sel.set(None);
        editing_block_id.set(None);
        current_page.set(clamped);
        let first_block = detail.with_untracked(|d| {
            d.as_ref()
                .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == clamped))
                .and_then(|p| p.blocks.first())
                .map(|b| b.id.clone())
        });
        active_block_id.set(first_block);
    };

    let load_doc = move |id: String, initial_page: Option<usize>, initial_block: Option<String>| {
        if id.is_empty() {
            return;
        }
        let req_id = load_doc_seq.get_value().wrapping_add(1);
        load_doc_seq.set_value(req_id);
        // Reset per-document transient UI state so switching /doc/A -> /doc/B never leaks state
        loading.set(true);
        detail.set(None);
        page_img_src.set(String::new());
        page_img_loading.set(false);
        highlight_sel.set(None);
        editing_block_id.set(None);
        editing_title.set(false);
        show_export_menu.set(false);
        show_share_popover.set(false);
        attach_cors_url.set(None);
        show_issue_report.set(false);
        issue_report_block_id.set(None);
        current_page.set(1);
        active_block_id.set(None);

        spawn_local(async move {
            let res = api::fetch_document(&id).await;
            if load_doc_seq.get_value() != req_id {
                return;
            }
            match res {
                Ok(d) => {
                    let max_pages = d.document.page_count.max(1);
                    let target_page = initial_page.unwrap_or(1).clamp(1, max_pages);
                    doc_title.set(d.document.filename.clone());
                    doc_domain.set(d.document.domain_tag.as_str().to_string());
                    doc_status.set(d.document.status.clone());
                    doc_tags.set(d.document.tags.clone());
                    doc_notes.set(d.document.notes.clone());
                    last_saved_notes.set(d.document.notes.clone());
                    share_url_input.set(d.document.source_url.clone().unwrap_or_default());
                    current_page.set(target_page);

                    let page_blocks = d
                        .pages
                        .iter()
                        .find(|p| p.page.page_number == target_page)
                        .map(|p| p.blocks.as_slice())
                        .unwrap_or(&[]);
                    let resolved_block = initial_block
                        .as_deref()
                        .and_then(|req_blk| {
                            if page_blocks.iter().any(|b| b.id == req_blk) {
                                return Some(req_blk.to_string());
                            }
                            if let Ok(one_based) = req_blk.parse::<usize>()
                                && one_based >= 1
                            {
                                return page_blocks
                                    .iter()
                                    .find(|b| b.block_order + 1 == one_based)
                                    .or_else(|| page_blocks.get(one_based - 1))
                                    .map(|b| b.id.clone());
                            }
                            None
                        })
                        .or_else(|| initial_block.clone())
                        .or_else(|| page_blocks.first().map(|b| b.id.clone()));
                    let scroll_target = initial_block.as_ref().and(resolved_block.clone());
                    active_block_id.set(resolved_block);
                    detail.set(Some(d));
                    if let Some(bid) = scroll_target {
                        let _ = set_timeout_with_handle(
                            move || {
                                if let Some(doc_dom) = web_sys::window().and_then(|w| w.document())
                                    && let Ok(Some(el)) =
                                        doc_dom.query_selector(&format!("[data-block-id=\"{bid}\"]"))
                                {
                                    el.scroll_into_view();
                                }
                            },
                            std::time::Duration::from_millis(60),
                        );
                    }
                }
                Err(e) => toast.set(Some(format!("Failed to load document: {e}"))),
            }
            loading.set(false);
        });
    };

    Effect::new(move |_| {
        let id = doc_id();
        let q = query.read_untracked();
        let q_page = q.get("page").and_then(|v| v.parse::<usize>().ok());
        let q_block = q.get("block");
        load_doc(id, q_page, q_block);
    });

    let dispatch_block_cmd = move |block_id: String, action: &'static str| {
        let next_seq = cmd_seq.get_value().wrapping_add(1);
        cmd_seq.set_value(next_seq);
        block_cmd.set(Some((next_seq, block_id, action)));
    };

    let scroll_block_into_view = move |id: &str| {
        if let Some(doc_dom) = web_sys::window().and_then(|w| w.document())
            && let Ok(Some(el)) = doc_dom.query_selector(&format!("[data-block-id=\"{id}\"]"))
        {
            el.scroll_into_view();
        }
    };

    let step_block = move |delta: isize| {
        let pnum = current_page.get_untracked();
        let ids: Vec<String> = detail.with_untracked(|d| {
            d.as_ref()
                .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                .map(|p| p.blocks.iter().map(|b| b.id.clone()).collect())
                .unwrap_or_default()
        });
        if ids.is_empty() {
            return;
        }
        let cur_idx = active_block_id
            .get_untracked()
            .and_then(|cid| ids.iter().position(|x| x == &cid));
        let Some(next_idx) = step_index(cur_idx, ids.len(), delta) else {
            return;
        };
        let target_id = ids[next_idx].clone();
        highlight_sel.set(None);
        active_block_id.set(Some(target_id.clone()));
        scroll_block_into_view(&target_id);
    };

    let goto_block_1based = move |one_based: Option<usize>, default_last: bool| {
        let pnum = current_page.get_untracked();
        let target_id = detail.with_untracked(|d| {
            let blocks = &d
                .as_ref()?
                .pages
                .iter()
                .find(|p| p.page.page_number == pnum)?
                .blocks;
            let idx = match one_based {
                Some(n) => goto_1based_index(blocks.len(), n)?,
                None if default_last => blocks.len().checked_sub(1)?,
                None => 0,
            };
            blocks.get(idx).map(|b| b.id.clone())
        });
        if let Some(id) = target_id {
            highlight_sel.set(None);
            active_block_id.set(Some(id.clone()));
            scroll_block_into_view(&id);
        }
    };

    // Full Vim Normal-Mode keyboard shortcuts for rapid page & block review:
    //   [N]j/[N]k/↓/↑ = move N blocks (e.g. 5j, 10k) | [N]gg/[N]G = first/last or Nth block
    //   [N]h/[N]l/←/→/[/]/PgUp/PgDn = prev/next N pages | [N]H/[N]L = first/last or Nth page | : = jump to page
    //   i/e/Enter = edit block | a = edit + Romanized bar | v/Space = verify & advance
    //   V = toggle approve page | r/o/t/f = AI fix / Vision OCR / Translate / Raw font
    //   y/Y = yank block / page | m = Romanized↔Unicode | E = English | [N]+/[N]-/z = zoom
    let key_handle = window_event_listener(ev::keydown, move |ev| {
        if ev.key() == "Escape" {
            if let Some(t) = prefix_timer.get_value() {
                t.clear();
                prefix_timer.set_value(None);
            }
            if vim_prefix.get_untracked().is_active() {
                vim_prefix.set(VimPrefixState::default());
                return;
            }
            if show_issue_report.get_untracked() {
                show_issue_report.set(false);
                return;
            }
            if editing_title.get_untracked() {
                editing_title.set(false);
                return;
            }
            if editing_block_id.get_untracked().is_some() {
                editing_block_id.set(None);
                return;
            }
            if highlight_sel.get_untracked().is_some() {
                highlight_sel.set(None);
                return;
            }
            if show_share_popover.get_untracked() {
                show_share_popover.set(false);
                return;
            }
            if show_export_menu.get_untracked() {
                show_export_menu.set(false);
                return;
            }
            if show_search.get_untracked() {
                show_search.set(false);
                doc_search_query.set(String::new());
                return;
            }
            return;
        }
        if show_issue_report.get_untracked()
            || editing_block_id.get_untracked().is_some()
            || a11y::is_any_dialog_open()
        {
            return;
        }
        // Standard Cmd+F / Ctrl+F opens cross-page PDF Find instead of single-page browser find
        if (ev.meta_key() || ev.ctrl_key())
            && !ev.alt_key()
            && ev.key().eq_ignore_ascii_case("f")
        {
            ev.prevent_default();
            show_search.set(true);
            focus_search_pending.set(true);
            return;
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

        let key = ev.key();
        if matches!(key.as_str(), "Enter" | " ") && a11y::is_interactive_target(&ev) {
            return;
        }
        let mut st = vim_prefix.get_untracked();
        let step = st.feed_key(&key);
        vim_prefix.set(st);

        // Reset/arm inactivity timer whenever a count or `g` prefix is active
        if let Some(t) = prefix_timer.get_value() {
            t.clear();
            prefix_timer.set_value(None);
        }
        if st.is_active() {
            let timeout_ms = if st.pending_g { 800 } else { 1500 };
            if let Ok(h) = set_timeout_with_handle(
                move || vim_prefix.set(VimPrefixState::default()),
                std::time::Duration::from_millis(timeout_ms),
            ) {
                prefix_timer.set_value(Some(h));
            }
        }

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
                ev.prevent_default();
                goto_block_1based(count, false);
                return;
            }
            VimPrefixStep::Execute { count } => count,
        };
        let n = count_opt.unwrap_or(1);

        let max_p = detail
            .with_untracked(|d| d.as_ref().map(|doc| doc.document.page_count.max(1)))
            .unwrap_or(1);

        match key.as_str() {
            // Block movement (`5j`, `10k`, `G`, `12G`)
            "j" | "ArrowDown" => {
                ev.prevent_default();
                step_block(n as isize);
            }
            "k" | "ArrowUp" => {
                ev.prevent_default();
                step_block(-(n as isize));
            }
            "G" => {
                ev.prevent_default();
                goto_block_1based(count_opt, true);
            }
            // Page movement (`3h`, `5l`, `H`, `15L`)
            "h" | "ArrowLeft" | "PageUp" | "[" => {
                let cur = current_page.get_untracked();
                if cur > 1 {
                    ev.prevent_default();
                    go_to_page(cur.saturating_sub(n).max(1));
                }
            }
            "l" | "ArrowRight" | "PageDown" | "]" => {
                let cur = current_page.get_untracked();
                if cur < max_p {
                    ev.prevent_default();
                    go_to_page((cur + n).min(max_p));
                }
            }
            "H" => {
                ev.prevent_default();
                go_to_page(count_opt.unwrap_or(1).clamp(1, max_p));
            }
            "L" => {
                ev.prevent_default();
                go_to_page(count_opt.unwrap_or(max_p).clamp(1, max_p));
            }
            ":" => {
                ev.prevent_default();
                if let Some(inp) = page_jump_ref.get() {
                    let _ = inp.focus();
                    inp.select();
                }
            }
            // Vim `/` opens & focuses in-document search; `[N]n`/`[N]N` step hits
            "/" => {
                ev.prevent_default();
                show_search.set(true);
                focus_search_pending.set(true);
            }
            "n" => {
                let len = doc_search_hits.get_untracked().len();
                if let Some(next) = step_wrapped(doc_search_idx.get_untracked(), len, n, true) {
                    ev.prevent_default();
                    jump_to_search_hit(next);
                }
            }
            "N" => {
                let len = doc_search_hits.get_untracked().len();
                if let Some(prev) = step_wrapped(doc_search_idx.get_untracked(), len, n, false) {
                    ev.prevent_default();
                    jump_to_search_hit(prev);
                }
            }
            // Edit active block
            "i" | "e" | "Enter" => {
                if let Some(bid) = active_block_id.get_untracked() {
                    ev.prevent_default();
                    highlight_sel.set(None);
                    editing_block_id.set(Some(bid.clone()));
                    dispatch_block_cmd(bid, "focus_textarea");
                }
            }
            "a" => {
                if let Some(bid) = active_block_id.get_untracked() {
                    ev.prevent_default();
                    highlight_sel.set(None);
                    input_mode.set(InputMode::Romanized);
                    save_input_mode(InputMode::Romanized);
                    editing_block_id.set(Some(bid.clone()));
                    dispatch_block_cmd(bid, "focus_romanized");
                }
            }
            // Rapid verify active block & advance to next block
            "v" | " " => {
                if let Some(bid) = active_block_id.get_untracked() {
                    ev.prevent_default();
                    dispatch_block_cmd(bid, "verify");
                    step_block(1);
                }
            }
            // Approve / unapprove current page
            "V" => {
                if can_edit()
                    && let Some(id) = detail.with_untracked(|d| d.as_ref().map(|doc| doc.document.id.clone()))
                {
                    ev.prevent_default();
                    let pnum = current_page.get_untracked();
                    let cur_app = detail.with_untracked(|d| {
                        d.as_ref()
                            .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                            .map(|p| p.page.approved)
                            .unwrap_or(false)
                    });
                    let next_val = !cur_app;
                    spawn_local(async move {
                        match api::update_page_approved(&id, pnum, next_val).await {
                            Ok(updated_page) => {
                                detail.update(|maybe| {
                                    if let Some(d) = maybe
                                        && let Some(p) = d.pages.iter_mut().find(|p| p.page.page_number == pnum)
                                    {
                                        p.page = updated_page;
                                    }
                                });
                                toast.set(Some(if next_val {
                                    format!("Page {pnum} approved ✓")
                                } else {
                                    format!("Page {pnum} approval cleared")
                                }));
                            }
                            Err(e) => toast.set(Some(format!("Page update failed: {e}"))),
                        }
                    });
                }
            }
            // AI & inspection shortcuts on active block
            "r" => {
                if can_edit()
                    && let Some(bid) = active_block_id.get_untracked()
                {
                    ev.prevent_default();
                    dispatch_block_cmd(bid, "clean-typos");
                }
            }
            "o" => {
                if can_edit()
                    && let Some(bid) = active_block_id.get_untracked()
                {
                    ev.prevent_default();
                    dispatch_block_cmd(bid, "vision-ocr");
                }
            }
            "t" => {
                if can_edit()
                    && let Some(bid) = active_block_id.get_untracked()
                {
                    ev.prevent_default();
                    dispatch_block_cmd(bid, "translate");
                }
            }
            "f" => {
                if let Some(bid) = active_block_id.get_untracked() {
                    ev.prevent_default();
                    highlight_sel.set(None);
                    editing_block_id.set(Some(bid.clone()));
                    dispatch_block_cmd(bid, "inspect_font");
                }
            }
            // Yank block / page
            "y" => {
                if let Some(bid) = active_block_id.get_untracked()
                    && let Some(txt) = detail.with_untracked(|d| {
                        d.as_ref().and_then(|doc| {
                            doc.pages
                                .iter()
                                .flat_map(|p| &p.blocks)
                                .find(|b| b.id == bid)
                                .map(|b| b.current_unicode_text.clone())
                        })
                    })
                {
                    ev.prevent_default();
                    api::copy_to_clipboard(&txt);
                    toast.set(Some("Yanked active block Unicode".to_string()));
                }
            }
            "Y" => {
                let pnum = current_page.get_untracked();
                if let Some(all) = detail.with_untracked(|d| {
                    d.as_ref()
                        .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                        .map(|p| {
                            p.blocks
                                .iter()
                                .map(|b| b.current_unicode_text.as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                }) {
                    ev.prevent_default();
                    api::copy_to_clipboard(&all);
                    toast.set(Some(format!("Yanked full page {pnum} Unicode")));
                }
            }
            // Toggles & Zoom
            "m" => {
                ev.prevent_default();
                let next = match input_mode.get_untracked() {
                    InputMode::Romanized => InputMode::Unicode,
                    InputMode::Unicode => InputMode::Romanized,
                };
                input_mode.set(next);
                save_input_mode(next);
                toast.set(Some(format!("Input mode: {}", next.as_str())));
            }
            "E" => {
                ev.prevent_default();
                show_english.update(|v| *v = !*v);
            }
            "+" | "=" => {
                ev.prevent_default();
                let step_z = (n as u32).saturating_mul(25);
                zoom_pct.update(|z| *z = z.saturating_add(step_z).min(225));
            }
            "-" => {
                ev.prevent_default();
                let step_z = (n as u32).saturating_mul(25);
                zoom_pct.update(|z| *z = z.saturating_sub(step_z).max(50));
            }
            "z" => {
                ev.prevent_default();
                zoom_pct.set(100);
            }
            _ => {}
        }
    });
    on_cleanup(move || {
        key_handle.remove();
        if let Some(t) = prefix_timer.get_value() {
            t.clear();
            prefix_timer.set_value(None);
        }
    });

    // Close Export / Share popovers on outside click
    let click_handle = window_event_listener(ev::click, move |_| {
        if show_export_menu.get_untracked() {
            show_export_menu.set(false);
        }
        if show_share_popover.get_untracked() {
            show_share_popover.set(false);
        }
    });
    on_cleanup(move || click_handle.remove());

    // Register WebMCP Workbench tools with owner tokens so rapid remounts never delete newer tools
    let mcp_get_owner = webmcp::register_sync_tool_owned(
        "akshar_workbench_get_state",
        "Get current workbench document ID, page number, page count, input mode, active block, and current page block previews.",
        json!({ "type": "object", "properties": {} }),
        move |_| {
            let pnum = current_page.get_untracked();
            let snapshot = detail.with_untracked(|d| {
                d.as_ref().map(|doc| {
                    let blocks: Vec<_> = doc
                        .pages
                        .iter()
                        .find(|p| p.page.page_number == pnum)
                        .map(|p| {
                            p.blocks
                                .iter()
                                .map(|b| {
                                    json!({
                                        "id": b.id,
                                        "text": b.current_unicode_text,
                                        "verification_state": b.verification_state,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({
                        "document_id": doc.document.id,
                        "filename": doc_title.get_untracked(),
                        "current_page": pnum,
                        "page_count": doc.document.page_count,
                        "input_mode": input_mode.get_untracked().as_str(),
                        "active_block_id": active_block_id.get_untracked(),
                        "editing_block_id": editing_block_id.get_untracked(),
                        "highlight": highlight_sel.get_untracked().map(|h| json!({
                            "block_id": h.block_id,
                            "selected_text": h.selected_text,
                            "start_byte": h.start_byte,
                            "end_byte": h.end_byte,
                        })),
                        "block_count": blocks.len(),
                        "blocks": blocks,
                    })
                })
            });
            Ok(snapshot.unwrap_or_else(|| json!({ "loaded": false })))
        },
    );

    let mcp_page_owner = webmcp::register_sync_tool_owned(
        "akshar_workbench_go_to_page",
        "Navigate the workbench viewer to a specific 1-based page number.",
        json!({
            "type": "object",
            "properties": { "page": { "type": "integer", "minimum": 1 } },
            "required": ["page"]
        }),
        move |args| {
            let target = args
                .get("page")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| "Missing integer `page`".to_string())? as usize;
            go_to_page(target);
            Ok(json!({ "current_page": current_page.get_untracked() }))
        },
    );

    let mcp_mode_owner = webmcp::register_sync_tool_owned(
        "akshar_workbench_set_input_mode",
        "Switch workbench keyboard input mode between `romanized` and `unicode`.",
        json!({
            "type": "object",
            "properties": { "mode": { "type": "string", "enum": ["romanized", "unicode"] } },
            "required": ["mode"]
        }),
        move |args| {
            let m = match args.get("mode").and_then(|v| v.as_str()).unwrap_or("") {
                "unicode" => InputMode::Unicode,
                "romanized" => InputMode::Romanized,
                other => return Err(format!("Unsupported mode: {other}")),
            };
            input_mode.set(m);
            save_input_mode(m);
            Ok(json!({ "input_mode": m.as_str() }))
        },
    );

    let mcp_hl_owner = webmcp::register_sync_tool_owned(
        "akshar_workbench_select_highlight",
        "Programmatically highlight a substring within a block on the active page to open the highlight-and-replace bar.",
        json!({
            "type": "object",
            "properties": {
                "block_id": { "type": "string" },
                "substring": { "type": "string" }
            },
            "required": ["block_id", "substring"]
        }),
        move |args| {
            let bid = args
                .get("block_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing `block_id`".to_string())?;
            let sub = args
                .get("substring")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing `substring`".to_string())?;
            let found = detail.with_untracked(|d| {
                d.as_ref().and_then(|doc| {
                    doc.pages.iter().flat_map(|p| &p.blocks).find(|b| b.id == bid).and_then(|b| {
                        let start = b.current_unicode_text.find(sub)?;
                        let end = start + sub.len();
                        Some((start, end))
                    })
                })
            });
            let (start_byte, end_byte) =
                found.ok_or_else(|| format!("Substring `{sub}` not found in block `{bid}`"))?;
            active_block_id.set(Some(bid.to_string()));
            editing_block_id.set(None);
            highlight_sel.set(Some(HighlightSelection {
                block_id: bid.to_string(),
                selected_text: sub.to_string(),
                start_byte,
                end_byte,
            }));
            Ok(json!({
                "highlighted": true,
                "block_id": bid,
                "start_byte": start_byte,
                "end_byte": end_byte,
            }))
        },
    );

    on_cleanup(move || {
        webmcp::unregister_tool_owned("akshar_workbench_get_state", mcp_get_owner);
        webmcp::unregister_tool_owned("akshar_workbench_go_to_page", mcp_page_owner);
        webmcp::unregister_tool_owned("akshar_workbench_set_input_mode", mcp_mode_owner);
        webmcp::unregister_tool_owned("akshar_workbench_select_highlight", mcp_hl_owner);
    });

    // Stable shell memo so block/metadata edits NEVER unmount the toolbar, PDF <img>, or sibling blocks
    let doc_shell = Memo::new(move |_| {
        detail.with(|d| {
            d.as_ref()
                .map(|doc| (doc.document.id.clone(), doc.document.page_count.max(1)))
        })
    });

    let doc_has_pdf = Memo::new(move |_| {
        detail.with(|d| d.as_ref().is_some_and(|doc| doc.document.has_pdf))
    });

    // Resolve active page image src (direct `/api/...` in server mode, cached hayro Blob URL in static-wasm)
    Effect::new(move |_| {
        let shell = doc_shell.get();
        let has_pdf = doc_has_pdf.get();
        let pnum = current_page.get();
        let req_id = page_img_seq.get_value().wrapping_add(1);
        page_img_seq.set_value(req_id);
        let Some((d_id, _)) = shell else {
            page_img_src.set(String::new());
            page_img_loading.set(false);
            return;
        };
        if !has_pdf {
            page_img_src.set(String::new());
            page_img_loading.set(false);
            return;
        }
        if !api::IS_STATIC_WASM {
            page_img_src.set(format!("/api/documents/{d_id}/pages/{pnum}/image"));
            page_img_loading.set(false);
            return;
        }
        // Clear previous page's PNG immediately so stale scans never show under new page bboxes.
        page_img_src.set(String::new());
        page_img_loading.set(true);
        spawn_local(async move {
            let res = api::load_page_image_src(&d_id, pnum).await;
            if page_img_seq.get_value() != req_id {
                return;
            }
            match res {
                Ok(src) => page_img_src.set(src),
                Err(e) => toast.set(Some(format!("Page render failed: {e}"))),
            }
            page_img_loading.set(false);
        });
    });

    // Stable list of block IDs for the current page (only recomputes on page switch or doc load)
    let page_block_ids = Memo::new(move |_| {
        let pnum = current_page.get();
        detail.with(|d| {
            d.as_ref()
                .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                .map(|p| p.blocks.iter().map(|b| b.id.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });

    // Grammar check mode & block filter for flagging impossible/corrupted Devanagari sequences
    let grammar_mode = RwSignal::new(akshar_transcode::GrammarMode::Editorial);
    let grammar_filter = RwSignal::new("all".to_string());

    let page_grammar_reports = Memo::new(move |_| {
        let pnum = current_page.get();
        let mode = grammar_mode.get();
        let mut map = std::collections::HashMap::<String, akshar_transcode::GrammarReport>::new();
        if mode == akshar_transcode::GrammarMode::Off {
            return map;
        }
        detail.with(|d| {
            if let Some(p) = d
                .as_ref()
                .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
            {
                for b in &p.blocks {
                    let rep = akshar_transcode::check_nepali_grammar(&b.current_unicode_text, mode);
                    map.insert(b.id.clone(), rep);
                }
            }
        });
        map
    });

    let grammar_counts = Memo::new(move |_| {
        let total = page_block_ids.get().len();
        let flagged = page_grammar_reports
            .get()
            .values()
            .filter(|r| !r.clean)
            .count();
        (total, flagged, total.saturating_sub(flagged))
    });

    let visible_block_ids = Memo::new(move |_| {
        let ids = page_block_ids.get();
        let filt = grammar_filter.get();
        if grammar_mode.get() == akshar_transcode::GrammarMode::Off || filt == "all" {
            return ids;
        }
        let reports = page_grammar_reports.get();
        ids.into_iter()
            .filter(|id| {
                let is_clean = reports.get(id).is_none_or(|r| r.clean);
                match filt.as_str() {
                    "flagged" => !is_clean,
                    "clean" => is_clean,
                    _ => true,
                }
            })
            .collect::<Vec<_>>()
    });

    let active_page_approved = Memo::new(move |_| {
        let pnum = current_page.get();
        detail.with(|d| {
            d.as_ref()
                .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                .map(|p| p.page.approved)
                .unwrap_or(false)
        })
    });

    let active_page_fonts = Memo::new(move |_| {
        let pnum = current_page.get();
        detail.with(|d| {
            d.as_ref()
                .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                .map(|p| aggregate_document_fonts(&p.page.font_audit))
                .unwrap_or_default()
        })
    });

    let patch_doc_meta = move |req: UpdateDocumentMetaRequest, ok_msg: &'static str| {
        let Some(id) = detail.with_untracked(|d| d.as_ref().map(|doc| doc.document.id.clone()))
        else {
            return;
        };
        spawn_local(async move {
            match api::update_document_meta(&id, &req).await {
                Ok(updated) => {
                    last_saved_notes.set(updated.notes.clone());
                    detail.update(|maybe| {
                        if let Some(d) = maybe {
                            d.document = updated;
                        }
                    });
                    toast.set(Some(ok_msg.to_string()));
                }
                Err(e) => toast.set(Some(format!("Update failed: {e}"))),
            }
        });
    };

    let commit_title = move || {
        editing_title.set(false);
        let trimmed = doc_title.get_untracked().trim().to_string();
        if trimmed.is_empty() {
            if let Some(orig) =
                detail.with_untracked(|d| d.as_ref().map(|doc| doc.document.filename.clone()))
            {
                doc_title.set(orig);
            }
            return;
        }
        doc_title.set(trimmed.clone());
        patch_doc_meta(
            UpdateDocumentMetaRequest {
                filename: Some(trimmed),
                status: None,
                domain_tag: None,
                tags: None,
                notes: None,
                source_url: None,
            },
            "Document title saved",
        );
    };

    let add_tag = move || {
        let t = new_tag.get_untracked().trim().to_string();
        new_tag.set(String::new());
        if t.is_empty() {
            return;
        }
        let mut next = doc_tags.get_untracked();
        if !next.contains(&t) {
            next.push(t);
            doc_tags.set(next.clone());
            patch_doc_meta(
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
        let mut next = doc_tags.get_untracked();
        next.retain(|x| x != &target);
        doc_tags.set(next.clone());
        patch_doc_meta(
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

    let commit_notes = move || {
        let notes = doc_notes.get_untracked();
        if notes == last_saved_notes.get_untracked() {
            return;
        }
        patch_doc_meta(
            UpdateDocumentMetaRequest {
                filename: None,
                status: None,
                domain_tag: None,
                tags: None,
                notes: Some(notes),
                source_url: None,
            },
            "Notes saved",
        );
    };

    let overlay_state_file = move |file: web_sys::File| {
        let Some(target_id) =
            detail.with_untracked(|d| d.as_ref().map(|doc| doc.document.id.clone()))
        else {
            return;
        };
        let keep_page = current_page.get_untracked();
        let keep_block = active_block_id.get_untracked();
        importing_state.set(true);
        spawn_local(async move {
            let text_res = JsFuture::from(file.text())
                .await
                .ok()
                .and_then(|v| v.as_string());
            match text_res {
                Some(raw_json) => match serde_json::from_str::<PortableDocumentState>(&raw_json) {
                    Ok(state) => match api::import_portable_state(&state, Some(&target_id)).await {
                        Ok(updated) => {
                            show_share_popover.set(false);
                            show_export_menu.set(false);
                            toast.set(Some(format!(
                                "Applied .akshar.json state onto {} (revisions preserved)",
                                updated.filename
                            )));
                            load_doc(target_id, Some(keep_page), keep_block);
                        }
                        Err(e) => toast.set(Some(format!("Apply state failed: {e}"))),
                    },
                    Err(e) => toast.set(Some(format!("Invalid .akshar.json file: {e}"))),
                },
                None => toast.set(Some("Failed to read .akshar.json file.".to_string())),
            }
            importing_state.set(false);
        });
    };

    view! {
        <div class="container">
            <Show
                when=move || !loading.get()
                fallback=|| view! {
                    <div class="card" role="status" aria-live="polite" data-testid="workbench-loading">
                        <h1 class="sr-only">"Loading Document Workbench"</h1>
                        "Loading document..."
                    </div>
                }
            >
                {move || match doc_shell.get() {
                    None => view! {
                        <div class="card" data-testid="workbench-not-found">
                            <h1 style="margin: 0 0 0.5rem; font-size: 1.25rem;">"Document not found"</h1>
                            <p>"The requested document could not be loaded."</p>
                            <A href=api::app_route("/") attr:class="btn">"← Back to Library"</A>
                        </div>
                    }.into_any(),
                    Some((d_id, page_count)) => {
                        let d_id_sv = StoredValue::new(d_id.clone());
                        let export_base = format!("/api/documents/{d_id}/export");

                        view! {
                            // Calm Top Toolbar (never unmounts during edits)
                            <div class="card" style="margin-bottom: 0.9rem; padding: 0.7rem 1rem;" data-testid="workbench-toolbar">
                                <div class="row" style="justify-content: space-between;">
                                    <div class="row">
                                        <A href=api::app_route("/") attr:class="btn btn-sm">"← Library"</A>
                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            data-testid="focus-mode-btn"
                                            title="Focus / full-screen mode: hide navigation and toolbars"
                                            aria-pressed=move || if focus_mode.get() { "true" } else { "false" }
                                            on:click=move |_| focus_mode.update(|v| *v = !*v)
                                        >
                                            "⛶ Focus"
                                        </button>

                                        // Click-to-rename Document Title
                                        <h1 style="margin: 0; font-size: 1.05rem; font-weight: 700; display: inline-flex; align-items: center;">
                                            <Show
                                                when=move || editing_title.get()
                                                fallback=move || view! {
                                                    <button
                                                        type="button"
                                                        class="inline-edit-trigger"
                                                        data-testid="doc-title-btn"
                                                        aria-label=move || format!("Rename document: {}", doc_title.get())
                                                        style="font-size: 1.05rem; font-weight: 700;"
                                                        title="Click to rename document"
                                                        disabled=move || !can_edit()
                                                        on:click=move |_| {
                                                            if can_edit() {
                                                                editing_title.set(true);
                                                            }
                                                        }
                                                    >
                                                        <span>{move || doc_title.get()}</span>
                                                        <Show when=can_edit>
                                                            <span class="inline-edit-icon" aria-hidden="true">"✎"</span>
                                                        </Show>
                                                    </button>
                                                }
                                            >
                                                <div class="row" style="gap: 0.35rem;">
                                                    <input
                                                        type="text"
                                                        class="input"
                                                        data-testid="doc-title-input"
                                                        aria-label="Document title"
                                                        style="width: 260px; padding: 0.25rem 0.5rem; font-size: 0.95rem; font-weight: 600;"
                                                        prop:value=move || doc_title.get()
                                                        on:input=move |ev| doc_title.set(api::event_target_value(&ev))
                                                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                            if ev.key() == "Enter" {
                                                                ev.prevent_default();
                                                                commit_title();
                                                            } else if ev.key() == "Escape" {
                                                                if let Some(orig) = detail.with_untracked(|d| d.as_ref().map(|doc| doc.document.filename.clone())) {
                                                                    doc_title.set(orig);
                                                                }
                                                                editing_title.set(false);
                                                            }
                                                        }
                                                    />
                                                    <button type="button" class="btn btn-sm btn-primary" data-testid="doc-title-save" on:click=move |_| commit_title()>"Save"</button>
                                                    <button type="button" class="btn btn-sm" aria-label="Cancel renaming document" on:click=move |_| editing_title.set(false)><span aria-hidden="true">"✕"</span></button>
                                                </div>
                                            </Show>
                                        </h1>

                                        // Page Switcher (FIXED: closure comparisons wrapped in `{...}` so RSTML never truncates `<button>`)
                                        <div class="row" style="gap: 0.25rem; margin-left: 0.25rem;" data-testid="page-switcher">
                                            <button
                                                type="button"
                                                class="btn btn-sm"
                                                data-testid="page-prev-btn"
                                                aria-label="Previous page"
                                                title="Previous page (Left Arrow)"
                                                disabled={move || current_page.get() <= 1}
                                                on:click=move |_| {
                                                    let cur = current_page.get_untracked();
                                                    if cur > 1 {
                                                        go_to_page(cur - 1);
                                                    }
                                                }
                                            >
                                                <span aria-hidden="true">"◀"</span>
                                            </button>
                                            <span
                                                role="status"
                                                aria-live="polite"
                                                data-testid="page-indicator"
                                                style="font-size: 0.82rem; font-weight: 600; padding: 0 0.2rem;"
                                            >
                                                {move || format!("p. {}/{}", current_page.get(), page_count)}
                                            </span>
                                            <input
                                                node_ref=page_jump_ref
                                                type="number"
                                                min="1"
                                                max=page_count.to_string()
                                                class="input"
                                                data-testid="page-jump-input"
                                                aria-label="Jump to page"
                                                title="Jump to page number (Vim: :)"
                                                style="width: 56px; padding: 0.16rem 0.35rem; font-size: 0.78rem; text-align: center;"
                                                prop:value=move || page_jump_input.get()
                                                on:input=move |ev| page_jump_input.set(api::event_target_value(&ev))
                                                on:change=move |_| {
                                                    if let Ok(n) = page_jump_input.get_untracked().trim().parse::<usize>() {
                                                        go_to_page(n);
                                                    } else {
                                                        page_jump_input.set(current_page.get_untracked().to_string());
                                                    }
                                                }
                                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                    if ev.key() == "Enter" {
                                                        ev.prevent_default();
                                                        if let Ok(n) = page_jump_input.get_untracked().trim().parse::<usize>() {
                                                            go_to_page(n);
                                                        }
                                                        if let Some(el) = page_jump_ref.get() {
                                                            let _ = el.blur();
                                                        }
                                                    } else if ev.key() == "Escape" {
                                                        page_jump_input.set(current_page.get_untracked().to_string());
                                                        if let Some(el) = page_jump_ref.get() {
                                                            let _ = el.blur();
                                                        }
                                                    }
                                                }
                                            />
                                            <button
                                                type="button"
                                                class="btn btn-sm"
                                                data-testid="page-next-btn"
                                                aria-label="Next page"
                                                title="Next page (Right Arrow)"
                                                disabled={move || current_page.get() >= page_count}
                                                on:click=move |_| {
                                                    let cur = current_page.get_untracked();
                                                    if cur < page_count {
                                                        go_to_page(cur + 1);
                                                    }
                                                }
                                            >
                                                <span aria-hidden="true">"▶"</span>
                                            </button>
                                        </div>
                                    </div>

                                    // Center/Right: Input Mode Segmented Toggle + Minimal Actions
                                    <div class="row">
                                        <div class="segmented" role="group" aria-label="Text input mode" title="Choose how you type when editing highlighted text">
                                            <button
                                                type="button"
                                                data-testid="mode-romanized-btn"
                                                aria-pressed=move || if input_mode.get() == InputMode::Romanized { "true" } else { "false" }
                                                class=move || if input_mode.get() == InputMode::Romanized { "active" } else { "" }
                                                on:click=move |_| {
                                                    input_mode.set(InputMode::Romanized);
                                                    save_input_mode(InputMode::Romanized);
                                                }
                                            >
                                                "Romanized (a → अ)"
                                            </button>
                                            <button
                                                type="button"
                                                data-testid="mode-unicode-btn"
                                                aria-pressed=move || if input_mode.get() == InputMode::Unicode { "true" } else { "false" }
                                                class=move || if input_mode.get() == InputMode::Unicode { "active" } else { "" }
                                                on:click=move |_| {
                                                    input_mode.set(InputMode::Unicode);
                                                    save_input_mode(InputMode::Unicode);
                                                }
                                            >
                                                "Unicode (ने)"
                                            </button>
                                        </div>

                                        <button
                                            type="button"
                                            class=move || if show_search.get() { "btn btn-sm btn-primary" } else { "btn btn-sm" }
                                            aria-pressed=move || if show_search.get() { "true" } else { "false" }
                                            data-testid="toggle-doc-search-btn"
                                            title="Find across all pages (/ or Ctrl/Cmd+F)"
                                            on:click=move |_| {
                                                let next = !show_search.get_untracked();
                                                show_search.set(next);
                                                if next {
                                                    focus_search_pending.set(true);
                                                } else {
                                                    doc_search_query.set(String::new());
                                                }
                                            }
                                        >
                                            <span aria-hidden="true">"⌕ "</span>"Find (/)"
                                        </button>

                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            aria-pressed=move || if show_english.get() { "true" } else { "false" }
                                            data-testid="toggle-english-btn"
                                            on:click=move |_| show_english.update(|v| *v = !*v)
                                        >
                                            {move || if show_english.get() { "Hide EN" } else { "English" }}
                                        </button>

                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            aria-pressed=move || if show_details.get() { "true" } else { "false" }
                                            aria-expanded=move || if show_details.get() { "true" } else { "false" }
                                            data-testid="toggle-details-btn"
                                            on:click=move |_| show_details.update(|v| *v = !*v)
                                        >
                                            {move || if show_details.get() { "Details ▴" } else { "Details ▾" }}
                                        </button>

                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            data-testid="workbench-report-issue-btn"
                                            title="Report a rendering or transcoding issue with local screenshot redaction"
                                            on:click=move |_| {
                                                issue_report_block_id.set(active_block_id.get_untracked());
                                                show_issue_report.set(true);
                                            }
                                        >
                                            <span aria-hidden="true">"⚑ "</span>"Report Issue"
                                        </button>

                                        // CyberChef-style Share Link + Portable .akshar.json Popover
                                        <div
                                            class="dropdown-wrap"
                                            on:click=move |ev: web_sys::MouseEvent| ev.stop_propagation()
                                        >
                                            <button
                                                type="button"
                                                class=move || if show_share_popover.get() { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                                data-testid="share-menu-btn"
                                                title="Generate a CyberChef-style #pdf=... share link or export/load .akshar.json edited state"
                                                on:click=move |_| {
                                                    show_export_menu.set(false);
                                                    show_share_popover.update(|v| *v = !*v);
                                                }
                                            >
                                                "🔗 Share"
                                            </button>
                                            <Show when=move || show_share_popover.get()>
                                                <div
                                                    class="dropdown-menu share-popover"
                                                    data-testid="share-popover"
                                                >
                                                    <div style="font-size: 0.84rem; font-weight: 700; margin-bottom: 0.25rem;">
                                                        "Shareable Deep-Link (#pdf=...)"
                                                    </div>
                                                    <div style="font-size: 0.74rem; color: var(--ink-muted); margin-bottom: 0.45rem; line-height: 1.4;">
                                                        "Paste any public PDF URL to generate a CyberChef-style link that opens directly to this page."
                                                    </div>

                                                    <div class="row" style="gap: 0.35rem; margin-bottom: 0.45rem; flex-wrap: nowrap;">
                                                        <input
                                                            type="url"
                                                            class="input mono"
                                                            style="flex: 1; padding: 0.3rem 0.5rem; font-size: 0.76rem;"
                                                            data-testid="share-source-url-input"
                                                            aria-label="Public source PDF URL"
                                                            placeholder="https://www.moljpa.gov.np/public/uploads/...pdf"
                                                            prop:value=move || share_url_input.get()
                                                            on:input=move |ev| share_url_input.set(api::event_target_value(&ev))
                                                        />
                                                        <Show when=can_edit>
                                                            <button
                                                                type="button"
                                                                class="btn btn-sm"
                                                                style="width: auto; white-space: nowrap;"
                                                                data-testid="share-save-url-btn"
                                                                on:click=move |_| {
                                                                    let raw = share_url_input.get_untracked();
                                                                    let trimmed = raw.trim().to_string();
                                                                    if !trimmed.is_empty()
                                                                        && let Err(e) = share_state::validate_public_pdf_url(&trimmed)
                                                                    {
                                                                        toast.set(Some(e));
                                                                        return;
                                                                    }
                                                                    patch_doc_meta(
                                                                        UpdateDocumentMetaRequest {
                                                                            filename: None,
                                                                            status: None,
                                                                            domain_tag: None,
                                                                            tags: None,
                                                                            notes: None,
                                                                            source_url: Some(trimmed),
                                                                        },
                                                                        "Source PDF URL saved",
                                                                    );
                                                                }
                                                            >
                                                                "Save URL"
                                                            </button>
                                                        </Show>
                                                    </div>

                                                    <div class="row" style="gap: 0.7rem; margin-bottom: 0.45rem; font-size: 0.76rem;">
                                                        <label class="issue-inline-check">
                                                            <input
                                                                type="checkbox"
                                                                prop:checked=move || share_include_page.get()
                                                                on:change=move |ev| {
                                                                    if let Some(t) = ev.target()
                                                                        && let Ok(inp) = t.dyn_into::<web_sys::HtmlInputElement>()
                                                                    {
                                                                        share_include_page.set(inp.checked());
                                                                    }
                                                                }
                                                            />
                                                            <span>{move || format!("Include page (&page={})", current_page.get())}</span>
                                                        </label>
                                                        <label class="issue-inline-check">
                                                            <input
                                                                type="checkbox"
                                                                prop:checked=move || share_include_block.get()
                                                                on:change=move |ev| {
                                                                    if let Some(t) = ev.target()
                                                                        && let Ok(inp) = t.dyn_into::<web_sys::HtmlInputElement>()
                                                                    {
                                                                        share_include_block.set(inp.checked());
                                                                    }
                                                                }
                                                            />
                                                            <span>"Include active block"</span>
                                                        </label>
                                                    </div>

                                                    {move || {
                                                        let raw = share_url_input.get();
                                                        let active_block_num = if share_include_block.get() {
                                                            let cur_bid = active_block_id.get();
                                                            let pnum = current_page.get();
                                                            cur_bid.and_then(|bid| {
                                                                detail.with(|d| {
                                                                    d.as_ref()
                                                                        .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                                                                        .and_then(|p| p.blocks.iter().find(|b| b.id == bid))
                                                                        .map(|b| b.block_order + 1)
                                                                })
                                                            })
                                                        } else {
                                                            None
                                                        };
                                                        let page_opt = share_include_page.get().then(|| current_page.get());
                                                        match share_state::validate_public_pdf_url(&raw) {
                                                            Ok(valid_url) => {
                                                                let share_url = share_state::build_share_url(
                                                                    &api::current_app_base_url(),
                                                                    &valid_url,
                                                                    page_opt,
                                                                    active_block_num,
                                                                );
                                                                let copy_url = share_url.clone();
                                                                view! {
                                                                    <div class="share-url-box" data-testid="share-url-preview">
                                                                        {share_url}
                                                                    </div>
                                                                    <button
                                                                        type="button"
                                                                        class="btn btn-sm btn-primary"
                                                                        style="margin-top: 0.35rem; justify-content: center;"
                                                                        data-testid="share-copy-link-btn"
                                                                        on:click=move |_| {
                                                                            api::copy_to_clipboard(&copy_url);
                                                                            toast.set(Some("Copied CyberChef-style share link to clipboard!".to_string()));
                                                                        }
                                                                    >
                                                                        "📋 Copy Share Link"
                                                                    </button>
                                                                }.into_any()
                                                            }
                                                            Err(_) => view! {
                                                                <div style="font-size: 0.74rem; color: var(--ink-muted); padding: 0.35rem 0.45rem; background: var(--surface-muted); border-radius: 6px;">
                                                                    "Enter a valid public http(s):// PDF URL above to generate a 1-click share link."
                                                                </div>
                                                            }.into_any(),
                                                        }
                                                    }}

                                                    <div style="border-top: 1px solid var(--border); margin: 0.6rem 0 0.5rem;"></div>

                                                    <div style="font-size: 0.8rem; font-weight: 700; margin-bottom: 0.35rem;">
                                                        "Portable Edited State (.akshar.json)"
                                                    </div>
                                                    <div class="row" style="gap: 0.35rem; flex-wrap: wrap;">
                                                        <button
                                                            type="button"
                                                            class="btn btn-sm btn-emerald"
                                                            style="width: auto;"
                                                            data-testid="share-export-state-btn"
                                                            disabled=move || exporting.get()
                                                            on:click=move |_| {
                                                                let id = d_id_sv.get_value();
                                                                exporting.set(true);
                                                                spawn_local(async move {
                                                                    match api::export_portable_state(&id).await {
                                                                        Ok(fname) => toast.set(Some(format!("Exported {fname}"))),
                                                                        Err(e) => toast.set(Some(format!("State export failed: {e}"))),
                                                                    }
                                                                    exporting.set(false);
                                                                });
                                                            }
                                                        >
                                                            "⬇ Export State (.akshar.json)"
                                                        </button>
                                                        <Show when=can_edit>
                                                            <label
                                                                class="btn btn-sm"
                                                                style="cursor: pointer; width: auto;"
                                                                data-testid="share-load-state-btn"
                                                                title="Overlay edits from an exported .akshar.json file onto this open document"
                                                            >
                                                                {move || if importing_state.get() { "Applying..." } else { "⬆ Load State JSON" }}
                                                                <input
                                                                    type="file"
                                                                    accept=".json,.akshar.json,application/json"
                                                                    style="display: none;"
                                                                    data-testid="share-load-state-input"
                                                                    disabled=move || importing_state.get()
                                                                    on:change=move |ev: web_sys::Event| {
                                                                        if let Some(t) = ev.target()
                                                                            && let Ok(inp) = t.dyn_into::<web_sys::HtmlInputElement>()
                                                                            && let Some(files) = inp.files()
                                                                            && let Some(file) = files.get(0)
                                                                        {
                                                                            overlay_state_file(file);
                                                                            inp.set_value("");
                                                                        }
                                                                    }
                                                                />
                                                            </label>
                                                        </Show>
                                                    </div>
                                                </div>
                                            </Show>
                                        </div>

                                        <div
                                            class="dropdown-wrap"
                                            on:click=move |ev: web_sys::MouseEvent| ev.stop_propagation()
                                        >
                                            <button
                                                type="button"
                                                class="btn btn-sm btn-primary"
                                                aria-haspopup="menu"
                                                aria-expanded=move || if show_export_menu.get() { "true" } else { "false" }
                                                data-testid="export-menu-btn"
                                                on:click=move |_| {
                                                    show_share_popover.set(false);
                                                    show_export_menu.update(|v| *v = !*v);
                                                }
                                            >
                                                "Export "<span aria-hidden="true">"▾"</span>
                                            </button>
                                            <Show when=move || show_export_menu.get()>
                                                <div
                                                    class="dropdown-menu"
                                                    role="menu"
                                                    aria-label="Export document formats"
                                                    data-testid="export-menu"
                                                    on:click=move |_| show_export_menu.set(false)
                                                >
                                                    {if api::IS_STATIC_WASM {
                                                        let items: [(&'static str, &'static str); 8] = [
                                                            ("original-ttf-pdf", "Original-TTF Exact Layout PDF (.pdf)"),
                                                            ("pdf", "Unicode TTF Layout PDF (.pdf)"),
                                                            ("bilingual-pdf", "Bilingual PDF (.pdf)"),
                                                            ("state-json", "Edited State (.akshar.json)"),
                                                            ("md", "Markdown (.md)"),
                                                            ("txt", "Plain Text (.txt)"),
                                                            ("preeti-txt", "Preeti Legacy Text (.txt)"),
                                                            ("json", "Structured JSON (.json)"),
                                                        ];
                                                        items
                                                            .into_iter()
                                                            .map(|(fmt, label)| {
                                                                view! {
                                                                    <button
                                                                        type="button"
                                                                        role="menuitem"
                                                                        data-testid=format!("export-{fmt}-btn")
                                                                        data-export-format=fmt
                                                                        disabled=move || exporting.get()
                                                                        on:click=move |_| {
                                                                            let id = d_id_sv.get_value();
                                                                            exporting.set(true);
                                                                            if fmt.ends_with("pdf") {
                                                                                toast.set(Some("Generating PDF locally in browser...".to_string()));
                                                                            }
                                                                            spawn_local(async move {
                                                                                match api::export_document(&id, fmt).await {
                                                                                    Ok(fname) => {
                                                                                        toast.set(Some(format!("Downloaded {fname}")));
                                                                                    }
                                                                                    Err(e) => {
                                                                                        toast.set(Some(format!("Export failed: {e}")));
                                                                                    }
                                                                                }
                                                                                exporting.set(false);
                                                                            });
                                                                        }
                                                                    >
                                                                        {label}
                                                                    </button>
                                                                }
                                                            })
                                                            .collect_view()
                                                            .into_any()
                                                    } else {
                                                        let state_json_url = format!("/api/documents/{d_id}/state.json");
                                                        view! {
                                                            <a role="menuitem" href=format!("{export_base}?format=original-ttf-pdf") target="_blank">"Original-TTF Exact Layout PDF (.pdf)"</a>
                                                            <a role="menuitem" href=format!("{export_base}?format=pdf") target="_blank">"Unicode TTF Layout PDF (.pdf)"</a>
                                                            <a role="menuitem" href=format!("{export_base}?format=bilingual-pdf") target="_blank">"Bilingual PDF (.pdf)"</a>
                                                            <a role="menuitem" href=state_json_url target="_blank" data-testid="export-state-json-btn">"Edited State (.akshar.json)"</a>
                                                            <a role="menuitem" href=format!("{export_base}?format=md") target="_blank">"Markdown (.md)"</a>
                                                            <a role="menuitem" href=format!("{export_base}?format=txt") target="_blank">"Plain Text (.txt)"</a>
                                                            <a role="menuitem" href=format!("{export_base}?format=preeti-txt") target="_blank">"Preeti Legacy Text (.txt)"</a>
                                                            <a role="menuitem" href=format!("{export_base}?format=json") target="_blank">"Structured JSON (.json)"</a>
                                                        }.into_any()
                                                    }}
                                                </div>
                                            </Show>
                                        </div>
                                    </div>
                                </div>

                                // Collapsible In-Document Standard Find Bar (Exact / Regex / Opt-in Fuzzy)
                                <Show when=move || show_search.get()>
                                    <div class="doc-search-bar" data-testid="workbench-search-bar">
                                        <div class="row" style="gap: 0.4rem;">
                                            <input
                                                node_ref=doc_search_ref
                                                type="text"
                                                class="input"
                                                aria-label="Find text across all pages in document"
                                                style="flex: 1; min-width: 220px; padding: 0.35rem 0.6rem; font-size: 0.9rem;"
                                                data-testid="workbench-search-input"
                                                placeholder=move || {
                                                    if search_regex.get() {
                                                        "Find with Rust regex (e.g. दफा\\s+[०-९0-9]+, 591|५९१)..."
                                                    } else if search_fuzzy.get() {
                                                        "Fuzzy Nepali / Romanized find (samjhauta, bikri, karyalaya)..."
                                                    } else {
                                                        "Find across all pages (exact text, 591 / ५९१)..."
                                                    }
                                                }
                                                prop:value=move || doc_search_query.get()
                                                on:input=move |ev| {
                                                    doc_search_query.set(api::event_target_value(&ev));
                                                    doc_search_idx.set(0);
                                                }
                                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                    if ev.key() == "Enter" {
                                                        ev.prevent_default();
                                                        let len = doc_search_hits.get_untracked().len();
                                                        if len > 0 {
                                                            let cur = doc_search_idx.get_untracked();
                                                            let target = if ev.shift_key() {
                                                                if cur == 0 { len - 1 } else { cur - 1 }
                                                            } else {
                                                                cur % len
                                                            };
                                                            jump_to_search_hit(target);
                                                            doc_search_idx.set((target + 1) % len);
                                                        }
                                                    } else if ev.key() == "Escape" {
                                                        show_search.set(false);
                                                        doc_search_query.set(String::new());
                                                    }
                                                }
                                            />
                                            <div class="find-flags" role="group" aria-label="Find options">
                                                <button
                                                    type="button"
                                                    class=move || if search_case.get() { "find-flag-btn active" } else { "find-flag-btn" }
                                                    data-testid="workbench-search-case"
                                                    aria-label="Match Case"
                                                    title="Match Case"
                                                    aria-pressed=move || if search_case.get() { "true" } else { "false" }
                                                    on:click=move |_| {
                                                        search_case.update(|v| *v = !*v);
                                                        doc_search_idx.set(0);
                                                    }
                                                >
                                                    "Aa"
                                                </button>
                                                <button
                                                    type="button"
                                                    class=move || if search_word.get() { "find-flag-btn active" } else { "find-flag-btn" }
                                                    data-testid="workbench-search-word"
                                                    aria-label="Whole Word"
                                                    title="Whole Word"
                                                    aria-pressed=move || if search_word.get() { "true" } else { "false" }
                                                    on:click=move |_| {
                                                        search_word.update(|v| *v = !*v);
                                                        doc_search_idx.set(0);
                                                    }
                                                >
                                                    "\\b"
                                                </button>
                                                <button
                                                    type="button"
                                                    class=move || if search_regex.get() { "find-flag-btn active" } else { "find-flag-btn" }
                                                    data-testid="workbench-search-regex"
                                                    aria-label="Use Regular Expression"
                                                    title="Use Regular Expression"
                                                    aria-pressed=move || if search_regex.get() { "true" } else { "false" }
                                                    on:click=move |_| {
                                                        let next = !search_regex.get_untracked();
                                                        search_regex.set(next);
                                                        if next {
                                                            search_fuzzy.set(false);
                                                        }
                                                        doc_search_idx.set(0);
                                                    }
                                                >
                                                    ".*"
                                                </button>
                                                <button
                                                    type="button"
                                                    class=move || if search_fuzzy.get() { "find-flag-btn find-flag-fuzzy fuzzy-active" } else { "find-flag-btn find-flag-fuzzy" }
                                                    data-testid="workbench-search-fuzzy"
                                                    aria-label="Fuzzy Nepali and Romanized Search"
                                                    title="Fuzzy Nepali & Romanized Search"
                                                    aria-pressed=move || if search_fuzzy.get() { "true" } else { "false" }
                                                    on:click=move |_| {
                                                        let next = !search_fuzzy.get_untracked();
                                                        search_fuzzy.set(next);
                                                        if next {
                                                            search_regex.set(false);
                                                        }
                                                        doc_search_idx.set(0);
                                                    }
                                                >
                                                    "≈ Fuzzy"
                                                </button>
                                            </div>
                                            <Show when=move || !doc_search_query.get().trim().is_empty() && doc_search_error.get().is_none()>
                                                <span class="badge badge-warn" role="status" aria-live="polite" data-testid="workbench-search-count">
                                                    {move || {
                                                        let n = doc_search_hits.get().len();
                                                        if n == 0 {
                                                            "0 matches".to_string()
                                                        } else {
                                                            let cur = (doc_search_idx.get() % n) + 1;
                                                            format!("{cur} / {n} match(es)")
                                                        }
                                                    }}
                                                </span>
                                                <button
                                                    type="button"
                                                    class="btn btn-sm"
                                                    aria-label="Previous search match"
                                                    title="Previous match (N)"
                                                    disabled=move || doc_search_hits.get().is_empty()
                                                    on:click=move |_| {
                                                        let len = doc_search_hits.get_untracked().len();
                                                        if len > 0 {
                                                            let cur = doc_search_idx.get_untracked();
                                                            let prev = if cur == 0 { len - 1 } else { cur - 1 };
                                                            jump_to_search_hit(prev);
                                                        }
                                                    }
                                                >
                                                    <span aria-hidden="true">"◀"</span>
                                                </button>
                                                <button
                                                    type="button"
                                                    class="btn btn-sm"
                                                    aria-label="Next search match"
                                                    title="Next match (n)"
                                                    disabled=move || doc_search_hits.get().is_empty()
                                                    on:click=move |_| {
                                                        let len = doc_search_hits.get_untracked().len();
                                                        if len > 0 {
                                                            let next = (doc_search_idx.get_untracked() + 1) % len;
                                                            jump_to_search_hit(next);
                                                        }
                                                    }
                                                >
                                                    <span aria-hidden="true">"▶"</span>
                                                </button>
                                            </Show>
                                            <button
                                                type="button"
                                                class="btn btn-sm"
                                                aria-label="Close document search"
                                                on:click=move |_| {
                                                    show_search.set(false);
                                                    doc_search_query.set(String::new());
                                                }
                                            >
                                                <span aria-hidden="true">"✕"</span>
                                            </button>
                                        </div>

                                        // Inline regex syntax error badge (never panics or crashes)
                                        <Show when=move || doc_search_error.get().is_some()>
                                            <div class="search-error-banner" data-testid="workbench-search-error">
                                                <strong>"Invalid regex: "</strong>
                                                <span>{move || doc_search_error.get().unwrap_or_default()}</span>
                                            </div>
                                        </Show>

                                        // 1-click prompt to enable Fuzzy Nepali/Romanized when Exact finds 0 ASCII hits
                                        <Show when=move || {
                                            let q = doc_search_query.get();
                                            !search_fuzzy.get()
                                                && !search_regex.get()
                                                && doc_search_error.get().is_none()
                                                && !q.trim().is_empty()
                                                && q.chars().any(|c| c.is_ascii_alphabetic())
                                                && doc_search_hits.get().is_empty()
                                        }>
                                            <div style="margin-top: 0.4rem;">
                                                <button
                                                    type="button"
                                                    class="try-fuzzy-btn"
                                                    data-testid="workbench-try-fuzzy-btn"
                                                    on:click=move |_| {
                                                        search_fuzzy.set(true);
                                                        doc_search_idx.set(0);
                                                    }
                                                >
                                                    "No exact matches — Try ≈ Fuzzy Nepali/Romanized"
                                                </button>
                                            </div>
                                        </Show>

                                        // Live Romanized preview hint ONLY when Fuzzy mode is ON and user types ASCII
                                        <Show when=move || {
                                            let q = doc_search_query.get();
                                            search_fuzzy.get()
                                                && !q.trim().is_empty()
                                                && q.chars().any(|c| c.is_ascii_alphabetic())
                                        }>
                                            <div style="margin-top: 0.35rem; font-size: 0.78rem; color: var(--ink-muted);">
                                                "Fuzzy Nepali / Romanized · Preview: "
                                                <span class="dev-text" lang="ne" style="font-size: 0.88rem; color: var(--emerald); font-weight: 600;">
                                                    {move || romanized_to_devanagari(&doc_search_query.get())}
                                                </span>
                                            </div>
                                        </Show>

                                        // Clickable cross-page match list
                                        <Show when=move || !doc_search_hits.get().is_empty()>
                                            <div class="doc-search-hits" data-testid="workbench-search-hits">
                                                {move || {
                                                    let cur_active = active_block_id.get();
                                                    doc_search_hits
                                                        .get()
                                                        .into_iter()
                                                        .enumerate()
                                                        .take(35)
                                                        .map(|(idx, hit)| {
                                                            let is_cur = cur_active.as_deref() == Some(hit.block_id.as_str());
                                                            view! {
                                                                <button
                                                                    type="button"
                                                                    data-testid="workbench-search-hit"
                                                                    class=if is_cur { "doc-search-hit current" } else { "doc-search-hit" }
                                                                    on:click=move |_| jump_to_search_hit(idx)
                                                                >
                                                                    <span class="badge">{format!("p.{}", hit.page_number)}</span>
                                                                    <span class="badge badge-blue">{hit.kind.label()}</span>
                                                                    <span class="dev-text" lang="ne" style="font-size: 0.88rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;">
                                                                        {hit.snippet}
                                                                    </span>
                                                                </button>
                                                            }
                                                        })
                                                        .collect_view()
                                                }}
                                            </div>
                                        </Show>
                                    </div>
                                </Show>

                                // Collapsible Details Drawer
                                <Show when=move || show_details.get()>
                                    <div class="meta-strip">
                                        <Show when=can_edit>
                                            <select
                                                class="inline-select"
                                                aria-label="Document domain"
                                                prop:value=move || doc_domain.get()
                                                on:change=move |ev| {
                                                    let d = api::event_target_value(&ev);
                                                    doc_domain.set(d.clone());
                                                    patch_doc_meta(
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
                                                <option value="private">"Domain: Private"</option>
                                                <option value="rajpatra">"Domain: Rajpatra"</option>
                                                <option value="supreme_court_nkp">"Domain: Supreme Court"</option>
                                                <option value="civil_code">"Domain: Civil Code"</option>
                                                <option value="nrb_directive">"Domain: NRB Directive"</option>
                                                <option value="malpot_template">"Domain: Malpot"</option>
                                            </select>

                                            <select
                                                class="inline-select"
                                                aria-label="Document status"
                                                prop:value=move || doc_status.get()
                                                on:change=move |ev| {
                                                    let st = api::event_target_value(&ev);
                                                    doc_status.set(st.clone());
                                                    patch_doc_meta(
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
                                                <option value="ingested">"Status: Ingested"</option>
                                                <option value="in_review">"Status: In Review"</option>
                                                <option value="verified">"Status: Verified"</option>
                                            </select>

                                            <button
                                                type="button"
                                                class=move || if active_page_approved.get() { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                                aria-pressed=move || if active_page_approved.get() { "true" } else { "false" }
                                                on:click=move |_| {
                                                    let id = d_id_sv.get_value();
                                                    let pnum = current_page.get_untracked();
                                                    let next_val = !active_page_approved.get_untracked();
                                                    spawn_local(async move {
                                                        match api::update_page_approved(&id, pnum, next_val).await {
                                                            Ok(updated_page) => {
                                                                detail.update(|maybe| {
                                                                    if let Some(d) = maybe
                                                                        && let Some(p) = d.pages.iter_mut().find(|p| p.page.page_number == pnum)
                                                                    {
                                                                        p.page = updated_page;
                                                                    }
                                                                });
                                                                toast.set(Some(if next_val {
                                                                    "Page approved".to_string()
                                                                } else {
                                                                    "Page approval cleared".to_string()
                                                                }));
                                                            }
                                                            Err(e) => toast.set(Some(format!("Page update failed: {e}"))),
                                                        }
                                                    });
                                                }
                                            >
                                                {move || if active_page_approved.get() { "✓ Page Approved" } else { "Approve Page" }}
                                            </button>
                                        </Show>

                                        <div class="row" style="gap: 0.3rem;">
                                            <For
                                                each=move || doc_tags.get()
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
                                                <input
                                                    type="text"
                                                    class="input"
                                                    aria-label="Add document tag"
                                                    style="width: 110px; padding: 0.16rem 0.45rem; font-size: 0.78rem;"
                                                    placeholder="+ tag (Enter)"
                                                    prop:value=move || new_tag.get()
                                                    on:input=move |ev| new_tag.set(api::event_target_value(&ev))
                                                    on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                        if ev.key() == "Enter" {
                                                            ev.prevent_default();
                                                            add_tag();
                                                        }
                                                    }
                                                />
                                            </Show>
                                        </div>

                                        <Show when=can_edit>
                                            <input
                                                type="text"
                                                class="input"
                                                aria-label="Document notes"
                                                style="flex: 1; min-width: 180px; padding: 0.2rem 0.5rem; font-size: 0.82rem;"
                                                placeholder="Document notes (Enter to save)..."
                                                prop:value=move || doc_notes.get()
                                                on:input=move |ev| doc_notes.set(api::event_target_value(&ev))
                                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                    if ev.key() == "Enter" {
                                                        ev.prevent_default();
                                                        commit_notes();
                                                    }
                                                }
                                                on:blur=move |_| commit_notes()
                                            />
                                        </Show>
                                    </div>
                                </Show>
                            </div>

                            // Mobile & Foldable Pane Switcher (Split | PDF | Text | Scroll Read)
                            <div class="mobile-pane-bar" role="tablist" aria-label="Workspace view">
                                <div class="segmented mobile-pane-segmented">
                                    <button
                                        type="button"
                                        role="tab"
                                        data-testid="mobile-tab-both"
                                        aria-selected=move || if mobile_pane.get() == "both" { "true" } else { "false" }
                                        class=move || if mobile_pane.get() == "both" { "active" } else { "" }
                                        on:click=move |_| mobile_pane.set("both")
                                    >
                                        "Split"
                                    </button>
                                    <button
                                        type="button"
                                        role="tab"
                                        data-testid="mobile-tab-pdf"
                                        aria-selected=move || if mobile_pane.get() == "pdf" { "true" } else { "false" }
                                        class=move || if mobile_pane.get() == "pdf" { "active" } else { "" }
                                        on:click=move |_| mobile_pane.set("pdf")
                                    >
                                        "PDF"
                                    </button>
                                    <button
                                        type="button"
                                        role="tab"
                                        data-testid="mobile-tab-text"
                                        aria-selected=move || if mobile_pane.get() == "text" { "true" } else { "false" }
                                        class=move || if mobile_pane.get() == "text" { "active" } else { "" }
                                        on:click=move |_| mobile_pane.set("text")
                                    >
                                        "Edit"
                                    </button>
                                    <button
                                        type="button"
                                        role="tab"
                                        data-testid="mobile-tab-read"
                                        aria-selected=move || if mobile_pane.get() == "read" { "true" } else { "false" }
                                        class=move || if mobile_pane.get() == "read" { "active" } else { "" }
                                        on:click=move |_| mobile_pane.set("read")
                                    >
                                        "Scroll Read"
                                    </button>
                                </div>
                            </div>

                            // Continuous All-Pages Scrolling Reader View (ideal for mobile & foldable reading)
                            <Show when=move || mobile_pane.get() == "read">
                                <div class="scroll-reader" data-testid="scroll-reader">
                                    <div class="scroll-reader-banner">
                                        <span>{format!("Continuous reading · {} pages", page_count)}</span>
                                        <span style="font-size: 0.78rem; color: var(--ink-muted);">
                                            "Tap any page header or line to jump to editor"
                                        </span>
                                    </div>
                                    {move || {
                                        let show_en = show_english.get();
                                        let pages_snapshot = detail.with(|d| {
                                            d.as_ref().map(|doc| doc.pages.clone()).unwrap_or_default()
                                        });
                                        pages_snapshot
                                            .into_iter()
                                            .map(|pd| {
                                                let pnum = pd.page.page_number;
                                                let blocks = pd.blocks;
                                                view! {
                                                    <section class="scroll-reader-page" data-page=pnum>
                                                        <div class="scroll-reader-page-head">
                                                            <span class="scroll-reader-page-label">
                                                                {format!("Page {} of {}", pnum, page_count)}
                                                            </span>
                                                            <button
                                                                type="button"
                                                                class="btn btn-sm"
                                                                on:click=move |_| {
                                                                    go_to_page(pnum);
                                                                    mobile_pane.set("both");
                                                                }
                                                            >
                                                                "Inspect PDF & Edit"
                                                            </button>
                                                        </div>
                                                        <div class="scroll-reader-body">
                                                            {if blocks.is_empty() {
                                                                view! {
                                                                    <p style="color: var(--ink-muted); font-size: 0.9rem; font-style: italic;">
                                                                        "No extracted text on this page (scanned or blank)."
                                                                    </p>
                                                                }.into_any()
                                                            } else {
                                                                blocks
                                                                    .into_iter()
                                                                    .map(|blk| {
                                                                        let bid = blk.id.clone();
                                                                        let modified = is_block_modified(&blk);
                                                                        let text = blk.current_unicode_text.clone();
                                                                        let en = blk.english_text.clone();
                                                                        let st = blk.style;
                                                                        let align_css = match st.align {
                                                                            TextAlign::Center => "center",
                                                                            TextAlign::Right => "right",
                                                                            TextAlign::Justify => "justify",
                                                                            TextAlign::Left => "left",
                                                                        };
                                                                        let fw = if st.bold { "700" } else { "400" };
                                                                        let fs = if st.italic { "italic" } else { "normal" };
                                                                        let td = if st.underline { "underline" } else { "none" };
                                                                        let inline_style = format!(
                                                                            "text-align: {align_css}; font-weight: {fw}; font-style: {fs}; text-decoration: {td};"
                                                                        );
                                                                        let row_cls = if modified {
                                                                            "scroll-reader-block is-modified"
                                                                        } else {
                                                                            "scroll-reader-block"
                                                                        };
                                                                        view! {
                                                                            <div
                                                                                class=row_cls
                                                                                on:click=move |_| {
                                                                                    go_to_page(pnum);
                                                                                    active_block_id.set(Some(bid.clone()));
                                                                                    editing_block_id.set(Some(bid.clone()));
                                                                                    mobile_pane.set("text");
                                                                                }
                                                                            >
                                                                                <div class="prose-text scroll-reader-text" style=inline_style>
                                                                                    {text}
                                                                                </div>
                                                                                {if show_en {
                                                                                    en.filter(|s| !s.trim().is_empty()).map(|en_s| {
                                                                                        view! { <div class="prose-en">{en_s}</div> }
                                                                                    })
                                                                                } else {
                                                                                    None
                                                                                }}
                                                                            </div>
                                                                        }
                                                                    })
                                                                    .collect_view()
                                                                    .into_any()
                                                            }}
                                                        </div>
                                                    </section>
                                                }
                                            })
                                            .collect_view()
                                    }}
                                </div>
                            </Show>

                            // Split-Pane Workspace (hidden in Scroll Read mode)
                            <div class=move || format!("workbench-grid mobile-pane-{}", mobile_pane.get())>
                                // LEFT PANE: PDF Preview with Prominent Modified-Block Highlights & Navigator
                                <div class="viewer-pane">
                                    <div class="row" style="justify-content: space-between; margin-bottom: 0.45rem; color: #e2e8f0; gap: 0.4rem;">
                                        <div class="row" style="gap: 0.45rem;">
                                            <h2 style="margin: 0; font-size: 0.82rem; font-weight: 700;">"Original PDF"</h2>
                                            <span
                                                class=move || {
                                                    if modified_blocks.get().is_empty() {
                                                        "pdf-mod-pill empty"
                                                    } else {
                                                        "pdf-mod-pill"
                                                    }
                                                }
                                                role="status"
                                                aria-live="polite"
                                                data-testid="pdf-modified-total"
                                                title="Total modified blocks across all pages"
                                            >
                                                {move || {
                                                    let n = modified_blocks.get().len();
                                                    if n == 0 {
                                                        "0 Modified".to_string()
                                                    } else {
                                                        format!("✎ {n} Modified")
                                                    }
                                                }}
                                            </span>
                                            <button
                                                type="button"
                                                class=move || if show_modified_highlights.get() { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                                aria-pressed=move || if show_modified_highlights.get() { "true" } else { "false" }
                                                data-testid="pdf-toggle-edits-btn"
                                                title="Toggle prominent highlights on modified regions in the PDF view"
                                                on:click=move |_| show_modified_highlights.update(|v| *v = !*v)
                                            >
                                                {move || if show_modified_highlights.get() { "Highlights ON" } else { "Highlights OFF" }}
                                            </button>
                                        </div>
                                        <div class="row" style="gap: 0.3rem;">
                                            <button type="button" class="btn btn-sm" aria-label="Zoom out PDF" on:click=move |_| zoom_pct.update(|z| *z = z.saturating_sub(25).max(50))><span aria-hidden="true">"−"</span></button>
                                            <span style="font-size: 0.78rem;" role="status" aria-live="polite">{move || format!("{}%", zoom_pct.get())}</span>
                                            <button type="button" class="btn btn-sm" aria-label="Zoom in PDF" on:click=move |_| zoom_pct.update(|z| *z = (*z + 25).min(225))><span aria-hidden="true">"+"</span></button>
                                        </div>
                                    </div>

                                    // High-level Modified Parts Navigator Strip (shows edited pages at a glance + Prev/Next Edit jump)
                                    <Show when=move || !modified_blocks.get().is_empty()>
                                        <div class="pdf-mod-strip" data-testid="pdf-modified-strip">
                                            <div class="row" style="gap: 0.3rem; flex-wrap: wrap;">
                                                <span class="pdf-mod-strip-label">"Edited pages:"</span>
                                                <For
                                                    each=move || modified_by_page.get()
                                                    key=|(pn, cnt)| (*pn, *cnt)
                                                    children=move |(pn, cnt)| {
                                                        view! {
                                                            <button
                                                                type="button"
                                                                class=move || if current_page.get() == pn { "pdf-mod-page-chip active" } else { "pdf-mod-page-chip" }
                                                                data-testid=format!("pdf-mod-page-{pn}")
                                                                title=format!("Jump to {cnt} modified block(s) on page {pn}")
                                                                on:click=move |_| {
                                                                    if let Some((_, bid, _, _)) = modified_blocks.get_untracked().into_iter().find(|(p, _, _, _)| *p == pn) {
                                                                        jump_to_modified_target(pn, bid, false);
                                                                    } else {
                                                                        go_to_page(pn);
                                                                    }
                                                                }
                                                            >
                                                                {format!("p.{pn} ({cnt})")}
                                                            </button>
                                                        }
                                                    }
                                                />
                                            </div>
                                            <div class="row" style="gap: 0.25rem;">
                                                <button
                                                    type="button"
                                                    class="btn btn-sm"
                                                    data-testid="pdf-prev-edit-btn"
                                                    title="Jump to previous modified block"
                                                    on:click=move |_| step_modified_block(-1)
                                                >
                                                    <span aria-hidden="true">"◀ "</span>"Prev Edit"
                                                </button>
                                                <button
                                                    type="button"
                                                    class="btn btn-sm btn-emerald"
                                                    data-testid="pdf-next-edit-btn"
                                                    title="Jump to next modified block"
                                                    on:click=move |_| step_modified_block(1)
                                                >
                                                    "Next Edit"<span aria-hidden="true">" ▶"</span>
                                                </button>
                                            </div>
                                        </div>
                                    </Show>

                                    <Show
                                        when=move || doc_has_pdf.get()
                                        fallback=move || {
                                            let expected_sha = detail.with(|d| {
                                                d.as_ref()
                                                    .map(|doc| doc.document.sha256.chars().take(16).collect::<String>())
                                                    .unwrap_or_default()
                                            });
                                            let maybe_src = detail.with(|d| {
                                                d.as_ref().and_then(|doc| doc.document.source_url.clone())
                                            });
                                            view! {
                                                <div class="missing-pdf-card" data-testid="missing-pdf-banner">
                                                    <div style="font-size: 1rem; font-weight: 700; color: #f8fafc; margin-bottom: 0.45rem;">
                                                        "📄 Edited State Loaded (No Source PDF Attached)"
                                                    </div>
                                                    <p style="font-size: 0.84rem; color: #cbd5e1; margin: 0 0 0.8rem; line-height: 1.55;">
                                                        "All pages, blocks, formatting, and edits from the imported "
                                                        <code>".akshar.json"</code>
                                                        " are active on the right. Attach the matching PDF to restore the original scan preview and Original-TTF export."
                                                    </p>
                                                    {(!expected_sha.is_empty()).then(|| view! {
                                                        <div class="mono" style="font-size: 0.74rem; color: #94a3b8; margin-bottom: 0.85rem;">
                                                            {format!("Expected SHA-256: {expected_sha}…")}
                                                        </div>
                                                    })}
                                                    <div class="row" style="justify-content: center; gap: 0.55rem; flex-wrap: wrap;">
                                                        <label class="btn btn-primary" style="cursor: pointer;" data-testid="attach-pdf-btn">
                                                            {move || if attaching_pdf.get() { "Attaching PDF..." } else { "📎 Attach Matching PDF" }}
                                                            <input
                                                                type="file"
                                                                accept=".pdf,application/pdf"
                                                                style="display: none;"
                                                                data-testid="attach-pdf-input"
                                                                disabled=move || attaching_pdf.get()
                                                                on:change=move |ev: web_sys::Event| {
                                                                    if let Some(t) = ev.target()
                                                                        && let Ok(inp) = t.dyn_into::<web_sys::HtmlInputElement>()
                                                                        && let Some(files) = inp.files()
                                                                        && let Some(file) = files.get(0)
                                                                    {
                                                                        let id = d_id_sv.get_value();
                                                                        attaching_pdf.set(true);
                                                                        spawn_local(async move {
                                                                            match api::attach_pdf_file_to_document(&id, file).await {
                                                                                Ok(updated) => {
                                                                                    attach_cors_url.set(None);
                                                                                    detail.update(|maybe| {
                                                                                        if let Some(d) = maybe {
                                                                                            d.document = updated;
                                                                                        }
                                                                                    });
                                                                                    toast.set(Some("Matching PDF attached — rendering scan!".to_string()));
                                                                                }
                                                                                Err(e) => toast.set(Some(e)),
                                                                            }
                                                                            attaching_pdf.set(false);
                                                                        });
                                                                        inp.set_value("");
                                                                    }
                                                                }
                                                            />
                                                        </label>

                                                        {maybe_src.map(|src_url| {
                                                            let fetch_url = src_url.clone();
                                                            view! {
                                                                <button
                                                                    type="button"
                                                                    class="btn btn-emerald"
                                                                    data-testid="attach-pdf-from-url-btn"
                                                                    disabled=move || attaching_pdf.get()
                                                                    on:click=move |_| {
                                                                        let id = d_id_sv.get_value();
                                                                        let u = fetch_url.clone();
                                                                        attaching_pdf.set(true);
                                                                        spawn_local(async move {
                                                                            match api::attach_pdf_url_to_document(&id, &u).await {
                                                                                Ok(api::RemotePdfImportOutcome::Loaded(updated)) => {
                                                                                    attach_cors_url.set(None);
                                                                                    detail.update(|maybe| {
                                                                                        if let Some(d) = maybe {
                                                                                            d.document = *updated;
                                                                                        }
                                                                                    });
                                                                                    toast.set(Some("Fetched & attached PDF from source URL!".to_string()));
                                                                                }
                                                                                Ok(api::RemotePdfImportOutcome::CorsBlocked { url, host, .. }) => {
                                                                                    attach_cors_url.set(Some((url, host)));
                                                                                }
                                                                                Err(e) => toast.set(Some(e)),
                                                                            }
                                                                            attaching_pdf.set(false);
                                                                        });
                                                                    }
                                                                >
                                                                    "🌐 Fetch PDF from Source URL"
                                                                </button>
                                                            }
                                                        })}
                                                    </div>

                                                    {move || attach_cors_url.get().map(|(url, host)| view! {
                                                        <div style="margin-top: 0.85rem; padding: 0.65rem 0.8rem; border-radius: 8px; background: rgba(245, 158, 11, 0.16); border: 1px solid rgba(251, 191, 36, 0.45); font-size: 0.78rem; color: #fde68a; text-align: left;">
                                                            <div style="margin-bottom: 0.4rem;">
                                                                {format!("Browser CORS blocked direct fetch from {host}. Download the file directly and click \"Attach Matching PDF\" above (or run `akshar serve` locally):")}
                                                            </div>
                                                            <a
                                                                href=url
                                                                target="_blank"
                                                                rel="noopener noreferrer"
                                                                class="btn btn-sm btn-primary"
                                                            >
                                                                "Download PDF from Source ↗"
                                                            </a>
                                                        </div>
                                                    })}
                                                </div>
                                            }
                                        }
                                    >
                                    <div
                                        class="page-canvas-wrap"
                                        style=move || format!("width: {}%;", zoom_pct.get())
                                    >
                                        <Show
                                            when=move || !page_img_src.get().is_empty()
                                            fallback=move || view! {
                                                <div role="status" aria-live="polite" style="padding: 3rem 1.5rem; text-align: center; color: var(--ink-muted); font-size: 0.88rem; min-height: 420px; display: flex; align-items: center; justify-content: center;">
                                                    {move || if page_img_loading.get() {
                                                        "Rendering PDF page in browser (Wasm)..."
                                                    } else {
                                                        "Loading PDF preview..."
                                                    }}
                                                </div>
                                            }
                                        >
                                            <img
                                                data-testid="pdf-page-img"
                                                src=move || page_img_src.get()
                                                alt=move || format!("Rendered PDF page {}", current_page.get())
                                            />
                                        </Show>
                                        <svg
                                            class="bbox-overlay"
                                            role="group"
                                            aria-label=move || format!("Interactive text regions on page {}", current_page.get())
                                            viewBox="0 0 1000 1000"
                                            preserveAspectRatio="none"
                                        >
                                            <For
                                                each=move || page_block_ids.get()
                                                key=|id| id.clone()
                                                children=move |bid| {
                                                    let bid_sv = StoredValue::new(bid.clone());
                                                    let pnum = current_page.get_untracked();
                                                    let block_info = detail.with_untracked(|d| {
                                                        d.as_ref()
                                                            .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                                                            .and_then(|p| p.blocks.iter().find(|b| b.id == bid))
                                                            .map(|b| (b.bbox, b.block_order))
                                                    });
                                                    let Some((bbox, block_order)) = block_info else {
                                                        return view! { <g /> }.into_any();
                                                    };
                                                    let x = (bbox.x0 * 1000.0).clamp(0.0, 1000.0);
                                                    let y = (bbox.y0 * 1000.0).clamp(0.0, 1000.0);
                                                    let w = ((bbox.x1 - bbox.x0) * 1000.0).max(8.0);
                                                    let h = ((bbox.y1 - bbox.y0) * 1000.0).max(8.0);
                                                    let bar_x = (x - 10.0).max(2.0);
                                                    let is_mod = move || {
                                                        bid_sv.with_value(|id| {
                                                            modified_block_ids.with(|s| s.contains(id))
                                                        })
                                                    };
                                                    let is_active = move || {
                                                        bid_sv.with_value(|id| {
                                                            active_block_id.with(|a| a.as_deref() == Some(id.as_str()))
                                                        })
                                                    };
                                                    let is_search_hit = move || {
                                                        bid_sv.with_value(|id| {
                                                            matched_block_ids.with(|s| s.contains(id))
                                                        })
                                                    };
                                                    let activate_bbox = move || {
                                                        let id = bid_sv.get_value();
                                                        active_block_id.set(Some(id.clone()));
                                                        editing_block_id.set(Some(id.clone()));
                                                        highlight_sel.set(None);
                                                        if let Some(doc_dom) = web_sys::window().and_then(|w| w.document())
                                                            && let Ok(Some(el)) = doc_dom.query_selector(&format!("[data-block-id=\"{id}\"]"))
                                                        {
                                                            el.scroll_into_view();
                                                        }
                                                    };
                                                    view! {
                                                        <g>
                                                            <rect
                                                                class=move || {
                                                                    if is_mod() && show_modified_highlights.get() {
                                                                        "bbox-rect bbox-modified"
                                                                    } else {
                                                                        "bbox-rect"
                                                                    }
                                                                }
                                                                role="button"
                                                                tabindex="0"
                                                                aria-label=format!("Select text block {} on PDF page", block_order + 1)
                                                                data-modified=move || if is_mod() { "true" } else { "false" }
                                                                x=format!("{x:.1}")
                                                                y=format!("{y:.1}")
                                                                width=format!("{w:.1}")
                                                                height=format!("{h:.1}")
                                                                fill=move || {
                                                                    if is_active() {
                                                                        "rgba(185, 28, 28, 0.22)"
                                                                    } else if is_search_hit() {
                                                                        "rgba(234, 179, 8, 0.28)"
                                                                    } else if is_mod() && show_modified_highlights.get() {
                                                                        "rgba(16, 185, 129, 0.24)"
                                                                    } else {
                                                                        "rgba(148, 163, 184, 0.03)"
                                                                    }
                                                                }
                                                                stroke=move || {
                                                                    if is_active() {
                                                                        "#b91c1c"
                                                                    } else if is_search_hit() {
                                                                        "#ca8a04"
                                                                    } else if is_mod() && show_modified_highlights.get() {
                                                                        "#047857"
                                                                    } else {
                                                                        "rgba(148, 163, 184, 0.24)"
                                                                    }
                                                                }
                                                                stroke-width=move || {
                                                                    if is_active() {
                                                                        "3.0"
                                                                    } else if is_mod() && show_modified_highlights.get() {
                                                                        "2.6"
                                                                    } else if is_search_hit() {
                                                                        "2.4"
                                                                    } else {
                                                                        "0.8"
                                                                    }
                                                                }
                                                                on:click=move |_| activate_bbox()
                                                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                                                    if ev.key() == "Enter" || ev.key() == " " {
                                                                        ev.prevent_default();
                                                                        activate_bbox();
                                                                    }
                                                                }
                                                            />
                                                            // Bold left margin indicator bar on modified blocks for instant high-level scanning
                                                            <Show when=move || is_mod() && show_modified_highlights.get()>
                                                                <rect
                                                                    aria-hidden="true"
                                                                    x=format!("{bar_x:.1}")
                                                                    y=format!("{y:.1}")
                                                                    width="7.0"
                                                                    height=format!("{h:.1}")
                                                                    rx="2"
                                                                    fill=move || if is_active() { "#b91c1c" } else { "#047857" }
                                                                    style="pointer-events: none;"
                                                                />
                                                            </Show>
                                                        </g>
                                                    }.into_any()
                                                }
                                            />
                                        </svg>

                                        // Non-stretched HTML `✎ EDITED` pin badges floating cleanly over modified regions
                                        <Show when=move || show_modified_highlights.get()>
                                            <div class="pdf-pins-overlay">
                                                <For
                                                    each=move || {
                                                        let pnum = current_page.get();
                                                        detail.with(|d| {
                                                            d.as_ref()
                                                                .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                                                                .map(|p| {
                                                                    p.blocks
                                                                        .iter()
                                                                        .filter(|b| is_block_modified(b))
                                                                        .map(|b| {
                                                                            (
                                                                                b.id.clone(),
                                                                                b.bbox,
                                                                                b.transcoded_text.clone(),
                                                                                b.current_unicode_text.clone(),
                                                                            )
                                                                        })
                                                                        .collect::<Vec<_>>()
                                                                })
                                                                .unwrap_or_default()
                                                        })
                                                    }
                                                    key=|(id, _, _, cur)| (id.clone(), cur.clone())
                                                    children=move |(bid, bbox, orig_txt, cur_txt)| {
                                                        let bid_sv = StoredValue::new(bid.clone());
                                                        let mid_y_pct = (((bbox.y0 + bbox.y1) * 0.5) * 100.0).clamp(1.0, 98.0);
                                                        let left_pct = (bbox.x0 * 100.0).clamp(6.0, 90.0);
                                                        let short_preview: String = cur_txt.chars().take(28).collect();
                                                        let pin_label = format!("Edit modified block: {short_preview}");
                                                        let tooltip = format!(
                                                            "MODIFIED — click to edit\n\nCurrent:\n{}\n\nOriginal:\n{}",
                                                            cur_txt, orig_txt
                                                        );
                                                        view! {
                                                            <button
                                                                type="button"
                                                                class=move || {
                                                                    if active_block_id.get().as_deref() == Some(bid_sv.get_value().as_str()) {
                                                                        "pdf-edited-pin active"
                                                                    } else {
                                                                        "pdf-edited-pin"
                                                                    }
                                                                }
                                                                data-testid="pdf-edited-pin"
                                                                aria-label=pin_label
                                                                style=format!("top: {mid_y_pct:.2}%; left: {left_pct:.2}%;")
                                                                title=tooltip
                                                                on:click=move |ev: web_sys::MouseEvent| {
                                                                    ev.stop_propagation();
                                                                    let id = bid_sv.get_value();
                                                                    active_block_id.set(Some(id.clone()));
                                                                    editing_block_id.set(Some(id.clone()));
                                                                    highlight_sel.set(None);
                                                                    if let Some(doc_dom) = web_sys::window().and_then(|w| w.document())
                                                                        && let Ok(Some(el)) = doc_dom.query_selector(&format!("[data-block-id=\"{id}\"]"))
                                                                    {
                                                                        el.scroll_into_view();
                                                                    }
                                                                }
                                                            >
                                                                <span aria-hidden="true">"✎"</span>
                                                            </button>
                                                        }
                                                    }
                                                />
                                            </div>
                                        </Show>
                                    </div>
                                    </Show>
                                </div>

                                // RIGHT PANE: Clean Highlight-and-Edit Document Sheet
                                <div class="doc-sheet" data-testid="doc-sheet">
                                    <h2 class="sr-only">"Extracted Devanagari Document Sheet"</h2>
                                    <div class="doc-sheet-hint">
                                        <span>
                                            <span
                                                data-testid="vim-mode-pill"
                                                class="badge badge-gold"
                                                style="margin-right: 0.45rem;"
                                            >
                                                {move || if editing_block_id.get().is_some() || highlight_sel.get().is_some() {
                                                    "INSERT"
                                                } else {
                                                    "VIM NORMAL"
                                                }}
                                            </span>
                                            {move || vim_prefix.get().display_label().map(|lbl| view! {
                                                <span
                                                    data-testid="vim-count-pill"
                                                    class="badge badge-blue"
                                                    style="margin-right: 0.45rem; font-family: var(--font-mono);"
                                                >
                                                    {lbl}
                                                </span>
                                            })}
                                            "Highlight any phrase or use "
                                            <span class="kbd">"5j/10k"</span>" block · "
                                            <span class="kbd">"h/l"</span>" page · "
                                            <span class="kbd">"i"</span>" edit · "
                                            <span class="kbd">"v"</span>" verify · "
                                            <span class="kbd">"?"</span>" keys"
                                        </span>
                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            on:click=move |_| {
                                                let pnum = current_page.get_untracked();
                                                let maybe_all = detail.with_untracked(|d| {
                                                    d.as_ref()
                                                        .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                                                        .map(|p| {
                                                            p.blocks
                                                                .iter()
                                                                .map(|b| b.current_unicode_text.as_str())
                                                                .collect::<Vec<_>>()
                                                                .join("\n")
                                                        })
                                                });
                                                if let Some(all) = maybe_all {
                                                    api::copy_to_clipboard(&all);
                                                    toast.set(Some("Copied full page Unicode to clipboard".to_string()));
                                                }
                                            }
                                        >
                                            "Copy Page"
                                        </button>
                                    </div>

                                    // Exact PDF Fonts & Encoding Provenance for the active page
                                    <Show when=move || !active_page_fonts.get().is_empty()>
                                        <div class="page-fonts-bar" data-testid="workbench-page-fonts">
                                            <span class="page-fonts-label">
                                                {move || format!("Fonts (p.{}):", current_page.get())}
                                            </span>
                                            <For
                                                each=move || active_page_fonts.get()
                                                key=|fi| format!("{}::{}", fi.display_name, fi.resolved_font.as_str())
                                                children=move |fi| {
                                                    let cls = font_provenance_badge_class(&fi);
                                                    let enc_attr = font_encoding_attr(fi.encoding);
                                                    let name = fi.badge_name();
                                                    let name_attr = name.clone();
                                                    let tag = fi.provenance_tag();
                                                    let tip = fi.tooltip();
                                                    view! {
                                                        <span
                                                            class=cls
                                                            title=tip
                                                            data-testid="page-font-badge"
                                                            data-font-name=name_attr
                                                            data-font-encoding=enc_attr
                                                        >
                                                            <span class="font-prov-name">{name}</span>
                                                            <span class="font-prov-tag">{tag}</span>
                                                        </span>
                                                    }
                                                }
                                            />
                                        </div>
                                    </Show>

                                    // Grammar & Orthotactics Filter Bar (client-side Wasm, legal-doc safe)
                                    <Show when=move || script_mode.get() == akshar_transcode::ScriptMode::Bangla>
                                        <div
                                            class="row"
                                            data-testid="workbench-bangla-banner"
                                            style="gap: 0.45rem; justify-content: space-between; flex-wrap: wrap; margin-bottom: 0.55rem; padding: 0.4rem 0.6rem; border-radius: 0.45rem; border: 1px solid var(--border); font-size: 0.78rem;"
                                        >
                                            <span>
                                                <strong>"Bangla (Bijoy) mode:"</strong>
                                                " Workbench IME, grammar check & BS↔AD dates are Nepali-only. Use Scratchpad for live Bijoy conversion."
                                            </span>
                                            <A href=api::app_route("/scratchpad") attr:class="btn btn-sm">"Open Scratchpad →"</A>
                                        </div>
                                    </Show>
                                    <div
                                        class="row"
                                        data-testid="grammar-filter-bar"
                                        style="gap: 0.45rem; flex-wrap: wrap; margin-bottom: 0.65rem; font-size: 0.8rem;"
                                    >
                                        <label for="wb-grammar-mode" style="font-weight: 700; color: var(--ink-muted);">"Grammar:"</label>
                                        <select
                                            id="wb-grammar-mode"
                                            class="select"
                                            style="width: auto; padding: 0.2rem 0.45rem; font-size: 0.78rem;"
                                            data-testid="wb-grammar-mode"
                                            prop:value=move || grammar_mode.get().as_str()
                                            on:change=move |ev| {
                                                if let Some(m) = akshar_transcode::GrammarMode::from_label(&api::event_target_value(&ev)) {
                                                    grammar_mode.set(m);
                                                }
                                            }
                                        >
                                            <option value="editorial">"Editorial"</option>
                                            <option value="strict">"Strict"</option>
                                            <option value="off">"Off"</option>
                                        </select>
                                        <Show when=move || grammar_mode.get() != akshar_transcode::GrammarMode::Off>
                                            <div class="segmented" role="group" aria-label="Grammar block filter">
                                                <button
                                                    type="button"
                                                    data-testid="grammar-filter-all"
                                                    class=move || if grammar_filter.get() == "all" { "active" } else { "" }
                                                    on:click=move |_| grammar_filter.set("all".to_string())
                                                >
                                                    {move || format!("All ({})", grammar_counts.get().0)}
                                                </button>
                                                <button
                                                    type="button"
                                                    data-testid="grammar-filter-flagged"
                                                    class=move || if grammar_filter.get() == "flagged" { "active" } else { "" }
                                                    on:click=move |_| grammar_filter.set("flagged".to_string())
                                                >
                                                    {move || format!("Flagged ({})", grammar_counts.get().1)}
                                                </button>
                                                <button
                                                    type="button"
                                                    data-testid="grammar-filter-clean"
                                                    class=move || if grammar_filter.get() == "clean" { "active" } else { "" }
                                                    on:click=move |_| grammar_filter.set("clean".to_string())
                                                >
                                                    {move || format!("Clean ({})", grammar_counts.get().2)}
                                                </button>
                                            </div>
                                        </Show>
                                    </div>

                                    <Show
                                        when=move || !visible_block_ids.get().is_empty()
                                        fallback=move || {
                                            if page_block_ids.get().is_empty() {
                                                view! { <p style="color: var(--ink-muted);">"No text blocks on this page."</p> }.into_any()
                                            } else {
                                                view! { <p style="color: var(--ink-muted);">"No blocks match the active grammar filter."</p> }.into_any()
                                            }
                                        }
                                    >
                                        <div>
                                            <For
                                                each=move || visible_block_ids.get()
                                                key=|id| id.clone()
                                                children=move |bid| {
                                                    let pnum = current_page.get_untracked();
                                                    let initial_block = detail.with_untracked(|d| {
                                                        d.as_ref()
                                                            .and_then(|doc| doc.pages.iter().find(|p| p.page.page_number == pnum))
                                                            .and_then(|p| p.blocks.iter().find(|b| b.id == bid))
                                                            .cloned()
                                                    });
                                                    let bid_flag = bid.clone();
                                                    match initial_block {
                                                        Some(block) => view! {
                                                            <div>
                                                                {move || {
                                                                    let maybe_rep = page_grammar_reports.with(|m| m.get(&bid_flag).cloned());
                                                                    maybe_rep.filter(|r| !r.clean).map(|rep| {
                                                                        view! {
                                                                            <div class="row" data-testid="block-grammar-flags" style="gap: 0.3rem; margin: 0.15rem 0 0.1rem; flex-wrap: wrap;">
                                                                                {rep.issues.into_iter().map(|i| {
                                                                                    let cls = match i.severity {
                                                                                        akshar_transcode::GrammarSeverity::Error => "badge badge-red",
                                                                                        akshar_transcode::GrammarSeverity::Ambiguous => "badge badge-warn",
                                                                                        akshar_transcode::GrammarSeverity::Variant => "badge badge-blue",
                                                                                    };
                                                                                    let sug = i.suggestion.as_deref().map(|s| format!(" → {s}")).unwrap_or_default();
                                                                                    view! {
                                                                                        <span class=cls title=i.message style="font-size: 0.72rem;">
                                                                                            {format!("{}: {}{}", i.category, i.token, sug)}
                                                                                        </span>
                                                                                    }
                                                                                }).collect_view()}
                                                                            </div>
                                                                        }
                                                                    })
                                                                }}
                                                                <ProseBlockItem
                                                                block=block
                                                                detail=detail
                                                                active_block_id=active_block_id
                                                                editing_block_id=editing_block_id
                                                                highlight_sel=highlight_sel
                                                                input_mode=input_mode
                                                                show_english=show_english
                                                                block_cmd=block_cmd
                                                                matched_block_ids=matched_block_ids
                                                                app_config=app_config
                                                                toast=toast
                                                                    on_report_issue=Callback::new(move |bid: String| {
                                                                        issue_report_block_id.set(Some(bid));
                                                                        show_issue_report.set(true);
                                                                    })
                                                                />
                                                            </div>
                                                        }.into_any(),
                                                        None => view! { <div /> }.into_any(),
                                                    }
                                                }
                                            />
                                        </div>
                                    </Show>
                                </div>
                            </div>

                            // Floating exit control while in focus / full-screen mode
                            <Show when=move || focus_mode.get()>
                                <button
                                    type="button"
                                    class="focus-exit-btn"
                                    data-testid="focus-exit-btn"
                                    aria-label="Exit focus mode"
                                    on:click=move |_| focus_mode.set(false)
                                >
                                    "✕ Exit Focus"
                                </button>
                            </Show>

                            // Persistent Mobile/Foldable Bottom Page Navigation Bar (visible on <= 980px)
                            <nav class="mobile-bottom-nav" aria-label="Page navigation" data-testid="mobile-bottom-nav">
                                <Show
                                    when=move || mobile_pane.get() == "read"
                                    fallback=move || view! {
                                        <button
                                            type="button"
                                            class="btn mobile-nav-btn"
                                            data-testid="mobile-page-prev-btn"
                                            disabled={move || current_page.get() <= 1}
                                            on:click=move |_| {
                                                let cur = current_page.get_untracked();
                                                if cur > 1 {
                                                    go_to_page(cur - 1);
                                                    if let Some(w) = web_sys::window() {
                                                        w.scroll_to_with_x_and_y(0.0, 0.0);
                                                    }
                                                }
                                            }
                                        >
                                            "◀ Prev"
                                        </button>
                                        <div class="mobile-nav-center">
                                            <span class="mobile-nav-page-pill" data-testid="mobile-page-indicator">
                                                {move || format!("Page {} / {}", current_page.get(), page_count)}
                                            </span>
                                            <button
                                                type="button"
                                                class="btn btn-sm mobile-nav-scroll-toggle"
                                                title="Switch to continuous scrolling reader"
                                                on:click=move |_| mobile_pane.set("read")
                                            >
                                                "Scroll"
                                            </button>
                                        </div>
                                        <button
                                            type="button"
                                            class="btn mobile-nav-btn"
                                            data-testid="mobile-page-next-btn"
                                            disabled={move || current_page.get() >= page_count}
                                            on:click=move |_| {
                                                let cur = current_page.get_untracked();
                                                if cur < page_count {
                                                    go_to_page(cur + 1);
                                                    if let Some(w) = web_sys::window() {
                                                        w.scroll_to_with_x_and_y(0.0, 0.0);
                                                    }
                                                }
                                            }
                                        >
                                            "Next ▶"
                                        </button>
                                    }
                                >
                                    <button
                                        type="button"
                                        class="btn mobile-nav-btn"
                                        on:click=move |_| {
                                            if let Some(w) = web_sys::window() {
                                                w.scroll_to_with_x_and_y(0.0, 0.0);
                                            }
                                        }
                                    >
                                        "↑ Top"
                                    </button>
                                    <div class="mobile-nav-center">
                                        <span class="mobile-nav-page-pill">
                                            {format!("Reading {} pages", page_count)}
                                        </span>
                                    </div>
                                    <button
                                        type="button"
                                        class="btn btn-primary mobile-nav-btn"
                                        on:click=move |_| mobile_pane.set("both")
                                    >
                                        "Split View"
                                    </button>
                                </Show>
                            </nav>

                            <Show when=move || show_issue_report.get()>
                                {move || {
                                    let pnum = current_page.get_untracked();
                                    let maybe_page = detail.with_untracked(|d| {
                                        d.as_ref().and_then(|doc| {
                                            doc.pages
                                                .iter()
                                                .find(|p| p.page.page_number == pnum)
                                                .cloned()
                                        })
                                    });
                                    let img_url = page_img_src.get_untracked();
                                    let init_bid = issue_report_block_id.get_untracked();
                                    let init_src_url = detail.with_untracked(|d| {
                                        d.as_ref().and_then(|doc| doc.document.source_url.clone())
                                    });
                                    let version = app_config.get_untracked().version;
                                    maybe_page.map(|pd| {
                                        view! {
                                            <IssueReportModal
                                                page_detail=pd
                                                page_image_url=img_url
                                                initial_block_id=init_bid
                                                initial_source_url=init_src_url
                                                app_version=version
                                                toast=toast
                                                on_close=Callback::new(move |_| show_issue_report.set(false))
                                            />
                                        }
                                    })
                                }}
                            </Show>
                        }.into_any()
                    }
                }}
            </Show>
        </div>
    }
}

#[component]
fn ProseBlockItem(
    block: BlockDto,
    detail: RwSignal<Option<DocumentDetail>>,
    active_block_id: RwSignal<Option<String>>,
    editing_block_id: RwSignal<Option<String>>,
    highlight_sel: RwSignal<Option<HighlightSelection>>,
    input_mode: RwSignal<InputMode>,
    show_english: RwSignal<bool>,
    block_cmd: RwSignal<Option<(u64, String, &'static str)>>,
    matched_block_ids: Memo<std::collections::HashSet<String>>,
    app_config: RwSignal<AppConfigDto>,
    toast: RwSignal<Option<String>>,
    on_report_issue: Callback<String>,
) -> impl IntoView {
    let block_id_sv = StoredValue::new(block.id.clone());
    let page_id_sv = StoredValue::new(block.page_id.clone());
    let raw_text_sv = StoredValue::new(block.raw_text.clone());
    let orig_transcoded_sv = StoredValue::new(block.transcoded_text.clone());
    let font_name_sig = RwSignal::new(block.font_name.clone());
    let font_fp_sv = StoredValue::new(block.font_fingerprint.clone());

    let initial_font_info = detail.with_untracked(|d| {
        resolve_block_font_info(
            d,
            &block.page_id,
            &block.font_name,
            &block.font_fingerprint,
            &block.raw_text,
        )
    });
    let initial_preview_font = match initial_font_info.resolved_font {
        LegacyFont::Unknown => LegacyFont::Preeti.as_str().to_string(),
        other => other.as_str().to_string(),
    };
    let block_font_info = Memo::new(move |_| {
        let fname = font_name_sig.get();
        let pid = page_id_sv.get_value();
        let fp = font_fp_sv.get_value();
        let raw = raw_text_sv.get_value();
        detail.with(|d| resolve_block_font_info(d, &pid, &fname, &fp, &raw))
    });

    let unicode_val = RwSignal::new(block.current_unicode_text.clone());
    let saved_unicode_val = RwSignal::new(block.current_unicode_text.clone());
    let is_modified = move || unicode_val.get().trim() != orig_transcoded_sv.get_value().trim();
    let english_val = RwSignal::new(block.english_text.clone().unwrap_or_default());
    let saved_english_val = RwSignal::new(block.english_text.clone().unwrap_or_default());
    let ver_state_sig = RwSignal::new(block.verification_state);
    let style_sig = RwSignal::new(block.style.clone());

    // Highlight replacement input + editor NodeRefs for instant Vim focus
    let replace_input = RwSignal::new(String::new());
    let replace_input_ref = NodeRef::<leptos::html::Input>::new();
    let editor_textarea_ref = NodeRef::<leptos::html::Textarea>::new();
    let romanized_input_ref = NodeRef::<leptos::html::Input>::new();
    let prose_div_ref = NodeRef::<leptos::html::Div>::new();

    // Full-line Romanized helper bar
    let romanized_line_buf = RwSignal::new(String::new());
    let saving = RwSignal::new(false);
    let show_more_tools = RwSignal::new(false);
    let show_inspect = RwSignal::new(false);
    let show_revisions = RwSignal::new(false);
    let revisions = RwSignal::new(Vec::<RevisionDto>::new());
    let preview_font = RwSignal::new(initial_preview_font);

    let admin_token_ctx = use_context::<crate::AdminTokenSignal>();
    let can_edit = move || {
        !app_config.get().public_corpus
            || admin_token_ctx
                .map(|sig| sig.0.get().is_some())
                .unwrap_or_else(|| api::get_admin_token().is_some())
    };

    let is_highlighted_here = move || {
        highlight_sel
            .get()
            .is_some_and(|h| h.block_id == block_id_sv.get_value())
    };
    let is_full_editing = move || {
        editing_block_id.get().as_deref() == Some(block_id_sv.get_value().as_str())
    };

    // Revert unsaved drafts whenever the inline editor closes via Escape, Done, or block switch.
    // Successful saves update `saved_*` inside `apply_updated_block` before closing.
    let was_editing = StoredValue::new_local(false);
    Effect::new(move |_| {
        let now_editing = is_full_editing();
        if was_editing.get_value() && !now_editing {
            unicode_val.set(saved_unicode_val.get_untracked());
            english_val.set(saved_english_val.get_untracked());
            romanized_line_buf.set(String::new());
        }
        was_editing.set_value(now_editing);
    });

    // Programmatically focus the highlight replacement input whenever this block's highlight bar mounts
    Effect::new(move |_| {
        if is_highlighted_here()
            && let Some(input_el) = replace_input_ref.get()
        {
            let _ = input_el.focus();
        }
    });

    let resolved_replacement = move || {
        let raw = replace_input.get();
        match input_mode.get() {
            InputMode::Romanized => romanized_to_devanagari(&raw),
            InputMode::Unicode => raw,
        }
    };

    let apply_updated_block = move |updated: BlockDto| {
        let eng = updated.english_text.clone().unwrap_or_default();
        saved_unicode_val.set(updated.current_unicode_text.clone());
        saved_english_val.set(eng.clone());
        unicode_val.set(updated.current_unicode_text.clone());
        english_val.set(eng);
        font_name_sig.set(updated.font_name.clone());
        ver_state_sig.set(updated.verification_state);
        style_sig.set(updated.style.clone());
        detail.update(|maybe_doc| {
            if let Some(doc) = maybe_doc {
                for p in &mut doc.pages {
                    for b in &mut p.blocks {
                        if b.id == updated.id {
                            *b = updated.clone();
                        }
                    }
                }
            }
        });
    };

    let persist_text = move |new_unicode: String,
                             mark_verified: bool,
                             font_override: Option<String>,
                             close_editors: bool| {
        let id = block_id_sv.get_value();
        let en = english_val.get_untracked();
        saving.set(true);
        if can_edit() {
            spawn_local(async move {
                let payload = UpdateBlockRequest {
                    current_unicode_text: new_unicode,
                    english_text: if en.trim().is_empty() { None } else { Some(en) },
                    font_override,
                    reason: Some("inline_highlight_edit".to_string()),
                    mark_verified: None,
                    verification_action: Some(if mark_verified {
                        akshar_types::VerificationAction::MarkVerified
                    } else {
                        akshar_types::VerificationAction::Preserve
                    }),
                    style: Some(style_sig.get_untracked()),
                };
                match api::update_block(&id, &payload).await {
                    Ok(updated) => {
                        apply_updated_block(updated);
                        if close_editors {
                            highlight_sel.set(None);
                            editing_block_id.set(None);
                        }
                        toast.set(Some(if mark_verified {
                            "Verified & saved".to_string()
                        } else {
                            "Saved".to_string()
                        }));
                    }
                    Err(e) => toast.set(Some(e)),
                }
                saving.set(false);
            });
        } else {
            spawn_local(async move {
                let req = ArenaVoteRequest {
                    block_id: id,
                    session_token: api::get_or_create_arena_session_token(),
                    candidate_chosen: ArenaCandidateChoice::CustomEdit,
                    proposed_text: new_unicode.clone(),
                    font_override,
                    failure_tags: vec![FailureTag::OcrTypo],
                };
                match api::submit_arena_vote(&req).await {
                    Ok(resp) => {
                        if resp.promoted_to_gold {
                            unicode_val.set(new_unicode);
                            ver_state_sig.set(VerificationState::VerifiedGold);
                        }
                        if close_editors {
                            highlight_sel.set(None);
                            editing_block_id.set(None);
                        }
                        toast.set(Some(if resp.promoted_to_gold {
                            "Improvement promoted to verified_gold!".to_string()
                        } else {
                            "Improvement submitted for crowd verification!".to_string()
                        }));
                    }
                    Err(e) => toast.set(Some(e)),
                }
                saving.set(false);
            });
        }
    };

    let apply_highlight_replace = move || {
        let Some(sel) = highlight_sel.get_untracked() else {
            return;
        };
        if sel.block_id != block_id_sv.get_value() {
            return;
        }
        let replacement = match input_mode.get_untracked() {
            InputMode::Romanized => romanized_to_devanagari(&replace_input.get_untracked()),
            InputMode::Unicode => replace_input.get_untracked(),
        };
        let replacement_trimmed = replacement.trim();
        if replacement_trimmed.is_empty() {
            return;
        }
        let current = unicode_val.get_untracked();
        // Exact byte-slice replacement (never replaces the wrong duplicate occurrence!)
        let updated = if sel.start_byte <= sel.end_byte
            && sel.end_byte <= current.len()
            && current.is_char_boundary(sel.start_byte)
            && current.is_char_boundary(sel.end_byte)
        {
            let mut next = String::with_capacity(current.len() + replacement_trimmed.len());
            next.push_str(&current[..sel.start_byte]);
            next.push_str(replacement_trimmed);
            next.push_str(&current[sel.end_byte..]);
            next
        } else {
            current.replacen(&sel.selected_text, replacement_trimmed, 1)
        };
        unicode_val.set(updated.clone());
        replace_input.set(String::new());
        persist_text(updated, false, None, true);
    };

    // Detect browser text selection inside this prose block on mouseup with exact DOM Range offsets
    let on_prose_mouseup = move |_| {
        active_block_id.set(Some(block_id_sv.get_value()));
        if let Some(win) = web_sys::window()
            && let Ok(Some(sel)) = win.get_selection()
        {
            let full = unicode_val.get_untracked();
            let maybe_range = prose_div_ref
                .get()
                .and_then(|div| selection_byte_range_in_container(&sel, div.as_ref(), &full));

            if let Some((start_byte, end_byte)) = maybe_range {
                let raw_slice = &full[start_byte..end_byte];
                let trimmed = raw_slice.trim();
                if !trimmed.is_empty() {
                    let lead_ws = raw_slice.len() - raw_slice.trim_start().len();
                    let trail_ws = raw_slice.len() - raw_slice.trim_end().len();
                    let adj_start = start_byte + lead_ws;
                    let adj_end = end_byte.saturating_sub(trail_ws).max(adj_start);
                    let final_text = full[adj_start..adj_end].to_string();
                    if !final_text.is_empty() {
                        replace_input.set(match input_mode.get_untracked() {
                            InputMode::Romanized => String::new(),
                            InputMode::Unicode => final_text.clone(),
                        });
                        editing_block_id.set(None);
                        highlight_sel.set(Some(HighlightSelection {
                            block_id: block_id_sv.get_value(),
                            selected_text: final_text,
                            start_byte: adj_start,
                            end_byte: adj_end,
                        }));
                    }
                }
            } else {
                // Fallback if Range container differed
                let text = sel
                    .to_string()
                    .as_string()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if !text.is_empty()
                    && let Some(start_byte) = full.find(&text)
                {
                    let end_byte = start_byte + text.len();
                    replace_input.set(match input_mode.get_untracked() {
                        InputMode::Romanized => String::new(),
                        InputMode::Unicode => text.clone(),
                    });
                    editing_block_id.set(None);
                    highlight_sel.set(Some(HighlightSelection {
                        block_id: block_id_sv.get_value(),
                        selected_text: text,
                        start_byte,
                        end_byte,
                    }));
                }
            }
        }
    };

    let wasm_preview = move || {
        let f = LegacyFont::from_label(&preview_font.get()).unwrap_or(LegacyFont::Preeti);
        transcode(&raw_text_sv.get_value(), f)
    };

    let load_revisions = move |_| {
        let next = !show_revisions.get_untracked();
        show_revisions.set(next);
        if next {
            let id = block_id_sv.get_value();
            spawn_local(async move {
                match api::fetch_revisions(&id).await {
                    Ok(list) => revisions.set(list),
                    Err(e) => toast.set(Some(format!("Revisions failed: {e}"))),
                }
            });
        }
    };

    let run_ai_improve = move |action: &'static str| {
        let id = block_id_sv.get_value();
        saving.set(true);
        spawn_local(async move {
            match api::run_llm_action(&id, action).await {
                Ok(res) => {
                    if res.used_llm && !res.text.is_empty() {
                        if action == "translate" {
                            english_val.set(res.text);
                            show_english.set(true);
                            toast.set(Some("English translation updated".to_string()));
                        } else {
                            unicode_val.set(res.text.clone());
                            editing_block_id.set(Some(id));
                            highlight_sel.set(None);
                            toast.set(Some("Improved text loaded — review & Save".to_string()));
                        }
                    } else {
                        toast.set(res.note.or(Some("LLM not configured (offline mode)".to_string())));
                    }
                }
                Err(e) => toast.set(Some(e)),
            }
            saving.set(false);
        });
    };

    // React to Vim normal-mode commands dispatched to this active block (one-shot consume).
    let pending_focus = RwSignal::new(Option::<&'static str>::None);
    Effect::new(move |_| {
        if let Some((_seq, target_id, action)) = block_cmd.get()
            && target_id == block_id_sv.get_value()
        {
            block_cmd.set(None);
            match action {
                "verify" => persist_text(unicode_val.get_untracked(), true, None, true),
                "clean-typos" => run_ai_improve("clean-typos"),
                "vision-ocr" => run_ai_improve("vision-ocr"),
                "translate" => run_ai_improve("translate"),
                "inspect_font" => {
                    show_more_tools.set(true);
                    show_inspect.set(true);
                }
                "focus_textarea" => pending_focus.set(Some("textarea")),
                "focus_romanized" => pending_focus.set(Some("romanized")),
                _ => {}
            }
        }
    });

    // Focus the inline textarea or Romanized input once mounted (never re-trigger on None!)
    Effect::new(move |_| {
        if is_full_editing() {
            match pending_focus.get() {
                Some("romanized") => {
                    if let Some(el) = romanized_input_ref.get() {
                        let _ = el.focus();
                        pending_focus.set(None);
                    }
                }
                Some("textarea") => {
                    if let Some(ta) = editor_textarea_ref.get() {
                        let _ = ta.focus();
                        pending_focus.set(None);
                    }
                }
                _ => {}
            }
        }
    });

    let block_order_num = block.block_order + 1;
    let block_container_ref = NodeRef::<leptos::html::Div>::new();

    view! {
        <div
            node_ref=block_container_ref
            data-block-id=block.id.clone()
            data-testid="prose-block"
            role="group"
            tabindex="0"
            aria-label=format!("Devanagari text block {block_order_num}")
            on:focus=move |_| {
                active_block_id.set(Some(block_id_sv.get_value()));
            }
            on:keydown=move |ev: web_sys::KeyboardEvent| {
                let is_self = ev.target().is_some_and(|t| {
                    block_container_ref
                        .get()
                        .is_some_and(|el| t.as_ref() as &wasm_bindgen::JsValue == el.as_ref() as &wasm_bindgen::JsValue)
                });
                if is_self && (ev.key() == "Enter" || ev.key() == " ") {
                    ev.prevent_default();
                    let id = block_id_sv.get_value();
                    active_block_id.set(Some(id.clone()));
                    highlight_sel.set(None);
                    editing_block_id.set(Some(id));
                    pending_focus.set(Some("textarea"));
                }
            }
            class=move || {
                let mut cls = String::from("prose-line");
                let is_active = block_id_sv.with_value(|bid| {
                    active_block_id.with(|a| a.as_deref() == Some(bid.as_str()))
                });
                let is_search_match = !is_active
                    && block_id_sv.with_value(|bid| matched_block_ids.with(|s| s.contains(bid)));
                if is_active {
                    cls.push_str(" active");
                } else if is_search_match {
                    cls.push_str(" search-match");
                } else if is_modified() {
                    cls.push_str(" is-modified");
                } else {
                    match ver_state_sig.get() {
                        VerificationState::VerifiedGold => cls.push_str(" gold"),
                        VerificationState::NeedsArena => cls.push_str(" needs-review"),
                        _ => {}
                    }
                }
                cls
            }
        >
            <Show when=is_modified>
                <span
                    class="prose-modified-pill"
                    data-testid="prose-modified-pill"
                    title=move || format!("Original text: {}", orig_transcoded_sv.get_value())
                >
                    <span aria-hidden="true">"✎ "</span>"Edited"
                </span>
            </Show>
            // Subtle hover actions (invisible until hover/active/focus-within)
            <div class="prose-hover-actions">
                <button
                    type="button"
                    class="btn btn-sm"
                    aria-label=format!("Edit block {block_order_num}")
                    title="Edit full line"
                    on:click=move |_| {
                        let id = block_id_sv.get_value();
                        active_block_id.set(Some(id.clone()));
                        highlight_sel.set(None);
                        if editing_block_id.get_untracked().as_deref() == Some(id.as_str()) {
                            editing_block_id.set(None);
                        } else {
                            editing_block_id.set(Some(id));
                        }
                    }
                >
                    <span aria-hidden="true">"✎ "</span>"Edit"
                </button>
                <Show when=move || can_edit() && ver_state_sig.get() != VerificationState::VerifiedGold>
                    <button
                        type="button"
                        class="btn btn-sm btn-emerald"
                        aria-label=format!("Mark block {block_order_num} verified")
                        title="Mark line verified"
                        on:click=move |_| persist_text(unicode_val.get_untracked(), true, None, true)
                    >
                        <span aria-hidden="true">"✓"</span>
                    </button>
                </Show>
            </div>

            // Formatted Selectable Devanagari Prose (retains original alignment, weight, size, indentation & dual-column signatures!)
            <div
                node_ref=prose_div_ref
                class="prose-text"
                data-testid="prose-text"
                lang="ne"
                style=move || {
                    let st = style_sig.get();
                    let font_rem = ((st.font_size_pt / 10.5) * 1.08).clamp(0.84, 1.65);
                    let pad_left_px = if st.align == TextAlign::Left {
                        (st.indent_pt * 0.95).clamp(0.0, 200.0)
                    } else {
                        0.0
                    };
                    format!(
                        "text-align: {}; font-size: {:.2}rem; font-weight: {}; font-style: {}; text-decoration: {}; padding-left: {:.0}px; line-height: {:.2};",
                        st.align.as_str(),
                        font_rem,
                        if st.bold { "700" } else { "400" },
                        if st.italic { "italic" } else { "normal" },
                        if st.underline { "underline" } else { "none" },
                        pad_left_px,
                        st.line_spacing.clamp(1.2, 2.2),
                    )
                }
                on:mouseup=on_prose_mouseup
            >
                {move || {
                    let txt = unicode_val.get();
                    if let Some(idx) = txt.find("      ") {
                        let left = txt[..idx].trim().to_string();
                        let right = txt[idx..].trim().to_string();
                        if !left.is_empty() && !right.is_empty() {
                            return view! {
                                <div class="prose-dual-col">
                                    <span>{left}</span>
                                    <span>{right}</span>
                                </div>
                            }.into_any();
                        }
                    }
                    view! { <span>{txt}</span> }.into_any()
                }}
            </div>

            <Show when=move || show_english.get() && !english_val.get().trim().is_empty()>
                <div class="prose-en">{move || english_val.get()}</div>
            </Show>

            // FLOATING HIGHLIGHT-AND-IMPROVE POPOVER (appears immediately on text highlight!)
            <Show when=is_highlighted_here>
                <div class="highlight-bar" data-testid="highlight-bar">
                    <div class="row" style="justify-content: space-between; margin-bottom: 0.5rem;">
                        <div class="row" style="gap: 0.45rem;">
                            <span style="font-size: 0.8rem; font-weight: 700; color: var(--ink-muted);">"Highlighted:"</span>
                            <span class="selected-quote" data-testid="highlight-quote">
                                {move || highlight_sel.get().map(|h| h.selected_text).unwrap_or_default()}
                            </span>
                        </div>
                        <button
                            type="button"
                            class="btn btn-sm"
                            aria-label="Close highlight replacement bar"
                            on:click=move |_| highlight_sel.set(None)
                        >
                            <span aria-hidden="true">"✕"</span>
                        </button>
                    </div>

                    <div class="row" style="gap: 0.5rem; margin-bottom: 0.5rem;">
                        <input
                            node_ref=replace_input_ref
                            type="text"
                            class="input"
                            aria-label="Replacement text for highlighted phrase"
                            data-testid="highlight-replace-input"
                            style="flex: 1; min-width: 200px;"
                            placeholder=move || match input_mode.get() {
                                InputMode::Romanized => "Type Romanized (e.g. kaaryaalaya, nepaal) or paste Unicode...",
                                InputMode::Unicode => "Type or paste Unicode Devanagari replacement...",
                            }
                            prop:value=move || replace_input.get()
                            on:input=move |ev| replace_input.set(api::event_target_value(&ev))
                            on:keydown=move |ev: web_sys::KeyboardEvent| {
                                if ev.key() == "Enter" {
                                    ev.prevent_default();
                                    apply_highlight_replace();
                                } else if ev.key() == "Escape" {
                                    highlight_sel.set(None);
                                }
                            }
                        />
                        <button
                            type="button"
                            class="btn btn-primary"
                            data-testid="highlight-replace-submit"
                            disabled=move || saving.get() || replace_input.get().trim().is_empty()
                            on:click=move |_| apply_highlight_replace()
                        >
                            "Replace (Enter)"
                        </button>
                    </div>

                    // Live Devanagari preview pill when in Romanized mode
                    <Show when=move || input_mode.get() == InputMode::Romanized>
                        <div class="row" style="justify-content: space-between; margin-bottom: 0.55rem;">
                            <Show
                                when=move || !replace_input.get().trim().is_empty()
                                fallback=|| view! {
                                    <span style="font-size: 0.76rem; color: var(--ink-muted);">
                                        "Romanized: nepaal → नेपाल · kaaryaalaya → कार्यालय · sharta → शर्त · `English` in backticks"
                                    </span>
                                }
                            >
                                <span class="romanized-preview" role="status" aria-live="polite" data-testid="romanized-preview">
                                    <span style="font-size: 0.75rem; color: var(--emerald);">"Preview →"</span>
                                    <span lang="ne">{resolved_replacement}</span>
                                </span>
                            </Show>
                        </div>
                    </Show>

                    // Quick 1-click Improve Actions right inside the highlight bar
                    <div class="row" style="gap: 0.35rem; padding-top: 0.45rem; border-top: 1px solid var(--border);">
                        <button
                            type="button"
                            class="btn btn-sm"
                            on:click=move |_| {
                                let id = block_id_sv.get_value();
                                highlight_sel.set(None);
                                editing_block_id.set(Some(id));
                            }
                        >
                            "Edit Full Line"
                        </button>
                        <button
                            type="button"
                            class="btn btn-sm"
                            on:click=move |_| {
                                let id = block_id_sv.get_value();
                                highlight_sel.set(None);
                                editing_block_id.set(Some(id));
                                show_more_tools.set(true);
                                show_inspect.set(true);
                            }
                        >
                            "⇄ Inspect / Override Font"
                        </button>
                        <Show when=can_edit>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || saving.get()
                                on:click=move |_| run_ai_improve("clean-typos")
                            >
                                "✨ AI Fix Typos"
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || saving.get()
                                on:click=move |_| run_ai_improve("vision-ocr")
                            >
                                "👁 Vision OCR"
                            </button>
                        </Show>
                    </div>
                </div>
            </Show>

            // CLEAN INLINE FULL-LINE EDITOR WITH LIVE FORMATTING TOOLBAR
            <Show when=is_full_editing>
                <div class="inline-editor-box" data-testid="inline-editor-box">
                    // Live Formatting Toolbar (Bold / Italic / Underline / Align / Size / Indent)
                    <Show when=can_edit>
                        <div class="format-toolbar" role="toolbar" aria-label="Block text formatting" data-testid="block-format-toolbar">
                            <button
                                type="button"
                                class=move || if style_sig.get().bold { "fmt-btn active" } else { "fmt-btn" }
                                aria-label="Bold"
                                aria-pressed=move || if style_sig.get().bold { "true" } else { "false" }
                                data-testid="fmt-bold-btn"
                                title="Bold"
                                on:click=move |_| {
                                    style_sig.update(|s| s.bold = !s.bold);
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <strong aria-hidden="true">"B"</strong>
                            </button>
                            <button
                                type="button"
                                class=move || if style_sig.get().italic { "fmt-btn active" } else { "fmt-btn" }
                                aria-label="Italic"
                                aria-pressed=move || if style_sig.get().italic { "true" } else { "false" }
                                data-testid="fmt-italic-btn"
                                title="Italic"
                                on:click=move |_| {
                                    style_sig.update(|s| s.italic = !s.italic);
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <em aria-hidden="true">"I"</em>
                            </button>
                            <button
                                type="button"
                                class=move || if style_sig.get().underline { "fmt-btn active" } else { "fmt-btn" }
                                aria-label="Underline"
                                aria-pressed=move || if style_sig.get().underline { "true" } else { "false" }
                                data-testid="fmt-underline-btn"
                                title="Underline"
                                on:click=move |_| {
                                    style_sig.update(|s| s.underline = !s.underline);
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <span aria-hidden="true" style="text-decoration: underline;">"U"</span>
                            </button>

                            <span class="fmt-sep" aria-hidden="true"></span>

                            {[
                                (TextAlign::Left, "⫷", "Align Left"),
                                (TextAlign::Center, "≡", "Align Center"),
                                (TextAlign::Right, "⫸", "Align Right"),
                                (TextAlign::Justify, "☰", "Justify"),
                            ].into_iter().map(|(al, icon, tip)| {
                                view! {
                                    <button
                                        type="button"
                                        class=move || if style_sig.get().align == al { "fmt-btn active" } else { "fmt-btn" }
                                        aria-label=tip
                                        aria-pressed=move || if style_sig.get().align == al { "true" } else { "false" }
                                        title=tip
                                        on:click=move |_| {
                                            style_sig.update(|s| s.align = al);
                                            persist_text(unicode_val.get_untracked(), false, None, false);
                                        }
                                    >
                                        <span aria-hidden="true">{icon}</span>
                                    </button>
                                }
                            }).collect_view()}

                            <span class="fmt-sep" aria-hidden="true"></span>

                            <button
                                type="button"
                                class="fmt-btn"
                                aria-label="Decrease font size"
                                title="Decrease font size"
                                on:click=move |_| {
                                    style_sig.update(|s| s.font_size_pt = (s.font_size_pt - 0.5).max(8.0));
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <span aria-hidden="true">"A−"</span>
                            </button>
                            <span class="mono" style="font-size: 0.74rem; padding: 0 0.25rem; color: var(--ink-muted);">
                                {move || format!("{:.1}pt", style_sig.get().font_size_pt)}
                            </span>
                            <button
                                type="button"
                                class="fmt-btn"
                                aria-label="Increase font size"
                                title="Increase font size"
                                on:click=move |_| {
                                    style_sig.update(|s| s.font_size_pt = (s.font_size_pt + 0.5).min(22.0));
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <span aria-hidden="true">"A+"</span>
                            </button>

                            <span class="fmt-sep" aria-hidden="true"></span>

                            <button
                                type="button"
                                class="fmt-btn"
                                aria-label="Outdent block"
                                title="Outdent (-12pt)"
                                on:click=move |_| {
                                    style_sig.update(|s| s.indent_pt = (s.indent_pt - 12.0).max(0.0));
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <span aria-hidden="true">"⇤"</span>
                            </button>
                            <button
                                type="button"
                                class="fmt-btn"
                                aria-label="Indent block"
                                title="Indent (+12pt)"
                                on:click=move |_| {
                                    style_sig.update(|s| {
                                        s.align = TextAlign::Left;
                                        s.indent_pt = (s.indent_pt + 12.0).min(180.0);
                                    });
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <span aria-hidden="true">"⇥"</span>
                            </button>
                            <button
                                type="button"
                                class="fmt-btn"
                                aria-label="Reset formatting to default body"
                                title="Reset formatting to default body"
                                on:click=move |_| {
                                    style_sig.set(BlockStyle::default());
                                    persist_text(unicode_val.get_untracked(), false, None, false);
                                }
                            >
                                <span aria-hidden="true">"↺"</span>
                            </button>
                            {move || {
                                let fi = block_font_info.get();
                                let cls = font_provenance_badge_class(&fi);
                                let enc_attr = font_encoding_attr(fi.encoding);
                                let name = fi.badge_name();
                                let name_attr = name.clone();
                                let tag = fi.provenance_tag();
                                let tip = fi.tooltip();
                                view! {
                                    <span
                                        class=cls
                                        style="margin-left: auto;"
                                        title=tip
                                        data-testid="block-font-provenance"
                                        data-font-name=name_attr
                                        data-font-encoding=enc_attr
                                    >
                                        <span class="font-prov-name">{name}</span>
                                        <span class="font-prov-tag">{tag}</span>
                                    </span>
                                }
                            }}
                        </div>
                    </Show>

                    <Show when=move || input_mode.get() == InputMode::Romanized>
                        <div class="row" style="margin-bottom: 0.5rem; gap: 0.45rem;">
                            <input
                                node_ref=romanized_input_ref
                                type="text"
                                class="input"
                                aria-label="Type Romanized Nepali to append or replace line"
                                data-testid="inline-romanized-input"
                                style="flex: 1; padding: 0.35rem 0.55rem; font-size: 0.88rem;"
                                placeholder="Type Romanized Nepali here (Enter appends to line below, Esc exits)..."
                                prop:value=move || romanized_line_buf.get()
                                on:input=move |ev| romanized_line_buf.set(api::event_target_value(&ev))
                                on:keydown=move |ev: web_sys::KeyboardEvent| {
                                    if ev.key() == "Enter" {
                                        ev.prevent_default();
                                        let dev = romanized_to_devanagari(&romanized_line_buf.get_untracked());
                                        if !dev.trim().is_empty() {
                                            unicode_val.update(|u| {
                                                if !u.is_empty() && !u.ends_with(' ') {
                                                    u.push(' ');
                                                }
                                                u.push_str(dev.trim());
                                            });
                                            romanized_line_buf.set(String::new());
                                        }
                                    } else if ev.key() == "Escape" {
                                        editing_block_id.set(None);
                                    }
                                }
                            />
                            <Show when=move || !romanized_line_buf.get().trim().is_empty()>
                                <span class="romanized-preview">
                                    {move || romanized_to_devanagari(&romanized_line_buf.get())}
                                </span>
                                <button
                                    type="button"
                                    class="btn btn-sm btn-primary"
                                    on:click=move |_| {
                                        let dev = romanized_to_devanagari(&romanized_line_buf.get_untracked());
                                        if !dev.trim().is_empty() {
                                            unicode_val.set(dev.trim().to_string());
                                            romanized_line_buf.set(String::new());
                                        }
                                    }
                                >
                                    "Replace Line"
                                </button>
                            </Show>
                        </div>
                    </Show>

                    <div class=move || if show_english.get() { "grid-2" } else { "" }>
                        <textarea
                            node_ref=editor_textarea_ref
                            class="textarea dev-text"
                            aria-label="Devanagari Unicode text"
                            data-testid="inline-editor-textarea"
                            lang="ne"
                            prop:value=move || unicode_val.get()
                            on:input=move |ev| unicode_val.set(api::event_target_value(&ev))
                            on:keydown=move |ev: web_sys::KeyboardEvent| {
                                if (ev.meta_key() || ev.ctrl_key()) && ev.key() == "Enter" {
                                    ev.prevent_default();
                                    persist_text(unicode_val.get_untracked(), false, None, true);
                                } else if ev.key() == "Escape" {
                                    editing_block_id.set(None);
                                }
                            }
                        />
                        <Show when=move || show_english.get()>
                            <textarea
                                class="textarea"
                                aria-label="English translation"
                                placeholder="English translation..."
                                prop:value=move || english_val.get()
                                on:input=move |ev| english_val.set(api::event_target_value(&ev))
                            />
                        </Show>
                    </div>

                    <div class="row" style="justify-content: space-between; margin-top: 0.5rem;">
                        <div class="row" style="gap: 0.35rem;">
                            <button
                                type="button"
                                class="btn btn-sm btn-primary"
                                disabled=move || saving.get()
                                on:click=move |_| persist_text(unicode_val.get_untracked(), false, None, true)
                            >
                                {move || if can_edit() { "Save (⌘↵)" } else { "Submit Improvement" }}
                            </button>
                            <Show when=can_edit>
                                <button
                                    type="button"
                                    class="btn btn-sm btn-emerald"
                                    disabled=move || saving.get()
                                    on:click=move |_| persist_text(unicode_val.get_untracked(), true, None, true)
                                >
                                    "✓ Save & Verify"
                                </button>
                            </Show>
                            <button
                                type="button"
                                class="btn btn-sm"
                                on:click=move |_| editing_block_id.set(None)
                            >
                                "Done"
                            </button>
                        </div>

                        <div class="row" style="gap: 0.35rem;">
                            <button
                                type="button"
                                class="btn btn-sm"
                                on:click=move |_| {
                                    api::copy_to_clipboard(&unicode_val.get_untracked());
                                    toast.set(Some("Copied line".to_string()));
                                }
                            >
                                "Copy"
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                aria-expanded=move || if show_more_tools.get() { "true" } else { "false" }
                                on:click=move |_| show_more_tools.update(|v| *v = !*v)
                            >
                                {move || if show_more_tools.get() { "Tools ▴" } else { "⋯ Tools" }}
                            </button>
                        </div>
                    </div>

                    <Show when=move || show_more_tools.get()>
                        <div class="row" style="margin-top: 0.55rem; padding-top: 0.55rem; border-top: 1px solid var(--border); gap: 0.35rem;">
                            <button
                                type="button"
                                class="btn btn-sm"
                                aria-expanded=move || if show_inspect.get() { "true" } else { "false" }
                                on:click=move |_| show_inspect.update(|v| *v = !*v)
                            >
                                <span aria-hidden="true">"⇄ "</span>"Raw Font Preview"
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                aria-expanded=move || if show_revisions.get() { "true" } else { "false" }
                                on:click=load_revisions
                            >
                                "Revisions"
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                data-testid="block-report-issue-btn"
                                title="Report a rendering or transcoding issue for this block"
                                on:click=move |_| on_report_issue.run(block_id_sv.get_value())
                            >
                                <span aria-hidden="true">"⚑ "</span>"Report Rendering Issue"
                            </button>
                            <Show when=can_edit>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    on:click=move |_| run_ai_improve("clean-typos")
                                >
                                    <span aria-hidden="true">"✨ "</span>"AI Fix Typos"
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    on:click=move |_| run_ai_improve("vision-ocr")
                                >
                                    <span aria-hidden="true">"👁 "</span>"Vision OCR"
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    on:click=move |_| run_ai_improve("translate")
                                >
                                    "Translate EN"
                                </button>
                            </Show>
                        </div>

                        <Show when=move || show_inspect.get()>
                            <div class="popover-panel" data-testid="block-font-inspector">
                                <div class="row" style="gap: 0.45rem; margin-bottom: 0.35rem; flex-wrap: wrap;">
                                    {move || {
                                        let fi = block_font_info.get();
                                        let cls = font_provenance_badge_class(&fi);
                                        let name = fi.badge_name();
                                        let tag = fi.provenance_tag();
                                        let tip = fi.tooltip();
                                        let fp = font_fp_sv.get_value();
                                        let short_fp = if fp.is_empty() {
                                            "(none)".to_string()
                                        } else {
                                            fp.chars().take(16).collect()
                                        };
                                        view! {
                                            <span class=cls title=tip>
                                                <span class="font-prov-name">{name}</span>
                                                <span class="font-prov-tag">{tag}</span>
                                            </span>
                                            <span class="mono" style="color: var(--ink-muted);">
                                                {format!(
                                                    "PDF: {} · Classifier: {} ({}) · Fingerprint: {}",
                                                    fi.raw_font_name,
                                                    fi.resolved_font.as_str(),
                                                    fi.tier.short_label(),
                                                    short_fp
                                                )}
                                            </span>
                                        }
                                    }}
                                </div>
                                <div class="mono" style="background: #fff; padding: 0.4rem; border: 1px solid var(--border); border-radius: 6px; margin-bottom: 0.45rem; word-break: break-all;">
                                    {move || raw_text_sv.get_value()}
                                </div>
                                <div class="row" style="margin-bottom: 0.4rem;">
                                    <select
                                        class="select"
                                        aria-label="Preview legacy font mapping"
                                        style="width: auto; padding: 0.22rem 0.5rem;"
                                        prop:value=move || preview_font.get()
                                        on:change=move |ev| preview_font.set(api::event_target_value(&ev))
                                    >
                                        {LegacyFont::selectable_legacy_fonts().iter().map(|f| view! {
                                            <option value=f.as_str()>{f.as_str()}</option>
                                        }).collect_view()}
                                    </select>
                                    <button
                                        type="button"
                                        class="btn btn-sm btn-primary"
                                        on:click=move |_| {
                                            let converted = wasm_preview();
                                            unicode_val.set(converted.clone());
                                            persist_text(converted, false, Some(preview_font.get_untracked()), false);
                                        }
                                    >
                                        "Apply Mapping"
                                    </button>
                                </div>
                                <div class="dev-text" lang="ne" style="background: #fff; padding: 0.45rem; border-radius: 6px; border: 1px solid var(--border);">
                                    {wasm_preview}
                                </div>
                            </div>
                        </Show>

                        <Show when=move || show_revisions.get()>
                            <div class="popover-panel">
                                <Show
                                    when=move || !revisions.get().is_empty()
                                    fallback=|| view! { <div style="color: var(--ink-muted);">"No edits recorded yet."</div> }
                                >
                                    <For
                                        each=move || revisions.get()
                                        key=|r| r.id.clone()
                                        children=move |rev| {
                                            let rid_sv = StoredValue::new(rev.id.clone());
                                            view! {
                                                <div style="padding: 0.35rem 0; border-bottom: 1px solid var(--border);">
                                                    <div class="row" style="justify-content: space-between;">
                                                        <span class="mono">{format!("{} · {}", rev.created_at, rev.reason)}</span>
                                                        <Show when=can_edit>
                                                            <button
                                                                type="button"
                                                                class="btn btn-sm"
                                                                on:click=move |_| {
                                                                    let b = block_id_sv.get_value();
                                                                    let r = rid_sv.get_value();
                                                                    spawn_local(async move {
                                                                        match api::rollback_revision(&b, &r).await {
                                                                            Ok(updated) => {
                                                                                apply_updated_block(updated);
                                                                                toast.set(Some("Rolled back revision".to_string()));
                                                                            }
                                                                            Err(e) => toast.set(Some(e)),
                                                                        }
                                                                    });
                                                                }
                                                            >
                                                                "Rollback"
                                                            </button>
                                                        </Show>
                                                    </div>
                                                    <div class="dev-text" lang="ne" style="font-size: 0.9rem;">{rev.new_text.clone()}</div>
                                                </div>
                                            }
                                        }
                                    />
                                </Show>
                            </div>
                        </Show>
                    </Show>
                </div>
            </Show>
        </div>
    }
}
