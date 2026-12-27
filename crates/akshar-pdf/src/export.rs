use crate::ttf_embed::{OriginalTtfBundle, ensure_krilla_safe_font, extract_original_ttf_fonts};
use akshar_transcode::{contains_devanagari, unicode_to_preeti};
use akshar_types::{BBox, BlockStyle, TextAlign};
use anyhow::{Result, anyhow};
use krilla::Document;
use krilla::color::rgb;
use krilla::geom::{PathBuilder, Point, Transform};
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::{Fill, Stroke};
use krilla::text::{Font, TextDirection};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) mod fill_render;

/// Output layout mode for `krilla` PDF export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportPdfMode {
    Nepali,
    English,
    Bilingual,
    OriginalTtf,
}

/// Block payload for `krilla` shaped PDF generation.
/// When `bbox`, `page_width_pt`/`page_height_pt`, and `style` are present, `Nepali` and
/// `OriginalTtf` modes retain exact 1-to-1 pages, alignment, indentation, bold/italic/underline,
/// font sizing, and dual-column signature layouts.
#[derive(Debug, Clone)]
pub struct ExportPdfBlock {
    pub page_number: usize,
    pub nepali: String,
    pub english: Option<String>,
    pub bbox: Option<BBox>,
    pub page_width_pt: Option<f32>,
    pub page_height_pt: Option<f32>,
    pub style: Option<BlockStyle>,
}

impl ExportPdfBlock {
    pub fn simple(page_number: usize, nepali: String, english: Option<String>) -> Self {
        Self {
            page_number,
            nepali,
            english,
            bbox: None,
            page_width_pt: None,
            page_height_pt: None,
            style: None,
        }
    }
}

/// Font byte buffers embedded into the binary via `rust-embed` (or loaded from `assets/fonts/`).
#[derive(Debug, Clone)]
pub struct EmbeddedFontBytes {
    pub devanagari_regular: Arc<Vec<u8>>,
    pub devanagari_bold: Arc<Vec<u8>>,
    pub latin_regular: Arc<Vec<u8>>,
    pub latin_bold: Arc<Vec<u8>>,
}

/// Optional additional Unicode script font byte buffers (TTF/OTF/TTC) beyond the
/// bundled Devanagari and Latin fonts.
#[derive(Debug, Clone, Default)]
pub struct ExtraScriptFonts {
    pub kannada_regular: Option<Arc<Vec<u8>>>,
    pub kannada_bold: Option<Arc<Vec<u8>>>,
}

struct MeasuredSegment {
    segment: ShapedSegment,
    advance_pt: f32,
}

struct MeasuredLine {
    segments: Vec<MeasuredSegment>,
    width_pt: f32,
}

struct DrawCommand {
    x: f32,
    y: f32,
    size: f32,
    italic: bool,
    underline: bool,
    width_pt: f32,
    segments: Vec<MeasuredSegment>,
}

struct FontSet<'a> {
    dev_reg: Font,
    dev_bold: Font,
    lat_reg: Font,
    lat_bold: Font,
    dev_reg_face: rustybuzz::Face<'a>,
    dev_bold_face: rustybuzz::Face<'a>,
    lat_reg_face: rustybuzz::Face<'a>,
    lat_bold_face: rustybuzz::Face<'a>,
    /// Optional Kannada font bytes (TTF/OTF/TTC) supplied via `ExtraScriptFonts`.
    kannada_reg: Option<(Font, rustybuzz::Face<'a>)>,
    kannada_bold: Option<(Font, rustybuzz::Face<'a>)>,
    /// Optional original embedded Preeti TTF recovered from source PDF (for OriginalTtf mode)
    orig_preeti_reg: Option<(Font, rustybuzz::Face<'a>)>,
    orig_preeti_bold: Option<(Font, rustybuzz::Face<'a>)>,
    /// Optional original embedded Latin TTF recovered from source PDF
    orig_latin_reg: Option<(Font, rustybuzz::Face<'a>)>,
    /// Reusable `rustybuzz::UnicodeBuffer` to avoid per-shaping heap allocations
    shape_buf: RefCell<Option<rustybuzz::UnicodeBuffer>>,
}

/// Scale factor converting NotoSansDevanagari point size to visually equivalent Preeti TTF point size.
const PREETI_VISUAL_SCALE: f32 = 1.38;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptRun {
    Devanagari,
    Kannada,
    Latin,
}

enum ShapedSegment {
    Preeti {
        text: String,
        bold: bool,
        size: f32,
    },
    Devanagari {
        text: String,
        bold: bool,
        size: f32,
    },
    Kannada {
        text: String,
        bold: bool,
        size: f32,
    },
    Latin {
        text: String,
        bold: bool,
        size: f32,
        use_orig_latin: bool,
    },
}

impl ShapedSegment {
    fn can_merge_with(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Preeti {
                    bold: b1,
                    size: s1,
                    ..
                },
                Self::Preeti {
                    bold: b2,
                    size: s2,
                    ..
                },
            ) => b1 == b2 && s1.to_bits() == s2.to_bits(),
            (
                Self::Devanagari {
                    bold: b1,
                    size: s1,
                    ..
                },
                Self::Devanagari {
                    bold: b2,
                    size: s2,
                    ..
                },
            ) => b1 == b2 && s1.to_bits() == s2.to_bits(),
            (
                Self::Kannada {
                    bold: b1,
                    size: s1,
                    ..
                },
                Self::Kannada {
                    bold: b2,
                    size: s2,
                    ..
                },
            ) => b1 == b2 && s1.to_bits() == s2.to_bits(),
            (
                Self::Latin {
                    bold: b1,
                    size: s1,
                    use_orig_latin: o1,
                    ..
                },
                Self::Latin {
                    bold: b2,
                    size: s2,
                    use_orig_latin: o2,
                    ..
                },
            ) => b1 == b2 && o1 == o2 && s1.to_bits() == s2.to_bits(),
            _ => false,
        }
    }

    fn text_mut(&mut self) -> &mut String {
        match self {
            Self::Preeti { text, .. }
            | Self::Devanagari { text, .. }
            | Self::Kannada { text, .. }
            | Self::Latin { text, .. } => text,
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::Preeti { text, .. }
            | Self::Devanagari { text, .. }
            | Self::Kannada { text, .. }
            | Self::Latin { text, .. } => text,
        }
    }
}

impl<'a> FontSet<'a> {
    fn from_embedded(
        fonts: &'a EmbeddedFontBytes,
        orig: Option<&'a OriginalTtfBundle>,
        extra: &'a ExtraScriptFonts,
    ) -> Result<Self> {
        let load_safe_font = |bytes: &Arc<Vec<u8>>, fallback_name: &str| -> Option<Font> {
            let safe = ensure_krilla_safe_font(bytes.clone(), fallback_name)?;
            Font::new(safe.into(), 0)
        };
        let load_optional_script_font =
            |bytes: &'a Option<Arc<Vec<u8>>>, fallback_name: &str| -> Option<(Font, rustybuzz::Face<'a>)> {
                let bytes = bytes.as_ref()?;
                let font = load_safe_font(bytes, fallback_name)
                    .or_else(|| Font::new(bytes.clone().into(), 0))?;
                let face = rustybuzz::Face::from_slice(bytes, 0)?;
                Some((font, face))
            };

        let (dev_reg, dev_reg_face) = if let Some(pair) = orig
            .and_then(|o| o.unicode_dev_regular.as_ref())
            .and_then(|bytes| {
                let font = load_safe_font(bytes, "DevanagariRegular")?;
                let face = rustybuzz::Face::from_slice(bytes, 0)?;
                Some((font, face))
            }) {
            pair
        } else {
            let font = load_safe_font(&fonts.devanagari_regular, "NotoSansDevanagari-Regular")
                .ok_or_else(|| anyhow!("failed to load Devanagari regular TTF"))?;
            let face = rustybuzz::Face::from_slice(&fonts.devanagari_regular, 0)
                .ok_or_else(|| anyhow!("failed to parse Devanagari regular face"))?;
            (font, face)
        };

        let kannada_reg =
            load_optional_script_font(&extra.kannada_regular, "NotoSansKannada-Regular");
        let kannada_bold = load_optional_script_font(&extra.kannada_bold, "NotoSansKannada-Bold");

        let orig_preeti_reg = orig
            .and_then(|o| o.legacy_preeti_regular.as_ref())
            .and_then(|bytes| {
                let font = load_safe_font(bytes, "Preeti-Regular")?;
                let face = rustybuzz::Face::from_slice(bytes, 0)?;
                Some((font, face))
            });
        let orig_preeti_bold = orig
            .and_then(|o| o.legacy_preeti_bold.as_ref())
            .and_then(|bytes| {
                let font = load_safe_font(bytes, "Preeti-Bold")?;
                let face = rustybuzz::Face::from_slice(bytes, 0)?;
                Some((font, face))
            });
        let orig_latin_reg = orig
            .and_then(|o| o.latin_regular.as_ref())
            .and_then(|bytes| {
                let font = load_safe_font(bytes, "Latin-Regular")?;
                let face = rustybuzz::Face::from_slice(bytes, 0)?;
                Some((font, face))
            });

        Ok(Self {
            dev_reg,
            dev_bold: load_safe_font(&fonts.devanagari_bold, "NotoSansDevanagari-Bold")
                .ok_or_else(|| anyhow!("failed to load NotoSansDevanagari-Bold.ttf"))?,
            lat_reg: load_safe_font(&fonts.latin_regular, "NotoSans-Regular")
                .ok_or_else(|| anyhow!("failed to load NotoSans-Regular.ttf"))?,
            lat_bold: load_safe_font(&fonts.latin_bold, "NotoSans-Bold")
                .ok_or_else(|| anyhow!("failed to load NotoSans-Bold.ttf"))?,
            dev_reg_face,
            dev_bold_face: rustybuzz::Face::from_slice(&fonts.devanagari_bold, 0)
                .ok_or_else(|| anyhow!("failed to parse NotoSansDevanagari-Bold face"))?,
            lat_reg_face: rustybuzz::Face::from_slice(&fonts.latin_regular, 0)
                .ok_or_else(|| anyhow!("failed to parse NotoSans-Regular face"))?,
            lat_bold_face: rustybuzz::Face::from_slice(&fonts.latin_bold, 0)
                .ok_or_else(|| anyhow!("failed to parse NotoSans-Bold face"))?,
            kannada_reg,
            kannada_bold,
            orig_preeti_reg,
            orig_preeti_bold,
            orig_latin_reg,
            shape_buf: RefCell::new(Some(rustybuzz::UnicodeBuffer::new())),
        })
    }

    fn kannada_slot(&self, bold: bool) -> Option<&(Font, rustybuzz::Face<'a>)> {
        if bold {
            self.kannada_bold.as_ref().or(self.kannada_reg.as_ref())
        } else {
            self.kannada_reg.as_ref()
        }
    }

    fn preeti_slot(&self, bold: bool) -> Option<&(Font, rustybuzz::Face<'a>)> {
        if bold {
            self.orig_preeti_bold
                .as_ref()
                .or(self.orig_preeti_reg.as_ref())
        } else {
            self.orig_preeti_reg.as_ref()
        }
    }

    fn shape_width_with_face(&self, face: &rustybuzz::Face<'_>, text: &str, size: f32) -> f32 {
        let mut buf = self.shape_buf.borrow_mut().take().unwrap_or_default();
        buf.push_str(text);
        buf.guess_segment_properties();
        let glyph_buf = rustybuzz::shape(face, &[], buf);
        let total_adv: i32 = glyph_buf
            .glyph_positions()
            .iter()
            .map(|p| p.x_advance)
            .sum();
        *self.shape_buf.borrow_mut() = Some(glyph_buf.clear());
        let upem = face.units_per_em().max(1) as f32;
        (total_adv as f32 / upem) * size
    }

    /// Break a line into exact renderable segments (using original Preeti TTF whenever available
    /// and every glyph is covered in the extracted TTF, falling back seamlessly to Unicode TTF).
    fn plan_segments(&self, text: &str, bold: bool, size: f32) -> Vec<ShapedSegment> {
        let cleaned: Cow<'_, str> = if text.contains('\t') {
            Cow::Owned(text.replace('\t', "  "))
        } else {
            Cow::Borrowed(text)
        };
        let script_runs = split_script_runs(&cleaned);
        let mut out = Vec::with_capacity(script_runs.len());

        for (script, run) in script_runs {
            match script {
                ScriptRun::Devanagari => {
                    if let Some((_, pface)) = self.preeti_slot(bold) {
                        // Encode word-by-word so if a single word has an un-subsetted glyph, ONLY that
                        // word falls back to NotoSansDevanagari while the rest renders in exact Preeti TTF!
                        for token in split_keep_whitespace(run) {
                            if token.chars().all(char::is_whitespace) {
                                if let Some(ShapedSegment::Preeti {
                                    text: prev,
                                    bold: pb,
                                    ..
                                }) = out.last_mut()
                                    && *pb == bold
                                {
                                    prev.push_str(token);
                                } else {
                                    out.push(ShapedSegment::Preeti {
                                        text: token.to_string(),
                                        bold,
                                        size: size * PREETI_VISUAL_SCALE,
                                    });
                                }
                                continue;
                            }
                            let encoded = unicode_to_preeti(token);
                            let all_present = !encoded.is_empty()
                                && encoded
                                    .chars()
                                    .all(|c| c.is_whitespace() || pface.glyph_index(c).is_some());
                            if all_present {
                                if let Some(ShapedSegment::Preeti {
                                    text: prev,
                                    bold: pb,
                                    ..
                                }) = out.last_mut()
                                    && *pb == bold
                                {
                                    prev.push_str(&encoded);
                                } else {
                                    out.push(ShapedSegment::Preeti {
                                        text: encoded,
                                        bold,
                                        size: size * PREETI_VISUAL_SCALE,
                                    });
                                }
                            } else {
                                out.push(ShapedSegment::Devanagari {
                                    text: token.to_string(),
                                    bold,
                                    size,
                                });
                            }
                        }
                    } else {
                        out.push(ShapedSegment::Devanagari {
                            text: run.to_string(),
                            bold,
                            size,
                        });
                    }
                }
                ScriptRun::Kannada => {
                    out.push(ShapedSegment::Kannada {
                        text: run.to_string(),
                        bold,
                        size,
                    });
                }
                ScriptRun::Latin => {
                    let use_orig_latin = !bold
                        && self.orig_latin_reg.as_ref().is_some_and(|(_, lface)| {
                            run.chars()
                                .all(|c| c.is_whitespace() || lface.glyph_index(c).is_some())
                        });
                    out.push(ShapedSegment::Latin {
                        text: run.to_string(),
                        bold,
                        size,
                        use_orig_latin,
                    });
                }
            }
        }
        out
    }

    fn measure_segment(&self, seg: &ShapedSegment) -> f32 {
        match seg {
            ShapedSegment::Preeti { text, bold, size } => {
                if let Some((_, face)) = self.preeti_slot(*bold) {
                    self.shape_width_with_face(face, text, *size)
                } else {
                    self.shape_width_with_face(&self.dev_reg_face, text, *size)
                }
            }
            ShapedSegment::Devanagari { text, bold, size } => {
                let face = if *bold {
                    &self.dev_bold_face
                } else {
                    &self.dev_reg_face
                };
                self.shape_width_with_face(face, text, *size)
            }
            ShapedSegment::Kannada { text, bold, size } => {
                if let Some((_, face)) = self.kannada_slot(*bold) {
                    self.shape_width_with_face(face, text, *size)
                } else {
                    self.shape_width_with_face(&self.lat_reg_face, text, *size)
                }
            }
            ShapedSegment::Latin {
                text,
                bold,
                size,
                use_orig_latin,
            } => {
                if *use_orig_latin
                    && let Some((_, lface)) = &self.orig_latin_reg
                {
                    return self.shape_width_with_face(lface, text, *size);
                }
                let face = if *bold {
                    &self.lat_bold_face
                } else {
                    &self.lat_reg_face
                };
                self.shape_width_with_face(face, text, *size)
            }
        }
    }

    fn plan_and_measure(&self, text: &str, bold: bool, size: f32) -> MeasuredLine {
        let planned = self.plan_segments(text, bold, size);
        let mut segments = Vec::with_capacity(planned.len());
        let mut width_pt = 0.0f32;
        for segment in planned {
            let advance_pt = self.measure_segment(&segment);
            width_pt += advance_pt;
            segments.push(MeasuredSegment {
                segment,
                advance_pt,
            });
        }
        MeasuredLine { segments, width_pt }
    }

    fn space_width_for_segment(&self, seg: &ShapedSegment) -> f32 {
        match seg {
            ShapedSegment::Preeti { bold, size, .. } => {
                if let Some((_, face)) = self.preeti_slot(*bold) {
                    self.shape_width_with_face(face, " ", *size)
                } else {
                    self.shape_width_with_face(&self.dev_reg_face, " ", *size)
                }
            }
            ShapedSegment::Devanagari { bold, size, .. } => {
                let face = if *bold {
                    &self.dev_bold_face
                } else {
                    &self.dev_reg_face
                };
                self.shape_width_with_face(face, " ", *size)
            }
            ShapedSegment::Kannada { bold, size, .. } => {
                if let Some((_, face)) = self.kannada_slot(*bold) {
                    self.shape_width_with_face(face, " ", *size)
                } else {
                    self.shape_width_with_face(&self.lat_reg_face, " ", *size)
                }
            }
            ShapedSegment::Latin {
                bold,
                size,
                use_orig_latin,
                ..
            } => {
                if *use_orig_latin
                    && let Some((_, lface)) = &self.orig_latin_reg
                {
                    return self.shape_width_with_face(lface, " ", *size);
                }
                let face = if *bold {
                    &self.lat_bold_face
                } else {
                    &self.lat_reg_face
                };
                self.shape_width_with_face(face, " ", *size)
            }
        }
    }
}

fn split_keep_whitespace(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_ws: Option<bool> = None;
    for (idx, ch) in s.char_indices() {
        let ws = ch.is_whitespace();
        if let Some(prev) = in_ws
            && prev != ws
        {
            parts.push(&s[start..idx]);
            start = idx;
        }
        in_ws = Some(ws);
    }
    if start < s.len() {
        parts.push(&s[start..]);
    }
    parts
}

fn split_script_runs(text: &str) -> Vec<(ScriptRun, &str)> {
    let mut runs: Vec<(ScriptRun, &str)> = Vec::new();
    let bytes = text.as_bytes();
    let mut cur_script = match text.chars().next() {
        Some(c) if ('\u{0900}'..='\u{097F}').contains(&c) => ScriptRun::Devanagari,
        Some(c) if ('\u{0C80}'..='\u{0CFF}').contains(&c) => ScriptRun::Kannada,
        _ => ScriptRun::Latin,
    };
    let mut run_start = 0usize;
    let mut run_script = cur_script;
    let mut has_started = false;

    for (idx, ch) in text.char_indices() {
        let ch_dev = ('\u{0900}'..='\u{097F}').contains(&ch);
        let ch_knd = ('\u{0C80}'..='\u{0CFF}').contains(&ch);
        // ASCII letters, ASCII digits, and ASCII symbols that legacy Preeti hijacks into
        // Devanagari glyphs (`%`->`५`, `-`->`(`, `/`->`र`, `0-9`->`०-९`/`ड`/`द`/`छ`) MUST stay Latin!
        let is_ascii_symbol_for_latin = matches!(
            ch,
            '%' | '-'
                | '/'
                | '+'
                | '='
                | '@'
                | '#'
                | '$'
                | '&'
                | '*'
                | '<'
                | '>'
                | '['
                | ']'
                | '{'
                | '}'
                | '\\'
                | '^'
                | '_'
                | '~'
        );
        // Keep `.` and `,` inside ASCII numbers like `25,400.00` in the Latin run.
        // ASCII digits (`0x30..=0x39`) never appear as UTF-8 continuation bytes, so byte checks
        // around 1-byte `.`/`,` are exact.
        let is_numeric_punct = matches!(ch, '.' | ',')
            && ((idx > 0 && bytes[idx - 1].is_ascii_digit())
                || (idx + 1 < bytes.len() && bytes[idx + 1].is_ascii_digit()));

        let ch_lat = ch.is_ascii_alphabetic()
            || ch.is_ascii_digit()
            || is_ascii_symbol_for_latin
            || is_numeric_punct;
        let next_script = if ch_dev {
            ScriptRun::Devanagari
        } else if ch_knd {
            ScriptRun::Kannada
        } else if ch_lat {
            ScriptRun::Latin
        } else {
            cur_script
        };
        cur_script = next_script;

        if !has_started {
            run_start = idx;
            run_script = next_script;
            has_started = true;
        } else if next_script != run_script {
            runs.push((run_script, &text[run_start..idx]));
            run_start = idx;
            run_script = next_script;
        }
    }
    if has_started {
        runs.push((run_script, &text[run_start..]));
    }
    runs
}

/// Collapse runs of whitespace to single ASCII spaces without allocating when already normalized.
fn normalize_single_spaces(s: &str) -> Cow<'_, str> {
    let mut prev_space = false;
    let mut needs_norm = false;
    for ch in s.chars() {
        if ch == ' ' {
            if prev_space {
                needs_norm = true;
                break;
            }
            prev_space = true;
        } else if ch.is_whitespace() {
            needs_norm = true;
            break;
        } else {
            prev_space = false;
        }
    }
    if !needs_norm {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for (i, word) in s.split_whitespace().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(word);
    }
    Cow::Owned(out)
}

/// Export Unicode Nepali, English, or side-by-side Bilingual PDFs using `krilla` with
/// `NotoSansDevanagari` + `NotoSans`, `rustybuzz` OpenType shaping, and full `BlockStyle`
/// formatting preservation.
pub fn export_unicode_pdf(
    title: &str,
    blocks: &[ExportPdfBlock],
    mode: ExportPdfMode,
    fonts: &EmbeddedFontBytes,
) -> Result<Vec<u8>> {
    export_unicode_pdf_with_scripts(title, blocks, mode, fonts, &ExtraScriptFonts::default())
}

/// Export Unicode PDFs with optional additional script fonts (such as Kannada) alongside the
/// bundled Devanagari and Latin fonts.
pub fn export_unicode_pdf_with_scripts(
    title: &str,
    blocks: &[ExportPdfBlock],
    mode: ExportPdfMode,
    fonts: &EmbeddedFontBytes,
    extra_scripts: &ExtraScriptFonts,
) -> Result<Vec<u8>> {
    let font_set = FontSet::from_embedded(fonts, None, extra_scripts)?;
    let has_layout_bboxes = matches!(mode, ExportPdfMode::Nepali | ExportPdfMode::OriginalTtf)
        && !blocks.is_empty()
        && blocks.iter().any(|b| b.bbox.is_some());

    if has_layout_bboxes {
        return export_layout_preserving_pdf(blocks, &font_set);
    }

    export_flow_pdf(title, blocks, mode, &font_set)
}

/// Export a layout-preserving PDF using the **exact original embedded TrueType (`.ttf`) fonts**
/// recovered from `source_pdf_bytes` (including automatic MacRoman -> Windows Unicode BMP `cmap`
/// patching for legacy `Preeti.ttf` subsets + `unicode_to_preeti` encoding), honoring all text and
/// `BlockStyle` formatting edits made in the Workbench!
pub fn export_original_ttf_pdf(
    source_pdf_bytes: &[u8],
    title: &str,
    blocks: &[ExportPdfBlock],
    fallback_fonts: &EmbeddedFontBytes,
) -> Result<Vec<u8>> {
    let orig_bundle = extract_original_ttf_fonts(source_pdf_bytes);
    let extra = ExtraScriptFonts::default();
    let font_set = FontSet::from_embedded(fallback_fonts, Some(&orig_bundle), &extra)?;
    let has_layout_bboxes = !blocks.is_empty() && blocks.iter().any(|b| b.bbox.is_some());
    if has_layout_bboxes {
        export_layout_preserving_pdf(blocks, &font_set)
    } else {
        export_flow_pdf(title, blocks, ExportPdfMode::Nepali, &font_set)
    }
}

/// Layout-preserving 1-to-1 page renderer retaining original PDF geometry, edited `BlockStyle`
/// formatting (`font_size_pt`, `bold`, `italic`, `underline`, `align`, `indent_pt`), and
/// dual-column signature blocks.
fn export_layout_preserving_pdf(
    blocks: &[ExportPdfBlock],
    fonts: &FontSet<'_>,
) -> Result<Vec<u8>> {
    let mut by_page: BTreeMap<usize, Vec<&ExportPdfBlock>> = BTreeMap::new();
    for b in blocks {
        by_page.entry(b.page_number.max(1)).or_default().push(b);
    }

    let mut document = Document::new();

    for page_blocks in by_page.values() {
        let page_w = page_blocks
            .iter()
            .find_map(|b| b.page_width_pt)
            .filter(|&w| w > 100.0)
            .unwrap_or(595.0);
        let page_h = page_blocks
            .iter()
            .find_map(|b| b.page_height_pt)
            .filter(|&h| h > 100.0)
            .unwrap_or(842.0);

        let settings = PageSettings::from_wh(page_w, page_h)
            .ok_or_else(|| anyhow!("invalid page dimensions {page_w}x{page_h}"))?;

        let margin_right = 32.0f32;
        let margin_bottom = 28.0f32;

        // Compute median box height & base page left margin for fallback style inference
        let mut heights: Vec<f32> = page_blocks
            .iter()
            .filter_map(|b| b.bbox.map(|bb| (bb.y1 - bb.y0).abs() * page_h))
            .filter(|&h| h > 4.0)
            .collect();
        heights.sort_by(|a, b| a.total_cmp(b));
        let median_h = if heights.is_empty() {
            16.0
        } else {
            heights[heights.len() / 2]
        };
        let mut lefts: Vec<f32> = page_blocks
            .iter()
            .filter_map(|b| b.bbox.map(|bb| bb.x0))
            .filter(|&x| x < 0.25)
            .collect();
        lefts.sort_by(|a, b| a.total_cmp(b));
        let page_left_x0 = lefts.first().copied().unwrap_or(0.08);
        let page_left_pt = (page_left_x0 * page_w).clamp(20.0, 180.0);

        // Strict total-order sort by y0, then x0
        let mut sorted: Vec<&ExportPdfBlock> = page_blocks.clone();
        sorted.sort_by(|a, b| {
            let ba = a.bbox.unwrap_or(BBox::clamped(0.08, 0.08, 0.92, 0.10));
            let bb = b.bbox.unwrap_or(BBox::clamped(0.08, 0.08, 0.92, 0.10));
            ba.y0.total_cmp(&bb.y0).then_with(|| ba.x0.total_cmp(&bb.x0))
        });

        let mut pages_cmds: Vec<Vec<DrawCommand>> = vec![Vec::new()];
        let mut last_baseline_y: f32 = 0.0;
        let mut last_source_orig_y: f32 = 0.0;
        let mut last_line_x1: f32 = 0.0;
        let mut overflowed_to_new_page = false;

        for blk in sorted {
            let text = blk.nepali.trim();
            if text.is_empty() {
                continue;
            }
            let bbox = blk.bbox.unwrap_or(BBox::clamped(0.08, 0.08, 0.92, 0.11));

            let style = blk.style.clone().unwrap_or_else(|| {
                BlockStyle::infer_from_geometry(
                    bbox,
                    page_w,
                    page_h,
                    "",
                    text,
                    median_h,
                    page_left_x0,
                )
            });

            let font_size = style.font_size_pt.clamp(8.0, 22.0);
            let line_h = (font_size * style.line_spacing.clamp(1.1, 2.2)).max(12.0);

            let base_left_x = match style.align {
                TextAlign::Left | TextAlign::Justify => {
                    (page_left_pt + style.indent_pt).clamp(24.0, page_w - 100.0)
                }
                TextAlign::Center | TextAlign::Right => page_left_pt,
            };
            let orig_y =
                (bbox.y0 * page_h + font_size * 0.88).clamp(24.0, page_h - margin_bottom);

            let same_row_right_col = last_baseline_y > 0.0
                && (orig_y - last_source_orig_y).abs() < line_h * 0.55
                && base_left_x > last_line_x1 + 8.0;

            let mut cur_y = if same_row_right_col {
                last_baseline_y
            } else if overflowed_to_new_page
                || (last_baseline_y > 0.0 && orig_y < last_baseline_y + line_h * 0.82)
            {
                last_baseline_y + line_h * 0.92
            } else {
                orig_y
            };

            // Dual-column signature rows (separated by 6+ spaces)
            if let Some((left_col, right_col)) = split_dual_column_line(text) {
                if cur_y > page_h - margin_bottom {
                    pages_cmds.push(Vec::new());
                    cur_y = 42.0;
                    overflowed_to_new_page = true;
                }
                let right_x = (page_w * 0.54).max(base_left_x + 180.0);
                let left_measured = fonts.plan_and_measure(left_col, style.bold, font_size);
                let right_measured = fonts.plan_and_measure(right_col, style.bold, font_size);
                let cur_page = pages_cmds.last_mut().unwrap();
                cur_page.push(DrawCommand {
                    x: base_left_x,
                    y: cur_y,
                    size: font_size,
                    italic: style.italic,
                    underline: style.underline,
                    width_pt: left_measured.width_pt,
                    segments: left_measured.segments,
                });
                cur_page.push(DrawCommand {
                    x: right_x,
                    y: cur_y,
                    size: font_size,
                    italic: style.italic,
                    underline: style.underline,
                    width_pt: right_measured.width_pt,
                    segments: right_measured.segments,
                });
                last_baseline_y = cur_y;
                last_source_orig_y = orig_y;
                last_line_x1 = page_w - margin_right;
                continue;
            }

            let avail_w = match style.align {
                TextAlign::Center | TextAlign::Right => (page_w - 2.0 * page_left_pt).max(160.0),
                TextAlign::Left | TextAlign::Justify => {
                    (page_w - margin_right - base_left_x).max(140.0)
                }
            };
            let lines = wrap_lines_by_width(text, avail_w, font_size, style.bold, fonts);

            for line in lines {
                if cur_y > page_h - margin_bottom {
                    pages_cmds.push(Vec::new());
                    cur_y = 42.0;
                    overflowed_to_new_page = true;
                }
                let line_w = line.width_pt;
                let draw_x = match style.align {
                    TextAlign::Center => ((page_w - line_w) * 0.5).max(24.0),
                    TextAlign::Right => (page_w - margin_right - line_w).max(24.0),
                    TextAlign::Left | TextAlign::Justify => base_left_x,
                };
                pages_cmds.last_mut().unwrap().push(DrawCommand {
                    x: draw_x,
                    y: cur_y,
                    size: font_size,
                    italic: style.italic,
                    underline: style.underline,
                    width_pt: line_w,
                    segments: line.segments,
                });
                last_baseline_y = cur_y;
                last_source_orig_y = orig_y;
                last_line_x1 = (draw_x + line_w).min(page_w - margin_right);
                cur_y += line_h;
            }
        }

        for cmds in pages_cmds {
            let mut page = document.start_page_with(settings.clone());
            let mut surface = page.surface();
            surface.set_fill(Some(Fill {
                paint: rgb::Color::new(18, 20, 26).into(),
                opacity: NormalizedF32::ONE,
                rule: Default::default(),
            }));
            for cmd in &cmds {
                draw_styled_line(&mut surface, cmd, fonts);
            }
            surface.finish();
            page.finish();
        }
    }

    document
        .finish()
        .map_err(|e| anyhow!("krilla failed to finish layout-preserving PDF: {e:?}"))
}

fn split_dual_column_line(text: &str) -> Option<(&str, &str)> {
    let idx = text.find("      ")?;
    let left = text[..idx].trim();
    let right = text[idx..].trim();
    if !left.is_empty() && !right.is_empty() {
        Some((left, right))
    } else {
        None
    }
}

fn export_flow_pdf(
    title: &str,
    blocks: &[ExportPdfBlock],
    mode: ExportPdfMode,
    fonts: &FontSet<'_>,
) -> Result<Vec<u8>> {
    let (page_w, page_h) = match mode {
        ExportPdfMode::Bilingual => (842.0f32, 595.0f32),
        ExportPdfMode::Nepali | ExportPdfMode::English | ExportPdfMode::OriginalTtf => {
            (595.0f32, 842.0f32)
        }
    };
    let margin_x = 44.0f32;
    let margin_top = 48.0f32;
    let margin_bottom = 44.0f32;
    let font_size = 11.0f32;
    let line_height = 17.0f32;

    let mut pages_cmds: Vec<Vec<DrawCommand>> = vec![Vec::new()];
    let mut y = margin_top;

    let title_measured = fonts.plan_and_measure(title, true, 15.0);
    pages_cmds[0].push(DrawCommand {
        x: margin_x,
        y,
        size: 15.0,
        italic: false,
        underline: false,
        width_pt: title_measured.width_pt,
        segments: title_measured.segments,
    });
    y += 28.0;

    for block in blocks {
        match mode {
            ExportPdfMode::Nepali | ExportPdfMode::OriginalTtf => {
                let avail = page_w - 2.0 * margin_x;
                for line in wrap_lines_by_width(&block.nepali, avail, font_size, false, fonts) {
                    if y + line_height > page_h - margin_bottom {
                        pages_cmds.push(Vec::new());
                        y = margin_top;
                    }
                    pages_cmds.last_mut().unwrap().push(DrawCommand {
                        x: margin_x,
                        y,
                        size: font_size,
                        italic: false,
                        underline: false,
                        width_pt: line.width_pt,
                        segments: line.segments,
                    });
                    y += line_height;
                }
                y += 6.0;
            }
            ExportPdfMode::English => {
                let text = block
                    .english
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&block.nepali);
                let avail = page_w - 2.0 * margin_x;
                for line in wrap_lines_by_width(text, avail, font_size, false, fonts) {
                    if y + line_height > page_h - margin_bottom {
                        pages_cmds.push(Vec::new());
                        y = margin_top;
                    }
                    pages_cmds.last_mut().unwrap().push(DrawCommand {
                        x: margin_x,
                        y,
                        size: font_size,
                        italic: false,
                        underline: false,
                        width_pt: line.width_pt,
                        segments: line.segments,
                    });
                    y += line_height;
                }
                y += 6.0;
            }
            ExportPdfMode::Bilingual => {
                let col_w = (page_w - 2.0 * margin_x - 24.0) / 2.0;
                let right_x = margin_x + col_w + 24.0;
                let np_lines = wrap_lines_by_width(&block.nepali, col_w, font_size, false, fonts);
                let en_text = block
                    .english
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("—");
                let en_lines = wrap_lines_by_width(en_text, col_w, font_size, false, fonts);
                let row_count = np_lines.len().max(en_lines.len()).max(1);
                let mut np_iter = np_lines.into_iter();
                let mut en_iter = en_lines.into_iter();
                for _ in 0..row_count {
                    if y + line_height > page_h - margin_bottom {
                        pages_cmds.push(Vec::new());
                        y = margin_top;
                    }
                    let cur_page = pages_cmds.last_mut().unwrap();
                    if let Some(np) = np_iter.next() {
                        cur_page.push(DrawCommand {
                            x: margin_x,
                            y,
                            size: font_size,
                            italic: false,
                            underline: false,
                            width_pt: np.width_pt,
                            segments: np.segments,
                        });
                    }
                    if let Some(en) = en_iter.next() {
                        cur_page.push(DrawCommand {
                            x: right_x,
                            y,
                            size: font_size,
                            italic: false,
                            underline: false,
                            width_pt: en.width_pt,
                            segments: en.segments,
                        });
                    }
                    y += line_height;
                }
                y += 7.0;
            }
        }
    }

    let mut document = Document::new();
    let settings = PageSettings::from_wh(page_w, page_h)
        .ok_or_else(|| anyhow!("invalid page dimensions"))?;

    for cmds in pages_cmds {
        let mut page = document.start_page_with(settings.clone());
        let mut surface = page.surface();
        surface.set_fill(Some(Fill {
            paint: rgb::Color::new(24, 24, 27).into(),
            opacity: NormalizedF32::ONE,
            rule: Default::default(),
        }));
        for cmd in &cmds {
            draw_styled_line(&mut surface, cmd, fonts);
        }
        surface.finish();
        page.finish();
    }

    document
        .finish()
        .map_err(|e| anyhow!("krilla failed to finish PDF: {e:?}"))
}

fn draw_styled_line(
    surface: &mut krilla::surface::Surface<'_>,
    cmd: &DrawCommand,
    fonts: &FontSet<'_>,
) {
    // Apply subtle synthetic italic skew around baseline `cmd.y` when italic is toggled
    if cmd.italic {
        let skew = -0.20f32;
        surface.push_transform(&Transform::from_row(1.0, 0.0, skew, 1.0, -skew * cmd.y, 0.0));
    }

    let mut cur_x = cmd.x;

    for mseg in &cmd.segments {
        match &mseg.segment {
            ShapedSegment::Preeti { text, bold, size } => {
                if let Some((font, _)) = fonts.preeti_slot(*bold) {
                    // Legacy Preeti TTF has no separate Bold weight; original Word/Quartz PDFs
                    // render bold Preeti using PDF `2 Tr` (Fill + Stroke faux bold). Replicate it!
                    let faux_bold = *bold && fonts.orig_preeti_bold.is_none();
                    if faux_bold {
                        surface.set_stroke(Some(Stroke {
                            paint: rgb::Color::new(18, 20, 26).into(),
                            width: (*size * 0.030).clamp(0.36, 0.65),
                            ..Default::default()
                        }));
                    }
                    surface.draw_text(
                        Point::from_xy(cur_x, cmd.y),
                        font.clone(),
                        *size,
                        text,
                        false,
                        TextDirection::LeftToRight,
                    );
                    if faux_bold {
                        surface.set_stroke(None);
                    }
                }
            }
            ShapedSegment::Devanagari { text, bold, size } => {
                let font = if *bold {
                    fonts.dev_bold.clone()
                } else {
                    fonts.dev_reg.clone()
                };
                surface.draw_text(
                    Point::from_xy(cur_x, cmd.y),
                    font,
                    *size,
                    text,
                    false,
                    TextDirection::Auto,
                );
            }
            ShapedSegment::Kannada { text, bold, size } => {
                let font = if let Some((kfont, _)) = fonts.kannada_slot(*bold) {
                    kfont.clone()
                } else if *bold {
                    fonts.lat_bold.clone()
                } else {
                    fonts.lat_reg.clone()
                };
                surface.draw_text(
                    Point::from_xy(cur_x, cmd.y),
                    font,
                    *size,
                    text,
                    false,
                    TextDirection::Auto,
                );
            }
            ShapedSegment::Latin {
                text,
                bold,
                size,
                use_orig_latin,
            } => {
                let font = if *use_orig_latin
                    && let Some((lfont, _)) = &fonts.orig_latin_reg
                {
                    lfont.clone()
                } else if *bold {
                    fonts.lat_bold.clone()
                } else {
                    fonts.lat_reg.clone()
                };
                surface.draw_text(
                    Point::from_xy(cur_x, cmd.y),
                    font,
                    *size,
                    text,
                    false,
                    TextDirection::Auto,
                );
            }
        }
        cur_x += mseg.advance_pt;
    }

    if cmd.italic {
        surface.pop();
    }

    // Crisp vector underline directly beneath the shaped text run
    if cmd.underline && cmd.width_pt > 1.0 {
        let mut pb = PathBuilder::new();
        let uy = cmd.y + (cmd.size * 0.16).max(1.5);
        pb.move_to(cmd.x, uy);
        pb.line_to(cmd.x + cmd.width_pt, uy);
        if let Some(path) = pb.finish() {
            surface.set_fill(None);
            surface.set_stroke(Some(Stroke {
                paint: rgb::Color::new(18, 20, 26).into(),
                width: (cmd.size * 0.065).clamp(0.55, 1.2),
                ..Default::default()
            }));
            surface.draw_path(&path);
            surface.set_stroke(None);
            surface.set_fill(Some(Fill {
                paint: rgb::Color::new(18, 20, 26).into(),
                opacity: NormalizedF32::ONE,
                rule: Default::default(),
            }));
        }
    }
}

fn append_word_to_line(
    current: &mut MeasuredLine,
    word: MeasuredLine,
    space_w: f32,
) {
    if !current.segments.is_empty()
        && let Some(last) = current.segments.last_mut()
    {
        last.segment.text_mut().push(' ');
        last.advance_pt += space_w;
        current.width_pt += space_w;
    }
    for mseg in word.segments {
        if let Some(last) = current.segments.last_mut()
            && last.segment.can_merge_with(&mseg.segment)
        {
            last.segment.text_mut().push_str(mseg.segment.text());
            last.advance_pt += mseg.advance_pt;
        } else {
            current.segments.push(mseg);
        }
    }
    current.width_pt += word.width_pt;
}

fn wrap_lines_by_width(
    text: &str,
    max_width_pt: f32,
    font_size: f32,
    bold: bool,
    fonts: &FontSet<'_>,
) -> Vec<MeasuredLine> {
    let mut lines = Vec::new();
    let mut cached_space_widths: Option<(f32, f32, f32, f32, f32)> = None;

    for para in text.lines() {
        let trimmed = para.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Single-line fast path: when the paragraph plausibly fits on one line, shape & measure
        // the whole line in ONE pass instead of shaping every individual word!
        let normalized = normalize_single_spaces(trimmed);
        let min_possible_w = normalized.chars().count() as f32 * (font_size * 0.22);
        if min_possible_w <= max_width_pt {
            let whole = fonts.plan_and_measure(&normalized, bold, font_size);
            if whole.width_pt <= max_width_pt {
                lines.push(whole);
                continue;
            }
        }

        let (preeti_sp, dev_sp, knd_sp, lat_sp, orig_lat_sp) =
            *cached_space_widths.get_or_insert_with(|| {
                let preeti_w = fonts.space_width_for_segment(&ShapedSegment::Preeti {
                    text: String::new(),
                    bold,
                    size: font_size * PREETI_VISUAL_SCALE,
                });
                let dev_w = fonts.space_width_for_segment(&ShapedSegment::Devanagari {
                    text: String::new(),
                    bold,
                    size: font_size,
                });
                let knd_w = fonts.space_width_for_segment(&ShapedSegment::Kannada {
                    text: String::new(),
                    bold,
                    size: font_size,
                });
                let lat_w = fonts.space_width_for_segment(&ShapedSegment::Latin {
                    text: String::new(),
                    bold,
                    size: font_size,
                    use_orig_latin: false,
                });
                let orig_lat_w = if !bold && fonts.orig_latin_reg.is_some() {
                    fonts.space_width_for_segment(&ShapedSegment::Latin {
                        text: String::new(),
                        bold,
                        size: font_size,
                        use_orig_latin: true,
                    })
                } else {
                    lat_w
                };
                (preeti_w, dev_w, knd_w, lat_w, orig_lat_w)
            });

        let mut current = MeasuredLine {
            segments: Vec::new(),
            width_pt: 0.0,
        };
        for word in trimmed.split_whitespace() {
            let word_measured = fonts.plan_and_measure(word, bold, font_size);
            let space_w = match current.segments.last().map(|m| &m.segment) {
                Some(ShapedSegment::Preeti { .. }) => preeti_sp,
                Some(ShapedSegment::Devanagari { .. }) => dev_sp,
                Some(ShapedSegment::Kannada { .. }) => knd_sp,
                Some(ShapedSegment::Latin {
                    use_orig_latin: true,
                    ..
                }) => orig_lat_sp,
                _ => lat_sp,
            };

            if !current.segments.is_empty()
                && current.width_pt + space_w + word_measured.width_pt > max_width_pt
            {
                lines.push(current);
                current = word_measured;
            } else {
                append_word_to_line(&mut current, word_measured, space_w);
            }
        }
        if !current.segments.is_empty() {
            lines.push(current);
        }
    }
    lines
}

#[allow(dead_code)]
fn _keep_dev_import_used(s: &str) -> bool {
    contains_devanagari(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::extract_document_from_bytes;
    use std::path::PathBuf;

    fn load_bundled_fonts() -> EmbeddedFontBytes {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        EmbeddedFontBytes {
            devanagari_regular: Arc::new(
                std::fs::read(dir.join("NotoSansDevanagari-Regular.ttf")).unwrap(),
            ),
            devanagari_bold: Arc::new(
                std::fs::read(dir.join("NotoSansDevanagari-Bold.ttf")).unwrap(),
            ),
            latin_regular: Arc::new(std::fs::read(dir.join("NotoSans-Regular.ttf")).unwrap()),
            latin_bold: Arc::new(std::fs::read(dir.join("NotoSans-Bold.ttf")).unwrap()),
        }
    }

    #[test]
    fn issue39_overflow_y_cursor_does_not_jump_to_page_bottom() {
        let fonts = load_bundled_fonts();
        let long_text = "नेपाल सरकारको आधिकारिक सूचना तथा निर्देशिका ".repeat(20);
        let blocks = vec![
            ExportPdfBlock {
                page_number: 1,
                nepali: long_text,
                english: None,
                bbox: Some(BBox::clamped(0.10, 0.88, 0.90, 0.93)),
                page_width_pt: Some(595.0),
                page_height_pt: Some(842.0),
                style: Some(BlockStyle {
                    font_size_pt: 12.0,
                    line_spacing: 1.4,
                    ..Default::default()
                }),
            },
            ExportPdfBlock {
                page_number: 1,
                nepali: "अन्तिम हरफ निरन्तरता".to_string(),
                english: None,
                bbox: Some(BBox::clamped(0.10, 0.92, 0.90, 0.95)),
                page_width_pt: Some(595.0),
                page_height_pt: Some(842.0),
                style: Some(BlockStyle {
                    font_size_pt: 12.0,
                    line_spacing: 1.4,
                    ..Default::default()
                }),
            },
        ];

        let pdf = export_unicode_pdf("overflow", &blocks, ExportPdfMode::Nepali, &fonts).unwrap();
        let extracted = extract_document_from_bytes(&pdf, None).unwrap();
        assert!(
            extracted.pages.len() >= 2,
            "expected overflow onto page 2, got {} page(s)",
            extracted.pages.len()
        );
        let tail_block = extracted.pages[1]
            .blocks
            .iter()
            .find(|b| b.transcoded_text.contains("अन्तिम"))
            .expect("overflow continuation block should exist on page 2");
        let y0 = tail_block.bbox.y0;
        assert!(
            y0 < 0.45,
            "overflow block should flow near top of page 2 (got y0={y0:.3})"
        );
    }

    #[test]
    fn spike_krilla_rustybuzz_kannada_shaping() {
        let ttc_path = PathBuf::from("/System/Library/Fonts/NotoSansKannada.ttc");
        if !ttc_path.exists() {
            return;
        }
        let bytes = Arc::new(std::fs::read(&ttc_path).expect("read NotoSansKannada.ttc"));
        let face = rustybuzz::Face::from_slice(&bytes, 0).expect("parse Kannada face 0");
        let sample = "ಕರ್ನಾಟಕ ಸರ್ಕಾರ ಕರ್ಮ ರಾಷ್ಟ್ರ ಕನ್ನಡ";

        // 1. Check rustybuzz shaping with implicit guess_segment_properties
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(sample);
        buf.guess_segment_properties();
        let shaped = rustybuzz::shape(&face, &[], buf);
        let infos = shaped.glyph_infos();
        assert!(!infos.is_empty(), "rustybuzz emitted zero glyphs");
        let missing = infos.iter().filter(|g| g.glyph_id == 0).count();
        assert_eq!(missing, 0, "expected 0 missing glyphs in NotoSansKannada.ttc");
        let total_adv: i32 = shaped.glyph_positions().iter().map(|p| p.x_advance).sum();
        assert!(total_adv > 0, "expected positive shaped advance width");

        // 2. Check krilla 0.8 subsetting & PDF generation
        let font = Font::new(bytes.clone().into(), 0).expect("krilla Font::new for Kannada TTC");
        let mut doc = Document::new();
        let settings = PageSettings::from_wh(400.0, 120.0).unwrap();
        let mut page = doc.start_page_with(settings);
        let mut surface = page.surface();
        surface.set_fill(Some(Fill {
            paint: rgb::Color::new(20, 20, 24).into(),
            opacity: NormalizedF32::ONE,
            rule: Default::default(),
        }));
        surface.draw_text(
            Point::from_xy(24.0, 64.0),
            font,
            18.0,
            sample,
            false,
            TextDirection::Auto,
        );
        surface.finish();
        page.finish();
        let pdf_bytes = doc.finish().expect("krilla finish Kannada PDF");
        assert!(pdf_bytes.len() > 500, "unexpectedly tiny Kannada PDF");

        // 3. Check hayro 0.9 rasterization produces dark ink pixels
        let pdf = hayro::hayro_syntax::Pdf::new(Arc::new(pdf_bytes.clone()))
            .expect("hayro parse Kannada PDF");
        let pixmap = hayro::render(
            &pdf.pages()[0],
            &hayro::RenderCache::new(),
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings {
                x_scale: 2.0,
                y_scale: 2.0,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );
        let dark_pixels = pixmap
            .data_as_u8_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 128 && px[1] < 128 && px[2] < 128)
            .count();
        assert!(dark_pixels > 200, "expected rendered Kannada ink, got {dark_pixels} dark pixels");

        // 4. Report round-trip text extraction status (informational)
        let extracted = extract_document_from_bytes(&pdf_bytes, None).expect("extract Kannada PDF");
        let extracted_text: String = extracted
            .pages
            .iter()
            .flat_map(|p| p.blocks.iter())
            .map(|b| b.transcoded_text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "KANNADA_SPIKE: shaped_glyphs={} pdf_bytes={} dark_pixels={} extracted={:?}",
            infos.len(),
            pdf_bytes.len(),
            dark_pixels,
            extracted_text
        );
        assert!(
            akshar_transcode::has_kannada_unicode(&extracted_text),
            "expected Kannada Unicode in extracted PDF text, got {extracted_text:?}"
        );
    }
}
