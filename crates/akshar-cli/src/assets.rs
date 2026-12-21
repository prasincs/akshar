use akshar_pdf::EmbeddedFontBytes;
use anyhow::{Result, anyhow};
use rust_embed::Embed;
use std::sync::{Arc, OnceLock};

#[derive(Embed)]
#[folder = "../../target/trunk-dist"]
pub struct WebAssets;

#[derive(Embed)]
#[folder = "../../assets/fonts"]
pub struct FontAssets;

static EMBEDDED_FONTS: OnceLock<EmbeddedFontBytes> = OnceLock::new();

pub fn embedded_font_bytes() -> Result<EmbeddedFontBytes> {
    if let Some(cached) = EMBEDDED_FONTS.get() {
        return Ok(cached.clone());
    }

    let load = |name: &str| -> Result<Arc<Vec<u8>>> {
        let f = FontAssets::get(name)
            .ok_or_else(|| anyhow!("embedded font asset missing: {name}"))?;
        Ok(Arc::new(f.data.into_owned()))
    };

    let loaded = EmbeddedFontBytes {
        devanagari_regular: load("NotoSansDevanagari-Regular.ttf")?,
        devanagari_bold: load("NotoSansDevanagari-Bold.ttf")?,
        latin_regular: load("NotoSans-Regular.ttf")?,
        latin_bold: load("NotoSans-Bold.ttf")?,
    };
    Ok(EMBEDDED_FONTS.get_or_init(|| loaded).clone())
}
