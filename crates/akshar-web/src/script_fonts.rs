//! Lazily fetched fonts for scripts beyond the always-loaded Devanagari and Latin pair.
//!
//! Kannada fonts are only downloaded once a PDF export actually contains Kannada text, so
//! Nepali-only sessions never pay for them.

use akshar_pdf::ExtraScriptFonts;
use gloo_net::http::Request;
use std::cell::RefCell;
use std::sync::Arc;

use crate::api;

thread_local! {
    static CACHE: RefCell<ExtraScriptFonts> = RefCell::new(ExtraScriptFonts::default());
}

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
