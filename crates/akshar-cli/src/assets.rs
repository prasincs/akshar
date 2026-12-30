use akshar_pdf::{EmbeddedFontBytes, ExtraScriptFonts};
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
static EXTRA_SCRIPT_FONTS: OnceLock<ExtraScriptFonts> = OnceLock::new();

fn load_font(name: &str) -> Result<Arc<Vec<u8>>> {
    let f =
        FontAssets::get(name).ok_or_else(|| anyhow!("embedded font asset missing: {name}"))?;
    Ok(Arc::new(f.data.into_owned()))
}

pub fn embedded_font_bytes() -> Result<EmbeddedFontBytes> {
    if let Some(cached) = EMBEDDED_FONTS.get() {
        return Ok(cached.clone());
    }

    let loaded = EmbeddedFontBytes {
        devanagari_regular: load_font("NotoSansDevanagari-Regular.ttf")?,
        devanagari_bold: load_font("NotoSansDevanagari-Bold.ttf")?,
        latin_regular: load_font("NotoSans-Regular.ttf")?,
        latin_bold: load_font("NotoSans-Bold.ttf")?,
    };
    Ok(EMBEDDED_FONTS.get_or_init(|| loaded).clone())
}

/// Bundled fonts for scripts beyond Devanagari and Latin (currently Kannada).
pub fn embedded_extra_script_fonts() -> Result<ExtraScriptFonts> {
    if let Some(cached) = EXTRA_SCRIPT_FONTS.get() {
        return Ok(cached.clone());
    }
    let loaded = ExtraScriptFonts {
        kannada_regular: Some(load_font("NotoSansKannada-Regular.ttf")?),
        kannada_bold: Some(load_font("NotoSansKannada-Bold.ttf")?),
    };
    Ok(EXTRA_SCRIPT_FONTS.get_or_init(|| loaded).clone())
}
