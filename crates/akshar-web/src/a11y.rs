use wasm_bindgen::JsCast;

const FOCUSABLE_SELECTOR: &str = "a[href], button:not([disabled]), input:not([disabled]):not([type=\"hidden\"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex=\"-1\"])";

/// Capture the currently focused `HtmlElement`, if any, so focus can be restored when a modal closes.
pub fn capture_active_element() -> Option<web_sys::HtmlElement> {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok())
}

/// Restore keyboard focus to a previously captured element if it is still connected to the DOM.
pub fn restore_focus(prev: Option<web_sys::HtmlElement>) {
    if let Some(el) = prev
        && el.is_connected()
    {
        let _ = el.focus();
    }
}

/// Returns true if any modal dialog (`[role="dialog"]`) is currently mounted in the document.
pub fn is_any_dialog_open() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector("[role=\"dialog\"]").ok())
        .flatten()
        .is_some()
}

/// Returns true if an inline block editor (`INSERT` mode) is currently mounted in the DOM.
pub fn is_block_editor_open() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| {
            d.query_selector("[data-testid=\"inline-editor-textarea\"]")
                .ok()
        })
        .flatten()
        .is_some()
}

/// Collect visible, keyboard-focusable elements within `container` in DOM order.
pub fn focusable_elements_in(container: &web_sys::Element) -> Vec<web_sys::HtmlElement> {
    let Ok(list) = container.query_selector_all(FOCUSABLE_SELECTOR) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for idx in 0..list.length() {
        if let Some(node) = list.item(idx)
            && let Ok(el) = node.dyn_into::<web_sys::HtmlElement>()
        {
            let rect = el.get_bounding_client_rect();
            if rect.width() > 0.0 || rect.height() > 0.0 {
                out.push(el);
            }
        }
    }
    out
}

/// Trap `Tab` and `Shift+Tab` inside an open modal dialog container.
pub fn trap_dialog_tab_key(ev: &web_sys::KeyboardEvent, container: &web_sys::HtmlElement) {
    if ev.key() != "Tab" {
        return;
    }
    let focusables = focusable_elements_in(container.as_ref());
    if focusables.is_empty() {
        ev.prevent_default();
        let _ = container.focus();
        return;
    }

    let active = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element());

    let container_node: &web_sys::Node = container.as_ref();
    let active_in_container = active
        .as_ref()
        .is_some_and(|a| container_node.contains(Some(a.as_ref())));
    let active_is_container = active
        .as_ref()
        .is_some_and(|a| a.as_ref() as &web_sys::Node == container_node);

    let first = &focusables[0];
    let last = &focusables[focusables.len() - 1];

    if ev.shift_key() {
        let on_first = active
            .as_ref()
            .is_some_and(|a| a.as_ref() as &web_sys::Node == first.as_ref() as &web_sys::Node);
        if !active_in_container || active_is_container || on_first {
            ev.prevent_default();
            let _ = last.focus();
        }
    } else {
        let on_last = active
            .as_ref()
            .is_some_and(|a| a.as_ref() as &web_sys::Node == last.as_ref() as &web_sys::Node);
        if !active_in_container || on_last {
            ev.prevent_default();
            let _ = first.focus();
        }
    }
}

/// Returns true if `ev.target()` is an interactive native control or button-role element
/// whose `Enter`/`Space` handling must not be hijacked by global Vim shortcuts.
pub fn is_interactive_target(ev: &web_sys::KeyboardEvent) -> bool {
    let Some(target) = ev.target() else {
        return false;
    };
    let Ok(el) = target.dyn_into::<web_sys::Element>() else {
        return false;
    };
    let tag = el.tag_name().to_ascii_uppercase();
    if matches!(
        tag.as_str(),
        "BUTTON" | "A" | "INPUT" | "TEXTAREA" | "SELECT" | "SUMMARY"
    ) {
        return true;
    }
    matches!(
        el.get_attribute("role").as_deref(),
        Some("button" | "link" | "menuitem" | "tab" | "checkbox" | "radio")
    )
}
