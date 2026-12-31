//! Lazily fetched fonts for scripts beyond the always-loaded Devanagari and Latin pair.
//!
//! Kannada fonts are only downloaded once an answer or export actually contains Kannada text,
//! so Nepali-only sessions never pay for them. `/fill` overlays use the regular weight only;
//! document export also needs bold.
//!
//! One fetch runs at a time. A caller that arrives during a fetch waits for it instead of
//! starting another, and a failed attempt is retried only by an explicit request
//! ([`load_in_background`], [`ensure_for`]), never by [`prefetch`].

use akshar_pdf::ExtraScriptFonts;
use gloo_net::http::Request;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use web_sys::RequestCache;

use crate::api;

thread_local! {
    static CACHE: RefCell<ExtraScriptFonts> = RefCell::new(ExtraScriptFonts::default());
    static LOADING: Cell<bool> = const { Cell::new(false) };
    static LAST_FAILURE: RefCell<Option<String>> = const { RefCell::new(None) };
    static WAITERS: RefCell<Vec<Waker>> = const { RefCell::new(Vec::new()) };
    /// Set by the first failure: later attempts must not be answered from the HTTP cache,
    /// which may hold the very response that failed.
    static BYPASS_HTTP_CACHE: Cell<bool> = const { Cell::new(false) };
}

const STILL_LOADING: &str = "Kannada fonts are still loading. Please try again in a moment.";
const FAILED: &str = "The Kannada fonts could not be loaded. Please try again.";

/// True when any of `texts` contains Kannada Unicode (`U+0C80..=U+0CFF`).
pub fn needs_kannada<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    texts.into_iter().any(akshar_transcode::has_kannada_unicode)
}

/// The script fonts fetched so far; empty slots make the exporter report a missing font.
pub fn loaded() -> ExtraScriptFonts {
    CACHE.with(|cache| cache.borrow().clone())
}

fn has_fonts(bold: bool) -> bool {
    let fonts = loaded();
    fonts.kannada_regular.is_some() && (!bold || fonts.kannada_bold.is_some())
}

fn last_failure() -> Option<String> {
    LAST_FAILURE.with(|failure| failure.borrow().clone())
}

/// True when `texts` need a regular-weight script font that has not been fetched yet.
pub fn missing_for<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    needs_kannada(texts) && !has_fonts(false)
}

/// Marks a fetch as in flight; dropping it (also on cancellation) wakes everyone waiting.
struct InFlight;

impl InFlight {
    fn start() -> Self {
        LOADING.with(|loading| loading.set(true));
        LAST_FAILURE.with(|failure| failure.borrow_mut().take());
        Self
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        LOADING.with(|loading| loading.set(false));
        for waker in WAITERS.with(|waiters| std::mem::take(&mut *waiters.borrow_mut())) {
            waker.wake();
        }
    }
}

/// Resolves once no fetch is in flight.
struct Idle;

impl Future for Idle {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if !LOADING.with(Cell::get) {
            return Poll::Ready(());
        }
        WAITERS.with(|waiters| waiters.borrow_mut().push(cx.waker().clone()));
        Poll::Pending
    }
}

/// Fetch the script fonts `texts` need (`bold` for document export) and return the loaded set.
///
/// Joins a fetch already in flight; if that one fails, its failure is returned rather than
/// starting another attempt.
pub async fn ensure_for<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    bold: bool,
) -> Result<ExtraScriptFonts, String> {
    if !needs_kannada(texts) {
        return Ok(loaded());
    }
    while !has_fonts(bold) {
        if LOADING.with(Cell::get) {
            Idle.await;
            if let Some(failure) = last_failure() {
                return Err(failure);
            }
            continue;
        }
        let _in_flight = InFlight::start();
        if let Err(message) = fetch_missing(bold).await {
            LAST_FAILURE.with(|failure| *failure.borrow_mut() = Some(message.clone()));
            BYPASS_HTTP_CACHE.with(|bypass| bypass.set(true));
            return Err(message);
        }
    }
    Ok(loaded())
}

async fn fetch_missing(bold: bool) -> Result<(), String> {
    if loaded().kannada_regular.is_none() {
        let bytes = fetch("NotoSansKannada-Regular.ttf").await?;
        CACHE.with(|cache| cache.borrow_mut().kannada_regular = Some(bytes));
    }
    if bold && loaded().kannada_bold.is_none() {
        let bytes = fetch("NotoSansKannada-Bold.ttf").await?;
        CACHE.with(|cache| cache.borrow_mut().kannada_bold = Some(bytes));
    }
    Ok(())
}

fn spawn_regular(texts: Vec<String>) {
    wasm_bindgen_futures::spawn_local(async move {
        // The outcome is read back through `loaded` and `last_failure`.
        let _ = ensure_for(texts.iter().map(String::as_str), false).await;
    });
}

/// Start fetching the fonts `texts` need as an answer is typed.
///
/// Does nothing while a fetch is in flight or after a failed attempt, so an offline session
/// does not issue a request per keystroke; the next explicit export retries.
pub fn prefetch(texts: Vec<String>) {
    if !LOADING.with(Cell::get) && last_failure().is_none() {
        spawn_regular(texts);
    }
}

/// For callers that must stay synchronous (the `/fill` export and its WebMCP tools), with
/// [`missing_for`]: make sure a fetch is running and return the message to show meanwhile.
///
/// While a fetch is in flight that is "still loading". When the previous attempt failed and
/// nothing is in flight, it is that failure, and this call starts the retry.
pub fn load_in_background(texts: Vec<String>) -> String {
    if LOADING.with(Cell::get) {
        return STILL_LOADING.into();
    }
    let message = last_failure().unwrap_or_else(|| STILL_LOADING.into());
    spawn_regular(texts);
    message
}

/// A host with SPA fallback answers a missing font with `200 OK` and an HTML page, so the
/// bytes are checked before they are cached: an SFNT signature and a plausible size.
fn is_font(bytes: &[u8]) -> bool {
    (1_024..=4_000_000).contains(&bytes.len())
        && matches!(&bytes[..4], [0, 1, 0, 0] | b"OTTO" | b"ttcf" | b"true")
}

async fn fetch(name: &str) -> Result<Arc<Vec<u8>>, String> {
    // `app_base_path` never ends in `/`, so this cannot become a protocol-relative `//` URL.
    let url = format!("{}/assets/fonts/{name}", api::app_base_path());
    let cache = if BYPASS_HTTP_CACHE.with(Cell::get) {
        RequestCache::Reload
    } else {
        RequestCache::Default
    };
    let response = Request::get(&url)
        .cache(cache)
        .send()
        .await
        .map_err(|_| FAILED.to_string())?;
    if !response.ok() {
        return Err(FAILED.into());
    }
    let bytes = response.binary().await.map_err(|_| FAILED.to_string())?;
    if !is_font(&bytes) {
        return Err(FAILED.into());
    }
    Ok(Arc::new(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::pin;

    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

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

    #[test]
    fn only_real_font_bytes_are_accepted() {
        let font = include_bytes!("../../../assets/fonts/NotoSansKannada-Regular.ttf");
        assert!(is_font(font));
        // An SPA fallback page served with 200 OK, padded past the size floor.
        let mut html = b"<!doctype html><html><head><title>akshar</title>".to_vec();
        html.resize(4_096, b' ');
        assert!(!is_font(&html));
        assert!(!is_font(&font[..512]), "truncated");
        assert!(!is_font(&[]));
        let mut huge = font.to_vec();
        huge.resize(4_000_001, 0);
        assert!(!is_font(&huge));
    }

    #[test]
    fn a_fetch_in_flight_holds_waiters_and_clears_the_old_failure() {
        LAST_FAILURE.with(|failure| *failure.borrow_mut() = Some(FAILED.into()));
        let in_flight = InFlight::start();
        assert_eq!(
            last_failure(),
            None,
            "a new attempt forgets the old failure"
        );
        assert_eq!(load_in_background(Vec::new()), STILL_LOADING);
        let mut idle = pin!(Idle);
        assert_eq!(poll_once(idle.as_mut()), Poll::Pending);

        drop(in_flight);
        assert_eq!(poll_once(idle.as_mut()), Poll::Ready(()));
        assert!(WAITERS.with(|waiters| waiters.borrow().is_empty()));
    }

    #[test]
    fn ensure_for_joins_a_fetch_in_flight_and_returns_its_failure() {
        let in_flight = InFlight::start();
        let mut ensure = pin!(ensure_for(["ಕನ್ನಡ"], false));
        assert!(
            poll_once(ensure.as_mut()).is_pending(),
            "waits instead of fetching again"
        );

        LAST_FAILURE.with(|failure| *failure.borrow_mut() = Some(FAILED.into()));
        drop(in_flight);
        let joined = poll_once(ensure.as_mut());
        assert!(matches!(joined, Poll::Ready(Err(message)) if message == FAILED));

        // Text without Kannada never touches the loader.
        let mut plain = pin!(ensure_for(["नमुना"], true));
        assert!(matches!(poll_once(plain.as_mut()), Poll::Ready(Ok(_))));
        LAST_FAILURE.with(|failure| failure.borrow_mut().take());
    }
}
