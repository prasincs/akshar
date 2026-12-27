//! Exact-position Unicode answer rendering for the source-preserving fill API.

use super::*;
use crate::fill::{FillError, FillField, FilledFieldReport, parse_color};

struct PreparedLine {
    measured: MeasuredLine,
    left_inset: f32,
    width: f32,
    ascent: f32,
    descent: f32,
}

fn prepare_line(
    fonts: &FontSet<'_>,
    field: &FillField,
    line: &str,
) -> std::result::Result<PreparedLine, FillError> {
    if line.chars().any(|c| c.is_control() && c != '\t') {
        return Err(FillError::field(
            field,
            "UNSUPPORTED_TEXT",
            "answer contains unsupported control characters",
        ));
    }
    let measured = fonts.plan_and_measure(line, false, field.font_size_pt);
    let mut ink_left = 0.0_f32;
    let mut ink_right = measured.width_pt;
    let mut ascent = 0.0_f32;
    let mut descent = 0.0_f32;
    let mut segment_x = 0.0;
    for segment in &measured.segments {
        let face = match segment.segment {
            ShapedSegment::Devanagari { .. } => &fonts.dev_reg_face,
            _ => &fonts.lat_reg_face,
        };
        let scale = field.font_size_pt / face.units_per_em() as f32;
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(segment.segment.text());
        let shaped = rustybuzz::shape(face, &[], buffer);
        let mut cursor = segment_x;
        for (glyph, position) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            if glyph.glyph_id == 0 {
                let message = if akshar_transcode::has_bengali_unicode(line) {
                    "Bangla/Bengali glyphs are not yet bundled for PDF export (only Devanagari and Latin fonts are embedded)"
                } else {
                    "an answer character is not supported by the bundled fonts"
                };
                return Err(FillError::field(field, "MISSING_GLYPH", message));
            }
            if let Some(bounds) =
                face.glyph_bounding_box(rustybuzz::ttf_parser::GlyphId(glyph.glyph_id as u16))
            {
                ink_left = ink_left
                    .min(cursor + (position.x_offset as f32 + f32::from(bounds.x_min)) * scale);
                ink_right = ink_right
                    .max(cursor + (position.x_offset as f32 + f32::from(bounds.x_max)) * scale);
                ascent = ascent.max((position.y_offset as f32 + f32::from(bounds.y_max)) * scale);
                descent =
                    descent.max(-(position.y_offset as f32 + f32::from(bounds.y_min)) * scale);
            }
            cursor += position.x_advance as f32 * scale;
        }
        segment_x += segment.advance_pt;
    }
    // Negative side bearings belong inside the requested region, too. Retain
    // the rectangle and inset the baseline rather than clipping visible ink.
    Ok(PreparedLine {
        measured,
        left_inset: -ink_left,
        width: ink_right - ink_left,
        ascent,
        descent,
    })
}

pub(crate) fn render_fill_overlay(
    page_sizes: &[(f32, f32)],
    fields: &[FillField],
    embedded: &EmbeddedFontBytes,
) -> std::result::Result<(Vec<u8>, Vec<FilledFieldReport>), FillError> {
    let fonts =
        FontSet::from_embedded(embedded, None).map_err(|e| FillError::Render(e.to_string()))?;
    let mut document = Document::new();
    let mut reports = Vec::new();
    for (index, &(width, height)) in page_sizes.iter().enumerate() {
        let settings = PageSettings::from_wh(width, height)
            .ok_or_else(|| FillError::Render("invalid overlay page dimensions".to_owned()))?;
        let mut page = document.start_page_with(settings);
        let mut surface = page.surface();
        for field in fields
            .iter()
            .filter(|f| f.page_number == index + 1 && !f.text.is_empty())
        {
            let size = field.font_size_pt;
            let normalized = field.text.replace("\r\n", "\n").replace('\r', "\n");
            let lines = normalized
                .split('\n')
                .map(|line| prepare_line(&fonts, field, line))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut uses_dev = false;
            let mut uses_lat = false;
            for line in &lines {
                for seg in &line.measured.segments {
                    match seg.segment {
                        ShapedSegment::Devanagari { .. } => uses_dev = true,
                        _ => uses_lat = true,
                    }
                }
            }
            if !uses_dev && !uses_lat {
                uses_lat = true;
            }
            let mut font_ascent = 0.0_f32;
            let mut font_descent = 0.0_f32;
            if uses_dev {
                font_ascent = font_ascent.max(
                    f32::from(fonts.dev_reg_face.ascender())
                        / fonts.dev_reg_face.units_per_em() as f32
                        * size,
                );
                font_descent = font_descent.max(
                    -f32::from(fonts.dev_reg_face.descender())
                        / fonts.dev_reg_face.units_per_em() as f32
                        * size,
                );
            }
            if uses_lat {
                font_ascent = font_ascent.max(
                    f32::from(fonts.lat_reg_face.ascender())
                        / fonts.lat_reg_face.units_per_em() as f32
                        * size,
                );
                font_descent = font_descent.max(
                    -f32::from(fonts.lat_reg_face.descender())
                        / fonts.lat_reg_face.units_per_em() as f32
                        * size,
                );
            }
            let mut ink_ascent = 0.0_f32;
            let mut ink_descent = 0.0_f32;
            for line in &lines {
                ink_ascent = ink_ascent.max(line.ascent);
                ink_descent = ink_descent.max(line.descent);
            }
            let ascent = font_ascent.max(ink_ascent);
            let descent = font_descent.max(ink_descent);
            let line_height = (ascent + descent).max(size * 1.35);
            // For single-line fields (common in compact government forms like 14 pt rules),
            // validate against actual shaped glyph ink bounds so normal 12 pt answers aren't
            // falsely rejected by worst-case font-wide OS/2 ascender+descender metrics.
            let (required_height, baseline_ascent) = if lines.len() == 1 {
                let ink_height = ink_ascent + ink_descent;
                let fitted_ascent = if ascent + descent <= field.rect.height + 0.01 {
                    ascent
                } else {
                    let extra = (field.rect.height - ink_height).max(0.0);
                    ink_ascent + extra * 0.5
                };
                (ink_height, fitted_ascent)
            } else {
                (
                    ascent + descent + line_height * (lines.len().saturating_sub(1) as f32),
                    ascent,
                )
            };
            if required_height > field.rect.height + 0.01 {
                return Err(FillError::field(
                    field,
                    "FIELD_OVERFLOW",
                    format!(
                        "text needs {required_height:.1} points of height; the field provides {:.1}",
                        field.rect.height
                    ),
                ));
            }
            let [r, g, b] = parse_color(field)?;
            surface.set_fill(Some(Fill {
                paint: rgb::Color::new(r, g, b).into(),
                opacity: NormalizedF32::ONE,
                rule: Default::default(),
            }));
            for (line_index, line) in lines.into_iter().enumerate() {
                if line.width > field.rect.width + 0.01 {
                    return Err(FillError::field(
                        field,
                        "FIELD_OVERFLOW",
                        format!(
                            "line {} needs {:.1} points of width; the field provides {:.1}",
                            line_index + 1,
                            line.width,
                            field.rect.width
                        ),
                    ));
                }
                let command = DrawCommand {
                    x: field.rect.x + line.left_inset,
                    y: field.rect.y + baseline_ascent + line_index as f32 * line_height,
                    size,
                    italic: false,
                    underline: false,
                    width_pt: line.measured.width_pt,
                    segments: line.measured.segments,
                };
                draw_styled_line(&mut surface, &command, &fonts);
            }
            reports.push(FilledFieldReport {
                id: field.id.clone(),
                page_number: field.page_number,
                rect: field.rect,
                font_size_pt: size,
                color: field.color.to_ascii_uppercase(),
            });
        }
        surface.finish();
        page.finish();
    }
    let bytes = document
        .finish()
        .map_err(|e| FillError::Render(format!("PDF rendering failed: {e:?}")))?;
    Ok((bytes, reports))
}
