//! Exact-position Unicode answer rendering for the source-preserving fill API.

use super::*;
use crate::fill::{FillError, FillField, FillTextAlign, FilledFieldReport, parse_color};

#[derive(Clone, Copy)]
enum VectorMark {
    Check,
    Cross,
}

fn classify_vector_mark(text: &str) -> Option<VectorMark> {
    let trimmed = text.trim_matches([' ', '\t']);
    let mut chars = trimmed.chars();
    let ch = chars.next()?;
    match chars.next() {
        None => {}
        Some('\u{FE0E}' | '\u{FE0F}') if chars.next().is_none() => {}
        _ => return None,
    }
    match ch {
        '\u{2713}' | '\u{2714}' | '\u{2611}' => Some(VectorMark::Check),
        '\u{00D7}' | '\u{2715}' | '\u{2716}' | '\u{2717}' | '\u{2718}' | '\u{2612}' => {
            Some(VectorMark::Cross)
        }
        _ => None,
    }
}

fn draw_vector_mark(
    surface: &mut krilla::surface::Surface<'_>,
    field: &FillField,
    mark: VectorMark,
) -> std::result::Result<(), FillError> {
    if field.rect.width < 4.0 || field.rect.height < 4.0 {
        return Err(FillError::field(
            field,
            "FIELD_OVERFLOW",
            "field rectangle is too small to draw a mark (< 4 pt)",
        ));
    }
    let box_side = field
        .font_size_pt
        .min(field.rect.width)
        .min(field.rect.height)
        * 0.76;
    if box_side <= 0.0 {
        return Err(FillError::field(
            field,
            "FIELD_OVERFLOW",
            "field rectangle is too small to draw a mark",
        ));
    }
    let extra_x = (field.rect.width - box_side).max(0.0);
    let origin_x = field.rect.x
        + match field.align {
            FillTextAlign::Left => 0.0,
            FillTextAlign::Center => extra_x * 0.5,
            FillTextAlign::Right => extra_x,
        };
    let origin_y = field.rect.y + (field.rect.height - box_side).max(0.0) * 0.5;
    let mut pb = PathBuilder::new();
    match mark {
        VectorMark::Check => {
            pb.move_to(origin_x + box_side * 0.12, origin_y + box_side * 0.54);
            pb.line_to(origin_x + box_side * 0.40, origin_y + box_side * 0.82);
            pb.line_to(origin_x + box_side * 0.88, origin_y + box_side * 0.20);
        }
        VectorMark::Cross => {
            pb.move_to(origin_x + box_side * 0.18, origin_y + box_side * 0.18);
            pb.line_to(origin_x + box_side * 0.82, origin_y + box_side * 0.82);
            pb.move_to(origin_x + box_side * 0.82, origin_y + box_side * 0.18);
            pb.line_to(origin_x + box_side * 0.18, origin_y + box_side * 0.82);
        }
    }
    let path = pb
        .finish()
        .ok_or_else(|| FillError::Render("failed to construct vector mark path".to_owned()))?;
    let [r, g, b] = parse_color(field)?;
    surface.set_fill(None);
    surface.set_stroke(Some(Stroke {
        paint: rgb::Color::new(r, g, b).into(),
        width: (box_side * 0.16).clamp(0.85, 3.0),
        line_cap: krilla::paint::LineCap::Round,
        line_join: krilla::paint::LineJoin::Round,
        ..Default::default()
    }));
    surface.draw_path(&path);
    // Reset stroke immediately so subsequent text never inherits stroke state.
    surface.set_stroke(None);
    Ok(())
}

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
            ShapedSegment::Kannada { .. } => match fonts.kannada_slot(false) {
                Some((_, kface)) => kface,
                None => {
                    return Err(FillError::field(
                        field,
                        "MISSING_GLYPH",
                        "Kannada fonts are not supplied for PDF export (provide ExtraScriptFonts::kannada_regular to render Kannada text)",
                    ));
                }
            },
            _ => &fonts.lat_reg_face,
        };
        let scale = field.font_size_pt / face.units_per_em() as f32;
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(segment.segment.text());
        buffer.guess_segment_properties();
        let shaped = rustybuzz::shape(face, &[], buffer);
        let mut cursor = segment_x;
        for (glyph, position) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            if glyph.glyph_id == 0 {
                let seg_text = segment.segment.text();
                let bad_char = seg_text[glyph.cluster as usize..].chars().next();
                let message = if akshar_transcode::has_bengali_unicode(line) {
                    "Bangla/Bengali glyphs are not yet bundled for PDF export (only Devanagari and Latin fonts are embedded)".to_owned()
                } else if akshar_transcode::has_kannada_unicode(line)
                    && fonts.kannada_slot(false).is_none()
                {
                    "Kannada fonts are not supplied for PDF export (provide ExtraScriptFonts::kannada_regular to render Kannada text)".to_owned()
                } else if let Some(ch) = bad_char {
                    format!(
                        "character '{}' (U+{:04X}) is not supported by the bundled fonts",
                        ch, ch as u32
                    )
                } else {
                    "an answer character is not supported by the bundled fonts".to_owned()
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
    extra_scripts: &ExtraScriptFonts,
) -> std::result::Result<(Vec<u8>, Vec<FilledFieldReport>), FillError> {
    let fonts = FontSet::from_embedded(embedded, None, extra_scripts)
        .map_err(|e| FillError::Render(e.to_string()))?;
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
            if let Some(comb_cells) = field.comb_cells {
                if field.text.contains('\n') || field.text.contains('\r') {
                    return Err(FillError::field(
                        field,
                        "UNSUPPORTED_TEXT",
                        "comb-box answers cannot contain line breaks",
                    ));
                }
                let chars: Vec<char> = field.text.chars().collect();
                if chars.len() > comb_cells {
                    return Err(FillError::field(
                        field,
                        "FIELD_OVERFLOW",
                        format!(
                            "comb box has {comb_cells} cells, but answer has {} characters",
                            chars.len()
                        ),
                    ));
                }
                let cell_w = field.rect.width / comb_cells as f32;
                let mut prepared_cells = Vec::with_capacity(chars.len());
                let mut ink_ascent = 0.0_f32;
                let mut ink_descent = 0.0_f32;
                let mut buf = [0u8; 4];
                for (cell_index, ch) in chars.into_iter().enumerate() {
                    if ch == ' ' {
                        continue;
                    }
                    let ch_str = ch.encode_utf8(&mut buf);
                    let line = prepare_line(&fonts, field, ch_str)?;
                    if line.width > cell_w + 0.01 {
                        return Err(FillError::field(
                            field,
                            "FIELD_OVERFLOW",
                            format!(
                                "character {} needs {:.1} points of width; comb cell provides {cell_w:.1}",
                                cell_index + 1,
                                line.width
                            ),
                        ));
                    }
                    ink_ascent = ink_ascent.max(line.ascent);
                    ink_descent = ink_descent.max(line.descent);
                    prepared_cells.push((cell_index, line));
                }
                if !prepared_cells.is_empty() {
                    let ink_height = ink_ascent + ink_descent;
                    if ink_height > field.rect.height + 0.01 {
                        return Err(FillError::field(
                            field,
                            "FIELD_OVERFLOW",
                            format!(
                                "text needs {ink_height:.1} points of height; the field provides {:.1}",
                                field.rect.height
                            ),
                        ));
                    }
                    let baseline_y =
                        field.rect.y + ink_ascent + (field.rect.height - ink_height).max(0.0) * 0.5;
                    let [r, g, b] = parse_color(field)?;
                    surface.set_fill(Some(Fill {
                        paint: rgb::Color::new(r, g, b).into(),
                        opacity: NormalizedF32::ONE,
                        rule: Default::default(),
                    }));
                    for (cell_index, line) in prepared_cells {
                        let cell_x = field.rect.x + cell_index as f32 * cell_w;
                        let command = DrawCommand {
                            x: cell_x + line.left_inset + (cell_w - line.width) * 0.5,
                            y: baseline_y,
                            size,
                            italic: false,
                            underline: false,
                            width_pt: line.measured.width_pt,
                            segments: line.measured.segments,
                        };
                        draw_styled_line(&mut surface, &command, &fonts);
                    }
                }
                reports.push(FilledFieldReport {
                    id: field.id.clone(),
                    page_number: field.page_number,
                    rect: field.rect,
                    font_size_pt: size,
                    color: field.color.to_ascii_uppercase(),
                    align: field.align,
                });
                continue;
            }
            if let Some(mark) = classify_vector_mark(&field.text) {
                draw_vector_mark(&mut surface, field, mark)?;
                reports.push(FilledFieldReport {
                    id: field.id.clone(),
                    page_number: field.page_number,
                    rect: field.rect,
                    font_size_pt: size,
                    color: field.color.to_ascii_uppercase(),
                    align: field.align,
                });
                continue;
            }
            let normalized = field.text.replace("\r\n", "\n").replace('\r', "\n");
            let lines = normalized
                .split('\n')
                .map(|line| prepare_line(&fonts, field, line))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut uses_dev = false;
            let mut uses_kn = false;
            let mut uses_lat = false;
            for line in &lines {
                for seg in &line.measured.segments {
                    match seg.segment {
                        ShapedSegment::Devanagari { .. } => uses_dev = true,
                        ShapedSegment::Kannada { .. } => uses_kn = true,
                        _ => uses_lat = true,
                    }
                }
            }
            if !uses_dev && !uses_kn && !uses_lat {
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
            if uses_kn && let Some((_, kface)) = fonts.kannada_slot(false) {
                font_ascent = font_ascent.max(
                    f32::from(kface.ascender()) / kface.units_per_em() as f32 * size,
                );
                font_descent = font_descent.max(
                    -f32::from(kface.descender()) / kface.units_per_em() as f32 * size,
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
                let extra = (field.rect.height - ink_height).max(0.0);
                (ink_height, ink_ascent + extra * 0.5)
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
                let extra_x = (field.rect.width - line.width).max(0.0);
                let pad_x = extra_x.min(2.0);
                let align_offset = match field.align {
                    FillTextAlign::Left => pad_x,
                    FillTextAlign::Center => extra_x * 0.5,
                    FillTextAlign::Right => (extra_x - pad_x).max(0.0),
                };
                let command = DrawCommand {
                    x: field.rect.x + line.left_inset + align_offset,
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
                align: field.align,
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
