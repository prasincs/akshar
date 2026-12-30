//! Lazily fetched fonts for scripts beyond the always-loaded Devanagari and Latin pair.
//!
//! Kannada fonts are only downloaded once an answer or export actually contains Kannada text,
//! so Nepali-only sessions never pay for them.

use akshar_pdf::ExtraScriptFonts;
use gloo_net::http::Request;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

use crate::api;

thread_local! {
    static CACHE: RefCell<ExtraScriptFonts> = RefCell::new(ExtraScriptFonts::default());
    static LOADING: Cell<bool> = const { Cell::new(false) };
    static LAST_FAILURE: RefCell<Option<String>> = const { RefCell::new(None) };
}

const STILL_LOADING: &str = "Kannada fonts are still loading. Please try again in a moment.";

/// True when any of `texts` contains Kannada Unicode (`U+0C80..=U+0CFF`).
pub fn needs_kannada<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    texts.into_iter().any(akshar_transcode::has_kannada_unicode)
}

/// The script fonts fetched so far; empty slots make the exporter report a missing font.
pub fn loaded() -> ExtraScriptFonts {
    CACHE.with(|cache| cache.borrow().clone())
}

/// True when `texts` need a script font that has not been fetched yet.
pub fn missing_for<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    needs_kannada(texts) && loaded().kannada_regular.is_none()
}

/// Fetch every script font `texts` need and return the loaded set.
pub async fn ensure_for<'a>(
    texts: impl IntoIterator<Item = &'a str>,
) -> Result<ExtraScriptFonts, String> {
    if missing_for(texts) {
        let regular = fetch("NotoSansKannada-Regular.ttf").await?;
        let bold = fetch("NotoSansKannada-Bold.ttf").await?;
        CACHE.with(|cache| {
            *cache.borrow_mut() = ExtraScriptFonts {
                kannada_regular: Some(regular),
                kannada_bold: Some(bold),
            };
        });
    }
    Ok(loaded())
}

/// Start fetching the fonts `texts` need in the background, at most one fetch at a time.
///
/// Callers that must stay synchronous (the `/fill` export and its WebMCP tools) use this with
/// [`missing_for`]: it returns the message to show until the fonts are in [`loaded`], which is
/// the previous attempt's failure when there was one.
pub fn load_in_background(texts: Vec<String>) -> String {
    let message = LAST_FAILURE
        .with(|failure| failure.borrow().clone())
        .unwrap_or_else(|| STILL_LOADING.into());
    if !LOADING.with(|loading| loading.replace(true)) {
        wasm_bindgen_futures::spawn_local(async move {
            let result = ensure_for(texts.iter().map(String::as_str)).await;
            LAST_FAILURE.with(|failure| *failure.borrow_mut() = result.err());
            LOADING.with(|loading| loading.set(false));
        });
    }
    message
}

async fn fetch(name: &str) -> Result<Arc<Vec<u8>>, String> {
    const FAILED: &str = "The Kannada fonts could not be loaded. Please try again.";
    let url = format!("{}/assets/fonts/{name}", api::app_base_path());
    let response = Request::get(&url)
        .send()
        .await
        .map_err(|_| FAILED.to_string())?;
    if !response.ok() {
        return Err(FAILED.into());
    }
    response
        .binary()
        .await
        .map(Arc::new)
        .map_err(|_| FAILED.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_kannada_text_needs_the_kannada_fonts() {
        assert!(needs_kannada(["Name", "ಕರ್ನಾಟಕ"]));
        assert!(!needs_kannada(["Name", "नमुना आवेदक", "বাংলা", ""]));
        assert!(!needs_kannada(std::iter::empty::<&str>()));
    }

    #[test]
    fn nothing_is_missing_until_kannada_text_appears() {
        assert!(!missing_for(["नमुना"]));
        assert!(missing_for(["ಕನ್ನಡ"]));
        assert!(loaded().kannada_regular.is_none());
    }
}
