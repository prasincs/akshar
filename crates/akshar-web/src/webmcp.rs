//! WebMCP (`navigator.modelContext`) + `window.__aksharWebMcp` browser automation & AI agent bridge.
//! Pure Rust / `wasm-bindgen` with zero external JS libraries.

use js_sys::{Array, Function, Object, Promise, Reflect};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::future_to_promise;

type ToolHandler = Rc<dyn Fn(Value) -> Promise>;

struct RegisteredTool {
    name: String,
    description: String,
    input_schema: Value,
    handler: ToolHandler,
}

thread_local! {
    static REGISTRY: RefCell<HashMap<String, RegisteredTool>> = RefCell::new(HashMap::new());
    static BRIDGE_INSTALLED: RefCell<bool> = const { RefCell::new(false) };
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
            let args_val = if args_js.is_undefined() || args_js.is_null() {
                Value::Object(serde_json::Map::new())
            } else if let Some(s) = args_js.as_string() {
                serde_json::from_str(&s).unwrap_or(Value::Null)
            } else {
                js_sys::JSON::stringify(&args_js)
                    .ok()
                    .and_then(|s| s.as_string())
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or(Value::Null)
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

    // hasNavigatorModelContext(): boolean
    let has_mc = has_navigator_model_context(&win);
    let _ = Reflect::set(&obj, &"navigatorModelContext".into(), &JsValue::from_bool(has_mc));

    let _ = Reflect::set(&win, &"__aksharWebMcp".into(), &obj);
    BRIDGE_INSTALLED.with(|b| *b.borrow_mut() = true);
}

fn has_navigator_model_context(win: &web_sys::Window) -> bool {
    let nav = win.navigator();
    Reflect::get(&nav, &"modelContext".into())
        .map(|v| !v.is_undefined() && !v.is_null())
        .unwrap_or(false)
}

/// Register a synchronous tool into `window.__aksharWebMcp` AND (when supported by Chrome)
/// into `navigator.modelContext.registerTool(...)`.
pub fn register_sync_tool<F>(name: &str, description: &str, input_schema: Value, handler: F)
where
    F: Fn(Value) -> Result<Value, String> + 'static,
{
    init_bridge();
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

    // Also register with native WebMCP `navigator.modelContext` if available in the browser
    if let Some(win) = web_sys::window()
        && let Ok(mc) = Reflect::get(&win.navigator(), &"modelContext".into())
        && !mc.is_undefined()
        && !mc.is_null()
        && let Ok(reg_fn) = Reflect::get(&mc, &"registerTool".into())
        && let Ok(func) = reg_fn.dyn_into::<Function>()
    {
        let tool_obj = Object::new();
        let _ = Reflect::set(&tool_obj, &"name".into(), &JsValue::from_str(name));
        let _ = Reflect::set(&tool_obj, &"description".into(), &JsValue::from_str(description));
        if let Ok(schema_js) = js_sys::JSON::parse(&input_schema.to_string()) {
            let _ = Reflect::set(&tool_obj, &"inputSchema".into(), &schema_js);
        }
        let h_clone = async_handler.clone();
        let exec = Closure::<dyn Fn(JsValue) -> Promise>::new(move |args_js| {
            let args_val = js_sys::JSON::stringify(&args_js)
                .ok()
                .and_then(|s| s.as_string())
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(Value::Null);
            h_clone(args_val)
        });
        let _ = Reflect::set(&tool_obj, &"execute".into(), exec.as_ref());
        exec.forget();
        let _ = func.call1(&mc, &tool_obj);
    }

    REGISTRY.with(|reg| {
        reg.borrow_mut().insert(
            name.to_string(),
            RegisteredTool {
                name: name.to_string(),
                description: description.to_string(),
                input_schema,
                handler: async_handler,
            },
        );
    });
}

pub fn unregister_tool(name: &str) {
    REGISTRY.with(|reg| {
        reg.borrow_mut().remove(name);
    });
    if let Some(win) = web_sys::window()
        && let Ok(mc) = Reflect::get(&win.navigator(), &"modelContext".into())
        && !mc.is_undefined()
        && !mc.is_null()
        && let Ok(unreg_fn) = Reflect::get(&mc, &"unregisterTool".into())
        && let Ok(func) = unreg_fn.dyn_into::<Function>()
    {
        let _ = func.call1(&mc, &JsValue::from_str(name));
    }
}
