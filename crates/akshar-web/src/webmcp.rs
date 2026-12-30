//! WebMCP (`navigator.modelContext`) + `window.__aksharWebMcp` browser automation & AI agent bridge.
//! Pure Rust / `wasm-bindgen` with zero external JS libraries.

use js_sys::{Array, Function, Object, Promise, Reflect};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::future_to_promise;

type ToolHandler = Rc<dyn Fn(Value) -> Promise>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum NativeRegistrationState {
    Unsupported,
    Pending,
    Registered,
    Failed(String),
}

impl NativeRegistrationState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Pending => "pending",
            Self::Registered => "registered",
            Self::Failed(_) => "failed",
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }
}

struct RegisteredTool {
    owner: u64,
    name: String,
    description: String,
    input_schema: Value,
    handler: ToolHandler,
    native_state: NativeRegistrationState,
    // Keep the native `navigator.modelContext` execute closure alive only while this tool
    // registration owns the name, preventing `Closure::forget()` leaks on remounts.
    _mc_exec: Option<Closure<dyn Fn(JsValue) -> Promise>>,
}

thread_local! {
    static REGISTRY: RefCell<HashMap<String, RegisteredTool>> = RefCell::new(HashMap::new());
    static BRIDGE_INSTALLED: RefCell<bool> = const { RefCell::new(false) };
    static NEXT_OWNER_ID: Cell<u64> = const { Cell::new(1) };
}

fn next_owner_id() -> u64 {
    NEXT_OWNER_ID.with(|id| {
        let cur = id.get();
        id.set(cur.wrapping_add(1).max(1));
        cur
    })
}

/// Ensure `window.__aksharWebMcp` is installed once on startup.
pub fn init_bridge() {
    let already = BRIDGE_INSTALLED.with(|b| *b.borrow());
    if already {
        return;
    }
    let Some(win) = web_sys::window() else {
        return;
    };

    let obj = Object::new();
    let _ = Reflect::set(&obj, &"version".into(), &"1.0".into());

    // listTools(): Array<{ name, description, inputSchema }>
    let list_fn = Closure::<dyn Fn() -> Array>::new(|| {
        let arr = Array::new();
        REGISTRY.with(|reg| {
            for t in reg.borrow().values() {
                let item = json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema,
                });
                if let Ok(js) = js_sys::JSON::parse(&item.to_string()) {
                    arr.push(&js);
                }
            }
        });
        arr
    });
    let _ = Reflect::set(&obj, &"listTools".into(), list_fn.as_ref());
    list_fn.forget();

    // callTool(name, argsJsonOrObj): Promise<unknown>
    let call_fn = Closure::<dyn Fn(String, JsValue) -> Promise>::new(
        |name: String, args_js: JsValue| {
            let args_val = match parse_tool_args(&args_js) {
                Ok(val) => val,
                Err(msg) => return Promise::reject(&JsValue::from_str(&msg)),
            };

            let maybe_handler =
                REGISTRY.with(|reg| reg.borrow().get(&name).map(|t| t.handler.clone()));
            match maybe_handler {
                Some(handler) => handler(args_val),
                None => Promise::reject(&JsValue::from_str(&format!("Unknown WebMCP tool: {name}"))),
            }
        },
    );
    let _ = Reflect::set(&obj, &"callTool".into(), call_fn.as_ref());
    call_fn.forget();

    // hasNavigatorModelContext(): boolean (true when either document or navigator exposes it)
    let has_nav = has_navigator_model_context(&win);
    let has_doc = has_document_model_context(&win);
    let _ = Reflect::set(
        &obj,
        &"navigatorModelContext".into(),
        &JsValue::from_bool(has_nav),
    );
    let _ = Reflect::set(
        &obj,
        &"documentModelContext".into(),
        &JsValue::from_bool(has_doc),
    );

    // getDiagnostics(): { navigatorModelContext, documentModelContext, modelContextSource, tools: [...] }
    let diag_fn = Closure::<dyn Fn() -> JsValue>::new(|| {
        let (has_nav_now, has_doc_now, source_now) = web_sys::window()
            .map(|w| {
                let nav = has_navigator_model_context(&w);
                let doc = has_document_model_context(&w);
                let src = if doc {
                    "document"
                } else if nav {
                    "navigator"
                } else {
                    "none"
                };
                (nav, doc, src)
            })
            .unwrap_or((false, false, "none"));
        let tools: Vec<Value> = REGISTRY.with(|reg| {
            reg.borrow()
                .values()
                .map(|t| {
                    serde_json::json!({
                        "name": t.name,
                        "nativeState": t.native_state.as_str(),
                        "error": t.native_state.error(),
                    })
                })
                .collect()
        });
        let registered = tools.iter().filter(|t| t["nativeState"] == "registered").count();
        let failed = tools.iter().filter(|t| t["nativeState"] == "failed").count();
        let payload = serde_json::json!({
            "navigatorModelContext": has_nav_now,
            "documentModelContext": has_doc_now,
            "modelContextSource": source_now,
            "totalTools": tools.len(),
            "nativeRegisteredCount": registered,
            "nativeFailedCount": failed,
            "tools": tools,
        });
        js_sys::JSON::parse(&payload.to_string()).unwrap_or(JsValue::NULL)
    });
    let _ = Reflect::set(&obj, &"getDiagnostics".into(), diag_fn.as_ref());
    diag_fn.forget();

    let _ = Reflect::set(&win, &"__aksharWebMcp".into(), &obj);
    BRIDGE_INSTALLED.with(|b| *b.borrow_mut() = true);
}

fn parse_tool_args(args_js: &JsValue) -> Result<Value, String> {
    if args_js.is_undefined() || args_js.is_null() {
        Ok(Value::Object(serde_json::Map::new()))
    } else if let Some(s) = args_js.as_string() {
        serde_json::from_str(&s).map_err(|e| format!("Invalid JSON arguments string: {e}"))
    } else {
        let json_str = js_sys::JSON::stringify(args_js)
            .ok()
            .and_then(|s| s.as_string())
            .ok_or_else(|| "Unable to serialize tool arguments as JSON.".to_string())?;
        serde_json::from_str(&json_str).map_err(|e| format!("Invalid JSON arguments: {e}"))
    }
}

fn has_navigator_model_context(win: &web_sys::Window) -> bool {
    let nav = win.navigator();
    Reflect::get(&nav, &"modelContext".into())
        .map(|v| !v.is_undefined() && !v.is_null())
        .unwrap_or(false)
}

fn has_document_model_context(win: &web_sys::Window) -> bool {
    let Some(doc) = win.document() else {
        return false;
    };
    Reflect::get(&doc, &"modelContext".into())
        .map(|v| !v.is_undefined() && !v.is_null())
        .unwrap_or(false)
}

/// Prefer `document.modelContext` (Chrome 159+), falling back to `navigator.modelContext`.
fn get_model_context(win: &web_sys::Window) -> Option<(&'static str, JsValue)> {
    if let Some(doc) = win.document()
        && let Ok(mc) = Reflect::get(&doc, &"modelContext".into())
        && !mc.is_undefined()
        && !mc.is_null()
    {
        return Some(("document.modelContext", mc));
    }
    if let Ok(mc) = Reflect::get(&win.navigator(), &"modelContext".into())
        && !mc.is_undefined()
        && !mc.is_null()
    {
        return Some(("navigator.modelContext", mc));
    }
    None
}

/// Register a synchronous tool into `window.__aksharWebMcp` AND (when supported by Chrome)
/// into `navigator.modelContext.registerTool(...)`, returning an owner token for safe cleanup.
pub fn register_sync_tool_owned<F>(
    name: &str,
    description: &str,
    input_schema: Value,
    handler: F,
) -> u64
where
    F: Fn(Value) -> Result<Value, String> + 'static,
{
    init_bridge();
    let owner = next_owner_id();
    let handler_rc = Rc::new(handler);
    let async_handler: ToolHandler = Rc::new(move |args: Value| {
        let h = handler_rc.clone();
        future_to_promise(async move {
            match h(args) {
                Ok(val) => js_sys::JSON::parse(&val.to_string())
                    .map_err(|e| JsValue::from_str(&format!("{e:?}"))),
                Err(msg) => Err(JsValue::from_str(&msg)),
            }
        })
    });

    // Unregister any existing native registration with the same name first to avoid
    // InvalidStateError and dropping a live Closure during component remounts.
    // Chrome 159's document.modelContext may not expose unregisterTool, so guard it.
    if let Some(win) = web_sys::window()
        && let Some((_, mc)) = get_model_context(&win)
        && let Ok(unreg_fn) = Reflect::get(&mc, &"unregisterTool".into())
        && let Ok(func) = unreg_fn.dyn_into::<Function>()
        && REGISTRY.with(|reg| reg.borrow().contains_key(name))
    {
        let _ = func.call1(&mc, &JsValue::from_str(name));
    }

    // Also register with native WebMCP (document.modelContext or navigator.modelContext)
    let mut mc_exec = None;
    let mut native_state = NativeRegistrationState::Unsupported;
    let mut pending_promise: Option<Promise> = None;
    if let Some(win) = web_sys::window()
        && let Some((mc_source, mc)) = get_model_context(&win)
        && let Ok(reg_fn) = Reflect::get(&mc, &"registerTool".into())
    {
        match reg_fn.dyn_into::<Function>() {
            Ok(func) => {
                let tool_obj = Object::new();
                let _ = Reflect::set(&tool_obj, &"name".into(), &JsValue::from_str(name));
                let _ = Reflect::set(
                    &tool_obj,
                    &"description".into(),
                    &JsValue::from_str(description),
                );
                if let Ok(schema_js) = js_sys::JSON::parse(&input_schema.to_string()) {
                    let _ = Reflect::set(&tool_obj, &"inputSchema".into(), &schema_js);
                }
                let h_clone = async_handler.clone();
                let exec = Closure::<dyn Fn(JsValue) -> Promise>::new(move |args_js: JsValue| {
                    match parse_tool_args(&args_js) {
                        Ok(args_val) => h_clone(args_val),
                        Err(msg) => Promise::reject(&JsValue::from_str(&msg)),
                    }
                });
                let _ = Reflect::set(&tool_obj, &"execute".into(), exec.as_ref());
                match func.call1(&mc, &tool_obj) {
                    Ok(ret) => {
                        mc_exec = Some(exec);
                        if ret.is_instance_of::<Promise>()
                            && let Ok(promise) = ret.dyn_into::<Promise>()
                        {
                            // In Chromium 151+, registerTool returns a Promise; settle asynchronously
                            // before reporting Registered vs Failed.
                            native_state = NativeRegistrationState::Pending;
                            pending_promise = Some(promise);
                        } else {
                            native_state = NativeRegistrationState::Registered;
                        }
                    }
                    Err(err) => {
                        let msg = err.as_string().unwrap_or_else(|| format!("{err:?}"));
                        native_state = NativeRegistrationState::Failed(msg);
                    }
                }
            }
            Err(_) => {
                native_state = NativeRegistrationState::Failed(format!(
                    "{mc_source}.registerTool is not callable"
                ));
            }
        }
    }

    REGISTRY.with(|reg| {
        reg.borrow_mut().insert(
            name.to_string(),
            RegisteredTool {
                owner,
                name: name.to_string(),
                description: description.to_string(),
                input_schema,
                handler: async_handler,
                native_state,
                _mc_exec: mc_exec,
            },
        );
    });

    if let Some(promise) = pending_promise {
        let name_owned = name.to_string();
        wasm_bindgen_futures::spawn_local(async move {
            let outcome = wasm_bindgen_futures::JsFuture::from(promise).await;
            REGISTRY.with(|reg| {
                let mut map = reg.borrow_mut();
                if let Some(tool) = map.get_mut(&name_owned)
                    && tool.owner == owner
                {
                    tool.native_state = match outcome {
                        Ok(_) => NativeRegistrationState::Registered,
                        Err(err) => {
                            let msg = err.as_string().unwrap_or_else(|| {
                                Reflect::get(&err, &"message".into())
                                    .ok()
                                    .and_then(|v| v.as_string())
                                    .unwrap_or_else(|| format!("{err:?}"))
                            });
                            NativeRegistrationState::Failed(msg)
                        }
                    };
                }
            });
        });
    }
    owner
}

/// Register a global synchronous tool into `window.__aksharWebMcp` and `navigator.modelContext`.
pub fn register_sync_tool<F>(name: &str, description: &str, input_schema: Value, handler: F)
where
    F: Fn(Value) -> Result<Value, String> + 'static,
{
    let _ = register_sync_tool_owned(name, description, input_schema, handler);
}

/// Unregister `name` only if `owner` still owns the active registration.
/// Prevents an unmounting component's cleanup from deleting a newly mounted replacement's tool.
pub fn unregister_tool_owned(name: &str, owner: u64) {
    let removed = REGISTRY.with(|reg| {
        let mut map = reg.borrow_mut();
        if map.get(name).is_some_and(|t| t.owner == owner) {
            map.remove(name).is_some()
        } else {
            false
        }
    });
    if !removed {
        return;
    }
    if let Some(win) = web_sys::window()
        && let Some((_, mc)) = get_model_context(&win)
        && let Ok(unreg_fn) = Reflect::get(&mc, &"unregisterTool".into())
        && let Ok(func) = unreg_fn.dyn_into::<Function>()
    {
        let _ = func.call1(&mc, &JsValue::from_str(name));
    }
}

pub fn unregister_tool(name: &str) {
    let removed = REGISTRY.with(|reg| reg.borrow_mut().remove(name).is_some());
    if !removed {
        return;
    }
    if let Some(win) = web_sys::window()
        && let Some((_, mc)) = get_model_context(&win)
        && let Ok(unreg_fn) = Reflect::get(&mc, &"unregisterTool".into())
        && let Ok(func) = unreg_fn.dyn_into::<Function>()
    {
        let _ = func.call1(&mc, &JsValue::from_str(name));
    }
}
