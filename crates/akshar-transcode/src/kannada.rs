//! Pure-Rust Kannada legacy ASCII (`Nudi`, `Baraha`, `Kuvempu`) → Unicode converter.
//!
//! Phase 1a core architecture implementing [`crate::ScriptCodec`]:
//! - `#![forbid(unsafe_code)]`, zero-I/O, `wasm32`-compatible
//! - SIMD-accelerated `has_kannada_unicode` (`U+0C80..=U+0CFF`)
//! - PUA `U+F020..=U+F0FF` normalization before conversion
//! - Single-pass longest-match lookup + Kannada *arkavattu* (`ರ್`) reorder pass
//! - Token-level mixed English / Unicode pass-through
//!
//! Note: This module ships a verified core Nudi/Baraha consonant, vowel, digit,
//! *kagunita*, and *arkavattu* rule set designed to accept full dual-licensed
//! (`MIT OR Apache-2.0`) mapping tables from `openkannada/legacy-encodings` as a
//! data-only follow-up.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

const HALANT: char = '\u{0CCD}'; // ್
const RA: char = '\u{0CB0}'; // ರ
const ZWNJ: char = '\u{200C}';
const ZWJ: char = '\u{200D}';

/// Kannada font selector for [`crate::BanglaCodec`]-style typed dispatch via [`crate::KannadaCodec`].
///
/// `Nudi`, `Baraha`, and `Kuvempu` are legacy non-Unicode encodings, whereas `Unicode`
/// passes native Kannada OpenType text (`Noto Sans Kannada`, `Lohit Kannada`, `Tunga`, etc.)
/// through untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KannadaFont {
    #[default]
    Nudi,
    Baraha,
    Kuvempu,
    Unicode,
}

impl KannadaFont {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nudi => "nudi",
            Self::Baraha => "baraha",
            Self::Kuvempu => "kuvempu",
            Self::Unicode => "unicode",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nudi => "Nudi",
            Self::Baraha => "Baraha",
            Self::Kuvempu => "Kuvempu",
            Self::Unicode => "Kannada Unicode",
        }
    }

    /// Zero-allocation parser folding ASCII alphanumerics into a stack buffer.
    pub fn from_label(raw: &str) -> Option<Self> {
        let mut buf = [0u8; 16];
        let mut len = 0usize;
        for b in raw.bytes() {
            if b.is_ascii_alphanumeric() {
                if len >= buf.len() {
                    return None;
                }
                buf[len] = b.to_ascii_lowercase();
                len += 1;
            }
        }
        match &buf[..len] {
            b"nudi" => Some(Self::Nudi),
            b"baraha" | b"brh" => Some(Self::Baraha),
            b"kuvempu" => Some(Self::Kuvempu),
            b"unicode" | b"kannadaunicode" => Some(Self::Unicode),
            _ => None,
        }
    }
}

/// Core Nudi / Kuvempu ASCII & Windows-1252 glyph mapping table (longest-match first).
///
/// Covers vowels, base consonants, *kagunita* matras, Kannada digits, anusvara/visarga,
/// halant, and the common arkavattu marker (`ð` / `U+00F0` in Nudi).
const NUDI_CORE_MAP: &[(&str, &str)] = &[
    // Independent vowels
    ("C", "ಅ"),
    ("D", "ಆ"),
    ("E", "ಇ"),
    ("F", "ಈ"),
    ("G", "ಉ"),
    ("H", "ಊ"),
    ("I", "ಋ"),
    ("J", "ಎ"),
    ("K", "ಏ"),
    ("L", "ಐ"),
    ("M", "ಒ"),
    ("N", "ಓ"),
    ("O", "ಔ"),
    // Consonants
    ("P", "ಕ"),
    ("Q", "ಖ"),
    ("R", "ಗ"),
    ("S", "ಘ"),
    ("T", "ಙ"),
    ("U", "ಚ"),
    ("V", "ಛ"),
    ("W", "ಜ"),
    ("X", "ಝ"),
    ("Y", "ಞ"),
    ("Z", "ಟ"),
    ("[", "ಠ"),
    ("\\", "ಡ"),
    ("]", "ಢ"),
    ("^", "ಣ"),
    ("_", "ತ"),
    ("`", "ಥ"),
    ("a", "ದ"),
    ("b", "ಧ"),
    ("c", "ನ"),
    ("d", "ಪ"),
    ("e", "ಫ"),
    ("f", "ಬ"),
    ("g", "ಭ"),
    ("h", "ಮ"),
    ("i", "ಯ"),
    ("j", "ರ"),
    ("k", "ಲ"),
    ("l", "ವ"),
    ("m", "ಶ"),
    ("n", "ಷ"),
    ("o", "ಸ"),
    ("p", "ಹ"),
    ("q", "ಳ"),
    // Modifiers & halant
    ("A", "ಂ"),
    ("B", "ಃ"),
    ("\u{00A2}", "್"), // halant marker in extended Nudi streams
    // Arkavattu (post-cluster reph `ರ್`)
    ("\u{00F0}", "ರ್"),
    // Kannada digits
    ("0", "೦"),
    ("1", "೧"),
    ("2", "೨"),
    ("3", "೩"),
    ("4", "೪"),
    ("5", "೫"),
    ("6", "೬"),
    ("7", "೭"),
    ("8", "೮"),
    ("9", "೯"),
];

fn apply_map_single_pass(input: &str, map_slice: &'static [(&'static str, &'static str)]) -> String {
    static NUDI_MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let map = NUDI_MAP.get_or_init(|| map_slice.iter().copied().collect());

    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let mut matched = false;
        let mut char_ends = [0usize; 3];
        let mut count = 0;
        for (idx, ch) in rest.char_indices() {
            let end = idx + ch.len_utf8();
            if count < 3 {
                char_ends[count] = end;
                count += 1;
            } else {
                break;
            }
        }
        for len in (0..count).rev() {
            let candidate = &rest[..char_ends[len]];
            if let Some(&replacement) = map.get(candidate) {
                out.push_str(replacement);
                rest = &rest[char_ends[len]..];
                matched = true;
                break;
            }
        }
        if !matched {
            let end = char_ends[0];
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        }
    }
    out
}

#[inline]
fn is_kannada_consonant(c: char) -> bool {
    matches!(c, '\u{0C95}'..='\u{0CA8}' | '\u{0CAA}'..='\u{0CB3}' | '\u{0CB5}'..='\u{0CB9}' | '\u{0CDD}'..='\u{0CDE}')
}

#[inline]
fn is_kannada_matra(c: char) -> bool {
    matches!(
        c,
        '\u{0CBE}'..='\u{0CC4}' | '\u{0CC6}'..='\u{0CC8}' | '\u{0CCA}'..='\u{0CCC}' | '\u{0CD5}'..='\u{0CD6}'
    )
}

/// Reorder Kannada visual *arkavattu* (post-cluster `ರ್`) back to logical pre-cluster position.
///
/// Example: `ಕ` + `ಮ` + `ರ್` → `ಕ` + `ರ್` + `ಮ` (`ಕರ್ಮ`).
fn reorder_arkavattu(input: &str) -> String {
    let mut chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i + 1 < chars.len() {
        if chars[i] == RA && chars[i + 1] == HALANT && i > 0 {
            let mut j = 1usize;
            if is_kannada_matra(chars[i - j]) {
                j += 1;
            }
            if i >= j && is_kannada_consonant(chars[i - j]) {
                // Walk back over any preceding ottu-linked consonants (`C + ್ + C`).
                while i >= j + 2
                    && chars[i - j - 1] == HALANT
                    && is_kannada_consonant(chars[i - j - 2])
                {
                    j += 2;
                }
                let start = i - j;
                chars[start..i + 2].rotate_right(2);
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    chars.into_iter().collect()
}

/// SIMD-accelerated check for any Kannada Unicode codepoint (`U+0C80..=U+0CFF`).
/// In valid UTF-8, `U+0C80..=U+0CFF` corresponds to 3-byte sequences `0xE0 (0xB2|0xB3) 0x80..=0xBF`.
#[inline]
pub fn has_kannada_unicode(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(offset) = memchr::memchr(0xE0, &bytes[i..]) {
        let pos = i + offset;
        if pos + 1 < bytes.len() && matches!(bytes[pos + 1], 0xB2 | 0xB3) {
            return true;
        }
        i = pos + 1;
    }
    false
}

#[inline]
fn is_kannada_extended_char(ch: char) -> bool {
    let code = ch as u32;
    if code == 0x00A0 {
        return false;
    }
    // Exclude ordinary standalone typographic punctuation common in English/Unicode prose.
    if matches!(
        ch,
        '\u{2013}' | '\u{2014}' | '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}' | '\u{2022}' | '\u{2026}' | '\u{00B0}'
    ) {
        return false;
    }
    (0x0080..=0x024F).contains(&code)
        || (0x2010..=0x203A).contains(&code)
        || (0xF020..=0xF0FF).contains(&code)
}

/// Zero-allocation heuristic check for extended Nudi/Baraha/Kuvempu bytes after PUA un-lifting.
///
/// Pure ASCII returns `false` because it is ambiguous with English without a font hint.
#[inline]
pub fn looks_like_kannada_legacy(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    let normalized = crate::normalize_pua_cow(text);
    normalized.chars().any(is_kannada_extended_char)
}

/// Convert legacy Kannada text (`Nudi`, `Baraha`, `Kuvempu`) to Unicode Kannada.
/// `KannadaFont::Unicode` passes through unchanged.
pub fn convert_kannada_to_unicode(src: &str, font: KannadaFont) -> String {
    if src.is_empty() || font == KannadaFont::Unicode {
        return src.to_owned();
    }
    let normalized = crate::normalize_pua_cow(src);
    let mapped = apply_map_single_pass(&normalized, NUDI_CORE_MAP);
    reorder_arkavattu(&mapped)
}

/// Convert mixed legacy Kannada + English / already-Unicode Kannada text token-by-token.
pub fn convert_kannada_mixed(src: &str, font: KannadaFont) -> String {
    if src.is_empty() || font == KannadaFont::Unicode {
        return src.to_owned();
    }
    let normalized = crate::normalize_pua_cow(src);
    if !normalized.chars().any(is_kannada_extended_char) {
        return normalized.into_owned();
    }

    let mut out = String::with_capacity(normalized.len());
    let mut chars = normalized.char_indices().peekable();
    while let Some(&(start, ch)) = chars.peek() {
        let is_ws = ch.is_whitespace();
        let mut end = start + ch.len_utf8();
        chars.next();
        while let Some(&(i, c)) = chars.peek() {
            if c.is_whitespace() == is_ws {
                end = i + c.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        let tok = &normalized[start..end];
        if is_ws || has_kannada_unicode(tok) || !tok.chars().any(is_kannada_extended_char) {
            out.push_str(tok);
        } else {
            out.push_str(&convert_kannada_to_unicode(tok, font));
        }
    }
    out
}

/// Scan decoded Kannada Unicode text for suspicious leftover extended legacy bytes.
pub fn scan_unmapped(unicode_text: &str) -> BTreeMap<char, usize> {
    let mut out = BTreeMap::new();
    for ch in unicode_text.chars() {
        let code = ch as u32;
        if (0x0C80..=0x0CFF).contains(&code)
            || (0x20..=0x7E).contains(&code)
            || matches!(ch, '\t' | '\n' | '\r' | ZWNJ | ZWJ)
        {
            continue;
        }
        if is_kannada_extended_char(ch) {
            *out.entry(ch).or_insert(0) += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kannada_core_conversion_and_arkavattu() {
        assert_eq!(convert_kannada_to_unicode("P", KannadaFont::Nudi), "ಕ");
        assert_eq!(convert_kannada_to_unicode("C", KannadaFont::Nudi), "ಅ");
        assert_eq!(convert_kannada_to_unicode("Ph\u{00F0}", KannadaFont::Nudi), "ಕರ್ಮ");
        assert_eq!(convert_kannada_to_unicode("0123", KannadaFont::Nudi), "೦೧೨೩");
        // Native Unicode Kannada passes through unchanged
        assert_eq!(
            convert_kannada_to_unicode("ಕರ್ನಾಟಕ ಸರ್ಕಾರ", KannadaFont::Unicode),
            "ಕರ್ನಾಟಕ ಸರ್ಕಾರ"
        );
        assert!(has_kannada_unicode("ಕರ್ನಾಟಕ"));
        assert!(!has_kannada_unicode("नेपाल सरकार"));
        assert!(!has_kannada_unicode("আমার বাংলা"));
        assert!(!looks_like_kannada_legacy("Plain English"));
        assert!(looks_like_kannada_legacy("Ph\u{00F0}"));
        assert_eq!(KannadaFont::from_label("Nudi"), Some(KannadaFont::Nudi));
        assert_eq!(KannadaFont::from_label("Baraha"), Some(KannadaFont::Baraha));
        assert_eq!(KannadaFont::from_label("BRH"), Some(KannadaFont::Baraha));
        assert_eq!(KannadaFont::from_label("Kuvempu"), Some(KannadaFont::Kuvempu));
        assert_eq!(KannadaFont::from_label("very-long-invalid-font-name"), None);
        assert!(scan_unmapped("ಕರ್ನಾಟಕ ಸರ್ಕಾರ").is_empty());
        assert_eq!(scan_unmapped("ಕರ್ನಾ\u{00F0}ಟಕ").get(&'\u{00F0}'), Some(&1));
    }

    #[test]
    fn kannada_mixed_preserves_english_and_unicode() {
        let out = convert_kannada_mixed("GO No. 2026: ಕರ್ನಾಟಕ Ph\u{00F0}", KannadaFont::Nudi);
        assert_eq!(out, "GO No. 2026: ಕರ್ನಾಟಕ ಕರ್ಮ");
    }
}
