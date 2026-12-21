pub mod fuzzy;
pub mod reverse;
pub mod romanized;
pub use fuzzy::{
    CompiledFuzzyQuery, FuzzyMatch, FuzzyMatchKind, fuzzy_match_block, nepali_orthographic_fold,
    phonetic_skeleton,
};
pub use reverse::unicode_to_preeti;
pub use romanized::romanized_to_devanagari;

use akshar_types::{
    ConfidenceIssue, ConfidenceIssueKind, ConfidenceReport, FontResolutionTier, LegacyFont,
};
use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

const MAP_JSON: &str = include_str!("map.json");
const FINGERPRINTS_JSON: &str = include_str!("fingerprints.json");

// Character-presence bitflags accumulated during char_map translation to gate post-rules
// and AST sanitization in O(1) without scanning unmodified words 32 times.
const FLAG_M: u32 = 1 << 0; // 'm'
const FLAG_LBRACE: u32 = 1 << 1; // '{'
const FLAG_HALANT: u32 = 1 << 2; // '्' U+094D
const FLAG_SHORT_I: u32 = 1 << 3; // 'ि' U+093F
const FLAG_NASAL: u32 = 1 << 4; // 'ं' U+0902 | 'ँ' U+0901
const FLAG_AA: u32 = 1 << 5; // 'ा' U+093E
const FLAG_E_MATRA: u32 = 1 << 6; // 'े' U+0947
const FLAG_AI_MATRA: u32 = 1 << 7; // 'ै' U+0948
const FLAG_U_MATRA: u32 = 1 << 8; // 'ु' U+0941
const FLAG_UU_MATRA: u32 = 1 << 9; // 'ू' U+0942
const FLAG_R_MATRA: u32 = 1 << 10; // 'ृ' U+0943
const FLAG_VISARGA: u32 = 1 << 11; // 'ः' U+0903
const FLAG_A_INDEP: u32 = 1 << 12; // 'अ' U+0905
const FLAG_I_INDEP: u32 = 1 << 13; // 'इ' U+0907
const FLAG_E_INDEP: u32 = 1 << 14; // 'ए' U+090F
const FLAG_TA_RETRO: u32 = 1 << 15; // 'ट' U+091F
const FLAG_POST_MATRA: u32 = 1 << 16; // any of ाीुूृेैोौंःँ
const FLAG_NASAL_FOLLOW: u32 = 1 << 17; // any of ािीुूृेैोौः

#[inline]
const fn char_flags(c: char) -> u32 {
    match c {
        'm' => FLAG_M,
        '{' => FLAG_LBRACE,
        '\u{094D}' => FLAG_HALANT,
        '\u{093F}' => FLAG_SHORT_I | FLAG_NASAL_FOLLOW,
        '\u{0901}' | '\u{0902}' => FLAG_NASAL | FLAG_POST_MATRA,
        '\u{0903}' => FLAG_VISARGA | FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{093E}' => FLAG_AA | FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{0940}' | '\u{094B}' | '\u{094C}' => FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{0941}' => FLAG_U_MATRA | FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{0942}' => FLAG_UU_MATRA | FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{0943}' => FLAG_R_MATRA | FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{0947}' => FLAG_E_MATRA | FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{0948}' => FLAG_AI_MATRA | FLAG_POST_MATRA | FLAG_NASAL_FOLLOW,
        '\u{0905}' => FLAG_A_INDEP,
        '\u{0907}' => FLAG_I_INDEP,
        '\u{090F}' => FLAG_E_INDEP,
        '\u{091F}' => FLAG_TA_RETRO,
        _ => 0,
    }
}

fn str_flags(s: &str) -> u32 {
    let mut flags = 0u32;
    for c in s.chars() {
        flags |= char_flags(c);
    }
    flags
}

#[derive(Debug, Deserialize)]
struct RawFontEntry {
    rules: RawFontRules,
}

#[derive(Debug, Deserialize)]
struct RawFontRules {
    #[serde(rename = "character-map")]
    character_map: HashMap<String, String>,
    #[serde(rename = "pre-rules")]
    pre_rules: Vec<[String; 2]>,
    #[serde(rename = "post-rules")]
    post_rules: Vec<[String; 2]>,
}

#[derive(Debug, Deserialize)]
struct FingerprintsFile {
    fingerprints: HashMap<String, LegacyFont>,
}

enum CompiledRuleKind {
    Literal {
        needle: String,
        replacement: String,
    },
    PrefixLiteral {
        prefix: String,
        replacement: String,
    },
    /// Specialized fast path for `ि((.्)*[^्])` -> `\1ि` (bit-for-bit identical to regex).
    ReorderShortI,
    Regex {
        pattern: Regex,
        replacement: String,
        adjacency_guard: RegexAdjacencyGuard,
    },
}

#[derive(Clone, Copy)]
enum RegexAdjacencyGuard {
    None,
    PostMatraBeforeHalant,
    PostMatraAfterHalant,
}

struct CompiledRule {
    required_flags: u32,
    produced_flags: u32,
    kind: CompiledRuleKind,
}

struct MappedValue {
    text: Box<str>,
    flags: u32,
}

struct CompiledCharMap {
    ascii: Box<[Option<MappedValue>; 128]>,
    other: HashMap<char, MappedValue>,
}

struct CompiledFontRules {
    char_map: Arc<CompiledCharMap>,
    pre_rules: Arc<Vec<CompiledRule>>,
    post_rules: Arc<Vec<CompiledRule>>,
}

struct TranscodeEngine {
    fonts: HashMap<LegacyFont, CompiledFontRules>,
    fingerprints: HashMap<String, LegacyFont>,
    dup_halant: Regex,
    short_i_cluster: Regex,
}

fn engine() -> &'static TranscodeEngine {
    static ENGINE: OnceLock<TranscodeEngine> = OnceLock::new();
    ENGINE.get_or_init(TranscodeEngine::load)
}

impl TranscodeEngine {
    fn load() -> Self {
        let raw_map: HashMap<String, RawFontEntry> =
            serde_json::from_str(MAP_JSON).expect("embedded map.json must be valid JSON");

        // Share identical compiled rule tables across all fonts (all 5 legacy fonts share
        // the exact same 32 post-rules and empty pre-rules, avoiding 5x redundant regex compilation).
        let mut rule_cache: HashMap<Vec<[String; 2]>, Arc<Vec<CompiledRule>>> = HashMap::new();
        let mut fonts = HashMap::new();
        for (key, entry) in raw_map {
            let Some(font) = LegacyFont::from_label(&key) else {
                continue;
            };
            let compiled = compile_rules(entry.rules, &mut rule_cache);
            fonts.insert(font, compiled);
        }

        // Kanchan shares the standard Preeti/Kantipur layout; alias to Preeti rules if absent.
        if !fonts.contains_key(&LegacyFont::Kanchan)
            && let Some(preeti) = fonts.get(&LegacyFont::Preeti)
        {
            fonts.insert(
                LegacyFont::Kanchan,
                CompiledFontRules {
                    char_map: Arc::clone(&preeti.char_map),
                    pre_rules: Arc::clone(&preeti.pre_rules),
                    post_rules: Arc::clone(&preeti.post_rules),
                },
            );
        }

        let fp_file: FingerprintsFile = serde_json::from_str(FINGERPRINTS_JSON)
            .expect("embedded fingerprints.json must be valid JSON");

        Self {
            fonts,
            fingerprints: fp_file.fingerprints,
            dup_halant: Regex::new("\u{094D}{2,}").expect("valid dup halant regex"),
            // Matches an orphaned word-initial short-i matra before a Devanagari consonant cluster.
            short_i_cluster: Regex::new(
                "^\u{093F}((?:[\u{0915}-\u{0939}\u{0958}-\u{095F}]\u{093C}?\u{094D})*[\u{0915}-\u{0939}\u{0958}-\u{095F}]\u{093C}?)",
            )
            .expect("valid short-i cluster regex"),
        }
    }
}

fn compile_rules(
    raw: RawFontRules,
    rule_cache: &mut HashMap<Vec<[String; 2]>, Arc<Vec<CompiledRule>>>,
) -> CompiledFontRules {
    let mut ascii: Box<[Option<MappedValue>; 128]> = Box::new(std::array::from_fn(|_| None));
    let mut other = HashMap::new();
    for (k, v) in raw.character_map {
        let mut chars = k.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let flags = str_flags(&v);
            let mv = MappedValue {
                text: v.into_boxed_str(),
                flags,
            };
            let cp = c as u32;
            if cp < 128 {
                ascii[cp as usize] = Some(mv);
            } else {
                other.insert(c, mv);
            }
        }
    }

    let pre_rules = Arc::clone(rule_cache.entry(raw.pre_rules).or_insert_with_key(|raw_list| {
        Arc::new(
            raw_list
                .iter()
                .map(|[pat, rep]| compile_single_rule(pat, rep))
                .collect(),
        )
    }));

    let post_rules = Arc::clone(
        rule_cache
            .entry(raw.post_rules)
            .or_insert_with_key(|raw_list| {
                Arc::new(
                    raw_list
                        .iter()
                        .map(|[pat, rep]| compile_single_rule(pat, rep))
                        .collect(),
                )
            }),
    );

    CompiledFontRules {
        char_map: Arc::new(CompiledCharMap { ascii, other }),
        pre_rules,
        post_rules,
    }
}

fn has_regex_metachar(pat: &str) -> bool {
    let bytes = pat.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'^' | b'$' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']' | b'|' | b'\\' => {
                return true;
            }
            b'{' => {
                // Only treat `{` as metachar if it starts a quantifier `{m}`, `{m,}`, `{m,n}`.
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > i + 1 && j < bytes.len() {
                    if bytes[j] == b'}' {
                        return true;
                    }
                    if bytes[j] == b',' {
                        let mut k = j + 1;
                        while k < bytes.len() && bytes[k].is_ascii_digit() {
                            k += 1;
                        }
                        if k < bytes.len() && bytes[k] == b'}' {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn has_python_backref(rep: &str) -> bool {
    let bytes = rep.as_bytes();
    bytes
        .windows(2)
        .any(|w| w[0] == b'\\' && w[1].is_ascii_digit())
}

/// Derive a sound required-character bitmask for regex post-rules from `map.json`.
/// Any pattern not explicitly recognized returns `0` (always runs).
fn regex_required_flags(python_pat: &str) -> u32 {
    match python_pat {
        "(त्र|त्त)([^उभप]+?)m" => FLAG_M | FLAG_HALANT,
        "([^उभप]+?)m" => FLAG_M,
        "ि((.्)*[^्])" => FLAG_SHORT_I,
        "(.[ािीुूृेैोौंःँ]*?){" | "((.्)*){" => FLAG_LBRACE,
        "([ाीुूृेैोौंःँ]+?)(्(.्)*[^्])" | "्([ाीुूृेैोौंःँ]+?)((.्)*[^्])" => {
            FLAG_HALANT | FLAG_POST_MATRA
        }
        "([ंँ])([ािीुूृेैोौः]*)" | "([ंँ])([ािीुूृेैोौः]+)" => FLAG_NASAL | FLAG_NASAL_FOLLOW,
        _ => 0,
    }
}

/// Convert a Python `re` pattern + replacement from `map.json` into a fast `CompiledRule`.
fn compile_single_rule(python_pat: &str, python_rep: &str) -> CompiledRule {
    let produced_flags = str_flags(python_rep);

    if !has_python_backref(python_rep) {
        if !has_regex_metachar(python_pat) {
            return CompiledRule {
                required_flags: str_flags(python_pat),
                produced_flags,
                kind: CompiledRuleKind::Literal {
                    needle: python_pat.to_string(),
                    replacement: python_rep.to_string(),
                },
            };
        }
        if let Some(prefix) = python_pat.strip_prefix('^')
            && !prefix.is_empty()
            && !has_regex_metachar(prefix)
        {
            return CompiledRule {
                required_flags: str_flags(prefix),
                produced_flags,
                kind: CompiledRuleKind::PrefixLiteral {
                    prefix: prefix.to_string(),
                    replacement: python_rep.to_string(),
                },
            };
        }
    }

    // Specialized zero-regex fast path for `ि((.्)*[^्])` -> `\1ि` (runs on ~25% of Nepali words).
    if python_pat == "ि((.्)*[^्])" && python_rep == "\\1ि" {
        return CompiledRule {
            required_flags: FLAG_SHORT_I,
            produced_flags: FLAG_SHORT_I,
            kind: CompiledRuleKind::ReorderShortI,
        };
    }

    // Rule `([ंँ])([ािीुूृेैोौः]*)` -> `\2\1` is mathematically identical to `+`
    // because swapping with empty `\2` is a no-op and the two char classes are disjoint;
    // using `+` avoids no-op allocations when a nasal is not followed by a matra.
    let effective_pat = if python_pat == "([ंँ])([ािीुूृेैोौः]*)" && python_rep == "\\2\\1" {
        "([ंँ])([ािीुूृेैोौः]+)"
    } else {
        python_pat
    };

    let adjacency_guard = match effective_pat {
        "([ाीुूृेैोौंःँ]+?)(्(.्)*[^्])" => RegexAdjacencyGuard::PostMatraBeforeHalant,
        "्([ाीुूृेैोौंःँ]+?)((.्)*[^्])" => RegexAdjacencyGuard::PostMatraAfterHalant,
        _ => RegexAdjacencyGuard::None,
    };

    let rust_pat = escape_literal_braces(effective_pat);
    let rust_rep = translate_python_replacement(python_rep);
    let pattern = Regex::new(&rust_pat)
        .unwrap_or_else(|e| panic!("failed to compile map.json regex `{python_pat}` -> `{rust_pat}`: {e}"));
    CompiledRule {
        required_flags: regex_required_flags(effective_pat),
        produced_flags,
        kind: CompiledRuleKind::Regex {
            pattern,
            replacement: rust_rep,
            adjacency_guard,
        },
    }
}

/// In Python `re`, `{` not forming `{m}`, `{m,}`, `{m,n}` is literal, whereas Rust `regex`
/// rejects unescaped literal `{`. Escape literal `{` and `}` that aren't valid quantifiers.
fn escape_literal_braces(pat: &str) -> String {
    let chars: Vec<char> = pat.chars().collect();
    let mut out = String::with_capacity(pat.len() + 4);
    let mut i = 0;
    let mut in_char_class = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            out.push(c);
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '[' && !in_char_class {
            in_char_class = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ']' && in_char_class {
            in_char_class = false;
            out.push(c);
            i += 1;
            continue;
        }
        if !in_char_class && c == '{' {
            // Check if this starts a quantifier like {2}, {2,}, {2,5}
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            let is_quantifier = if j > i + 1 && j < chars.len() {
                if chars[j] == '}' {
                    true
                } else if chars[j] == ',' {
                    let mut k = j + 1;
                    while k < chars.len() && chars[k].is_ascii_digit() {
                        k += 1;
                    }
                    k < chars.len() && chars[k] == '}'
                } else {
                    false
                }
            } else {
                false
            };

            if is_quantifier {
                out.push(c);
            } else {
                out.push_str("\\{");
            }
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Translate Python `re.sub` backreferences (`\1`, `\2`, ...) into Rust `regex` `${1}`, `${2}`.
fn translate_python_replacement(rep: &str) -> String {
    let chars: Vec<char> = rep.chars().collect();
    let mut out = String::with_capacity(rep.len() + 4);
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
            out.push_str("${");
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                out.push(chars[i]);
                i += 1;
            }
            out.push('}');
        } else if chars[i] == '$' {
            out.push_str("$$");
            i += 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Zero-alloc iterator splitting a string into alternating whitespace (`true`) and
/// non-whitespace (`false`) runs, matching `Regex::new(r"\s+|\S+")` identically.
struct SplitWsRuns<'a> {
    rest: &'a str,
}

impl<'a> SplitWsRuns<'a> {
    #[inline]
    fn new(s: &'a str) -> Self {
        Self { rest: s }
    }
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}

impl<'a> Iterator for SplitWsRuns<'a> {
    type Item = (&'a str, bool);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let bytes = self.rest.as_bytes();
        let first_ws = if bytes[0] < 128 {
            is_ascii_ws(bytes[0])
        } else {
            self.rest.chars().next().unwrap().is_whitespace()
        };

        let mut pos = 0usize;
        while pos < bytes.len() {
            let b = bytes[pos];
            if b < 128 {
                if is_ascii_ws(b) != first_ws {
                    break;
                }
                pos += 1;
            } else {
                let ch = self.rest[pos..].chars().next().unwrap();
                if ch.is_whitespace() != first_ws {
                    break;
                }
                pos += ch.len_utf8();
            }
        }
        let (tok, tail) = self.rest.split_at(pos);
        self.rest = tail;
        Some((tok, first_ws))
    }
}

/// SIMD-accelerated PUA normalization returning `Cow::Borrowed` when no `U+F020..=U+F0FF`
/// codepoints are present (every `U+F020..=U+F0FF` UTF-8 sequence starts with lead byte `0xEF`).
fn normalize_pua_cow(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let Some(first_ef) = memchr::memchr(0xEF, bytes) else {
        return Cow::Borrowed(input);
    };

    // Confirm at least one actual U+F020..=U+F0FF codepoint exists starting at `first_ef`.
    let has_pua = input[first_ef..]
        .chars()
        .any(|c| ('\u{F020}'..='\u{F0FF}').contains(&c));
    if !has_pua {
        return Cow::Borrowed(input);
    }

    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..first_ef]);
    for c in input[first_ef..].chars() {
        let cp = c as u32;
        if (0xF020..=0xF0FF).contains(&cp) {
            let b = (cp - 0xF000) as u8;
            out.push(match b {
                0x80 => '\u{20AC}',
                0x82 => '\u{201A}',
                0x83 => '\u{0192}',
                0x84 => '\u{201E}',
                0x85 => '\u{2026}',
                0x86 => '\u{2020}',
                0x87 => '\u{2021}',
                0x88 => '\u{02C6}',
                0x89 => '\u{2030}',
                0x8A => '\u{0160}',
                0x8B => '\u{2039}',
                0x8C => '\u{0152}',
                0x8E => '\u{017D}',
                0x91 => '\u{2018}',
                0x92 => '\u{2019}',
                0x93 => '\u{201C}',
                0x94 => '\u{201D}',
                0x95 => '\u{2022}',
                0x96 => '\u{2013}',
                0x97 => '\u{2014}',
                0x98 => '\u{02DC}',
                0x99 => '\u{2122}',
                0x9A => '\u{0161}',
                0x9B => '\u{203A}',
                0x9C => '\u{0153}',
                0x9E => '\u{017E}',
                0x9F => '\u{0178}',
                other => char::from(other),
            });
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Normalize Windows PDF `ToUnicode` Private Use Area (PUA) shifts:
/// `U+F020..=U+F0FF` -> CP1252/Latin-1 codepoint (`0xF080..=0xF09F` mapped through CP1252 so
/// glyphs like `U+F088` `ˆ` (`फ्`) or `U+F095` `•` (`ड्ड`) do not become C1 control chars).
pub fn normalize_pua(input: &str) -> String {
    normalize_pua_cow(input).into_owned()
}

/// Compute a deterministic SHA-256 fingerprint for a PDF font dictionary's glyph-width vector
/// and optional `ToUnicode` CMap signature.
pub fn compute_font_fingerprint(
    subtype: &str,
    base_font_clean: &str,
    first_char: Option<i64>,
    last_char: Option<i64>,
    widths: &[i64],
    to_unicode_signature: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(subtype.as_bytes());
    hasher.update(b"|");
    // Only include base_font_clean if it is not obfuscated (F1, TT0, C2_0),
    // so identical fonts with different obfuscated resource tags hash identically.
    if !is_obfuscated_font_name(base_font_clean) {
        hasher.update(base_font_clean.to_ascii_lowercase().as_bytes());
    }
    hasher.update(b"|");
    if let Some(fc) = first_char {
        hasher.update(fc.to_string().as_bytes());
    }
    hasher.update(b":");
    if let Some(lc) = last_char {
        hasher.update(lc.to_string().as_bytes());
    }
    hasher.update(b"|w=");
    for w in widths {
        hasher.update(w.to_string().as_bytes());
        hasher.update(b",");
    }
    hasher.update(b"|cmap=");
    if let Some(sig) = to_unicode_signature {
        hasher.update(sig.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Strip a 6-uppercase-letter PDF font subset prefix (`^[A-Z]{6}\+`).
pub fn strip_subset_prefix(raw_font_name: &str) -> &str {
    let trimmed = raw_font_name.trim().trim_start_matches('/');
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 7 && bytes[6] == b'+' && bytes[..6].iter().all(u8::is_ascii_uppercase) {
        &trimmed[7..]
    } else {
        trimmed
    }
}

/// Detect obfuscated PDF font tags like `F1`, `TT0`, `C2_0`, `T1_0`, `R7`, `G0`.
pub fn is_obfuscated_font_name(font_name: &str) -> bool {
    let clean = strip_subset_prefix(font_name);
    if clean.is_empty() {
        return true;
    }
    let bytes = clean.as_bytes();
    if bytes.len() <= 5 {
        let has_digit = bytes.iter().any(|b| b.is_ascii_digit());
        let short_alpha_prefix = bytes
            .iter()
            .take_while(|b| b.is_ascii_alphabetic())
            .count()
            <= 2;
        if has_digit && short_alpha_prefix {
            return true;
        }
    }
    false
}

/// Result of 3-tier font resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontResolution {
    pub font: LegacyFont,
    pub tier: FontResolutionTier,
}

fn resolve_font_normalized(
    raw_font_name: &str,
    font_fingerprint: Option<&str>,
    normalized_text: &str,
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> FontResolution {
    // If the text already contains Devanagari Unicode codepoints, treat as Unicode immediately.
    if contains_devanagari(normalized_text) {
        return FontResolution {
            font: LegacyFont::Unicode,
            tier: FontResolutionTier::AlreadyUnicode,
        };
    }

    // Tier 1: Clean font-name match.
    let clean = strip_subset_prefix(raw_font_name);
    if let Some(font) = match_clean_font_name(clean) {
        let tier = match font {
            LegacyFont::Unicode => FontResolutionTier::AlreadyUnicode,
            LegacyFont::Latin => FontResolutionTier::PreservedLatin,
            _ => FontResolutionTier::FontNameMatch,
        };
        return FontResolution { font, tier };
    }

    // Tier 2: Fingerprint lookup (runtime overrides take precedence over embedded fingerprints.json).
    if let Some(fp) = font_fingerprint
        && !fp.is_empty()
    {
        if let Some(extra) = extra_fingerprints
            && let Some(&font) = extra.get(fp)
            && font != LegacyFont::Unknown
        {
            return FontResolution {
                font,
                tier: FontResolutionTier::FingerprintMatch,
            };
        }
        if let Some(&font) = engine().fingerprints.get(fp)
            && font != LegacyFont::Unknown
        {
            return FontResolution {
                font,
                tier: FontResolutionTier::FingerprintMatch,
            };
        }
    }

    // Tier 3: Token-level Preeti punctuation density heuristic.
    if looks_like_legacy_preeti(normalized_text) {
        FontResolution {
            font: LegacyFont::Preeti,
            tier: FontResolutionTier::HeuristicFallback,
        }
    } else {
        FontResolution {
            font: LegacyFont::Latin,
            tier: FontResolutionTier::PreservedLatin,
        }
    }
}

/// Resolve a PDF span's encoding using the 3-tier lookup:
/// 1. Clean font-name match after stripping `^[A-Z]{6}\+`.
/// 2. Lookup in `fingerprints.json` (plus optional dynamic runtime fingerprint map).
/// 3. Token-level Preeti punctuation density heuristic that preserves inline English spans.
pub fn resolve_font(
    raw_font_name: &str,
    font_fingerprint: Option<&str>,
    raw_text: &str,
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> FontResolution {
    let normalized_text = normalize_pua_cow(raw_text);
    resolve_font_normalized(
        raw_font_name,
        font_fingerprint,
        &normalized_text,
        extra_fingerprints,
    )
}

fn match_clean_font_name(clean: &str) -> Option<LegacyFont> {
    let lower = clean.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();

    if compact.is_empty() {
        return None;
    }

    // Known legacy Nepali TTF families
    if compact.contains("preeti") || compact.contains("priti") {
        return Some(LegacyFont::Preeti);
    }
    if compact.contains("kantipur") {
        return Some(LegacyFont::Kantipur);
    }
    if compact.contains("himali") || compact.contains("fontasy") {
        return Some(LegacyFont::FontasyHimaliTt);
    }
    if compact.contains("sagarmatha") {
        return Some(LegacyFont::Sagarmatha);
    }
    if compact.contains("kanchan") {
        return Some(LegacyFont::Kanchan);
    }
    if compact.contains("pcsnepali") || compact.contains("pcs") && compact.contains("nepali") {
        return Some(LegacyFont::PcsNepali);
    }

    // Known Unicode Devanagari fonts
    if compact.contains("devanagari")
        || compact.contains("kalimati")
        || compact.contains("mangal")
        || compact.contains("kokila")
        || compact.contains("aparajita")
        || compact.contains("utsaah")
        || compact.contains("mukta")
        || compact.contains("lohit")
        || compact.contains("annapurna")
    {
        return Some(LegacyFont::Unicode);
    }

    // Known Latin standard fonts
    if compact.contains("helvetica")
        || compact.contains("times")
        || compact.contains("courier")
        || compact.contains("arial")
        || compact.contains("calibri")
        || compact.contains("cambria")
        || compact.contains("georgia")
        || compact.contains("verdana")
        || compact.contains("tahoma")
        || compact.contains("notosans")
        || compact.contains("liberation")
        || compact.contains("dejavu")
        || compact.contains("roboto")
        || compact.contains("inter")
        || compact.contains("garamond")
    {
        return Some(LegacyFont::Latin);
    }

    None
}

#[inline]
const fn is_post_matra_char(c: char) -> bool {
    matches!(
        c,
        '\u{093E}'
            | '\u{0940}'..='\u{0943}'
            | '\u{0947}'
            | '\u{0948}'
            | '\u{094B}'
            | '\u{094C}'
            | '\u{0901}'..='\u{0903}'
    )
}

#[inline]
fn has_post_matra_before_halant(s: &str) -> bool {
    for (idx, _) in s.match_indices('\u{094D}') {
        if s[..idx].chars().next_back().is_some_and(is_post_matra_char) {
            return true;
        }
    }
    false
}

#[inline]
fn has_post_matra_after_halant(s: &str) -> bool {
    for (idx, _) in s.match_indices('\u{094D}') {
        if s[idx + '\u{094D}'.len_utf8()..]
            .chars()
            .next()
            .is_some_and(is_post_matra_char)
        {
            return true;
        }
    }
    false
}

/// Bit-for-bit equivalent of `Regex::new("ि((.्)*[^्])").replace_all(buf, "${1}ि")`
/// on whitespace-free words, without invoking the regex engine.
fn reorder_short_i_in_place(buf: &mut String, scratch: &mut String) {
    if !buf.contains('\u{093F}') {
        return;
    }
    // Collect char positions into a stack buffer for typical words (<= 64 chars)
    let mut stack_chars = ['\0'; 64];
    let mut len = 0usize;
    let mut overflow: Option<Vec<char>> = None;
    for c in buf.chars() {
        if let Some(ref mut v) = overflow {
            v.push(c);
        } else if len < 64 {
            stack_chars[len] = c;
            len += 1;
        } else {
            let mut v = Vec::with_capacity(128);
            v.extend_from_slice(&stack_chars);
            v.push(c);
            overflow = Some(v);
        }
    }
    let chars: &[char] = match overflow.as_deref() {
        Some(v) => v,
        None => &stack_chars[..len],
    };

    scratch.clear();
    let mut changed = false;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\u{093F}' {
            let mut j = i + 1;
            while j + 1 < chars.len() && chars[j + 1] == '\u{094D}' {
                j += 2;
            }
            while j > i + 1 && (j == chars.len() || chars[j] == '\u{094D}') {
                j -= 2;
            }
            if j < chars.len() && chars[j] != '\u{094D}' {
                for &c in &chars[i + 1..=j] {
                    scratch.push(c);
                }
                scratch.push('\u{093F}');
                changed = true;
                i = j + 1;
                continue;
            }
        }
        scratch.push(chars[i]);
        i += 1;
    }
    if changed {
        std::mem::swap(buf, scratch);
    }
}

#[inline]
fn replace_literal_in_place(
    buf: &mut String,
    scratch: &mut String,
    needle: &str,
    replacement: &str,
) -> bool {
    let Some(first) = buf.find(needle) else {
        return false;
    };
    scratch.clear();
    let mut last_end = 0usize;
    let mut pos = first;
    loop {
        scratch.push_str(&buf[last_end..pos]);
        scratch.push_str(replacement);
        last_end = pos + needle.len();
        match buf[last_end..].find(needle) {
            Some(next_off) => pos = last_end + next_off,
            None => break,
        }
    }
    scratch.push_str(&buf[last_end..]);
    std::mem::swap(buf, scratch);
    true
}

#[inline]
fn apply_rule_list(
    rules: &[CompiledRule],
    buf: &mut String,
    scratch: &mut String,
    flags: &mut u32,
) {
    for rule in rules {
        if (*flags & rule.required_flags) != rule.required_flags {
            continue;
        }
        match &rule.kind {
            CompiledRuleKind::Literal {
                needle,
                replacement,
            } => {
                if replace_literal_in_place(buf, scratch, needle.as_str(), replacement.as_str()) {
                    *flags |= rule.produced_flags;
                }
            }
            CompiledRuleKind::PrefixLiteral {
                prefix,
                replacement,
            } => {
                if buf.starts_with(prefix.as_str()) {
                    buf.replace_range(..prefix.len(), replacement.as_str());
                    *flags |= rule.produced_flags;
                }
            }
            CompiledRuleKind::ReorderShortI => {
                reorder_short_i_in_place(buf, scratch);
            }
            CompiledRuleKind::Regex {
                pattern,
                replacement,
                adjacency_guard,
            } => {
                let pass_guard = match adjacency_guard {
                    RegexAdjacencyGuard::None => true,
                    RegexAdjacencyGuard::PostMatraBeforeHalant => {
                        has_post_matra_before_halant(buf)
                    }
                    RegexAdjacencyGuard::PostMatraAfterHalant => has_post_matra_after_halant(buf),
                };
                if !pass_guard {
                    continue;
                }
                if let Cow::Owned(next) = pattern.replace_all(buf, replacement.as_str()) {
                    *buf = next;
                    *flags |= rule.produced_flags;
                }
            }
        }
    }
}

fn transcode_word_into(
    word_slice: &str,
    rules: &CompiledFontRules,
    eng: &TranscodeEngine,
    sanitize: bool,
    buf: &mut String,
    scratch: &mut String,
    out: &mut String,
) {
    let mut pre_owned: Cow<'_, str> = Cow::Borrowed(word_slice);
    if !rules.pre_rules.is_empty() {
        let mut pre_buf = word_slice.to_string();
        let mut pre_flags = str_flags(&pre_buf);
        apply_rule_list(&rules.pre_rules, &mut pre_buf, scratch, &mut pre_flags);
        pre_owned = Cow::Owned(pre_buf);
    }
    let word_str: &str = &pre_owned;

    buf.clear();
    let mut flags = 0u32;
    if word_str.is_ascii() {
        for &b in word_str.as_bytes() {
            if let Some(val) = rules.char_map.ascii[b as usize].as_ref() {
                buf.push_str(&val.text);
                flags |= val.flags;
            } else {
                buf.push(b as char);
                flags |= char_flags(b as char);
            }
        }
    } else {
        for ch in word_str.chars() {
            let cp = ch as u32;
            let mapped = if cp < 128 {
                rules.char_map.ascii[cp as usize].as_ref()
            } else {
                rules.char_map.other.get(&ch)
            };
            if let Some(val) = mapped {
                buf.push_str(&val.text);
                flags |= val.flags;
            } else {
                buf.push(ch);
                flags |= char_flags(ch);
            }
        }
    }

    apply_rule_list(&rules.post_rules, buf, scratch, &mut flags);

    if sanitize {
        sanitize_word_in_place(buf, flags, eng);
    }

    out.push_str(buf);
}

fn transcode_normalized_impl(normalized: &str, font: LegacyFont, sanitize: bool) -> String {
    let eng = engine();
    let Some(rules) = eng.fonts.get(&font) else {
        return normalized.to_string();
    };

    let mut out = String::with_capacity(normalized.len() * 3);
    let mut word_buf = String::with_capacity(64);
    let mut scratch_buf = String::with_capacity(64);
    for (tok, is_ws) in SplitWsRuns::new(normalized) {
        if is_ws {
            out.push_str(tok);
        } else {
            transcode_word_into(
                tok,
                rules,
                eng,
                sanitize,
                &mut word_buf,
                &mut scratch_buf,
                &mut out,
            );
        }
    }
    out
}

/// Exact `npttf2utf`-compatible transcoding (with PUA `U+F020..=U+F0FF` recovery).
/// Use this when exact parity with Python `npttf2utf.FontMapper.map_to_unicode` is required.
pub fn transcode_oracle_compat(input: &str, font: LegacyFont) -> String {
    let normalized = normalize_pua_cow(input);
    if !font.is_legacy_nepali() {
        return normalized.into_owned();
    }
    transcode_normalized_impl(&normalized, font, false)
}

/// SIMD-friendly Preeti extended glyph normalization returning `Cow::Borrowed` when the input
/// is pure ASCII (via `str::is_ascii`) or contains none of the 6 target high-byte glyphs.
fn normalize_preeti_extended_glyphs_cow(input: &str) -> Cow<'_, str> {
    if input.is_ascii() {
        return Cow::Borrowed(input);
    }
    if !input
        .chars()
        .any(|c| matches!(c, 'Ð' | 'Ñ' | 'Ç' | '»' | 'è' | 'ö'))
    {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        out.push(match c {
            'Ð' => '–',
            'Ñ' => '—',
            'Ç' => '«',
            '»' => 'ª',
            'è' => 'Ë',
            'ö' => 'ˆ',
            other => other,
        });
    }
    Cow::Owned(out)
}

/// Normalize MacRoman / extended Preeti high-byte glyphs that are missing from `npttf2utf`'s
/// `map.json` when PDFs authored on macOS / Word / LibreOffice use WinAnsi/MacRoman mixes:
/// - `Ð` (`U+00D0`, MacRoman en-dash) -> `–` (`U+2013`)
/// - `Ñ` (`U+00D1`, MacRoman em-dash) -> `—` (`U+2014`)
/// - `Ç` (`U+00C7`, MacRoman `«`) -> `«` (Preeti subjoined `्र`, e.g. `रजिष्ट्रेशन`, `राष्ट्रिय`)
/// - `»` (`U+00BB`, MacRoman `ª`) -> `ª` (Preeti `ङ`, e.g. `उल्लङ्घन`, `बुकिङ`)
/// - `è` (`U+00E8`, Preeti Alt+0232) -> `Ë` (Preeti `ङ्ग`, e.g. `बुकिङ्ग`, `भङ्ग`, `फिनिसिङ्ग`)
/// - `ö` (`U+00F6`, Preeti Alt+0246) -> `ˆ` (Preeti `फ्`, e.g. `आफ्नो`, `आफ्नै`)
pub fn normalize_preeti_extended_glyphs(input: &str) -> String {
    normalize_preeti_extended_glyphs_cow(input).into_owned()
}

fn transcode_pua_normalized(pua: &str, font: LegacyFont) -> String {
    if !font.is_legacy_nepali() {
        return pua.to_string();
    }
    let pre = if matches!(font, LegacyFont::Preeti | LegacyFont::Kanchan) {
        normalize_preeti_extended_glyphs_cow(pua)
    } else {
        Cow::Borrowed(pua)
    };
    transcode_normalized_impl(&pre, font, true)
}

/// Production pure-Rust transcoder: applies PUA normalization, font-scoped MacRoman/extended Preeti
/// normalization, `map.json` rules, and Devanagari syllable AST reordering/sanitization.
pub fn transcode(input: &str, font: LegacyFont) -> String {
    let pua = normalize_pua_cow(input);
    if !font.is_legacy_nepali() {
        return pua.into_owned();
    }
    let pre = if matches!(font, LegacyFont::Preeti | LegacyFont::Kanchan) {
        normalize_preeti_extended_glyphs_cow(&pua)
    } else {
        pua
    };
    transcode_normalized_impl(&pre, font, true)
}

fn transcode_mixed_pua_normalized(normalized: &str, font: LegacyFont) -> String {
    if !font.is_legacy_nepali() || contains_devanagari(normalized) {
        return normalized.to_string();
    }

    let eng = engine();
    let Some(rules) = eng.fonts.get(&font) else {
        return normalized.to_string();
    };
    let normalize_preeti_ext = matches!(font, LegacyFont::Preeti | LegacyFont::Kanchan);

    // Tokenize keeping whitespace intact, then detect English runs vs legacy Nepali tokens.
    let tokens: Vec<(&str, bool)> = SplitWsRuns::new(normalized).collect();
    let is_english_token: Vec<bool> = tokens
        .iter()
        .map(|&(tok, is_ws)| {
            if is_ws {
                false
            } else {
                looks_like_preserved_english_token(tok)
            }
        })
        .collect();

    let mut out = String::with_capacity(normalized.len() * 3);
    let mut word_buf = String::with_capacity(64);
    let mut scratch_buf = String::with_capacity(64);
    for (idx, &(tok, is_ws)) in tokens.iter().enumerate() {
        if is_ws {
            out.push_str(tok);
            continue;
        }
        // Check if this token is English itself, or a short connector like "/" or "-"
        // directly sandwiched between two English tokens (e.g., "Core Capital / Tier-1").
        let prev_en = idx >= 2 && is_english_token[idx - 2];
        let next_en = idx + 2 < tokens.len() && is_english_token[idx + 2];
        let is_connector_between_english =
            prev_en && next_en && matches!(tok, "/" | "-" | "&" | ":" | "vs." | "of" | "to");

        if is_english_token[idx] || is_connector_between_english {
            out.push_str(tok);
        } else {
            let pre = if normalize_preeti_ext {
                normalize_preeti_extended_glyphs_cow(tok)
            } else {
                Cow::Borrowed(tok)
            };
            transcode_word_into(
                &pre,
                rules,
                eng,
                true,
                &mut word_buf,
                &mut scratch_buf,
                &mut out,
            );
        }
    }
    out
}

/// Transcode a text span that may contain mixed legacy Nepali and inline English citations
/// (e.g. `"Writ No. 079-WO-1024"`, `"Core Capital / Tier-1 CAR: 8.50%"`, `"500.25 Sq. M."`),
/// preserving English/numeric segments byte-for-byte while converting Nepali segments.
pub fn transcode_mixed(input: &str, font: LegacyFont) -> String {
    let normalized = normalize_pua_cow(input);
    if !font.is_legacy_nepali() || contains_devanagari(&normalized) {
        return normalized.into_owned();
    }
    transcode_mixed_pua_normalized(&normalized, font)
}

/// Automatically resolve the font via the 3-tier pipeline and transcode the span.
pub fn transcode_span(
    raw_text: &str,
    raw_font_name: &str,
    font_fingerprint: Option<&str>,
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> (String, FontResolution, ConfidenceReport) {
    let normalized = normalize_pua_cow(raw_text);
    let resolution = resolve_font_normalized(
        raw_font_name,
        font_fingerprint,
        &normalized,
        extra_fingerprints,
    );
    let unicode = match resolution.tier {
        FontResolutionTier::HeuristicFallback => {
            transcode_mixed_pua_normalized(&normalized, resolution.font)
        }
        FontResolutionTier::FontNameMatch
        | FontResolutionTier::FingerprintMatch
        | FontResolutionTier::ManualOverride => {
            transcode_pua_normalized(&normalized, resolution.font)
        }
        FontResolutionTier::AlreadyUnicode | FontResolutionTier::PreservedLatin => {
            normalized.into_owned()
        }
    };
    let report = lint_unicode_confidence(&unicode);
    (unicode, resolution, report)
}

#[inline]
fn sanitize_word_in_place(word: &mut String, flags: u32, eng: &TranscodeEngine) {
    // 1. Collapse duplicate halants (`््+` -> `्`) and double subjoined ra (`्र्र` -> `्र`)
    if (flags & FLAG_HALANT) != 0 {
        if word.contains("\u{094D}\u{094D}")
            && let Cow::Owned(next) = eng.dup_halant.replace_all(word, "\u{094D}")
        {
            *word = next;
        }
        while word.contains("\u{094D}\u{0930}\u{094D}\u{0930}") {
            *word = word.replace("\u{094D}\u{0930}\u{094D}\u{0930}", "\u{094D}\u{0930}");
        }
    }

    // 1b, 2, 3, 5: Leading short-i (`ि`) handling.
    // `short_i_cluster` is anchored at `^\u{093F}`, so if the word doesn't start with `ि`,
    // all leading-`ि` steps are guaranteed no-ops.
    if (flags & FLAG_SHORT_I) != 0 && word.starts_with('\u{093F}') {
        // Collapse accidental double leading `िि` -> `ि` before reordering
        while word.starts_with("\u{093F}\u{093F}") {
            word.remove(0);
        }

        // 2. Reorder any remaining `ि` sitting in front of a consonant cluster
        //    (e.g. complex 3-consonant conjuncts where single-pass post-rules stopped early).
        let mut reordered = false;
        while word.starts_with('\u{093F}') {
            match eng.short_i_cluster.replace_all(word, "${1}\u{093F}") {
                Cow::Owned(next) if next != *word => {
                    *word = next;
                    reordered = true;
                }
                _ => break,
            }
        }

        // 3. Re-collapse duplicate halants if any appeared adjacent after reordering
        if reordered
            && (flags & FLAG_HALANT) != 0
            && word.contains("\u{094D}\u{094D}")
            && let Cow::Owned(next) = eng.dup_halant.replace_all(word, "\u{094D}")
        {
            *word = next;
        }

        // 5. Strip any truly orphaned leading `ि` (U+093F) at word start
        //    (cannot attach to any base consonant).
        while word.starts_with('\u{093F}') {
            word.remove(0);
        }
    }

    // 4. Convert Preeti visarga-before-dash (`विवरणः–`) to colon (`विवरण:–`)
    if (flags & FLAG_VISARGA) != 0
        && (word.contains("\u{0903}-")
            || word.contains("\u{0903}–")
            || word.contains("\u{0903}—"))
    {
        *word = word
            .replace("\u{0903}-", ":-")
            .replace("\u{0903}–", ":–")
            .replace("\u{0903}—", ":—");
    }
}

/// Post-pass syllable AST sanitizer guaranteeing structural Devanagari invariants:
/// - No adjacent duplicate halants (`\u{094D}\u{094D}`).
/// - Short *i* matra (`\u{093F}`) reordered across multi-consonant conjuncts.
/// - No leading orphaned `\u{093F}` at word starts.
pub fn sanitize_devanagari_ast(input: &str) -> String {
    let eng = engine();
    let mut out = String::with_capacity(input.len());
    let mut word_buf = String::new();

    for (tok, is_ws) in SplitWsRuns::new(input) {
        if is_ws {
            out.push_str(tok);
            continue;
        }

        let needs_work = tok.starts_with('\u{093F}')
            || tok.contains("\u{094D}\u{094D}")
            || tok.contains("\u{094D}\u{0930}\u{094D}\u{0930}")
            || tok.contains('\u{0903}');
        if !needs_work {
            out.push_str(tok);
            continue;
        }

        word_buf.clear();
        word_buf.push_str(tok);
        sanitize_word_in_place(&mut word_buf, u32::MAX, eng);
        out.push_str(&word_buf);
    }

    out
}

/// Determine whether an unknown-font span is likely legacy Preeti-encoded Nepali
/// versus regular English/numeric text.
pub fn looks_like_legacy_preeti(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || contains_devanagari(trimmed) {
        return false;
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }

    let mut preeti_score: i32 = 0;
    let mut english_score: i32 = 0;

    for tok in &tokens {
        if looks_like_preserved_english_token(tok) {
            english_score += 2;
        }
        // Signature Preeti punctuation embedded inside words: ], }, {, \, |, ;, [, ', "
        let chars: Vec<char> = tok.chars().collect();
        let has_internal_preeti_punct = chars.iter().enumerate().any(|(i, &c)| {
            matches!(c, ']' | '}' | '{' | '\\' | '|' | '[' | '´' | '«' | 'å' | '¿')
                || (c == ';' && i < chars.len().saturating_sub(1))
                || (c == '/' && i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase())
                || (c == '0' && i + 1 < chars.len() && chars[i + 1] == 'f')
                || (c == '\'' && i > 0 && chars[i - 1].is_ascii_alphabetic())
        });
        if has_internal_preeti_punct {
            preeti_score += 3;
        }
        // Common Preeti syllables: `sf`, `g]`, `kfn`, `xf]`, `x?`, `df`, `sf]`, `nfO{`, `af6`
        if tok.contains("sf]")
            || tok.contains("g]")
            || tok.contains("x?")
            || tok.contains("nfO{")
            || tok.contains("af6")
            || tok.contains("df")
            || tok.contains(";/sf/")
            || tok.contains("k|")
            || tok.contains("lj")
            || tok.contains("l;")
            || tok.contains("If")
            || tok.contains("0f")
        {
            preeti_score += 2;
        }
    }

    preeti_score > english_score && preeti_score >= 3
}

/// Heuristic deciding whether a single whitespace-delimited token is an inline English word,
/// legal/financial citation, acronym, or Arabic number that MUST be preserved verbatim.
pub fn looks_like_preserved_english_token(tok: &str) -> bool {
    let trimmed = tok.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | ':' | '"' | '\''));
    if trimmed.is_empty() {
        return false;
    }

    // Never classify tokens with strong Preeti-only internal punctuation as English
    if trimmed
        .chars()
        .any(|c| matches!(c, ']' | '}' | '{' | '\\' | '|' | '[' | '´' | '«' | 'å' | '¿'))
    {
        return false;
    }

    // Pure Arabic numbers, decimals, percentages, currency, and hyphenated docket IDs
    // e.g. "079-WO-1024", "8.50%", "500.25", "Tier-1", "2024-07-30", "NFRS", "CAR"
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    let all_ascii_alnum_punct = trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '%' | '/' | ':' | ',' | '+' | '#')
    });
    if has_digit && all_ascii_alnum_punct {
        // Guard against Preeti `0f` (ण), `1` (ज्ञ), `2`-`9` followed by Preeti consonant clusters
        // Real citations/numbers either start with a digit followed by digit/punct/uppercase
        // (e.g., "079-WO-1024", "8.50%", "500.25", "9") or have uppercase prefix ("Tier-1", "ISO-9001").
        let has_preeti_digit_lowercase = trimmed
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_digit() && w[1].is_ascii_lowercase());
        if !has_preeti_digit_lowercase {
            return true;
        }
    }

    // URLs and emails
    if trimmed.contains("://") || trimmed.contains('@') || trimmed.starts_with("www.") {
        return true;
    }

    // Acronyms (2+ uppercase ASCII letters, optionally ending with '.', ':', etc.)
    // e.g., "CAR", "CAR:", "NFRS", "NRB", "PDF", "WO", "USD", "NPR", "VAT", "BS", "AD"
    let alpha_only: String = trimmed.chars().filter(|c| c.is_ascii_alphabetic()).collect();
    if alpha_only.len() >= 2
        && alpha_only.chars().all(|c| c.is_ascii_uppercase())
        && trimmed
            .chars()
            .all(|c| c.is_ascii_uppercase() || matches!(c, '.' | ':' | '-' | '/'))
    {
        // Guard against Preeti half-letter clusters (which almost always end in lowercase or `f`)
        if !matches!(alpha_only.as_str(), "IF" | "OF" | "SF") || alpha_only.len() >= 3 {
            return true;
        }
    }

    // Common English legal/financial/measurement words and Title-Case English words
    // e.g., "Writ", "No.", "Core", "Capital", "Tier-1", "Sq.", "M.", "Act", "Rule", "Section",
    // "Article", "Schedule", "Bank", "Nepal", "Supreme", "Court", "Notice", "Date", "Page",
    // "Ltd.", "Pvt.", "Rs.", "USD", "Total", "Rate", "Ratio", "Annex"
    if matches!(
        trimmed,
        "No."
            | "Sq."
            | "M."
            | "Ft."
            | "Rs."
            | "Dr."
            | "Mr."
            | "Mrs."
            | "Ms."
            | "vs."
            | "Ltd."
            | "Pvt."
            | "Inc."
            | "Co."
            | "Vol."
            | "Sec."
            | "Art."
            | "Ref."
            | "Tel."
            | "Fax."
            | "etc."
            | "e.g."
            | "i.e."
    ) {
        return true;
    }

    // Title-Case English words: starts with uppercase ASCII, followed by 2+ lowercase ASCII
    // with standard English vowel/consonant distribution (excludes Preeti patterns like `ZjLs[lt`, `If]q`).
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || *b == b'.' || *b == b'-')
    {
        let lower_part: String = trimmed
            .chars()
            .skip(1)
            .filter(|c| c.is_ascii_lowercase())
            .collect();
        let has_english_vowel = lower_part
            .chars()
            .any(|c| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y'));
        // Preeti title-case tokens almost always have `f` right after uppercase (like `If` = क्ष,
        // `Sf`, `Af`, `Kf`, `Gf`, `Df`, `Nf`) or end in `f` without normal English vowel structure.
        let looks_like_preeti_half_plus_aa =
            lower_part.starts_with('f') && !trimmed.starts_with("Of") && !trimmed.starts_with("Af");
        if has_english_vowel && !looks_like_preeti_half_plus_aa {
            return true;
        }
    }

    false
}

#[inline]
fn is_thrash_latin(c: char) -> bool {
    c.is_ascii_alphabetic()
        || (('\u{00A1}'..='\u{00FF}').contains(&c) && !matches!(c, '°' | '±' | '×' | '·'))
}

#[inline]
fn is_vowel_matra(c: char) -> bool {
    ('\u{093E}'..='\u{094C}').contains(&c)
}

/// Lint a transcoded UTF-8 Devanagari string for conversion defects and return a `ConfidenceReport`
/// used to prioritize blocks for `/arena` review or Vision OCR comparison.
pub fn lint_unicode_confidence(text: &str) -> ConfidenceReport {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ConfidenceReport {
            score: 0.0,
            issues: vec![ConfidenceIssue {
                kind: ConfidenceIssueKind::EmptyOutput,
                message: "Empty transcoded block".to_string(),
                penalty: 1.0,
            }],
            needs_review: true,
        };
    }

    let mut pua_count = 0usize;
    let mut unresolved_cid_count = 0usize;
    let mut has_dup_halant = false;
    let mut orphaned_matra_count = 0usize;
    let mut thrash_count = 0usize;
    let mut structural_defect_count = 0usize;
    let mut has_dev = false;
    let mut non_ws_count = 0usize;
    let mut suspicious_count = 0usize;

    let mut prev_any: Option<char> = None;
    let mut prev_in_word: Option<(char, bool, bool, bool)> = None; // (char, is_dev, is_lat, is_matra)

    for c in trimmed.chars() {
        if ('\u{E000}'..='\u{F8FF}').contains(&c) {
            pua_count += 1;
        }
        if c == '\u{FFFD}' {
            unresolved_cid_count += 1;
        }
        if prev_any == Some('\u{094D}') && c == '\u{094D}' {
            has_dup_halant = true;
        }
        prev_any = Some(c);

        if c.is_whitespace() {
            prev_in_word = None;
            continue;
        }

        non_ws_count += 1;
        let c_dev = is_devanagari(c);
        if c_dev {
            has_dev = true;
        }
        let c_lat = !c_dev && is_thrash_latin(c);
        let c_matra = c_dev && is_vowel_matra(c);

        if matches!(
            c,
            '{' | '}' | '[' | ']' | '\\' | '|' | '~' | '`' | '^' | '´' | '«' | 'å' | '¿'
        ) {
            suspicious_count += 1;
        }

        match prev_in_word {
            None => {
                if c_dev && is_devanagari_dependent_sign(c) {
                    orphaned_matra_count += 1;
                }
            }
            Some((prev_c, a_dev, a_lat, a_matra)) => {
                if (a_dev && c_lat) || (a_lat && c_dev) {
                    thrash_count += 1;
                }
                if (prev_c == '\u{094D}' && c_matra) || (a_matra && c_matra) {
                    structural_defect_count += 1;
                }
            }
        }
        prev_in_word = Some((c, c_dev, c_lat, c_matra));
    }

    let mut issues = Vec::new();
    let mut penalty: f32 = 0.0;

    // 1. Unresolved Private Use Area characters
    if pua_count > 0 {
        let p = (0.35 * pua_count as f32).min(0.7);
        penalty += p;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::UnresolvedPua,
            message: format!("Found {pua_count} unresolved PUA codepoint(s)"),
            penalty: p,
        });
    }

    // 1b. Unresolved Type0 CID glyphs (`\u{FFFD}`) from missing or broken `/ToUnicode` CMaps
    if unresolved_cid_count > 0 {
        let p = (0.35 * unresolved_cid_count as f32).min(0.75);
        penalty += p;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::UnresolvedCid,
            message: format!(
                "Found {unresolved_cid_count} unresolved Type0 CID glyph(s) (missing or broken /ToUnicode CMap)"
            ),
            penalty: p,
        });
    }

    // 2. Duplicate halants (`््`)
    if has_dup_halant {
        penalty += 0.25;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::DuplicateHalant,
            message: "Adjacent duplicate halant (\\u{094D}\\u{094D}) detected".to_string(),
            penalty: 0.25,
        });
    }

    // 3. Orphaned dependent vowel signs / matras at word start
    if orphaned_matra_count > 0 {
        let p = (0.20 * orphaned_matra_count as f32).min(0.6);
        penalty += p;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::OrphanedMatra,
            message: format!(
                "Found {orphaned_matra_count} word(s) starting with an orphaned Devanagari matra/sign"
            ),
            penalty: p,
        });
    }

    // 4. Mid-word Latin / Latin-1 Supplement / Devanagari script thrashing & stacked matras
    if thrash_count > 0 {
        let p = (0.20 * thrash_count as f32).min(0.5);
        penalty += p;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::ScriptThrashing,
            message: format!("Found {thrash_count} mid-word Devanagari/Latin script transition(s)"),
            penalty: p,
        });
    }
    if structural_defect_count > 0 {
        let p = (0.22 * structural_defect_count as f32).min(0.55);
        penalty += p;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::OrphanedMatra,
            message: format!(
                "Found {structural_defect_count} invalid halant+matra or stacked matra sequence(s)"
            ),
            penalty: p,
        });
    }

    // 5. Suspiciously high unmapped legacy symbol ratio inside Devanagari text
    if has_dev {
        let ratio = suspicious_count as f32 / non_ws_count.max(1) as f32;
        if suspicious_count > 0 && ratio >= 0.04 {
            let p = (ratio * 2.5).min(0.55);
            penalty += p;
            issues.push(ConfidenceIssue {
                kind: ConfidenceIssueKind::HighUnmappedRatio,
                message: format!(
                    "Suspicious unmapped legacy symbol ratio ({:.1}%, {suspicious_count} char(s))",
                    ratio * 100.0
                ),
                penalty: p,
            });
        }
    }

    let score = (1.0 - penalty).clamp(0.0, 1.0);
    let needs_review = score < 0.85 || !issues.is_empty();
    ConfidenceReport {
        score,
        issues,
        needs_review,
    }
}

/// SIMD-accelerated check for any Devanagari Unicode codepoint (`U+0900..=U+097F`).
/// In valid UTF-8, `U+0900..=U+097F` corresponds exactly to 3-byte sequences `0xE0 (0xA4|0xA5) 0x80..=0xBF`.
pub fn contains_devanagari(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while let Some(offset) = memchr::memchr(0xE0, &bytes[i..]) {
        let pos = i + offset;
        if pos + 1 < bytes.len() && matches!(bytes[pos + 1], 0xA4 | 0xA5) {
            return true;
        }
        i = pos + 1;
    }
    false
}

pub fn is_devanagari(c: char) -> bool {
    ('\u{0900}'..='\u{097F}').contains(&c)
}

fn is_devanagari_dependent_sign(c: char) -> bool {
    matches!(
        c,
        '\u{0901}'..='\u{0903}'
            | '\u{093E}'..='\u{094D}'
            | '\u{0951}'..='\u{0957}'
            | '\u{0962}'..='\u{0963}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pua_shift_recovery() {
        // Preeti `g]kfn` shifted by +0xF000
        let shifted: String = "g]kfn"
            .chars()
            .map(|c| char::from_u32(c as u32 + 0xF000).unwrap())
            .collect();
        assert_eq!(normalize_pua(&shifted), "g]kfn");
        assert_eq!(transcode(&shifted, LegacyFont::Preeti), "नेपाल");
    }

    #[test]
    fn contains_devanagari_simd_matches_char_scan() {
        assert!(!contains_devanagari(""));
        assert!(!contains_devanagari("Writ No. 079-WO-1024 g]kfn ;/sf/"));
        assert!(!contains_devanagari("\u{08FF}\u{0980}\u{0A00}hello"));
        assert!(contains_devanagari("\u{0900}"));
        assert!(contains_devanagari("\u{097F}"));
        assert!(contains_devanagari("prefix नेपाल suffix"));
        assert!(contains_devanagari("\u{08FF}नेपाल"));
    }

    #[test]
    fn subset_prefix_stripping_and_resolution() {
        assert_eq!(strip_subset_prefix("ABCDEF+Preeti-Bold"), "Preeti-Bold");
        let res = resolve_font("ABCDEF+Preeti", None, "g]kfn", None);
        assert_eq!(res.font, LegacyFont::Preeti);
        assert_eq!(res.tier, FontResolutionTier::FontNameMatch);

        let en = resolve_font("F1", None, "Writ No. 079-WO-1024", None);
        assert_eq!(en.font, LegacyFont::Latin);
        assert_eq!(en.tier, FontResolutionTier::PreservedLatin);

        let heur = resolve_font("F1", None, "g]kfn ;/sf/sf] lg0f{o", None);
        assert_eq!(heur.font, LegacyFont::Preeti);
        assert_eq!(heur.tier, FontResolutionTier::HeuristicFallback);
    }

    #[test]
    fn fingerprint_resolution_overrides_obfuscated_font() {
        let fp = compute_font_fingerprint("TrueType", "F1", Some(32), Some(126), &[500, 600], None);
        let mut extra = HashMap::new();
        extra.insert(fp.clone(), LegacyFont::Kantipur);
        let res = resolve_font("F1", Some(&fp), "hello", Some(&extra));
        assert_eq!(res.font, LegacyFont::Kantipur);
        assert_eq!(res.tier, FontResolutionTier::FingerprintMatch);
    }

    #[test]
    fn confidence_linter_flags_defects() {
        let good = lint_unicode_confidence("नेपाल सरकारको निर्णय");
        assert!(good.score >= 0.99);
        assert!(!good.needs_review);

        let bad_matra = lint_unicode_confidence("नेपाल ि सरकार");
        assert!(bad_matra.needs_review);
        assert!(
            bad_matra
                .issues
                .iter()
                .any(|i| i.kind == ConfidenceIssueKind::OrphanedMatra)
        );

        let bad_thrash = lint_unicode_confidence("नेaपाल");
        assert!(bad_thrash.needs_review);
        assert!(
            bad_thrash
                .issues
                .iter()
                .any(|i| i.kind == ConfidenceIssueKind::ScriptThrashing)
        );

        let bad_pua = lint_unicode_confidence("नेपाल\u{F067}");
        assert!(bad_pua.needs_review);
        assert!(
            bad_pua
                .issues
                .iter()
                .any(|i| i.kind == ConfidenceIssueKind::UnresolvedPua)
        );

        let bad_cid = lint_unicode_confidence("नेपाल\u{FFFD}सरकार");
        assert!(bad_cid.needs_review);
        assert!(bad_cid.score < 0.85);
        assert!(
            bad_cid
                .issues
                .iter()
                .any(|i| i.kind == ConfidenceIssueKind::UnresolvedCid)
        );
    }
}
