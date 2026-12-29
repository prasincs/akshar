//! Browser-local persistence for opt-in saved PDF forms (`localStorage` index +
//! IndexedDB source PDF bytes). Nothing leaves the browser; saving is strictly off
//! by default unless the user opts in on `/fill` or via `?save=1`.

use crate::form_schema::FormFieldType;
use akshar_pdf::{FillRect, FillTextAlign, pdf_sha256_hex};
use serde::{Deserialize, Serialize};

#[cfg(target_arch = "wasm32")]
const STORAGE_KEY: &str = "akshar_saved_forms_v1";
#[cfg(target_arch = "wasm32")]
const IDB_NAME: &str = "akshar_saved_forms_db";
#[cfg(target_arch = "wasm32")]
const IDB_STORE: &str = "pdfs";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedFormField {
    pub id: String,
    pub page_number: usize,
    pub rect: FillRect,
    pub text: String,
    pub font_size_pt: f32,
    pub color: String,
    #[serde(default)]
    pub align: FillTextAlign,
    pub label: String,
    pub suggested: bool,
    #[serde(default)]
    pub field_type: FormFieldType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedFormMeta {
    pub id: String,
    #[serde(default)]
    pub pdf_sha256: String,
    pub filename: String,
    pub page_count: usize,
    pub updated_at_ms: f64,
    pub filled_count: usize,
    pub total_count: usize,
}

impl SavedFormMeta {
    /// Percentage of fields with non-empty trimmed answers (`0..=100`).
    pub fn percent_filled(&self) -> u32 {
        if self.total_count == 0 {
            return 0;
        }
        ((self.filled_count as f64 / self.total_count as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u32
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedFormRecord {
    pub meta: SavedFormMeta,
    pub fields: Vec<SavedFormField>,
}

/// Collision-resistant SHA-256 lowercase hex digest of the source PDF bytes.
pub fn form_id_from_bytes(bytes: &[u8]) -> String {
    pdf_sha256_hex(bytes)
}

/// Generate a unique draft ID decoupled from the source PDF hash so starting
/// a second application from the same blank template never overwrites the first.
pub fn new_draft_id(pdf_sha256: &str, now_ms: f64, seq: u64) -> String {
    let prefix: String = pdf_sha256
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(12)
        .collect();
    let ts = if now_ms.is_finite() && now_ms > 0.0 {
        now_ms as u64
    } else {
        0
    };
    #[cfg(target_arch = "wasm32")]
    let rand_bits = (js_sys::Math::random() * (u32::MAX as f64)) as u32;
    #[cfg(not(target_arch = "wasm32"))]
    let rand_bits = 0u32;
    format!("draft-{prefix}-{ts:x}-{seq:x}-{rand_bits:08x}")
}

/// Count `(filled_count, total_count)` across fillable (non-manual-only) fields.
pub fn compute_progress(fields: &[SavedFormField]) -> (usize, usize) {
    let fillable = fields.iter().filter(|f| !f.field_type.is_manual_only());
    let mut filled = 0usize;
    let mut total = 0usize;
    for f in fillable {
        total += 1;
        if !f.text.trim().is_empty() {
            filled += 1;
        }
    }
    (filled, total)
}

/// Insert or replace a record by `meta.id`, sorting newest-first.
pub fn upsert_record(records: &mut Vec<SavedFormRecord>, record: SavedFormRecord) {
    records.retain(|r| r.meta.id != record.meta.id);
    records.push(record);
    records.sort_by(|a, b| {
        b.meta
            .updated_at_ms
            .partial_cmp(&a.meta.updated_at_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// Remove a record by `id`.
pub fn remove_record(records: &mut Vec<SavedFormRecord>, id: &str) {
    records.retain(|r| r.meta.id != id);
}

/// Lifetime-independent per-draft persistence coordinator.
///
/// Tracks generation tokens and explicit opt-out outside Leptos component owners so
/// unmounting `/fill` mid-operation can never leave deleted answer metadata behind
/// or let a stale delayed save resurrect a deleted draft.
#[derive(Debug, Default)]
pub struct DraftCoordinator {
    entries: std::collections::HashMap<String, (u64, bool)>,
}

impl DraftCoordinator {
    pub fn begin_save(&mut self, draft_id: &str) -> u64 {
        let entry = self.entries.entry(draft_id.to_owned()).or_insert((0, false));
        entry.0 = entry.0.wrapping_add(1);
        entry.1 = false;
        entry.0
    }

    pub fn begin_delete(&mut self, draft_id: &str) -> u64 {
        let entry = self.entries.entry(draft_id.to_owned()).or_insert((0, true));
        entry.0 = entry.0.wrapping_add(1);
        entry.1 = true;
        entry.0
    }

    pub fn can_commit_save(&self, draft_id: &str, generation: u64) -> bool {
        self.entries
            .get(draft_id)
            .is_some_and(|&(cur, opted_out)| cur == generation && !opted_out)
    }

    pub fn current_generation(&self, draft_id: &str) -> u64 {
        self.entries.get(draft_id).map_or(0, |&(cur, _)| cur)
    }

    pub fn can_commit_delete(&self, draft_id: &str, generation: u64) -> bool {
        self.entries
            .get(draft_id)
            .is_some_and(|&(cur, opted_out)| cur == generation && opted_out)
    }
}

thread_local! {
    static DRAFT_COORDINATOR: std::cell::RefCell<DraftCoordinator> =
        std::cell::RefCell::new(DraftCoordinator::default());
}

pub fn begin_draft_save(draft_id: &str) -> u64 {
    DRAFT_COORDINATOR.with(|c| c.borrow_mut().begin_save(draft_id))
}

pub fn begin_draft_delete(draft_id: &str) -> u64 {
    DRAFT_COORDINATOR.with(|c| c.borrow_mut().begin_delete(draft_id))
}

pub fn can_commit_draft_save(draft_id: &str, generation: u64) -> bool {
    DRAFT_COORDINATOR.with(|c| c.borrow().can_commit_save(draft_id, generation))
}

pub fn draft_generation(draft_id: &str) -> u64 {
    DRAFT_COORDINATOR.with(|c| c.borrow().current_generation(draft_id))
}

pub fn can_commit_draft_delete(draft_id: &str, generation: u64) -> bool {
    DRAFT_COORDINATOR.with(|c| c.borrow().can_commit_delete(draft_id, generation))
}

#[cfg(target_arch = "wasm32")]
pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

#[cfg(not(target_arch = "wasm32"))]
pub fn now_ms() -> f64 {
    0.0
}

#[cfg(target_arch = "wasm32")]
pub fn list_saved_forms() -> Vec<SavedFormRecord> {
    let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else {
        return Vec::new();
    };
    let Ok(Some(raw)) = storage.get_item(STORAGE_KEY) else {
        return Vec::new();
    };
    let mut records: Vec<SavedFormRecord> = serde_json::from_str(&raw).unwrap_or_default();
    records.sort_by(|a, b| {
        b.meta
            .updated_at_ms
            .partial_cmp(&a.meta.updated_at_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    records
}

#[cfg(not(target_arch = "wasm32"))]
pub fn list_saved_forms() -> Vec<SavedFormRecord> {
    Vec::new()
}

#[cfg(target_arch = "wasm32")]
pub fn get_saved_form(id: &str) -> Option<SavedFormRecord> {
    list_saved_forms().into_iter().find(|r| r.meta.id == id)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn get_saved_form(_id: &str) -> Option<SavedFormRecord> {
    None
}

#[cfg(target_arch = "wasm32")]
pub fn save_form_record(record: SavedFormRecord) -> Result<(), String> {
    let storage = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .ok_or_else(|| "localStorage is unavailable in this browser.".to_string())?;
    let mut records = list_saved_forms();
    upsert_record(&mut records, record);
    let json = serde_json::to_string(&records)
        .map_err(|e| format!("Failed serializing saved form metadata: {e}"))?;
    storage
        .set_item(STORAGE_KEY, &json)
        .map_err(|e| format!("Could not save form metadata to localStorage: {e:?}"))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save_form_record(_record: SavedFormRecord) -> Result<(), String> {
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub fn delete_form_record(id: &str) -> Result<(), String> {
    let storage = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .ok_or_else(|| "localStorage is unavailable in this browser.".to_string())?;
    let mut records = list_saved_forms();
    remove_record(&mut records, id);
    let json = serde_json::to_string(&records)
        .map_err(|e| format!("Failed serializing saved form index: {e}"))?;
    storage
        .set_item(STORAGE_KEY, &json)
        .map_err(|e| format!("Could not remove form metadata from localStorage: {e:?}"))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn delete_form_record(_id: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(target_arch = "wasm32")]
mod idb {
    use super::{IDB_NAME, IDB_STORE};
    use js_sys::{Promise, Uint8Array};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{IdbDatabase, IdbTransaction, IdbTransactionMode};

    fn format_js_err(err: wasm_bindgen::JsValue) -> String {
        err.as_string().unwrap_or_else(|| {
            js_sys::Reflect::get(&err, &"message".into())
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_else(|| format!("{err:?}"))
        })
    }

    /// Synchronously attaches `oncomplete`/`onerror`/`onabort` BEFORE any `.await`,
    /// avoiding the W3C IndexedDB auto-commit race.
    struct TxWatcher {
        promise: Promise,
    }

    impl TxWatcher {
        fn new(tx: &IdbTransaction) -> Self {
            let promise = Promise::new(&mut |resolve, reject| {
                let resolve_ok = resolve;
                let on_complete = Closure::once(move |_: web_sys::Event| {
                    let _ = resolve_ok.call1(&wasm_bindgen::JsValue::NULL, &wasm_bindgen::JsValue::NULL);
                });
                let reject_err = reject.clone();
                let tx_err = tx.clone();
                let on_error = Closure::once(move |_: web_sys::Event| {
                    let msg = tx_err
                        .error()
                        .map(|e| format_js_err(e.into()))
                        .unwrap_or_else(|| "IndexedDB transaction failed".to_string());
                    let _ = reject_err.call1(
                        &wasm_bindgen::JsValue::NULL,
                        &wasm_bindgen::JsValue::from_str(&msg),
                    );
                });
                let tx_abort = tx.clone();
                let on_abort = Closure::once(move |_: web_sys::Event| {
                    let msg = tx_abort
                        .error()
                        .map(|e| format_js_err(e.into()))
                        .unwrap_or_else(|| "IndexedDB transaction aborted".to_string());
                    let _ = reject.call1(
                        &wasm_bindgen::JsValue::NULL,
                        &wasm_bindgen::JsValue::from_str(&msg),
                    );
                });
                tx.set_oncomplete(Some(on_complete.as_ref().unchecked_ref()));
                tx.set_onerror(Some(on_error.as_ref().unchecked_ref()));
                tx.set_onabort(Some(on_abort.as_ref().unchecked_ref()));
                on_complete.forget();
                on_error.forget();
                on_abort.forget();
            });
            Self { promise }
        }

        async fn wait(self) -> Result<(), String> {
            JsFuture::from(self.promise).await.map_err(format_js_err)?;
            Ok(())
        }
    }

    async fn open_db() -> Result<IdbDatabase, String> {
        let window = web_sys::window().ok_or_else(|| "No browser window".to_string())?;
        let factory = window
            .indexed_db()
            .map_err(format_js_err)?
            .ok_or_else(|| "IndexedDB is unavailable".to_string())?;
        let open_req = factory.open_with_u32(IDB_NAME, 1).map_err(format_js_err)?;
        let req_clone = open_req.clone();
        let on_upgrade = Closure::once(move |_ev: web_sys::IdbVersionChangeEvent| {
            if let Ok(db) = req_clone.result().and_then(|v| v.dyn_into::<IdbDatabase>())
                && !db.object_store_names().contains(IDB_STORE)
            {
                let _ = db.create_object_store(IDB_STORE);
            }
        });
        open_req.set_onupgradeneeded(Some(on_upgrade.as_ref().unchecked_ref()));

        let req_for_promise = open_req.clone();
        let promise = Promise::new(&mut |resolve, reject| {
            let ok_req = req_for_promise.clone();
            let on_ok = Closure::once(move |_: web_sys::Event| {
                let _ = resolve.call1(&wasm_bindgen::JsValue::NULL, &ok_req.result().unwrap_or_default());
            });
            let err_req = req_for_promise.clone();
            let on_err = Closure::once(move |_: web_sys::Event| {
                let _ = reject.call1(
                    &wasm_bindgen::JsValue::NULL,
                    &err_req.error().ok().flatten().map(Into::into).unwrap_or_default(),
                );
            });
            req_for_promise.set_onsuccess(Some(on_ok.as_ref().unchecked_ref()));
            req_for_promise.set_onerror(Some(on_err.as_ref().unchecked_ref()));
            on_ok.forget();
            on_err.forget();
        });
        let db_val = JsFuture::from(promise).await.map_err(format_js_err)?;
        on_upgrade.forget();
        db_val.dyn_into::<IdbDatabase>().map_err(format_js_err)
    }

    pub async fn put_pdf(id: &str, bytes: &[u8]) -> Result<(), String> {
        let db = open_db().await?;
        let tx = db
            .transaction_with_str_and_mode(IDB_STORE, IdbTransactionMode::Readwrite)
            .map_err(format_js_err)?;
        let watcher = TxWatcher::new(&tx);
        let store = tx.object_store(IDB_STORE).map_err(format_js_err)?;
        let data = Uint8Array::from(bytes);
        let req = store
            .put_with_key(&data, &wasm_bindgen::JsValue::from_str(id))
            .map_err(format_js_err)?;
        let req_res = await_request(req).await;
        let tx_res = watcher.wait().await;
        db.close();
        req_res?;
        tx_res?;
        Ok(())
    }

    pub async fn get_pdf(id: &str) -> Result<Option<Vec<u8>>, String> {
        let db = open_db().await?;
        let tx = db
            .transaction_with_str_and_mode(IDB_STORE, IdbTransactionMode::Readonly)
            .map_err(format_js_err)?;
        let watcher = TxWatcher::new(&tx);
        let store = tx.object_store(IDB_STORE).map_err(format_js_err)?;
        let req = store
            .get(&wasm_bindgen::JsValue::from_str(id))
            .map_err(format_js_err)?;
        let val = await_request(req).await;
        let tx_res = watcher.wait().await;
        db.close();
        let val = val?;
        tx_res?;
        if val.is_undefined() || val.is_null() {
            return Ok(None);
        }
        let arr = val
            .dyn_into::<Uint8Array>()
            .map_err(|_| "Stored PDF entry is invalid".to_string())?;
        Ok(Some(arr.to_vec()))
    }

    pub async fn delete_pdf(id: &str) -> Result<(), String> {
        let db = open_db().await?;
        let tx = db
            .transaction_with_str_and_mode(IDB_STORE, IdbTransactionMode::Readwrite)
            .map_err(format_js_err)?;
        let watcher = TxWatcher::new(&tx);
        let store = tx.object_store(IDB_STORE).map_err(format_js_err)?;
        let req = store
            .delete(&wasm_bindgen::JsValue::from_str(id))
            .map_err(format_js_err)?;
        let req_res = await_request(req).await;
        let tx_res = watcher.wait().await;
        db.close();
        req_res?;
        tx_res?;
        Ok(())
    }

    async fn await_request(req: web_sys::IdbRequest) -> Result<wasm_bindgen::JsValue, String> {
        let req_for_promise = req.clone();
        let promise = Promise::new(&mut |resolve, reject| {
            let ok_req = req_for_promise.clone();
            let on_ok = Closure::once(move |_: web_sys::Event| {
                let _ = resolve.call1(&wasm_bindgen::JsValue::NULL, &ok_req.result().unwrap_or_default());
            });
            let err_req = req_for_promise.clone();
            let on_err = Closure::once(move |_: web_sys::Event| {
                let _ = reject.call1(
                    &wasm_bindgen::JsValue::NULL,
                    &err_req.error().ok().flatten().map(Into::into).unwrap_or_default(),
                );
            });
            req_for_promise.set_onsuccess(Some(on_ok.as_ref().unchecked_ref()));
            req_for_promise.set_onerror(Some(on_err.as_ref().unchecked_ref()));
            on_ok.forget();
            on_err.forget();
        });
        JsFuture::from(promise).await.map_err(format_js_err)
    }
}

#[cfg(target_arch = "wasm32")]
pub async fn save_pdf_bytes(id: &str, bytes: &[u8]) -> Result<(), String> {
    idb::put_pdf(id, bytes).await
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn save_pdf_bytes(_id: &str, _bytes: &[u8]) -> Result<(), String> {
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub async fn load_pdf_bytes(id: &str) -> Result<Option<Vec<u8>>, String> {
    idb::get_pdf(id).await
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn load_pdf_bytes(_id: &str) -> Result<Option<Vec<u8>>, String> {
    Ok(None)
}

#[cfg(target_arch = "wasm32")]
pub async fn delete_pdf_bytes(id: &str) -> Result<(), String> {
    idb::delete_pdf(id).await
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn delete_pdf_bytes(_id: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(id: &str, text: &str) -> SavedFormField {
        SavedFormField {
            id: id.into(),
            page_number: 1,
            rect: FillRect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 18.0,
            },
            text: text.into(),
            font_size_pt: 10.0,
            color: "#0033CC".into(),
            align: FillTextAlign::Left,
            label: id.into(),
            suggested: true,
            field_type: FormFieldType::Text,
            max_length: None,
            required: false,
        }
    }

    #[test]
    fn percent_filled_handles_empty_whitespace_and_manual_only() {
        let mut sig = field("sig", "");
        sig.field_type = FormFieldType::Signature;
        let fields = vec![field("a", "Demo"), field("b", "   "), field("c", "नमूना"), sig];
        let (filled, total) = compute_progress(&fields);
        assert_eq!((filled, total), (2, 3));
        let meta = SavedFormMeta {
            id: "form-1".into(),
            pdf_sha256: "abc".into(),
            filename: "sample.pdf".into(),
            page_count: 1,
            updated_at_ms: 1.0,
            filled_count: filled,
            total_count: total,
        };
        assert_eq!(meta.percent_filled(), 67);
        assert_eq!(
            SavedFormMeta {
                total_count: 0,
                filled_count: 0,
                ..meta
            }
            .percent_filled(),
            0
        );
    }

    #[test]
    fn form_id_is_sha256_hex() {
        let id = form_id_from_bytes(b"%PDF-1.4");
        assert_eq!(id.len(), 64);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(id, form_id_from_bytes(b"%PDF-1.4"));
        assert_ne!(id, form_id_from_bytes(b"%PDF-1.5"));
        let d1 = new_draft_id(&id, 1000.0, 1);
        let d2 = new_draft_id(&id, 1000.0, 2);
        assert_ne!(d1, d2);
        assert!(d1.starts_with("draft-"));
    }

    #[test]
    fn upsert_and_remove_sort_newest_first() {
        let mut records = Vec::new();
        upsert_record(
            &mut records,
            SavedFormRecord {
                meta: SavedFormMeta {
                    id: "old".into(),
                    pdf_sha256: "sha1".into(),
                    filename: "old.pdf".into(),
                    page_count: 1,
                    updated_at_ms: 10.0,
                    filled_count: 0,
                    total_count: 2,
                },
                fields: vec![],
            },
        );
        upsert_record(
            &mut records,
            SavedFormRecord {
                meta: SavedFormMeta {
                    id: "new".into(),
                    pdf_sha256: "sha1".into(),
                    filename: "new.pdf".into(),
                    page_count: 2,
                    updated_at_ms: 20.0,
                    filled_count: 1,
                    total_count: 2,
                },
                fields: vec![],
            },
        );
        assert_eq!(records[0].meta.id, "new");
        remove_record(&mut records, "new");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].meta.id, "old");
    }

    #[test]
    fn coordinator_prevents_stale_save_and_allows_delete_after_unmount() {
        let mut coord = DraftCoordinator::default();
        // 1. User saves draft containing answers (IDB write in flight).
        let save_gen = coord.begin_save("draft-1");
        assert!(coord.can_commit_save("draft-1", save_gen));

        // 2. User disables Save state to Library while IDB save is pending.
        let del_gen = coord.begin_delete("draft-1");

        // 3. Editor unmounts — coordinator state persists independently of signals.
        // 4. Deletion completes -> still allowed to remove metadata.
        assert!(coord.can_commit_delete("draft-1", del_gen));
        // 5. Delayed save resolves later -> must NOT resurrect deleted metadata.
        assert!(!coord.can_commit_save("draft-1", save_gen));

        // 6. If user re-enables saving later, stale delete must NOT wipe new save.
        let save_gen_2 = coord.begin_save("draft-1");
        assert!(!coord.can_commit_delete("draft-1", del_gen));
        assert!(coord.can_commit_save("draft-1", save_gen_2));
    }

    #[test]
    fn resume_generation_detects_opt_out_delete_then_opt_in_while_pending() {
        let mut coord = DraftCoordinator::default();
        // 1. Resume starts while draft is untouched (gen = 0).
        let resume_start_gen = coord.current_generation("draft-2");
        assert_eq!(resume_start_gen, 0);

        // 2. User disables saving and deletion completes while resume is pending.
        let del_gen = coord.begin_delete("draft-2");
        assert!(coord.can_commit_delete("draft-2", del_gen));

        // 3. User re-enables saving before resume completes.
        let _save_gen = coord.begin_save("draft-2");

        // 4. Resume completes: even though saving is enabled again, generation moved
        //    so resume must NOT mark the deleted PDF as persisted.
        assert_ne!(coord.current_generation("draft-2"), resume_start_gen);
    }
}
