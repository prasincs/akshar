use akshar_pdf::EmbeddedFontBytes;
use anyhow::{Result, anyhow};
use rust_embed::Embed;
use std::sync::Arc;

#[derive(Embed)]
#[folder = "../../target/trunk-dist"]
pub struct WebAssets;

#[derive(Embed)]
#[folder = "../../assets/fonts"]
pub struct FontAssets;

pub fn embedded_font_bytes() -> Result<EmbeddedFontBytes> {
    let load = |name: &str| -> Result<Arc<Vec<u8>>> {
        let f = FontAssets::get(name)
            .ok_or_else(|| anyhow!("embedded font asset missing: {name}"))?;
        Ok(Arc::new(f.data.into_owned()))
    };

    Ok(EmbeddedFontBytes {
        devanagari_regular: load("NotoSansDevanagari-Regular.ttf")?,
        devanagari_bold: load("NotoSansDevanagari-Bold.ttf")?,
        latin_regular: load("NotoSans-Regular.ttf")?,
        latin_bold: load("NotoSans-Bold.ttf")?,
    })
}
