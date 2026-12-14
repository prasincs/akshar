//! Pure-Rust extraction and Unicode `cmap` patching for embedded TrueType (`.ttf`) fonts
//! stored inside source PDFs (`/FontDescriptor` -> `/FontFile2`).
//!
//! Many macOS-authored Nepali Preeti PDFs embed `Preeti.ttf` subsets containing ONLY a
//! Macintosh Roman (`platformID=1, encodingID=0`) `cmap` subtable. `patch_ttf_with_unicode_cmap`
//! appends a spec-compliant Windows Unicode BMP (`platformID=3, encodingID=1`, format 4) `cmap`
//! subtable in pure Rust so `krilla` and `rustybuzz` can embed and shape the **exact original
//! TrueType glyph outlines** when exporting rewritten PDFs!

use akshar_transcode::strip_subset_prefix;
use akshar_types::LegacyFont;
use lopdf::{Document, Object};
use std::collections::BTreeMap;
use std::sync::Arc;

/// MacRoman high bytes (`0x80..=0xFF`) mapped to Unicode scalars (identical to PDF MacRomanEncoding).
const MAC_ROMAN_HIGH: [u16; 128] = [
    0x00C4, 0x00C5, 0x00C7, 0x00C9, 0x00D1, 0x00D6, 0x00DC, 0x00E1,
    0x00E0, 0x00E2, 0x00E4, 0x00E3, 0x00E5, 0x00E7, 0x00E9, 0x00E8,
    0x00EA, 0x00EB, 0x00ED, 0x00EC, 0x00EE, 0x00EF, 0x00F1, 0x00F3,
    0x00F2, 0x00F4, 0x00F6, 0x00F5, 0x00FA, 0x00F9, 0x00FB, 0x00FC,
    0x2020, 0x00B0, 0x00A2, 0x00A3, 0x00A7, 0x2022, 0x00B6, 0x00DF,
    0x00AE, 0x00A9, 0x2122, 0x00B4, 0x00A8, 0x2260, 0x00C6, 0x00D8,
    0x221E, 0x00B1, 0x2264, 0x2265, 0x00A5, 0x00B5, 0x2202, 0x2211,
    0x220F, 0x03C0, 0x222B, 0x00AA, 0x00BA, 0x03A9, 0x00E6, 0x00F8,
    0x00BF, 0x00A1, 0x00AC, 0x221A, 0x0192, 0x2248, 0x2206, 0x00AB,
    0x00BB, 0x2026, 0x00A0, 0x00C0, 0x00C3, 0x00D5, 0x0152, 0x0153,
    0x2013, 0x2014, 0x201C, 0x201D, 0x2018, 0x2019, 0x00F7, 0x25CA,
    0x00FF, 0x0178, 0x2044, 0x20AC, 0x2039, 0x203A, 0xFB01, 0xFB02,
    0x2021, 0x00B7, 0x201A, 0x201E, 0x2030, 0x00C2, 0x00CA, 0x00C1,
    0x00CB, 0x00C8, 0x00CD, 0x00CE, 0x00CF, 0x00CC, 0x00D3, 0x00D4,
    0xF8FF, 0x00D2, 0x00DA, 0x00DB, 0x00D9, 0x0131, 0x02C6, 0x02DC,
    0x00AF, 0x02D8, 0x02D9, 0x02DA, 0x00B8, 0x02DD, 0x02DB, 0x02C7,
];

/// Embedded TrueType fonts recovered directly from the source PDF.
#[derive(Debug, Default, Clone)]
pub struct OriginalTtfBundle {
    pub legacy_preeti_regular: Option<Arc<Vec<u8>>>,
    pub legacy_preeti_bold: Option<Arc<Vec<u8>>>,
    pub unicode_dev_regular: Option<Arc<Vec<u8>>>,
    pub latin_regular: Option<Arc<Vec<u8>>>,
}

/// Extract and Unicode-cmap-patch embedded TrueType (`/FontFile2`) fonts from a source PDF.
pub fn extract_original_ttf_fonts(pdf_bytes: &[u8]) -> OriginalTtfBundle {
    let Ok(doc) = Document::load_mem(pdf_bytes) else {
        return OriginalTtfBundle::default();
    };

    let mut preeti_candidates: Vec<(bool, usize, Arc<Vec<u8>>)> = Vec::new();
    let mut unicode_dev_candidates: Vec<(usize, Arc<Vec<u8>>)> = Vec::new();
    let mut latin_candidates: Vec<(usize, Arc<Vec<u8>>)> = Vec::new();

    for obj in doc.objects.values() {
        let Ok(dict) = obj.as_dict() else {
            continue;
        };
        let is_font = dict
            .get(b"Type")
            .ok()
            .and_then(|o| o.as_name().ok())
            .is_some_and(|n| n == b"Font");
        if !is_font {
            continue;
        }
        let base_font = dict
            .get(b"BaseFont")
            .ok()
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).to_string())
            .unwrap_or_default();
        if base_font.is_empty() {
            continue;
        }
        let Some(fd_dict) = resolve_font_descriptor(&doc, dict) else {
            continue;
        };
        let Some(ttf_raw) = fd_dict
            .get(b"FontFile2")
            .ok()
            .and_then(|o| deref(&doc, o))
            .and_then(|o| o.as_stream().ok())
            .map(|s| s.decompressed_content().unwrap_or_else(|_| s.content.clone()))
        else {
            continue;
        };
        if ttf_raw.len() < 64 {
            continue;
        }

        let patched = ensure_unicode_cmap(&ttf_raw).unwrap_or(ttf_raw);
        let Some(face) = rustybuzz::Face::from_slice(&patched, 0) else {
            continue;
        };
        // Verify krilla can also parse this font cleanly
        if krilla::text::Font::new(Arc::new(patched.clone()).into(), 0).is_none() {
            continue;
        }

        let clean = strip_subset_prefix(&base_font);
        let lower = clean.to_ascii_lowercase();
        let is_bold = lower.contains("bold") || lower.contains("heavy") || lower.contains("black");

        if matches!(
            LegacyFont::from_label(clean),
            Some(LegacyFont::Preeti | LegacyFont::Kanchan)
        ) || lower.contains("preeti")
        {
            let glyph_cov = ('!'..='~')
                .filter(|&c| face.glyph_index(c).is_some())
                .count();
            if glyph_cov >= 25 {
                preeti_candidates.push((is_bold, glyph_cov, Arc::new(patched)));
            }
        } else {
            // Check if this embedded TTF has substantial Unicode Devanagari coverage
            let dev_cov = ('क'..='ह')
                .filter(|&c| face.glyph_index(c).is_some())
                .count();
            if dev_cov >= 20 {
                unicode_dev_candidates.push((dev_cov, Arc::new(patched)));
            } else {
                let lat_cov = ('a'..='z')
                    .chain('A'..='Z')
                    .filter(|&c| face.glyph_index(c).is_some())
                    .count();
                if lat_cov >= 44 {
                    latin_candidates.push((lat_cov, Arc::new(patched)));
                }
            }
        }
    }

    // Pick richest coverage for each slot
    preeti_candidates.sort_by_key(|a| std::cmp::Reverse(a.1));
    unicode_dev_candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    latin_candidates.sort_by_key(|a| std::cmp::Reverse(a.0));

    let legacy_preeti_regular = preeti_candidates
        .iter()
        .find(|(b, _, _)| !b)
        .or_else(|| preeti_candidates.first())
        .map(|(_, _, data)| data.clone());
    let legacy_preeti_bold = preeti_candidates
        .iter()
        .find(|(b, _, _)| *b)
        .map(|(_, _, data)| data.clone());

    OriginalTtfBundle {
        legacy_preeti_regular,
        legacy_preeti_bold,
        unicode_dev_regular: unicode_dev_candidates.first().map(|(_, d)| d.clone()),
        latin_regular: latin_candidates.first().map(|(_, d)| d.clone()),
    }
}

fn deref<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Object> {
    match obj {
        Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

fn resolve_font_descriptor<'a>(
    doc: &'a Document,
    font_dict: &'a lopdf::Dictionary,
) -> Option<&'a lopdf::Dictionary> {
    if let Some(fd) = font_dict
        .get(b"FontDescriptor")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_dict().ok())
    {
        return Some(fd);
    }
    // Type0 fonts store FontDescriptor inside DescendantFonts[0]
    let desc = font_dict
        .get(b"DescendantFonts")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_array().ok())?
        .first()?;
    let cid_dict = deref(doc, desc)?.as_dict().ok()?;
    cid_dict
        .get(b"FontDescriptor")
        .ok()
        .and_then(|o| deref(doc, o))
        .and_then(|o| o.as_dict().ok())
}

/// If a TrueType binary lacks a Windows Unicode BMP (`pid=3, eid=1`) / Unicode (`pid=0`) cmap
/// subtable, extract mappings from its MacRoman (`pid=1, eid=0`, format 0 or 6) subtable and
/// rebuild the TTF with a valid Windows Unicode BMP format-4 `cmap` table.
pub fn ensure_unicode_cmap(ttf: &[u8]) -> Option<Vec<u8>> {
    if ttf.len() < 12 {
        return None;
    }
    let sfnt_ver = u32::from_be_bytes([ttf[0], ttf[1], ttf[2], ttf[3]]);
    // Only patch TrueType sfnt (0x00010000 or 'true')
    if sfnt_ver != 0x0001_0000 && sfnt_ver != 0x7472_7565 {
        return None;
    }
    let num_tables = u16::from_be_bytes([ttf[4], ttf[5]]) as usize;
    if ttf.len() < 12 + num_tables * 16 {
        return None;
    }

    let mut tables: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
    for i in 0..num_tables {
        let base = 12 + i * 16;
        let tag = [ttf[base], ttf[base + 1], ttf[base + 2], ttf[base + 3]];
        let offset = u32::from_be_bytes([
            ttf[base + 8],
            ttf[base + 9],
            ttf[base + 10],
            ttf[base + 11],
        ]) as usize;
        let length = u32::from_be_bytes([
            ttf[base + 12],
            ttf[base + 13],
            ttf[base + 14],
            ttf[base + 15],
        ]) as usize;
        if offset + length > ttf.len() {
            return None;
        }
        tables.insert(tag, ttf[offset..offset + length].to_vec());
    }

    let cmap = tables.get(b"cmap")?;
    if cmap.len() < 4 {
        return None;
    }
    let nsub = u16::from_be_bytes([cmap[2], cmap[3]]) as usize;
    if cmap.len() < 4 + nsub * 8 {
        return None;
    }

    let mut has_unicode = false;
    let mut mac_sub_offset: Option<usize> = None;
    for i in 0..nsub {
        let rec = 4 + i * 8;
        let pid = u16::from_be_bytes([cmap[rec], cmap[rec + 1]]);
        let eid = u16::from_be_bytes([cmap[rec + 2], cmap[rec + 3]]);
        let sub_off = u32::from_be_bytes([
            cmap[rec + 4],
            cmap[rec + 5],
            cmap[rec + 6],
            cmap[rec + 7],
        ]) as usize;
        if pid == 0 || (pid == 3 && (eid == 1 || eid == 10)) {
            has_unicode = true;
        }
        if pid == 1 && eid == 0 && sub_off + 6 <= cmap.len() {
            mac_sub_offset = Some(sub_off);
        }
    }

    if has_unicode {
        return None; // Already has Unicode cmap
    }

    let sub_off = mac_sub_offset?;
    let fmt = u16::from_be_bytes([cmap[sub_off], cmap[sub_off + 1]]);
    let mut unicode_to_gid: BTreeMap<u16, u16> = BTreeMap::new();

    match fmt {
        6 => {
            if sub_off + 10 > cmap.len() {
                return None;
            }
            let first_code = u16::from_be_bytes([cmap[sub_off + 6], cmap[sub_off + 7]]) as usize;
            let entry_count = u16::from_be_bytes([cmap[sub_off + 8], cmap[sub_off + 9]]) as usize;
            if sub_off + 10 + entry_count * 2 > cmap.len() {
                return None;
            }
            for i in 0..entry_count {
                let gid = u16::from_be_bytes([
                    cmap[sub_off + 10 + i * 2],
                    cmap[sub_off + 10 + i * 2 + 1],
                ]);
                if gid == 0 {
                    continue;
                }
                let code = first_code + i;
                if code < 128 {
                    unicode_to_gid.insert(code as u16, gid);
                } else if code < 256 {
                    let uni = MAC_ROMAN_HIGH[code - 128];
                    unicode_to_gid.insert(uni, gid);
                }
            }
        }
        0 => {
            if sub_off + 6 + 256 > cmap.len() {
                return None;
            }
            for code in 0..256usize {
                let gid = cmap[sub_off + 6 + code] as u16;
                if gid == 0 {
                    continue;
                }
                if code < 128 {
                    unicode_to_gid.insert(code as u16, gid);
                } else {
                    unicode_to_gid.insert(MAC_ROMAN_HIGH[code - 128], gid);
                }
            }
        }
        _ => return None,
    }

    if unicode_to_gid.is_empty() {
        return None;
    }

    // Build Windows Unicode BMP Format-4 cmap subtable
    let fmt4 = build_cmap_format4(&unicode_to_gid);
    let mut new_cmap = Vec::with_capacity(12 + fmt4.len());
    // version = 0, numTables = 1 (pid=3, eid=1)
    new_cmap.extend_from_slice(&0u16.to_be_bytes());
    new_cmap.extend_from_slice(&1u16.to_be_bytes());
    new_cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
    new_cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
    new_cmap.extend_from_slice(&12u32.to_be_bytes()); // offset to subtable
    new_cmap.extend_from_slice(&fmt4);

    tables.insert(*b"cmap", new_cmap);

    // Zero head.checkSumAdjustment before rebuilding
    if let Some(head) = tables.get_mut(b"head")
        && head.len() >= 12
    {
        head[8..12].copy_from_slice(&[0, 0, 0, 0]);
    }

    Some(rebuild_sfnt(sfnt_ver, &tables))
}

fn build_cmap_format4(map: &BTreeMap<u16, u16>) -> Vec<u8> {
    // Group contiguous codepoints with simple single-code segments or contiguous ranges
    // (using 1-char segments with idDelta is compact, simple, and 100% OpenType spec-compliant)
    let mut end_codes: Vec<u16> = Vec::with_capacity(map.len() + 1);
    let mut start_codes: Vec<u16> = Vec::with_capacity(map.len() + 1);
    let mut id_deltas: Vec<i16> = Vec::with_capacity(map.len() + 1);
    let mut id_range_offsets: Vec<u16> = Vec::with_capacity(map.len() + 1);

    for (&ch, &gid) in map {
        if ch == 0xFFFF {
            continue;
        }
        start_codes.push(ch);
        end_codes.push(ch);
        let delta = (gid as i32 - ch as i32) as i16;
        id_deltas.push(delta);
        id_range_offsets.push(0);
    }
    // Mandatory 0xFFFF sentinel segment
    start_codes.push(0xFFFF);
    end_codes.push(0xFFFF);
    id_deltas.push(1);
    id_range_offsets.push(0);

    let seg_count = start_codes.len() as u16;
    let seg_count_x2 = seg_count * 2;
    let mut pow2 = 1u16;
    let mut entry_selector = 0u16;
    while pow2 * 2 <= seg_count {
        pow2 *= 2;
        entry_selector += 1;
    }
    let search_range = pow2 * 2;
    let range_shift = seg_count_x2 - search_range;
    let length = 16 + (seg_count as usize) * 8;

    let mut out = Vec::with_capacity(length);
    out.extend_from_slice(&4u16.to_be_bytes()); // format = 4
    out.extend_from_slice(&(length as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // language
    out.extend_from_slice(&seg_count_x2.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    for v in &end_codes {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for v in &start_codes {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for v in &id_deltas {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for v in &id_range_offsets {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out
}

fn calc_ttf_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut i = 0;
    while i < data.len() {
        let b0 = *data.get(i).unwrap_or(&0);
        let b1 = *data.get(i + 1).unwrap_or(&0);
        let b2 = *data.get(i + 2).unwrap_or(&0);
        let b3 = *data.get(i + 3).unwrap_or(&0);
        sum = sum.wrapping_add(u32::from_be_bytes([b0, b1, b2, b3]));
        i += 4;
    }
    sum
}

fn rebuild_sfnt(sfnt_ver: u32, tables: &BTreeMap<[u8; 4], Vec<u8>>) -> Vec<u8> {
    let num_tables = tables.len() as u16;
    let mut pow2 = 1u16;
    let mut entry_selector = 0u16;
    while pow2 * 2 <= num_tables {
        pow2 *= 2;
        entry_selector += 1;
    }
    let search_range = pow2 * 16;
    let range_shift = num_tables * 16 - search_range;

    let header_len = 12 + (num_tables as usize) * 16;
    let mut out = Vec::with_capacity(header_len + 32768);
    out.extend_from_slice(&sfnt_ver.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut cur_offset = header_len;
    let mut head_offset = None;
    for (tag, data) in tables {
        if tag == b"head" {
            head_offset = Some(cur_offset);
        }
        let checksum = calc_ttf_checksum(data);
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&(cur_offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let padded_len = (data.len() + 3) & !3;
        cur_offset += padded_len;
    }

    for data in tables.values() {
        out.extend_from_slice(data);
        let pad = (4 - (data.len() % 4)) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }

    if let Some(hoff) = head_offset
        && hoff + 12 <= out.len()
    {
        let whole_sum = calc_ttf_checksum(&out);
        let adj = 0xB1B0_AFBAu32.wrapping_sub(whole_sum);
        out[hoff + 8..hoff + 12].copy_from_slice(&adj.to_be_bytes());
    }

    out
}
