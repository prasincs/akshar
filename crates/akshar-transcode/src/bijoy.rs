//! `bijoy-rs` — Pure-Rust Bijoy / SutonnyMJ ASCII → Bengali Unicode converter.
//!
//! Ported with permission under the MIT License from `JehadurRE/Bijoy2Unicode`
//! (`Copyright (c) 2026 Md. Jehadur Rahman Emran`), with dual `MIT OR Apache-2.0`
//! licensing matching the `akshar` ecosystem. See `THIRD_PARTY_NOTICES.md`.
//!
//! Intentionally preserves precomposed nukta letters (`ড়` U+09DC, `ঢ়` U+09DD,
//! `য়` U+09DF) — Unicode NFC would decompose them because they are in the
//! Composition Exclusions list.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

const HALANT: char = '\u{09CD}';
const ZWNJ: char = '\u{200C}';
const ZWJ: char = '\u{200D}';
const RA: char = '\u{09B0}'; // র

const PRE_CONVERSION_MAP: &[(&str, &str)] = &[
    ("  ", " "),
    ("yy", "y"),
    ("vv", "v"),
    ("\u{00AD}\u{00AD}", "\u{00AD}"),
    ("y&", "y"),
    ("\u{201E}&", "\u{201E}"),
    ("\\\\", "॥"),
    (" ,", ","),
    (" |", "|"),
    ("\\ ", ""),
    (" \\", ""),
    ("\\", ""),
    ("\n ", "\n"),
    (" \n", "\n"),
    ("\n\n\n\n\n", "\n\n"),
    ("\n\n\n\n", "\n\n"),
    ("\n\n\n", "\n\n"),
];

/// Order matters: multi-char sequences MUST appear before single-char entries
/// (e.g. `iæ` -> `রু` before `æ` -> `ু`, `¯Í¡` -> `স্ত্ব` before `¯Í` -> `স্ত`).
const CONVERSION_MAP: &[(&str, &str)] = &[
    // Multi-character sequences first
    ("i\u{00E6}", "রু"),
    ("i\u{201C}", "রু"),
    ("i\u{0192}", "রূ"),
    ("M\u{00F8}", "গ্ল"),
    ("\u{201D}Q\u{00A6}", "চ্ছ্ব"),
    ("c\u{00F8}", "প্ল"),
    ("e\u{00F8}", "ব্ল"),
    ("k\u{00F8}", "শ্ল"),
    ("\u{00A4}\u{00F8}", "ম্ল"),
    ("\u{00AF}\u{00F8}", "স্ল"),
    ("\u{00E5}\u{201C}", "ভ্রু"),
    // 'Í' (U+00CD) Sutonny MJ alternate prefix-pairs (note: 3-char entries before 2-char!)
    ("\u{00AF}\u{00CD}\u{00A1}", "স্ত্ব"),
    ("\u{0161}\u{00CD}\u{00A1}", "ন্ত্ব"),
    ("\u{00AF}\u{00CD}", "স্ত"),
    ("\u{0161}\u{00CD}", "ন্ত"),
    ("\u{00CB}\u{00A1}", "ত্ত্ব"),
    ("\\\\", "॥"),
    // Vowels (Av before A)
    ("Av", "আ"),
    ("A", "অ"),
    ("B", "ই"),
    ("C", "ঈ"),
    ("D", "উ"),
    ("E", "ঊ"),
    ("F", "ঋ"),
    ("G", "এ"),
    ("H", "ঐ"),
    ("I", "ও"),
    ("J", "ঔ"),
    // Consonants
    ("K", "ক"),
    ("L", "খ"),
    ("M", "গ"),
    ("N", "ঘ"),
    ("O", "ঙ"),
    ("P", "চ"),
    ("Q", "ছ"),
    ("R", "জ"),
    ("S", "ঝ"),
    ("T", "ঞ"),
    ("U", "ট"),
    ("V", "ঠ"),
    ("W", "ড"),
    ("X", "ঢ"),
    ("Y", "ণ"),
    ("Z", "ত"),
    ("_", "থ"),
    ("`", "দ"),
    ("a", "ধ"),
    ("b", "ন"),
    ("c", "প"),
    ("d", "ফ"),
    ("e", "ব"),
    ("f", "ভ"),
    ("g", "ম"),
    ("h", "য"),
    ("i", "র"),
    ("j", "ল"),
    ("k", "শ"),
    ("l", "ষ"),
    ("m", "স"),
    ("n", "হ"),
    ("o", "\u{09DC}"), // ড় (precomposed)
    ("p", "\u{09DD}"), // ঢ় (precomposed)
    ("q", "\u{09DF}"), // য় (precomposed)
    ("r", "ৎ"),
    ("s", "ং"),
    ("t", "ঃ"),
    ("u", "ঁ"),
    // Numbers
    ("0", "০"),
    ("1", "১"),
    ("2", "২"),
    ("3", "৩"),
    ("4", "৪"),
    ("5", "৫"),
    ("6", "৬"),
    ("7", "৭"),
    ("8", "৮"),
    ("9", "৯"),
    // Kars
    ("\u{2022}", "ঙ্"),
    ("v", "া"),
    ("w", "ি"),
    ("x", "ী"),
    ("y", "ু"),
    ("z", "ু"),
    ("\u{201C}", "ু"),
    ("\u{2013}", "ু"),
    ("~", "ূ"),
    ("\u{0192}", "ূ"),
    ("\u{201A}", "ূ"),
    ("\u{201E}\u{201E}", "ৃ"),
    ("\u{201E}", "ৃ"),
    ("\u{2026}", "ৃ"),
    ("\u{2020}", "ে"),
    ("\u{2021}", "ে"),
    ("\u{02C6}", "ৈ"),
    ("\u{2030}", "ৈ"),
    ("\u{0160}", "ৗ"),
    ("|", "।"),
    ("&", "্\u{200C}"),
    // Conjuncts & alternates
    ("^", "্ব"),
    ("\u{2018}", "্তু"),
    ("\u{2019}", "্থ"),
    ("\u{2039}", "্ক"),
    ("\u{0152}", "্ক্র"),
    ("\u{201D}", "চ্"),
    ("\u{2014}", "্ত"),
    ("\u{02DC}", "দ্"),
    ("\u{2122}", "দ্"),
    ("\u{0161}", "ন্"),
    ("\u{203A}", "ন্"),
    ("\u{0153}", "্ন"),
    ("\u{0178}", "্ব"),
    ("\u{00A1}", "্ব"),
    ("\u{00A2}", "্ভ"),
    ("\u{00A3}", "্ভ্র"),
    ("\u{00A4}", "ম্"),
    ("\u{00A5}", "্ম"),
    ("\u{00A6}", "্ব"),
    ("\u{00A7}", "্ম"),
    ("\u{00A8}", "্য"),
    ("\u{00A9}", "র্"),
    ("\u{00AA}", "্র"),
    ("\u{00AB}", "্র"),
    ("\u{00AC}", "্ল"),
    ("\u{00AD}", "্ল"),
    ("\u{00AE}", "ষ্"),
    ("\u{00AF}", "স্"),
    ("\u{00B0}", "ক্ক"),
    ("\u{00B1}", "ক্ট"),
    ("\u{00B2}", "ক্ষ্ণ"),
    ("\u{00B3}", "ক্ত"),
    ("\u{00B4}", "ক্ম"),
    ("\u{00B5}", "ক্র"),
    ("\u{00B6}", "ক্ষ"),
    ("\u{00B7}", "ক্স"),
    ("\u{00B8}", "গু"),
    ("\u{00B9}", "জ্ঞ"),
    ("\u{00BA}", "গ্দ"),
    ("\u{00BB}", "গ্ধ"),
    ("\u{00BC}", "ঙ্ক"),
    ("\u{00BD}", "ঙ্গ"),
    ("\u{00BE}", "জ্জ"),
    ("\u{00BF}", "্ত্র"),
    ("\u{00C0}", "জ্ঝ"),
    ("\u{00C1}", "জ্ঞ"),
    ("\u{00C2}", "ঞ্চ"),
    ("\u{00C3}", "ঞ্ছ"),
    ("\u{00C4}", "ঞ্জ"),
    ("\u{00C5}", "ঞ্ঝ"),
    ("\u{00C6}", "ট্ট"),
    ("\u{00C7}", "ড্ড"),
    ("\u{00C8}", "ণ্ট"),
    ("\u{00C9}", "ণ্ঠ"),
    ("\u{00CA}", "ণ্ড"),
    ("\u{00CB}", "ত্ত"),
    ("\u{00CC}", "ত্থ"),
    ("\u{00CD}", "ত্ম"),
    ("\u{00CE}", "ত্র"),
    ("\u{00CF}", "দ্দ"),
    ("\u{00D0}", "-"),
    ("\u{00D1}", "-"),
    ("\u{00D2}", "\""),
    ("\u{00D3}", "\""),
    ("\u{00D4}", "'"),
    ("\u{00D5}", "'"),
    ("\u{00D6}", "্র"),
    ("\u{00D7}", "দ্ধ"),
    ("\u{00D8}", "দ্ব"),
    ("\u{00D9}", "দ্ম"),
    ("\u{00DA}", "ন্ঠ"),
    ("\u{00DB}", "ন্ড"),
    ("\u{00DC}", "ন্ধ"),
    ("\u{00DD}", "ন্স"),
    ("\u{00DE}", "প্ট"),
    ("\u{00DF}", "প্ত"),
    ("\u{00E0}", "প্প"),
    ("\u{00E1}", "প্স"),
    ("\u{00E2}", "ব্জ"),
    ("\u{00E3}", "ব্দ"),
    ("\u{00E4}", "ব্ধ"),
    ("\u{00E5}", "ভ্র"),
    ("\u{00E6}", "ু"),
    ("\u{00E7}", "ম্ফ"),
    ("\u{00E8}", "্ন"),
    ("\u{00E9}", "ল্ক"),
    ("\u{00EA}", "ল্গ"),
    ("\u{00EB}", "ল্ট"),
    ("\u{00EC}", "ল্ড"),
    ("\u{00ED}", "ল্প"),
    ("\u{00EE}", "ল্ফ"),
    ("\u{00EF}", "শু"),
    ("\u{00F0}", "শ্চ"),
    ("\u{00F1}", "শ্ছ"),
    ("\u{00F2}", "ষ্ণ"),
    ("\u{00F3}", "ষ্ট"),
    ("\u{00F4}", "ষ্ঠ"),
    ("\u{00F5}", "ষ্ফ"),
    ("\u{00F6}", "স্খ"),
    ("\u{00F7}", "স্ট"),
    ("\u{00F8}", "স্ন"),
    ("\u{00F9}", "স্ফ"),
    ("\u{00FA}", "্প"),
    ("\u{00FB}", "হু"),
    ("\u{00FC}", "হৃ"),
    ("\u{00FD}", "হ্ন"),
    ("\u{00FE}", "হ্ম"),
    ("\u{00FF}", "ক্ষ"),
];

const PRO_CONVERSION_MAP: &[(&str, &str)] = &[("্্", "্")];

const POST_CONVERSION_MAP: &[(&str, &str)] = &[
    ("০ঃ", "০:"),
    ("১ঃ", "১:"),
    ("২ঃ", "২:"),
    ("৩ঃ", "৩:"),
    ("৪ঃ", "৪:"),
    ("৫ঃ", "৫:"),
    ("৬ঃ", "৬:"),
    ("৭ঃ", "৭:"),
    ("৮ঃ", "৮:"),
    ("৯ঃ", "৯:"),
    (" ঃ", ":"),
    ("\nঃ", "\n:"),
    ("]ঃ", "]:"),
    ("[ঃ", "[:"),
    ("  ", " "),
    ("অা", "আ"),
    ("েঁা", "োঁ"),
    ("েঁৗ", "ৌঁ"),
    ("ো", "ো"),
    ("ৌ", "ৌ"),
    ("্\u{200C}্\u{200C}", "্\u{200C}"),
];

#[inline]
fn apply_map(input: &str, map: &[(&str, &str)]) -> String {
    let mut out = input.to_owned();
    for &(from, to) in map {
        if out.contains(from) {
            out = out.replace(from, to);
        }
    }
    out
}

/// Single-pass greedy longest-match (up to 3 chars) converter for `CONVERSION_MAP`.
/// Eliminates 221× sequential full-string `String::replace` scans.
fn apply_conversion_map_single_pass(input: &str) -> String {
    static CONV_MAP: std::sync::OnceLock<std::collections::HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    let map = CONV_MAP.get_or_init(|| CONVERSION_MAP.iter().copied().collect());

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
        // Try longest match first (3 -> 2 -> 1 chars)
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
fn is_bangla_pre_kar(c: char) -> bool {
    matches!(c, 'ি' | 'ৈ' | 'ে')
}

#[inline]
fn is_bangla_post_kar(c: char) -> bool {
    matches!(c, 'া' | 'ো' | 'ৌ' | 'ৗ' | 'ু' | 'ূ' | 'ী' | 'ৃ')
}

#[inline]
fn is_bangla_kar(c: char) -> bool {
    is_bangla_pre_kar(c) || is_bangla_post_kar(c)
}

#[inline]
fn is_bangla_banjonborno(c: char) -> bool {
    matches!(
        c,
        'ক' | 'খ'
            | 'গ'
            | 'ঘ'
            | 'ঙ'
            | 'চ'
            | 'ছ'
            | 'জ'
            | 'ঝ'
            | 'ঞ'
            | 'ট'
            | 'ঠ'
            | 'ড'
            | 'ঢ'
            | 'ণ'
            | 'ত'
            | 'থ'
            | 'দ'
            | 'ধ'
            | 'ন'
            | 'প'
            | 'ফ'
            | 'ব'
            | 'ভ'
            | 'ম'
            | 'য'
            | 'র'
            | 'ল'
            | 'শ'
            | 'ষ'
            | 'স'
            | 'হ'
            | '\u{09DC}'
            | '\u{09DD}'
            | '\u{09DF}'
            | 'ৎ'
    )
}

#[inline]
fn is_bangla_nukta(c: char) -> bool {
    c == 'ঁ'
}

#[inline]
fn is_space(c: char) -> bool {
    c.is_whitespace()
}

/// Collapse `([^র]্)্+` -> `$1` (keeps double halant after a reph `©¨`).
fn collapse_double_halant(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        out.push(ch);
        if ch == HALANT && i > 0 && chars[i - 1] != RA {
            while i + 1 < chars.len() && chars[i + 1] == HALANT {
                i += 1;
            }
        }
        i += 1;
    }
    out
}

fn rearrange(input: &str) -> String {
    let collapsed = collapse_double_halant(input);
    let mut chars: Vec<char> = collapsed.chars().collect();

    // Pass 1: trailing-© reph reorder (`Kg©KZ©vi` -> `কর্মকর্তার`).
    let mut i = 0;
    while i + 1 < chars.len() {
        if chars[i] == RA && chars[i + 1] == HALANT && i > 0 && is_bangla_banjonborno(chars[i - 1])
        {
            let mut j = 1usize;
            while i >= j + 2
                && chars[i - j - 1] == HALANT
                && is_bangla_banjonborno(chars[i - j - 2])
                && chars[i - j - 2] != RA
            {
                j += 2;
            }
            let start = i - j;
            chars[start..i + 2].rotate_right(2);
            i += 2;
            continue;
        }
        i += 1;
    }

    // Pro-conversion cleanup (`্্` -> `্`)
    let pro: String = chars.iter().collect();
    let pro = apply_map(&pro, PRO_CONVERSION_MAP);
    let mut chars: Vec<char> = pro.chars().collect();

    // Pass 2: conjunct reph, kar/halant ordering, pre-kar -> post-kar, and ে+া/ে+ৗ merge.
    // Uses a separate `deleted` mask so literal `U+0000` NUL characters are never corrupted.
    let mut deleted = vec![false; chars.len()];
    let mut i = 0;
    while i < chars.len() {
        if i + 2 < chars.len()
            && chars[i] == RA
            && chars[i + 1] == HALANT
            && (i == 0 || chars[i - 1] != HALANT)
            && chars[i + 2] == HALANT
        {
            let mut j = 1usize;
            while i >= j {
                if i > j
                    && is_bangla_banjonborno(chars[i - j])
                    && chars[i - j - 1] == HALANT
                {
                    j += 2;
                } else if j == 1 && is_bangla_kar(chars[i - j]) {
                    j += 1;
                } else {
                    break;
                }
            }
            if i >= j {
                let start = i - j;
                chars[start..i + 2].rotate_right(2);
            }
            i += 1;
            continue;
        }

        // Vowel + halant + consonant -> halant + consonant + vowel
        if i > 0
            && i + 1 < chars.len()
            && chars[i] == HALANT
            && is_bangla_banjonborno(chars[i + 1])
            && (is_bangla_kar(chars[i - 1]) || is_bangla_nukta(chars[i - 1]))
        {
            chars[i - 1..i + 2].rotate_right(2);
        }

        // র + halant + vowel -> vowel + র + halant
        if i > 0
            && i + 1 < chars.len()
            && chars[i] == HALANT
            && chars[i - 1] == RA
            && (i < 2 || chars[i - 2] != HALANT)
            && is_bangla_kar(chars[i + 1])
        {
            chars[i - 1..i + 2].rotate_right(1);
        }

        // Pre-kar (ি, ৈ, ে) to post-kar Unicode placement
        if i + 1 < chars.len() && is_bangla_pre_kar(chars[i]) && !is_space(chars[i + 1]) {
            let mut j = 1usize;
            while i + j + 1 < chars.len() && is_bangla_banjonborno(chars[i + j]) {
                if chars[i + j + 1] == HALANT
                    && i + j + 2 < chars.len()
                    && is_bangla_banjonborno(chars[i + j + 2])
                {
                    j += 2;
                } else {
                    break;
                }
            }
            let mut placed = chars[i];
            let mut merge_idx: Option<usize> = None;
            let mut chandra_after = false;
            if chars[i] == 'ে' && i + j + 1 < chars.len() {
                let next1 = chars[i + j + 1];
                if next1 == 'া' {
                    placed = 'ো';
                    merge_idx = Some(i + j + 1);
                } else if next1 == 'ৗ' {
                    placed = 'ৌ';
                    merge_idx = Some(i + j + 1);
                } else if next1 == 'ঁ' && i + j + 2 < chars.len() {
                    let next2 = chars[i + j + 2];
                    if next2 == 'া' {
                        placed = 'ো';
                        merge_idx = Some(i + j + 2);
                        chandra_after = true;
                    } else if next2 == 'ৗ' {
                        placed = 'ৌ';
                        merge_idx = Some(i + j + 2);
                        chandra_after = true;
                    }
                }
            }
            let end = (i + j + 1).min(chars.len());
            chars[i..end].rotate_left(1);
            chars[end - 1] = placed;
            if let Some(rm) = merge_idx {
                if chandra_after {
                    chars[i + j + 1] = 'ঁ';
                    deleted[rm] = true;
                } else {
                    deleted[rm] = true;
                }
            }
            i += j;
        }

        // Nukta after kar
        if i + 1 < chars.len() && is_bangla_nukta(chars[i]) && is_bangla_post_kar(chars[i + 1]) {
            chars[i..i + 2].rotate_right(1);
        }

        i += 1;
    }

    chars
        .into_iter()
        .zip(deleted)
        .filter_map(|(c, is_del)| if is_del { None } else { Some(c) })
        .collect()
}

/// High-level script mode selector shared across Web UI and Rust `akshar-transcode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptMode {
    #[default]
    Nepali,
    Bangla,
}

impl ScriptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nepali => "nepali",
            Self::Bangla => "bangla",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nepali => "Nepali (Devanagari / Preeti)",
            Self::Bangla => "Bangla (Bengali / Bijoy)",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nepali" | "ne" | "devanagari" | "preeti" => Some(Self::Nepali),
            "bangla" | "bn" | "bengali" | "bijoy" | "sutonnymj" => Some(Self::Bangla),
            _ => None,
        }
    }
}

#[inline]
fn is_bijoy_extended_char(ch: char) -> bool {
    let code = ch as u32;
    if code == 0x00A0 {
        return false;
    }
    // Exclude ordinary standalone typographic punctuation that routinely appears in English/Unicode text
    if matches!(
        ch,
        '\u{2013}' | '\u{2014}' | '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}' | '\u{2022}' | '\u{2026}' | '\u{00B0}'
    ) {
        return false;
    }
    (0x0080..=0x024F).contains(&code)
        || (0x2010..=0x203A).contains(&code)
        || matches!(code, 0x02C6 | 0x02DC | 0x2122 | 0x20AC)
        || (0xF020..=0xF0FF).contains(&code)
}

#[inline]
fn is_english_like_bijoy_token(token: &str) -> bool {
    if token.is_empty() || token.chars().any(is_bijoy_extended_char) {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
        || lower.contains('@')
    {
        return true;
    }
    // Pure ASCII digits/punctuation (e.g. "2026/BD:", "079-WO-1024", "—")
    let trimmed = token.trim_matches(|c: char| c.is_ascii_punctuation());
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',' || c == '-' || c == '/') {
        return true;
    }
    // Mixed alphanumeric IDs/dockets (e.g. "2026/BD", "WO-1024", "v0.82")
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    let has_alpha = trimmed.chars().any(|c| c.is_ascii_alphabetic());
    if has_digit && has_alpha {
        return true;
    }
    // Common short English prose tokens / labels that should stay English in mixed lines
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "order"
            | "no"
            | "writ"
            | "case"
            | "act"
            | "section"
            | "article"
            | "page"
            | "date"
            | "ref"
            | "id"
            | "pdf"
            | "url"
            | "and"
            | "the"
            | "for"
            | "from"
            | "with"
            | "this"
            | "that"
            | "is"
            | "are"
            | "was"
            | "not"
            | "test"
    )
}

/// Explicit classification for tokens in [`convert_bijoy_mixed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenClass {
    Whitespace,
    BengaliUnicode,
    EnglishLike,
    BijoyToken,
}

#[inline]
fn classify_mixed_token(token: &str) -> TokenClass {
    if token.chars().all(char::is_whitespace) {
        TokenClass::Whitespace
    } else if has_bengali_unicode(token) {
        TokenClass::BengaliUnicode
    } else if is_english_like_bijoy_token(token) {
        TokenClass::EnglishLike
    } else {
        TokenClass::BijoyToken
    }
}

/// Convert a string of Bijoy / SutonnyMJ ASCII text to Unicode Bengali.
/// Normalizes Windows PDF Symbol-CMap PUA (`U+F020..=U+F0FF`) before mapping.
pub fn convert_bijoy_to_unicode(src: &str) -> String {
    if src.is_empty() {
        return String::new();
    }
    let normalized = crate::normalize_pua_cow(src);
    let out = apply_map(&normalized, PRE_CONVERSION_MAP);
    let out = apply_conversion_map_single_pass(&out);
    let out = rearrange(&out);
    apply_map(&out, POST_CONVERSION_MAP)
}

/// Convert mixed Bijoy / SutonnyMJ text token-by-token while preserving:
/// - existing Unicode Bengali tokens (`U+0980..=U+09FF`)
/// - plain English prose/URL/docket tokens
/// - pure typographic English lines containing smart quotes/dashes.
///
/// Note: pure-ASCII Bijoy with zero extended markers (e.g. `"Avgvi evsjv"`) requires
/// `convert_bijoy_to_unicode` directly because ASCII alone is ambiguous with English.
pub fn convert_bijoy_mixed(src: &str) -> String {
    if src.is_empty() {
        return String::new();
    }
    let normalized = crate::normalize_pua_cow(src);
    if !normalized.chars().any(is_bijoy_extended_char) {
        return src.to_owned();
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
        match classify_mixed_token(tok) {
            TokenClass::Whitespace | TokenClass::BengaliUnicode | TokenClass::EnglishLike => {
                out.push_str(tok);
            }
            TokenClass::BijoyToken => {
                out.push_str(&convert_bijoy_to_unicode(tok));
            }
        }
    }
    out
}

#[inline]
pub fn is_suspicious_leftover(ch: char) -> bool {
    let code = ch as u32;
    if (0x0980..=0x09FF).contains(&code) {
        return false;
    }
    if (0x20..=0x7E).contains(&code) || matches!(ch, '\t' | '\n' | '\r' | ZWNJ | ZWJ) {
        return false;
    }
    if matches!(code, 0x0964 | 0x0965) {
        return false;
    }
    is_bijoy_extended_char(ch)
}

pub fn scan_unmapped(unicode_text: &str) -> BTreeMap<char, usize> {
    let mut out = BTreeMap::new();
    for ch in unicode_text.chars() {
        if is_suspicious_leftover(ch) {
            *out.entry(ch).or_insert(0) += 1;
        }
    }
    out
}

#[inline]
pub fn has_bengali_unicode(text: &str) -> bool {
    text.chars().any(|c| ('\u{0980}'..='\u{09FF}').contains(&c))
}

#[inline]
pub fn looks_like_bijoy(text: &str) -> bool {
    let normalized = crate::normalize_pua_cow(text);
    normalized.chars().any(is_bijoy_extended_char)
}

/// Parameterized conversion check across supported [`ScriptMode`]s.
///
/// When `font_hint` is `Some(flag)`, it takes precedence unconditionally.
/// Otherwise, falls back to script-specific legacy byte heuristics and returns
/// `false` if the text already contains Unicode characters in that script.
pub fn should_convert_as(mode: ScriptMode, text: &str, font_hint: Option<bool>) -> bool {
    if text.is_empty() {
        return false;
    }
    if let Some(hint) = font_hint {
        return hint;
    }
    match mode {
        ScriptMode::Bangla => !has_bengali_unicode(text) && looks_like_bijoy(text),
        ScriptMode::Nepali => {
            !crate::contains_devanagari(text) && crate::looks_like_legacy_preeti(text)
        }
    }
}

pub fn should_convert_as_bijoy(text: &str, font_is_bijoy: Option<bool>) -> bool {
    should_convert_as(ScriptMode::Bangla, text, font_is_bijoy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_bijoy2unicode_test_vectors() {
        let cases: &[(&str, &str)] = &[
            ("Avgvi †mvbvi evsjv", "আমার সোনার বাংলা"),
            ("evsjv", "বাংলা"),
            ("(†iKW©)", "(রেকর্ড)"),
            ("Kg©KZ©vi", "কর্মকর্তার"),
            ("ch©šÍ", "পর্যন্ত"),
            ("wbw`©ó", "নির্দিষ্ট"),
            ("Kvh©µg", "কার্যক্রম"),
            ("me©¯Í‡i", "সর্বস্তরে"),
            ("D×©Zb", "উর্দ্ধতন"),
            ("KvwË©K", "কার্ত্তিক"),
            ("Av`ª©", "আর্দ্র"),
            ("K¤§©Pvix", "কর্ম্মচারী"),
            ("Uª¨vK", "ট্র্যাক"),
            ("÷ª¨v‡UwR", "স্ট্র্যাটেজি"),
            ("we¯ÍvwiZ", "বিস্তারিত"),
            ("msµvšÍ", "সংক্রান্ত"),
            ("msµvšÍ Z_¨mg~nt", "সংক্রান্ত তথ্যসমূহঃ"),
            ("†gvt b~iæj", "মোঃ নূরুল"),
            ("iæcv", "রুপা"),
            ("wkÿv", "শিক্ষা"),
            ("ÿgZv", "ক্ষমতা"),
            ("wek¦we`¨vjq", "বিশ্ববিদ্যাল\u{09DF}"),
            ("cÖavbgš¿x", "প্রধানমন্ত্রী"),
            ("K…wlweÁvb", "কৃষিবিজ্ঞান"),
            ("", ""),
        ];
        for &(input, expected) in cases {
            assert_eq!(
                convert_bijoy_to_unicode(input),
                expected,
                "failed for input {input:?}"
            );
        }
    }

    #[test]
    fn detection_and_unmapped_helpers() {
        assert!(!has_bengali_unicode("Hello world"));
        assert!(!has_bengali_unicode("Avgvi"));
        assert!(has_bengali_unicode("আমার"));
        assert!(!looks_like_bijoy("Hello"));
        assert!(looks_like_bijoy("Avgvi †mvbvi"));
        assert!(!should_convert_as_bijoy("Hello world", None));
        assert!(should_convert_as_bijoy("Avgvi †mvbvi evsjv", None));
        assert!(!should_convert_as_bijoy("আমার বাংলা", None));
        assert!(should_convert_as_bijoy("Hello", Some(true)));
        assert!(!should_convert_as_bijoy("Avgvi", Some(false)));

        let unmapped = scan_unmapped("partial ÿ test ÿ ‡");
        assert_eq!(unmapped.get(&'ÿ'), Some(&2));
        assert_eq!(unmapped.get(&'‡'), Some(&1));
        assert!(scan_unmapped("পরিচিতি বিস্তারিত").is_empty());
    }

    #[test]
    fn mixed_conversion_and_edge_cases() {
        // Inline English citations & URLs preserved while Bijoy runs convert
        let mixed = "Order No. 2026/BD: Avgvi †mvbvi evsjv";
        assert_eq!(
            convert_bijoy_mixed(mixed),
            "Order No. 2026/BD: আমার সোনার বাংলা"
        );
        // Pure smart-quoted English must NOT become Bengali mojibake
        let english = "It\u{2019}s a test \u{2014} 2026";
        assert_eq!(convert_bijoy_mixed(english), english);
        // Mixed Unicode Bengali + Bijoy converts only the Bijoy tokens
        assert_eq!(
            convert_bijoy_mixed("বাংলা: Avgvi †mvbvi evsjv"),
            "বাংলা: আমার সোনার বাংলা"
        );
        // Double-danda mapping is reachable (not stripped by single `\`)
        assert_eq!(convert_bijoy_to_unicode("\\\\"), "॥");
        // Two-part kar merges across chandrabindu
        let chandra = convert_bijoy_to_unicode("†cuŠQv‡bv");
        assert!(
            !chandra.contains("\u{09C7}\u{09D7}"),
            "expected merged ৌ in {chandra:?}"
        );
        // Pre-kar must NOT jump across whitespace after a dangling halant
        let dangling = convert_bijoy_to_unicode("†\u{00AF} evsjv");
        assert!(
            dangling.ends_with("বাংলা"),
            "pre-kar jumped across space: {dangling:?}"
        );
        // Windows PDF Symbol-CMap PUA normalized cleanly
        assert_eq!(convert_bijoy_to_unicode("\u{F041}\u{F076}\u{F067}\u{F076}\u{F069}"), "আমার");
        // Precomposed nukta letters preserved without U+09BC combining nukta
        let yya = convert_bijoy_to_unicode("wek¦we`¨vjq");
        assert!(yya.contains('\u{09DF}') && !yya.contains('\u{09BC}'));
        // Extended Bijoy markers detected, ordinary punctuation ignored
        assert!(looks_like_bijoy("\u{02C6}`wbK"));
        assert!(looks_like_bijoy("D\u{2122}NvUb"));
        assert!(scan_unmapped("আমার বাংলা — “পাঠ্য” °").is_empty());
        assert_eq!(scan_unmapped("partial \u{02C6} \u{2122}").len(), 2);
    }

    #[test]
    fn reph_rearrangement_stays_fast_on_208k_chars() {
        let phrase = "Kg©KZ©vi ch©šÍ Kvh©µg me©¯Í‡i †mvbvi †KŠkj ";
        let expected_phrase = "কর্মকর্তার পর্যন্ত কার্যক্রম সর্বস্তরে সোনার কৌশল ";
        let repeats = 208_000usize.div_ceil(phrase.len());
        let input = phrase.repeat(repeats);
        let expected = expected_phrase.repeat(repeats);
        let start = std::time::Instant::now();
        let output = convert_bijoy_to_unicode(&input);
        let elapsed = start.elapsed();
        assert_eq!(output, expected);
        assert!(
            elapsed.as_millis() < 500,
            "converting {} chars took {:?}",
            input.len(),
            elapsed
        );
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn prop_convert_never_panics_and_preserves_nul(s in "\\PC{0,120}") {
                let out = convert_bijoy_to_unicode(&s);
                let _ = convert_bijoy_mixed(&s);
                let _ = looks_like_bijoy(&s);
                let _ = scan_unmapped(&out);
                // Ensure zero in-band U+0000 tombstone collision
                let nul_in = s.chars().filter(|&c| c == '\0').count();
                let nul_out = out.chars().filter(|&c| c == '\0').count();
                prop_assert_eq!(nul_in, nul_out);
            }

            #[test]
            fn prop_pure_bengali_unicode_mixed_is_idempotent(
                s in "[\\u{0985}-\\u{09B9}\\u{09BE}-\\u{09CC} \\u{0964}—–“”]{0,80}"
            ) {
                prop_assert_eq!(convert_bijoy_mixed(&s), s);
            }

            #[test]
            fn prop_mixed_preserves_whitespace_structure(
                s in "[Avgvi†mvbvi©šÍ \t]{0,80}"
            ) {
                let out = convert_bijoy_mixed(&s);
                let in_ws: String = s.chars().filter(|c| c.is_whitespace()).collect();
                let out_ws: String = out.chars().filter(|c| c.is_whitespace()).collect();
                // PRE_CONVERSION_MAP collapses repeated spaces inside Bijoy tokens only;
                // whitespace tokens themselves are preserved verbatim.
                prop_assert!(out_ws.len() <= in_ws.len());
                prop_assert_eq!(
                    in_ws.chars().filter(|&c| c == '\t').count(),
                    out_ws.chars().filter(|&c| c == '\t').count()
                );
            }

            #[test]
            fn prop_scan_unmapped_ignores_valid_bengali_and_ascii(
                s in "[\\u{0980}-\\u{09FF}\\u{0020}-\\u{007E}\\u{0964}\\u{0965}\\u{200C}\\u{200D}—–“”‘’°\\u{00A0}]{0,100}"
            ) {
                prop_assert!(scan_unmapped(&s).is_empty());
            }

            #[test]
            fn prop_should_convert_respects_explicit_hint(
                s in ".{1,60}",
                is_bangla in any::<bool>(),
                hint in any::<bool>()
            ) {
                let mode = if is_bangla { ScriptMode::Bangla } else { ScriptMode::Nepali };
                prop_assert_eq!(should_convert_as(mode, &s, Some(hint)), hint);
            }

            #[test]
            fn prop_precomposed_nukta_never_decomposed(
                prefix in "[Avgvi ]{0,10}",
                suffix in "[ evsjv]{0,10}"
            ) {
                let sample = format!("{prefix}o p wek¦we`¨vjq{suffix}");
                let out = convert_bijoy_to_unicode(&sample);
                prop_assert!(!out.contains('\u{09BC}'), "decomposed nukta in {:?}", out);
            }

            #[test]
            fn prop_script_mode_roundtrip(is_bangla in any::<bool>()) {
                let m = if is_bangla { ScriptMode::Bangla } else { ScriptMode::Nepali };
                prop_assert_eq!(ScriptMode::from_label(m.as_str()), Some(m));
            }
        }
    }
}
