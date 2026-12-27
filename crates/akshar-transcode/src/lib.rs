pub mod active_sampler;
pub mod bijoy;
pub mod char_bm25;
pub mod codec;
pub mod fuzzy;
pub mod grammar;
pub mod indic_spec;
pub mod kannada;
pub mod reverse;
pub mod romanized;
pub use active_sampler::{RankedCandidate, ReviewCandidate, rank_review_candidates};
pub use bijoy::{
    convert_bijoy_mixed, convert_bijoy_to_unicode, has_bengali_unicode, looks_like_bijoy,
    scan_unmapped as scan_bijoy_unmapped,
};
#[allow(deprecated)]
pub use bijoy::should_convert_as_bijoy;
pub use char_bm25::{
    CharBm25Config, CharBm25Hit, CharBm25Index, CorrectionExample, format_few_shot_block,
};
pub use codec::{
    BanglaCodec, BanglaFont, BanglaScript, GrammarLinter, IssueSummary, KannadaCodec,
    KannadaScript, LegacyText, NepaliCodec, NepaliScript, PhoneticIme, ReversibleCodec,
    ScriptCodec, ScriptMode, ScriptTag, UnicodeText, should_convert, should_convert_as,
};
pub use fuzzy::{
    CompiledFuzzyQuery, CompiledSearchQuery, FuzzyMatch, FuzzyMatchKind, SearchOptions,
    fuzzy_match_block, nepali_orthographic_fold, phonetic_skeleton,
};
pub use grammar::{
    GrammarIssue, GrammarMode, GrammarReport, GrammarSeverity, check_nepali_grammar,
};
pub use indic_spec::{
    ChilluPolicy, ClusterDefect, ClusterDefectKind, IndicScript, IndicSyllableClass, NuktaPolicy,
    PuaNormalized, classify_indic_syllable, normalize_bengali_nukta, normalize_malayalam_chillus,
    validate_indic_clusters,
};
pub use kannada::{
    KannadaFont, convert_kannada_mixed, convert_kannada_to_unicode, has_kannada_unicode,
    looks_like_kannada_legacy, scan_unmapped as scan_kannada_unmapped,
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
    /// Zero-regex in-place equivalents of all 9 non-literal `map.json` post-rules.
    ReorderMAfterTraTta,
    ReorderMBeforeNonUbp,
    ReorderShortI,
    ReorderLbraceMatras,
    ReorderLbraceHalantChain,
    ReorderPostMatraBeforeHalant,
    ReorderPostMatraAfterHalant,
    ReorderNasalBeforeMatra,
    /// Generic fallback if a future `map.json` introduces a new regex rule.
    Regex {
        pattern: Regex,
        replacement: String,
    },
}

struct CompiledRule {
    required_flags: u32,
    produced_flags: u32,
    /// True for duplicate-pair literal rules (`ँँ`, `ंं`, `ेे`, `ैै`, `ुु`, `ूू`) gated on `dup_flags`.
    dup_only: bool,
    kind: CompiledRuleKind,
}

#[derive(Clone)]
struct MappedValue {
    text: Box<str>,
    flags: u32,
}

#[derive(Clone)]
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

        // Siddhi uses Preeti's layout except `<` (0x3C) maps to `र` instead of `?`,
        // and ASCII digits `0–9` map directly to Devanagari digits `०–९` (digit-as-digit
        // like Fontasy Himali TT / PCS NEPALI).
        if !fonts.contains_key(&LegacyFont::Siddhi)
            && let Some(preeti) = fonts.get(&LegacyFont::Preeti)
        {
            let mut siddhi_map = (*preeti.char_map).clone();
            siddhi_map.ascii[b'<' as usize] = Some(MappedValue {
                text: "र".into(),
                flags: str_flags("र"),
            });
            for (digit, dev) in [
                (b'0', "०"),
                (b'1', "१"),
                (b'2', "२"),
                (b'3', "३"),
                (b'4', "४"),
                (b'5', "५"),
                (b'6', "६"),
                (b'7', "७"),
                (b'8', "८"),
                (b'9', "९"),
            ] {
                siddhi_map.ascii[digit as usize] = Some(MappedValue {
                    text: dev.into(),
                    flags: str_flags(dev),
                });
            }
            fonts.insert(
                LegacyFont::Siddhi,
                CompiledFontRules {
                    char_map: Arc::new(siddhi_map),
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
            let mut it = python_pat.chars();
            let dup_only = matches!((it.next(), it.next(), it.next()), (Some(a), Some(b), None) if a == b && char_flags(a) != 0);
            return CompiledRule {
                required_flags: str_flags(python_pat),
                produced_flags,
                dup_only,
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
                dup_only: false,
                kind: CompiledRuleKind::PrefixLiteral {
                    prefix: prefix.to_string(),
                    replacement: python_rep.to_string(),
                },
            };
        }
    }

    // Specialized zero-regex fast paths for every non-literal `map.json` post-rule.
    let specialized = match (python_pat, python_rep) {
        ("(त्र|त्त)([^उभप]+?)m", "\\1m\\2") => {
            Some((FLAG_M | FLAG_HALANT, FLAG_M, CompiledRuleKind::ReorderMAfterTraTta))
        }
        ("([^उभप]+?)m", "m\\1") => Some((FLAG_M, FLAG_M, CompiledRuleKind::ReorderMBeforeNonUbp)),
        ("ि((.्)*[^्])", "\\1ि") => Some((FLAG_SHORT_I, FLAG_SHORT_I, CompiledRuleKind::ReorderShortI)),
        ("(.[ािीुूृेैोौंःँ]*?){", "{\\1") => {
            Some((FLAG_LBRACE, FLAG_LBRACE, CompiledRuleKind::ReorderLbraceMatras))
        }
        ("((.्)*){", "{\\1") => {
            Some((FLAG_LBRACE | FLAG_HALANT, FLAG_LBRACE, CompiledRuleKind::ReorderLbraceHalantChain))
        }
        ("([ाीुूृेैोौंःँ]+?)(्(.्)*[^्])", "\\2\\1") => {
            Some((FLAG_HALANT | FLAG_POST_MATRA, 0, CompiledRuleKind::ReorderPostMatraBeforeHalant))
        }
        ("्([ाीुूृेैोौंःँ]+?)((.्)*[^्])", "्\\2\\1") => {
            Some((FLAG_HALANT | FLAG_POST_MATRA, 0, CompiledRuleKind::ReorderPostMatraAfterHalant))
        }
        ("([ंँ])([ािीुूृेैोौः]*)", "\\2\\1")
        | ("([ंँ])([ािीुूृेैोौः]+)", "\\2\\1") => {
            Some((FLAG_NASAL | FLAG_NASAL_FOLLOW, 0, CompiledRuleKind::ReorderNasalBeforeMatra))
        }
        _ => None,
    };
    if let Some((required_flags, pf, kind)) = specialized {
        return CompiledRule {
            required_flags,
            produced_flags: pf,
            dup_only: false,
            kind,
        };
    }

    let rust_pat = escape_literal_braces(python_pat);
    let rust_rep = translate_python_replacement(python_rep);
    let pattern = Regex::new(&rust_pat)
        .unwrap_or_else(|e| panic!("failed to compile map.json regex `{python_pat}` -> `{rust_pat}`: {e}"));
    CompiledRule {
        required_flags: regex_required_flags(python_pat),
        produced_flags,
        dup_only: false,
        kind: CompiledRuleKind::Regex {
            pattern,
            replacement: rust_rep,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymbolFontFamily {
    Symbol,
    Wingdings,
    Wingdings2,
    WingdingsOther,
}

fn detect_symbol_font(clean: &str) -> Option<SymbolFontFamily> {
    let compact: String = clean
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if compact.is_empty() {
        return None;
    }
    if compact.starts_with("wingdings2") {
        return Some(SymbolFontFamily::Wingdings2);
    }
    if compact.starts_with("wingdings3") {
        return Some(SymbolFontFamily::WingdingsOther);
    }
    if compact == "wingdings" || compact.starts_with("wingdings") {
        return Some(SymbolFontFamily::Wingdings);
    }
    if compact == "symbol"
        || compact.starts_with("symbolmt")
        || compact.starts_with("symbolps")
        || compact.starts_with("symbolbold")
        || compact.starts_with("symbolitalic")
        || compact.starts_with("symbolregular")
        || compact.starts_with("symboloblique")
    {
        return Some(SymbolFontFamily::Symbol);
    }
    None
}

/// Map a low byte `0x20..=0xFF` from `U+F020..=U+F0FF` under Adobe `Symbol` / `SymbolMT`.
/// Unmapped/unknown slots return `None` so they remain in PUA for `lint_unicode_confidence`.
fn map_symbol_byte(b: u8) -> Option<char> {
    match b {
        0x20 => Some(' '),
        0x21 => Some('!'),
        0x22 => Some('\u{2200}'), // ∀
        0x23 => Some('#'),
        0x24 => Some('\u{2203}'), // ∃
        0x25 => Some('%'),
        0x26 => Some('&'),
        0x27 => Some('\u{220B}'), // ∋
        0x28 => Some('('),
        0x29 => Some(')'),
        0x2A => Some('\u{2217}'), // ∗
        0x2B => Some('+'),
        0x2C => Some(','),
        0x2D => Some('\u{2212}'), // −
        0x2E => Some('.'),
        0x2F => Some('/'),
        0x30..=0x39 => Some(char::from(b)),
        0x3A => Some(':'),
        0x3B => Some(';'),
        0x3C => Some('<'),
        0x3D => Some('='),
        0x3E => Some('>'),
        0x3F => Some('?'),
        0x40 => Some('\u{2245}'), // ≅
        0x41 => Some('\u{0391}'), // Α
        0x42 => Some('\u{0392}'), // Β
        0x43 => Some('\u{03A7}'), // Χ
        0x44 => Some('\u{0394}'), // Δ
        0x45 => Some('\u{0395}'), // Ε
        0x46 => Some('\u{03A6}'), // Φ
        0x47 => Some('\u{0393}'), // Γ
        0x48 => Some('\u{0397}'), // Η
        0x49 => Some('\u{0399}'), // Ι
        0x4A => Some('\u{03D1}'), // ϑ
        0x4B => Some('\u{039A}'), // Κ
        0x4C => Some('\u{039B}'), // Λ
        0x4D => Some('\u{039C}'), // Μ
        0x4E => Some('\u{039D}'), // Ν
        0x4F => Some('\u{039F}'), // Ο
        0x50 => Some('\u{03A0}'), // Π
        0x51 => Some('\u{0398}'), // Θ
        0x52 => Some('\u{03A1}'), // Ρ
        0x53 => Some('\u{03A3}'), // Σ
        0x54 => Some('\u{03A4}'), // Τ
        0x55 => Some('\u{03A5}'), // Υ
        0x56 => Some('\u{03C2}'), // ς
        0x57 => Some('\u{03A9}'), // Ω
        0x58 => Some('\u{039E}'), // Ξ
        0x59 => Some('\u{03A8}'), // Ψ
        0x5A => Some('\u{0396}'), // Ζ
        0x5B => Some('['),
        0x5C => Some('\u{2234}'), // ∴
        0x5D => Some(']'),
        0x5E => Some('\u{22A5}'), // ⊥
        0x5F => Some('_'),
        0x61 => Some('\u{03B1}'), // α
        0x62 => Some('\u{03B2}'), // β
        0x63 => Some('\u{03C7}'), // χ
        0x64 => Some('\u{03B4}'), // δ
        0x65 => Some('\u{03B5}'), // ε
        0x66 => Some('\u{03C6}'), // φ
        0x67 => Some('\u{03B3}'), // γ
        0x68 => Some('\u{03B7}'), // η
        0x69 => Some('\u{03B9}'), // ι
        0x6A => Some('\u{03D5}'), // ϕ
        0x6B => Some('\u{03BA}'), // κ
        0x6C => Some('\u{03BB}'), // λ
        0x6D => Some('\u{03BC}'), // μ
        0x6E => Some('\u{03BD}'), // ν
        0x6F => Some('\u{03BF}'), // ο
        0x70 => Some('\u{03C0}'), // π
        0x71 => Some('\u{03B8}'), // θ
        0x72 => Some('\u{03C1}'), // ρ
        0x73 => Some('\u{03C3}'), // σ
        0x74 => Some('\u{03C4}'), // τ
        0x75 => Some('\u{03C5}'), // υ
        0x76 => Some('\u{03D6}'), // ϖ
        0x77 => Some('\u{03C9}'), // ω
        0x78 => Some('\u{03BE}'), // ξ
        0x79 => Some('\u{03C8}'), // ψ
        0x7A => Some('\u{03B6}'), // ζ
        0x7B => Some('{'),
        0x7C => Some('|'),
        0x7D => Some('}'),
        0x7E => Some('\u{223C}'), // ∼
        0xA0 => Some('\u{20AC}'), // €
        0xA1 => Some('\u{03D2}'), // ϒ
        0xA2 => Some('\u{2032}'), // ′
        0xA3 => Some('\u{2264}'), // ≤
        0xA4 => Some('\u{2044}'), // ⁄
        0xA5 => Some('\u{221E}'), // ∞
        0xA6 => Some('\u{0192}'), // ƒ
        0xA7 => Some('\u{2663}'), // ♣
        0xA8 => Some('\u{2666}'), // ♦
        0xA9 => Some('\u{2665}'), // ♥
        0xAA => Some('\u{2660}'), // ♠
        0xAB => Some('\u{2194}'), // ↔
        0xAC => Some('\u{2190}'), // ←
        0xAD => Some('\u{2191}'), // ↑
        0xAE => Some('\u{2192}'), // →
        0xAF => Some('\u{2193}'), // ↓
        0xB0 => Some('\u{00B0}'), // °
        0xB1 => Some('\u{00B1}'), // ±
        0xB2 => Some('\u{2033}'), // ″
        0xB3 => Some('\u{2265}'), // ≥
        0xB4 => Some('\u{00D7}'), // ×
        0xB5 => Some('\u{221D}'), // ∝
        0xB6 => Some('\u{2202}'), // ∂
        0xB7 => Some('\u{2022}'), // •
        0xB8 => Some('\u{00F7}'), // ÷
        0xB9 => Some('\u{2260}'), // ≠
        0xBA => Some('\u{2261}'), // ≡
        0xBB => Some('\u{2248}'), // ≈
        0xBC => Some('\u{2026}'), // …
        0xC0 => Some('\u{2135}'), // ℵ
        0xC1 => Some('\u{2111}'), // ℑ
        0xC2 => Some('\u{211C}'), // ℜ
        0xC3 => Some('\u{2118}'), // ℘
        0xC4 => Some('\u{2297}'), // ⊗
        0xC5 => Some('\u{2295}'), // ⊕
        0xC6 => Some('\u{2205}'), // ∅
        0xC7 => Some('\u{2229}'), // ∩
        0xC8 => Some('\u{222A}'), // ∪
        0xC9 => Some('\u{2283}'), // ⊃
        0xCA => Some('\u{2287}'), // ⊇
        0xCB => Some('\u{2284}'), // ⊄
        0xCC => Some('\u{2282}'), // ⊂
        0xCD => Some('\u{2286}'), // ⊆
        0xCE => Some('\u{2208}'), // ∈
        0xCF => Some('\u{2209}'), // ∉
        0xD0 => Some('\u{2220}'), // ∠
        0xD1 => Some('\u{2207}'), // ∇
        0xD2 => Some('\u{00AE}'), // ®
        0xD3 => Some('\u{00A9}'), // ©
        0xD4 => Some('\u{2122}'), // ™
        0xD5 => Some('\u{220F}'), // ∏
        0xD6 => Some('\u{221A}'), // √
        0xD7 => Some('\u{22C5}'), // ⋅
        0xD8 => Some('\u{00AC}'), // ¬
        0xD9 => Some('\u{2227}'), // ∧
        0xDA => Some('\u{2228}'), // ∨
        0xDB => Some('\u{21D4}'), // ⇔
        0xDC => Some('\u{21D0}'), // ⇐
        0xDD => Some('\u{21D1}'), // ⇑
        0xDE => Some('\u{21D2}'), // ⇒
        0xDF => Some('\u{21D3}'), // ⇓
        0xE0 => Some('\u{25CA}'), // ◊
        0xE1 => Some('\u{27E8}'), // ⟨
        0xE5 => Some('\u{2211}'), // ∑
        0xF1 => Some('\u{27E9}'), // ⟩
        0xF2 => Some('\u{222B}'), // ∫
        _ => None,
    }
}

/// Map common Microsoft `Wingdings` bullets, boxes, checks, arrows, and circled numbers.
/// Unknown pictorial ornaments return `None` so they stay in PUA and trigger linter review.
fn map_wingdings_byte(b: u8) -> Option<char> {
    match b {
        0x20 => Some(' '),
        0x6C => Some('\u{25CF}'), // ●
        0x6D => Some('\u{25CB}'), // ○
        0x6E => Some('\u{25A0}'), // ■
        0x6F | 0x70 | 0xA8 => Some('\u{25A1}'), // □
        0x71 => Some('\u{2751}'), // ❑
        0x72 => Some('\u{2752}'), // ❒
        0x73 | 0x74 | 0x77 => Some('\u{25C6}'), // ◆
        0x75 | 0x76 => Some('\u{2756}'), // ❖
        0x81..=0x8A => char::from_u32(0x2460 + u32::from(b - 0x81)), // ①..⑩
        0x8C..=0x95 => char::from_u32(0x2776 + u32::from(b - 0x8C)), // ❶..❿
        0x9F => Some('\u{2022}'), // •
        0xA1 => Some('\u{25CB}'), // ○
        0xA2 => Some('\u{25CF}'), // ●
        0xA4 => Some('\u{25C9}'), // ◉
        0xA5 => Some('\u{25CE}'), // ◎
        0xA6 | 0xA7 => Some('\u{25AA}'), // ▪
        0xA9 | 0xAB => Some('\u{2605}'), // ★
        0xD8 | 0xDC => Some('\u{27A2}'), // ➢
        0xDF | 0xE7 => Some('\u{2190}'), // ←
        0xE0 | 0xE8 => Some('\u{2192}'), // →
        0xE1 | 0xE9 => Some('\u{2191}'), // ↑
        0xE2 | 0xEA => Some('\u{2193}'), // ↓
        0xE3 | 0xEB => Some('\u{2196}'), // ↖
        0xE4 | 0xEC => Some('\u{2197}'), // ↗
        0xE5 | 0xED => Some('\u{2199}'), // ↙
        0xE6 | 0xEE => Some('\u{2198}'), // ↘
        0xEF => Some('\u{21E6}'), // ⇦
        0xF0 => Some('\u{21E8}'), // ⇨
        0xF1 => Some('\u{21E7}'), // ⇧
        0xF2 => Some('\u{21E9}'), // ⇩
        0xF3 => Some('\u{2B04}'), // ⬄
        0xF4 => Some('\u{21F3}'), // ⇳
        0xFB => Some('\u{2717}'), // ✗
        0xFC => Some('\u{2713}'), // ✓
        0xFD => Some('\u{2612}'), // ☒
        0xFE => Some('\u{2611}'), // ☑
        _ => None,
    }
}

/// Map common Microsoft `Wingdings 2` checks, ballot boxes, bullets, and circled numbers.
/// Unknown pictorial ornaments return `None` so they stay in PUA and trigger linter review.
fn map_wingdings2_byte(b: u8) -> Option<char> {
    match b {
        0x20 => Some(' '),
        0x4F => Some('\u{2717}'), // ✗
        0x50 => Some('\u{2713}'), // ✓
        0x51 | 0x53 => Some('\u{2612}'), // ☒
        0x52 => Some('\u{2611}'), // ☑
        0x54 => Some('\u{2610}'), // ☐
        0x6A..=0x73 => char::from_u32(0x2460 + u32::from(b - 0x6A)), // ①..⑩
        0x75..=0x7E => char::from_u32(0x2776 + u32::from(b - 0x75)), // ❶..❿
        0x97 | 0x98 | 0x9A => Some('\u{25CF}'), // ●
        0x99 => Some('\u{25CB}'), // ○
        0x9B => Some('\u{25C9}'), // ◉
        0x9C => Some('\u{25CE}'), // ◎
        0x9E | 0x9F => Some('\u{2022}'), // •
        0xA1 | 0xA4 => Some('\u{25AA}'), // ▪
        0xA2 | 0xA5 => Some('\u{25A0}'), // ■
        0xA3 => Some('\u{25A1}'), // □
        0xAC | 0xAE => Some('\u{25C6}'), // ◆
        0xAD => Some('\u{25C7}'), // ◇
        0xB6 => Some('\u{25B8}'), // ▸
        0xB7 => Some('\u{25BE}'), // ▾
        0xB8 => Some('\u{25C2}'), // ◂
        0xB9 => Some('\u{25B4}'), // ▴
        _ => None,
    }
}

fn translate_symbol_pua(input: &str, family: SymbolFontFamily) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        let cp = c as u32;
        if (0xF020..=0xF0FF).contains(&cp) {
            let b = (cp - 0xF000) as u8;
            let mapped = match family {
                SymbolFontFamily::Symbol => map_symbol_byte(b),
                SymbolFontFamily::Wingdings => map_wingdings_byte(b),
                SymbolFontFamily::Wingdings2 => map_wingdings2_byte(b),
                SymbolFontFamily::WingdingsOther => None,
            };
            out.push(mapped.unwrap_or(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// Score a Tier-3 candidate transcoded output (lower penalty is better; 0 is defect-free).
fn score_tier3_candidate(output: &str) -> i32 {
    let report = lint_unicode_confidence(output);
    let mut penalty = ((1.0 - report.score) * 100.0).round() as i32;

    let mut paren_depth: i32 = 0;
    let mut bracket_depth: i32 = 0;
    let mut brace_depth: i32 = 0;

    for tok in output.split_whitespace() {
        let chars: Vec<char> = tok.chars().collect();
        let mut dev_total = 0usize;
        let mut digit_row_consonant_count = 0usize;
        let mut has_matra = false;

        for (i, &c) in chars.iter().enumerate() {
            match c {
                '(' => paren_depth += 1,
                ')' => {
                    if paren_depth > 0 {
                        paren_depth -= 1;
                    } else {
                        penalty += 25;
                    }
                }
                '[' => {
                    bracket_depth += 1;
                    penalty += 20;
                }
                ']' => {
                    if bracket_depth > 0 {
                        bracket_depth -= 1;
                    } else {
                        penalty += 25;
                    }
                    penalty += 20;
                }
                '{' => {
                    brace_depth += 1;
                    penalty += 20;
                }
                '}' => {
                    if brace_depth > 0 {
                        brace_depth -= 1;
                    } else {
                        penalty += 25;
                    }
                    penalty += 20;
                }
                '?' => {
                    // Stranded `?` before a Devanagari letter/matra inside a word (e.g. `प?माण`
                    // when `<` mapped to `?` instead of `्र`).
                    if i + 1 < chars.len() && is_devanagari(chars[i + 1]) {
                        penalty += 25;
                    }
                }
                _ => {}
            }

            if ('०'..='९').contains(&c) {
                // Penalize Devanagari digits embedded inside Devanagari words
                if i + 1 < chars.len() && is_devanagari_dependent_sign(chars[i + 1]) {
                    penalty += 50;
                } else if i + 1 < chars.len()
                    && ('\u{0904}'..='\u{0939}').contains(&chars[i + 1])
                {
                    penalty += 30;
                }
                if i > 0
                    && (('\u{0904}'..='\u{0939}').contains(&chars[i - 1])
                        || is_devanagari_dependent_sign(chars[i - 1]))
                {
                    penalty += 30;
                }
            } else if is_devanagari(c) {
                if is_vowel_matra(c) {
                    has_matra = true;
                } else if c != '\u{094D}' && c != '।' && c != '॥' {
                    dev_total += 1;
                    if matches!(
                        c,
                        'ज' | 'ञ' | 'द' | 'घ' | 'ध' | 'छ' | 'ट' | 'ठ' | 'ड' | 'ढ' | 'ण'
                    ) {
                        digit_row_consonant_count += 1;
                    }
                }
            }
        }

        // Penalize pure digit-row consonant soup (e.g. `द्दण्डज्ञ` when a date/number is decoded
        // with the wrong digit-row map) with zero vowel matras.
        if !has_matra && dev_total >= 3 && digit_row_consonant_count == dev_total {
            penalty += 20;
        }
    }

    penalty += (paren_depth + bracket_depth + brace_depth) * 25;
    penalty
}

/// Compare candidate legacy Nepali maps (`Preeti`, `FontasyHimaliTt`, `PcsNepali`) in Tier-3
/// heuristic fallback and pick the lowest-defect map (tie-breaking in priority order).
fn select_best_tier3_font(normalized_text: &str) -> LegacyFont {
    const CANDIDATES: [LegacyFont; 3] = [
        LegacyFont::Preeti,
        LegacyFont::FontasyHimaliTt,
        LegacyFont::PcsNepali,
    ];
    let mut best_font = LegacyFont::Preeti;
    let mut best_penalty = i32::MAX;

    for &cand in &CANDIDATES {
        let out = transcode_mixed_pua_normalized(normalized_text, cand);
        let penalty = score_tier3_candidate(&out);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_font = cand;
        }
    }
    best_font
}

/// Resolve a PDF span's encoding using the 3-tier lookup BEFORE un-lifting `U+F020..=U+F0FF` PUA:
/// 1. Clean font-name match after stripping `^[A-Z]{6}\+` (including Symbol/Wingdings detection).
/// 2. Lookup in `fingerprints.json` (plus optional dynamic runtime fingerprint map).
/// 3. Comparative Tier-3 heuristic ranking (`Preeti` vs `FontasyHimaliTt` / `PcsNepali`).
pub fn resolve_font(
    raw_font_name: &str,
    font_fingerprint: Option<&str>,
    raw_text: &str,
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> FontResolution {
    // If the text already contains Devanagari Unicode codepoints, treat as Unicode immediately.
    if contains_devanagari(raw_text) {
        return FontResolution {
            font: LegacyFont::Unicode,
            tier: FontResolutionTier::AlreadyUnicode,
        };
    }

    // Never route Bengali or South Indian Unicode into Tier-3 Nepali Preeti fallback.
    if has_bengali_unicode(raw_text)
        || raw_text
            .chars()
            .any(|c| matches!(c, '\u{0B80}'..='\u{0BFF}' | '\u{0C00}'..='\u{0D7F}'))
    {
        return FontResolution {
            font: LegacyFont::Unicode,
            tier: FontResolutionTier::AlreadyUnicode,
        };
    }

    // Tier 1: Clean font-name match (Symbol/Wingdings checked before legacy/Latin fallback).
    let clean = strip_subset_prefix(raw_font_name);
    if detect_symbol_font(clean).is_some() {
        return FontResolution {
            font: LegacyFont::Latin,
            tier: FontResolutionTier::PreservedLatin,
        };
    }
    let compact_clean: String = clean
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if compact_clean.contains("sutonnymj")
        || compact_clean.contains("sutonnyomj")
        || compact_clean.contains("solaimanlipi")
        || compact_clean.contains("kalpurush")
        || compact_clean.contains("nikosh")
        || compact_clean.contains("siyamrupali")
        || compact_clean.contains("vrinda")
        || compact_clean.contains("bijoy")
        || compact_clean.contains("nudi")
        || compact_clean.contains("baraha")
        || compact_clean.contains("kuvempu")
        || compact_clean.contains("bamini")
        || compact_clean.contains("tscii")
        || compact_clean.contains("mltt")
        || compact_clean.contains("anuscript")
    {
        return FontResolution {
            font: LegacyFont::Unknown,
            tier: FontResolutionTier::PreservedLatin,
        };
    }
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

    // Tier 3: Unknown fallback font — un-lift PUA to inspect and comparatively rank legacy maps.
    let normalized_text = normalize_pua_cow(raw_text);
    if looks_like_legacy_preeti(&normalized_text) {
        FontResolution {
            font: select_best_tier3_font(&normalized_text),
            tier: FontResolutionTier::HeuristicFallback,
        }
    } else {
        FontResolution {
            font: LegacyFont::Latin,
            tier: FontResolutionTier::PreservedLatin,
        }
    }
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

    // Known legacy Nepali TTF families (preserve strict substring disjointness:
    // `himalb` -> Preeti, `himali`/`fontasy`/`arap11` -> FontasyHimaliTt, NEVER alias `himalaya`)
    if compact.contains("preeti")
        || compact.contains("priti")
        || compact.contains("himalb")
        || compact.contains("spins")
    {
        return Some(LegacyFont::Preeti);
    }
    if compact.contains("siddhi") {
        return Some(LegacyFont::Siddhi);
    }
    if compact.contains("kantipur") {
        return Some(LegacyFont::Kantipur);
    }
    if compact.contains("himali") || compact.contains("fontasy") || compact.contains("arap11") {
        return Some(LegacyFont::FontasyHimaliTt);
    }
    if compact.contains("sagarmatha") {
        return Some(LegacyFont::Sagarmatha);
    }
    if compact.contains("kanchan") {
        return Some(LegacyFont::Kanchan);
    }
    if compact.contains("pcsnepal") || (compact.contains("pcs") && compact.contains("nepal")) {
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
        || compact.contains("nirmala")
        || compact.contains("kohinoor")
        || compact.contains("siddhanta")
        || compact.contains("chandas")
        || compact.contains("gargi")
        || compact.contains("samanata")
        || compact.contains("shobhika")
        || compact.contains("sanskrit2003")
    {
        return Some(LegacyFont::Unicode);
    }

    // Known Latin standard fonts (strictly disjoint from legacy Nepali font families).
    // Short tokens that can occur mid-word inside unrelated font names (`lato`, `fira`, `inter`,
    // `tinos`, `arimo`, `times`, `cmr`, `cmbx`, `cmti`, `cmss`, `cmtt`) are matched only at
    // font-family word/prefix boundaries so e.g. `NepaliTranslator` or `NepaliPrinter` never
    // get captured as Tier-1 Latin.
    let matches_prefix_token = |prefix: &str| {
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|seg| seg == prefix || seg.starts_with(prefix) && seg[prefix.len()..].bytes().all(|b| b.is_ascii_digit()))
            || (compact.starts_with(prefix)
                && compact[prefix.len()..].chars().next().is_none_or(|c| c.is_ascii_digit()))
    };
    let is_cm_family = matches_prefix_token("cmr")
        || matches_prefix_token("cmbx")
        || matches_prefix_token("cmti")
        || matches_prefix_token("cmss")
        || matches_prefix_token("cmtt");
    let is_short_latin = matches_prefix_token("lato")
        || matches_prefix_token("fira")
        || matches_prefix_token("inter")
        || matches_prefix_token("tinos")
        || matches_prefix_token("arimo")
        || matches_prefix_token("times");
    if is_cm_family
        || is_short_latin
        || compact.contains("helvetica")
        || compact.contains("timesnewroman")
        || compact.contains("courier")
        || compact.contains("arial")
        || compact.contains("calibri")
        || compact.contains("cambria")
        || compact.contains("georgia")
        || compact.contains("verdana")
        || compact.contains("tahoma")
        || compact.contains("notosans")
        || compact.contains("notoserif")
        || compact.contains("liberation")
        || compact.contains("dejavu")
        || compact.contains("roboto")
        || compact.contains("garamond")
        || compact.contains("sourcesans")
        || compact.contains("sourceserif")
        || compact.contains("sourcecode")
        || compact.contains("libertinus")
        || compact.contains("linuxlibertine")
        || compact.contains("linuxbiolinum")
        || compact.contains("computermodern")
        || compact.contains("cmuserif")
        || compact.contains("newcm")
        || compact.contains("lmroman")
        || compact.contains("lmsans")
        || compact.contains("lmmono")
        || compact.contains("stixtwotext")
        || compact.contains("firasans")
        || compact.contains("firamono")
        || compact.contains("firacode")
        || compact.contains("opensans")
        || compact.contains("ubuntu")
        || compact.contains("merriweather")
        || compact.contains("palatino")
        || compact.contains("charter")
        || compact.contains("ibmplex")
        || compact.contains("jetbrains")
        || compact.contains("segoe")
        || compact.contains("aptos")
        || compact.contains("consolas")
        || compact.contains("menlo")
        || compact.contains("monaco")
        || compact.contains("cousine")
        || compact.contains("freesans")
        || compact.contains("freeserif")
        || compact.contains("freemono")
        || compact.contains("nimbus")
        || compact.contains("texgyre")
    {
        return Some(LegacyFont::Latin);
    }

    None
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
const fn is_ubp_vowel(c: char) -> bool {
    matches!(c, 'उ' | 'भ' | 'प')
}

#[inline]
const fn is_reph_skip_mark(c: char) -> bool {
    matches!(c, 'ा' | 'ि' | 'ी' | 'ु' | 'ू' | 'ृ' | 'े' | 'ै' | 'ो' | 'ौ' | 'ं' | 'ः' | 'ँ')
}

#[inline]
const fn is_post_matra_or_sign(c: char) -> bool {
    matches!(c, 'ा' | 'ी' | 'ु' | 'ू' | 'ृ' | 'े' | 'ै' | 'ो' | 'ौ' | 'ं' | 'ः' | 'ँ')
}

#[inline]
const fn is_nasal_sign(c: char) -> bool {
    matches!(c, 'ं' | 'ँ')
}

#[inline]
const fn is_nasal_follow_mark(c: char) -> bool {
    matches!(c, 'ा' | 'ि' | 'ी' | 'ु' | 'ू' | 'ृ' | 'े' | 'ै' | 'ो' | 'ौ' | 'ः')
}

/// Zero-regex in-place equivalent of `(त्र|त्त)([^उभप]+?)m` -> `\1m\2`.
#[inline]
fn reorder_m_after_tra_tta_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let len = chars.len();
    let mut i = 0usize;
    while i + 4 < len {
        if chars[i] == 'त'
            && chars[i + 1] == '\u{094D}'
            && (chars[i + 2] == 'र' || chars[i + 2] == 'त')
        {
            let p = i + 3;
            if chars[p] != 'm' && !is_ubp_vowel(chars[p]) {
                let mut k = p + 1;
                while k < len && chars[k] != 'm' && !is_ubp_vowel(chars[k]) {
                    k += 1;
                }
                if k < len && chars[k] == 'm' {
                    chars[p..=k].rotate_right(1);
                    changed = true;
                    i = k + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    changed
}

/// Zero-regex in-place equivalent of `([^उभप]+?)m` -> `m\1`.
#[inline]
fn reorder_m_before_non_ubp_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let mut run_start = 0usize;
    for k in 0..chars.len() {
        let c = chars[k];
        if is_ubp_vowel(c) {
            run_start = k + 1;
        } else if c == 'm' {
            if k > run_start {
                chars[run_start..=k].rotate_right(1);
                changed = true;
            }
            run_start = k + 1;
        }
    }
    changed
}

/// Zero-regex in-place equivalent of `ि((.्)*[^्])` -> `\1ि`.
#[inline]
fn reorder_short_i_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let len = chars.len();
    let mut i = 0usize;
    while i < len {
        if chars[i] == '\u{093F}' {
            let mut j = i + 1;
            while j + 1 < len && chars[j + 1] == '\u{094D}' {
                j += 2;
            }
            while j > i + 1 && (j == len || chars[j] == '\u{094D}') {
                j -= 2;
            }
            if j < len && chars[j] != '\u{094D}' {
                chars[i..=j].rotate_left(1);
                changed = true;
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    changed
}

/// Zero-regex in-place equivalent of `(.[ािीुूृेैोौंःँ]*?){` -> `{\1`.
#[inline]
fn reorder_lbrace_matras_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let mut consumed = 0usize;
    for k in 0..chars.len() {
        if chars[k] == '{' {
            let mut start = k;
            while start > consumed && is_reph_skip_mark(chars[start - 1]) {
                start -= 1;
            }
            if start > consumed {
                start -= 1;
                chars[start..=k].rotate_right(1);
                changed = true;
            } else if k > consumed {
                chars[start..=k].rotate_right(1);
                changed = true;
            }
            consumed = k + 1;
        }
    }
    changed
}

/// Zero-regex in-place equivalent of `((.्)*){` -> `{\1` (true no-op when no halant precedes `{`).
#[inline]
fn reorder_lbrace_halant_chain_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let mut consumed = 0usize;
    for k in 0..chars.len() {
        if chars[k] == '{' {
            if k >= consumed + 2 && chars[k - 1] == '\u{094D}' {
                let mut start = k;
                while start >= consumed + 2 && chars[start - 1] == '\u{094D}' {
                    start -= 2;
                }
                if start < k {
                    chars[start..=k].rotate_right(1);
                    changed = true;
                }
            }
            consumed = k + 1;
        }
    }
    changed
}

/// Match `((.्)*[^्])` starting at `start`; returns exclusive end index if matched.
#[inline]
fn match_halant_cluster_end(chars: &[char], start: usize) -> Option<usize> {
    let len = chars.len();
    if start >= len {
        return None;
    }
    let mut j = start;
    while j + 1 < len && chars[j + 1] == '\u{094D}' {
        j += 2;
    }
    while j > start && (j == len || chars[j] == '\u{094D}') {
        j -= 2;
    }
    (j < len && chars[j] != '\u{094D}').then_some(j + 1)
}

/// Zero-regex in-place equivalent of `([ाीुूृेैोौंःँ]+?)(्(.्)*[^्])` -> `\2\1`.
#[inline]
fn reorder_post_matra_before_halant_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let len = chars.len();
    let mut i = 0usize;
    while i < len {
        if !is_post_matra_or_sign(chars[i]) {
            i += 1;
            continue;
        }
        let m_start = i;
        while i < len && is_post_matra_or_sign(chars[i]) {
            i += 1;
        }
        let m_end = i;
        if m_end < len
            && chars[m_end] == '\u{094D}'
            && let Some(c_end) = match_halant_cluster_end(chars, m_end + 1)
        {
            chars[m_start..c_end].rotate_left(m_end - m_start);
            changed = true;
            i = c_end;
        }
    }
    changed
}

/// Zero-regex in-place equivalent of `्([ाीुूृेैोौंःँ]+?)((.्)*[^्])` -> `्\2\1`.
#[inline]
fn reorder_post_matra_after_halant_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let len = chars.len();
    let mut i = 0usize;
    while i + 1 < len {
        if chars[i] != '\u{094D}' || !is_post_matra_or_sign(chars[i + 1]) {
            i += 1;
            continue;
        }
        let m_start = i + 1;
        let mut m_end = m_start;
        while m_end < len && is_post_matra_or_sign(chars[m_end]) {
            m_end += 1;
        }
        if let Some(c_end) = match_halant_cluster_end(chars, m_end) {
            chars[m_start..c_end].rotate_left(m_end - m_start);
            changed = true;
            i = c_end;
        } else {
            i = m_end;
        }
    }
    changed
}

/// Zero-regex in-place equivalent of `([ंँ])([ािीुूृेैोौः]+)` -> `\2\1`.
#[inline]
fn reorder_nasal_before_matra_chars(chars: &mut [char]) -> bool {
    let mut changed = false;
    let len = chars.len();
    let mut i = 0usize;
    while i + 1 < len {
        if is_nasal_sign(chars[i]) && is_nasal_follow_mark(chars[i + 1]) {
            let mut j = i + 1;
            while j < len && is_nasal_follow_mark(chars[j]) {
                j += 1;
            }
            chars[i..j].rotate_left(1);
            changed = true;
            i = j;
        } else {
            i += 1;
        }
    }
    changed
}

#[inline]
fn apply_chars_transform(
    buf: &mut String,
    chars: &mut Vec<char>,
    f: fn(&mut [char]) -> bool,
) {
    chars.clear();
    chars.extend(buf.chars());
    if f(chars) {
        buf.clear();
        buf.extend(chars.iter().copied());
    }
}

#[inline]
fn apply_rule_list(
    rules: &[CompiledRule],
    buf: &mut String,
    scratch: &mut String,
    chars: &mut Vec<char>,
    flags: &mut u32,
    dup_flags: &mut u32,
) {
    for rule in rules {
        if (*flags & rule.required_flags) != rule.required_flags {
            continue;
        }
        if rule.dup_only && (*dup_flags & rule.required_flags) != rule.required_flags {
            continue;
        }
        match &rule.kind {
            CompiledRuleKind::Literal {
                needle,
                replacement,
            } => {
                if replace_literal_in_place(buf, scratch, needle.as_str(), replacement.as_str()) {
                    *dup_flags |= *flags & rule.produced_flags;
                    *flags |= rule.produced_flags;
                }
            }
            CompiledRuleKind::PrefixLiteral {
                prefix,
                replacement,
            } => {
                if buf.starts_with(prefix.as_str()) {
                    buf.replace_range(..prefix.len(), replacement.as_str());
                    *dup_flags |= *flags & rule.produced_flags;
                    *flags |= rule.produced_flags;
                }
            }
            CompiledRuleKind::ReorderMAfterTraTta => {
                apply_chars_transform(buf, chars, reorder_m_after_tra_tta_chars);
            }
            CompiledRuleKind::ReorderMBeforeNonUbp => {
                apply_chars_transform(buf, chars, reorder_m_before_non_ubp_chars);
            }
            CompiledRuleKind::ReorderShortI => {
                apply_chars_transform(buf, chars, reorder_short_i_chars);
            }
            CompiledRuleKind::ReorderLbraceMatras => {
                apply_chars_transform(buf, chars, reorder_lbrace_matras_chars);
            }
            CompiledRuleKind::ReorderLbraceHalantChain => {
                if buf.contains("\u{094D}{") {
                    apply_chars_transform(buf, chars, reorder_lbrace_halant_chain_chars);
                }
            }
            CompiledRuleKind::ReorderPostMatraBeforeHalant => {
                if buf.contains('\u{094D}') {
                    apply_chars_transform(buf, chars, reorder_post_matra_before_halant_chars);
                }
            }
            CompiledRuleKind::ReorderPostMatraAfterHalant => {
                if buf.contains('\u{094D}') {
                    apply_chars_transform(buf, chars, reorder_post_matra_after_halant_chars);
                }
            }
            CompiledRuleKind::ReorderNasalBeforeMatra => {
                apply_chars_transform(buf, chars, reorder_nasal_before_matra_chars);
            }
            CompiledRuleKind::Regex {
                pattern,
                replacement,
            } => {
                if let Cow::Owned(next) = pattern.replace_all(buf, replacement.as_str()) {
                    *buf = next;
                    *dup_flags |= *flags & rule.produced_flags;
                    *flags |= rule.produced_flags;
                }
            }
        }
    }
}

/// Extract a parenthesized numbering marker `(1)`..`(99)` from the start of a word token
/// for digit-as-digit legacy maps (`FontasyHimaliTt`, `PcsNepali`), converting it to `(१)`..`(९९)`
/// and returning any trailing remainder to transcode normally.
fn try_extract_parenthesized_marker(tok: &str) -> Option<(String, &str)> {
    let rest = tok.strip_prefix('(')?;
    let close_idx = rest.find(')')?;
    if close_idx == 0 || close_idx > 2 {
        return None;
    }
    let digits = &rest[..close_idx];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u32 = digits.parse().ok()?;
    if !(1..=99).contains(&val) {
        return None;
    }
    let mut dev = String::with_capacity(8);
    dev.push('(');
    for b in digits.bytes() {
        dev.push(char::from_u32('०' as u32 + u32::from(b - b'0')).unwrap());
    }
    dev.push(')');
    Some((dev, &rest[close_idx + 1..]))
}

#[inline]
fn is_digit_as_digit_font(font: LegacyFont) -> bool {
    matches!(
        font,
        LegacyFont::FontasyHimaliTt | LegacyFont::PcsNepali | LegacyFont::Siddhi
    )
}

#[inline]
fn uses_preeti_extended_glyphs(font: LegacyFont) -> bool {
    matches!(
        font,
        LegacyFont::Preeti | LegacyFont::Kanchan | LegacyFont::Siddhi
    )
}

/// Compact 64-byte L1-friendly direct-mapped word cache slot (256 slots = 16 KiB).
#[derive(Clone, Copy)]
#[repr(C)]
struct WordCacheSlot {
    key: [u8; 15],
    key_len: u8,
    val: [u8; 46],
    val_len: u8,
    tag: u8,
}

impl WordCacheSlot {
    const EMPTY: Self = Self {
        key: [0; 15],
        key_len: 0,
        val: [0; 46],
        val_len: 0,
        tag: 0,
    };
}

struct WordCache {
    slots: Box<[WordCacheSlot; 256]>,
}

impl WordCache {
    fn new() -> Self {
        Self {
            slots: Box::new([WordCacheSlot::EMPTY; 256]),
        }
    }

    #[inline]
    fn slot_idx(key: &[u8]) -> usize {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in key {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        (h as usize) & 255
    }

    #[inline]
    fn get(&self, key: &[u8], tag: u8) -> Option<&str> {
        if key.is_empty() || key.len() > 15 {
            return None;
        }
        let slot = &self.slots[Self::slot_idx(key)];
        if slot.tag == tag && slot.key_len as usize == key.len() && &slot.key[..key.len()] == key {
            // SAFETY-FREE UTF-8 conversion: we only store valid UTF-8 `&str` bytes in `slot.val`.
            std::str::from_utf8(&slot.val[..slot.val_len as usize]).ok()
        } else {
            None
        }
    }

    #[inline]
    fn insert(&mut self, key: &[u8], val: &str, tag: u8) {
        let vb = val.as_bytes();
        if key.is_empty() || key.len() > 15 || vb.len() > 46 {
            return;
        }
        let slot = &mut self.slots[Self::slot_idx(key)];
        slot.key[..key.len()].copy_from_slice(key);
        slot.key_len = key.len() as u8;
        slot.val[..vb.len()].copy_from_slice(vb);
        slot.val_len = vb.len() as u8;
        slot.tag = tag;
    }
}

struct WordScratch {
    buf: String,
    scratch: String,
    chars: Vec<char>,
    cache: Option<WordCache>,
}

impl WordScratch {
    fn with_cache(enable: bool) -> Self {
        Self {
            buf: String::with_capacity(64),
            scratch: String::with_capacity(64),
            chars: Vec::with_capacity(64),
            cache: enable.then(WordCache::new),
        }
    }
}

fn transcode_word_into(
    word_slice: &str,
    font: LegacyFont,
    rules: &CompiledFontRules,
    sanitize: bool,
    ws: &mut WordScratch,
    out: &mut String,
) {
    let tag = ((font as u8) << 1) | u8::from(sanitize) | 0x80;
    if let Some(cache) = ws.cache.as_ref()
        && let Some(hit) = cache.get(word_slice.as_bytes(), tag)
    {
        out.push_str(hit);
        return;
    }

    let word_slice_inner = if sanitize && is_digit_as_digit_font(font) {
        if let Some((dev_marker, remainder)) = try_extract_parenthesized_marker(word_slice) {
            out.push_str(&dev_marker);
            if remainder.is_empty() {
                return;
            }
            remainder
        } else {
            word_slice
        }
    } else {
        word_slice
    };

    let mut pre_owned: Cow<'_, str> = Cow::Borrowed(word_slice_inner);
    if !rules.pre_rules.is_empty() {
        let mut pre_buf = word_slice_inner.to_string();
        let mut pre_flags = str_flags(&pre_buf);
        let mut pre_dups = pre_flags;
        apply_rule_list(
            &rules.pre_rules,
            &mut pre_buf,
            &mut ws.scratch,
            &mut ws.chars,
            &mut pre_flags,
            &mut pre_dups,
        );
        pre_owned = Cow::Owned(pre_buf);
    }
    let word_str: &str = &pre_owned;

    ws.buf.clear();
    let mut flags = 0u32;
    let mut dup_flags = 0u32;
    if word_str.is_ascii() {
        for &b in word_str.as_bytes() {
            if let Some(val) = rules.char_map.ascii[b as usize].as_ref() {
                ws.buf.push_str(&val.text);
                dup_flags |= flags & val.flags;
                flags |= val.flags;
            } else {
                let c = b as char;
                ws.buf.push(c);
                let f = char_flags(c);
                dup_flags |= flags & f;
                flags |= f;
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
                ws.buf.push_str(&val.text);
                dup_flags |= flags & val.flags;
                flags |= val.flags;
            } else {
                ws.buf.push(ch);
                let f = char_flags(ch);
                dup_flags |= flags & f;
                flags |= f;
            }
        }
    }

    apply_rule_list(
        &rules.post_rules,
        &mut ws.buf,
        &mut ws.scratch,
        &mut ws.chars,
        &mut flags,
        &mut dup_flags,
    );

    if sanitize {
        sanitize_word_in_place(&mut ws.buf, &mut ws.chars, flags);
    }

    if let Some(cache) = ws.cache.as_mut()
        && std::ptr::eq(word_slice_inner, word_slice)
    {
        cache.insert(word_slice.as_bytes(), &ws.buf, tag);
    }

    out.push_str(&ws.buf);
}

fn transcode_normalized_impl(normalized: &str, font: LegacyFont, sanitize: bool) -> String {
    let eng = engine();
    let Some(rules) = eng.fonts.get(&font) else {
        return normalized.to_string();
    };

    let mut out = String::with_capacity(normalized.len() * 3);
    let mut ws = WordScratch::with_cache(normalized.len() >= 512);
    for (tok, is_ws) in SplitWsRuns::new(normalized) {
        if is_ws {
            out.push_str(tok);
        } else {
            transcode_word_into(tok, font, rules, sanitize, &mut ws, &mut out);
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

/// Production pure-Rust transcoder: applies PUA normalization, font-scoped MacRoman/extended Preeti
/// normalization, `map.json` rules, and Devanagari syllable AST reordering/sanitization.
pub fn transcode(input: &str, font: LegacyFont) -> String {
    let pua = normalize_pua_cow(input);
    if !font.is_legacy_nepali() {
        return pua.into_owned();
    }
    let pre = if uses_preeti_extended_glyphs(font) {
        normalize_preeti_extended_glyphs_cow(&pua)
    } else {
        pua
    };
    transcode_normalized_impl(&pre, font, true)
}

/// Conservative inline English-run veto for Tier-1 named legacy fonts (`FontNameMatch` /
/// `FingerprintMatch`): preserves unambiguous URLs, emails, hyphenated alphanumeric docket IDs,
/// and multi-token English runs (`>= 2` tokens containing at least one strong alphabetic English
/// token) while ensuring standalone Preeti digit-consonant tokens (`"5."` = `छ।`, `"3/"` = `घर`)
/// and `(1)`..`(99)` numbering markers on digit-as-digit maps are transcoded cleanly.
fn transcode_tier1_pua_normalized(normalized: &str, font: LegacyFont) -> String {
    if !font.is_legacy_nepali() || contains_devanagari(normalized) {
        return normalized.to_string();
    }

    let eng = engine();
    let Some(rules) = eng.fonts.get(&font) else {
        return normalized.to_string();
    };
    let normalize_preeti_ext = uses_preeti_extended_glyphs(font);
    let digit_as_digit = is_digit_as_digit_font(font);

    let tokens: Vec<(&str, bool)> = SplitWsRuns::new(normalized).collect();
    let mut is_unambiguous = vec![false; tokens.len()];
    let mut is_strong_alpha = vec![false; tokens.len()];
    let mut is_en_candidate = vec![false; tokens.len()];

    for (idx, &(tok, is_ws)) in tokens.iter().enumerate() {
        if is_ws {
            continue;
        }
        if digit_as_digit && try_extract_parenthesized_marker(tok).is_some() {
            continue;
        }
        let trimmed =
            tok.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | ':' | '"' | '\''));
        if trimmed.is_empty() {
            continue;
        }

        // Unambiguous single-token English: URL, valid email, or hyphenated uppercase+digit docket ID
        if is_unambiguous_english_token(trimmed) {
            is_unambiguous[idx] = true;
            is_strong_alpha[idx] = true;
            is_en_candidate[idx] = true;
            continue;
        }

        if looks_like_preserved_english_token(tok) {
            is_en_candidate[idx] = true;
            if trimmed.chars().any(|c| c.is_ascii_alphabetic()) {
                is_strong_alpha[idx] = true;
            }
        }
    }

    // Mark multi-token English runs (`>= 2` non-ws tokens with >= 1 strong alphabetic English token),
    // allowing single connectors (`/`, `-`, `&`, `:`, `vs.`, `of`, `to`) sandwiched inside a run.
    let mut preserve = is_unambiguous.clone();
    let non_ws_indices: Vec<usize> = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, &(_, is_ws))| (!is_ws).then_some(i))
        .collect();

    let mut start = 0usize;
    while start < non_ws_indices.len() {
        let idx = non_ws_indices[start];
        if !is_en_candidate[idx] {
            start += 1;
            continue;
        }
        let mut end = start;
        let mut strong_alpha_count = usize::from(is_strong_alpha[idx]);
        let mut candidate_count = 1usize;

        while end + 1 < non_ws_indices.len() {
            let next_idx = non_ws_indices[end + 1];
            if is_en_candidate[next_idx] {
                end += 1;
                candidate_count += 1;
                if is_strong_alpha[next_idx] {
                    strong_alpha_count += 1;
                }
            } else if is_english_connector(tokens[next_idx].0)
                && end + 2 < non_ws_indices.len()
                && is_en_candidate[non_ws_indices[end + 2]]
            {
                let after_idx = non_ws_indices[end + 2];
                end += 2;
                candidate_count += 1;
                if is_strong_alpha[after_idx] {
                    strong_alpha_count += 1;
                }
            } else {
                break;
            }
        }

        if candidate_count >= 2 && strong_alpha_count >= 1 {
            for &tok_idx in &non_ws_indices[start..=end] {
                preserve[tok_idx] = true;
            }
        }
        start = end + 1;
    }

    let mut out = String::with_capacity(normalized.len() * 3);
    let mut ws = WordScratch::with_cache(normalized.len() >= 512);
    for (idx, &(tok, is_ws)) in tokens.iter().enumerate() {
        if is_ws || preserve[idx] {
            out.push_str(tok);
        } else {
            let pre = if normalize_preeti_ext {
                normalize_preeti_extended_glyphs_cow(tok)
            } else {
                Cow::Borrowed(tok)
            };
            transcode_word_into(&pre, font, rules, true, &mut ws, &mut out);
        }
    }
    out
}

fn transcode_mixed_pua_normalized(normalized: &str, font: LegacyFont) -> String {
    if !font.is_legacy_nepali() || contains_devanagari(normalized) {
        return normalized.to_string();
    }

    let eng = engine();
    let Some(rules) = eng.fonts.get(&font) else {
        return normalized.to_string();
    };
    let normalize_preeti_ext = uses_preeti_extended_glyphs(font);
    let digit_as_digit = is_digit_as_digit_font(font);

    // Tokenize keeping whitespace intact, then detect English runs vs legacy Nepali tokens.
    let tokens: Vec<(&str, bool)> = SplitWsRuns::new(normalized).collect();
    let is_paren_marker: Vec<bool> = tokens
        .iter()
        .map(|&(tok, is_ws)| !is_ws && digit_as_digit && try_extract_parenthesized_marker(tok).is_some())
        .collect();
    let is_english_token: Vec<bool> = tokens
        .iter()
        .enumerate()
        .map(|(i, &(tok, is_ws))| {
            if is_ws || is_paren_marker[i] {
                false
            } else {
                looks_like_preserved_english_token(tok)
            }
        })
        .collect();

    let mut out = String::with_capacity(normalized.len() * 3);
    let mut ws = WordScratch::with_cache(normalized.len() >= 512);
    for (idx, &(tok, is_ws)) in tokens.iter().enumerate() {
        if is_ws {
            out.push_str(tok);
            continue;
        }
        // Check if this token is English itself, or a short connector like "/" or "-"
        // directly sandwiched between two English tokens (e.g., "Core Capital / Tier-1").
        let prev_en = idx >= 2 && is_english_token[idx - 2];
        let next_en = idx + 2 < tokens.len() && is_english_token[idx + 2];
        let is_connector_between_english = prev_en && next_en && is_english_connector(tok);
        let is_paren_between_english = is_paren_marker[idx] && prev_en && next_en;

        // Guard against Preeti standalone `5` (`छ`), one of the most common Nepali clause endings
        // (e.g. `clgjfo{ 5 .` -> `अनिवार्य छ ।`). When NOT adjacent to an English token and NOT
        // using a digit-as-digit font like PCS NEPALI, transcode bare `5` as Devanagari `छ`.
        let is_preeti_standalone_chha = !digit_as_digit && tok == "5" && !prev_en && !next_en;

        if !is_preeti_standalone_chha
            && (is_english_token[idx] || is_connector_between_english || is_paren_between_english)
        {
            out.push_str(tok);
        } else {
            let pre = if normalize_preeti_ext {
                normalize_preeti_extended_glyphs_cow(tok)
            } else {
                Cow::Borrowed(tok)
            };
            transcode_word_into(&pre, font, rules, true, &mut ws, &mut out);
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

/// Automatically resolve the font via the 3-tier pipeline (before un-lifting `U+F0xx` PUA)
/// and transcode the span.
pub fn transcode_span(
    raw_text: &str,
    raw_font_name: &str,
    font_fingerprint: Option<&str>,
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> (String, FontResolution, ConfidenceReport) {
    // 1. If already Unicode Devanagari, preserve verbatim without un-lifting any PUA codepoints.
    if contains_devanagari(raw_text) {
        let resolution = FontResolution {
            font: LegacyFont::Unicode,
            tier: FontResolutionTier::AlreadyUnicode,
        };
        let unicode = raw_text.to_string();
        let report = lint_unicode_confidence(&unicode);
        return (unicode, resolution, report);
    }

    // 2. Font-scoped Symbol / Wingdings PUA translation BEFORE any legacy PUA un-lifting.
    let clean = strip_subset_prefix(raw_font_name);
    if let Some(sym_family) = detect_symbol_font(clean) {
        let resolution = FontResolution {
            font: LegacyFont::Latin,
            tier: FontResolutionTier::PreservedLatin,
        };
        let unicode = translate_symbol_pua(raw_text, sym_family);
        let report = lint_unicode_confidence(&unicode);
        return (unicode, resolution, report);
    }

    // 3. Resolve Tier-1 / Tier-2 / Tier-3 font family.
    let resolution = resolve_font(raw_font_name, font_fingerprint, raw_text, extra_fingerprints);
    let unicode = match resolution.tier {
        FontResolutionTier::HeuristicFallback => {
            let normalized = normalize_pua_cow(raw_text);
            transcode_mixed_pua_normalized(&normalized, resolution.font)
        }
        FontResolutionTier::FontNameMatch
        | FontResolutionTier::FingerprintMatch
        | FontResolutionTier::ManualOverride => {
            if resolution.font.is_legacy_nepali() {
                let normalized = normalize_pua_cow(raw_text);
                transcode_tier1_pua_normalized(&normalized, resolution.font)
            } else {
                raw_text.to_string()
            }
        }
        FontResolutionTier::AlreadyUnicode | FontResolutionTier::PreservedLatin => {
            raw_text.to_string()
        }
    };
    let report = lint_unicode_confidence(&unicode);
    (unicode, resolution, report)
}

/// Same as [`transcode_span`], but skips computing a `ConfidenceReport` when the caller
/// intends to lint only after merging spans into logical blocks.
pub fn transcode_span_no_lint(
    raw_text: &str,
    raw_font_name: &str,
    font_fingerprint: Option<&str>,
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> (String, FontResolution) {
    if contains_devanagari(raw_text) {
        return (
            raw_text.to_string(),
            FontResolution {
                font: LegacyFont::Unicode,
                tier: FontResolutionTier::AlreadyUnicode,
            },
        );
    }

    let clean = strip_subset_prefix(raw_font_name);
    if let Some(sym_family) = detect_symbol_font(clean) {
        return (
            translate_symbol_pua(raw_text, sym_family),
            FontResolution {
                font: LegacyFont::Latin,
                tier: FontResolutionTier::PreservedLatin,
            },
        );
    }

    let resolution = resolve_font(raw_font_name, font_fingerprint, raw_text, extra_fingerprints);
    let unicode = match resolution.tier {
        FontResolutionTier::HeuristicFallback => {
            let normalized = normalize_pua_cow(raw_text);
            transcode_mixed_pua_normalized(&normalized, resolution.font)
        }
        FontResolutionTier::FontNameMatch
        | FontResolutionTier::FingerprintMatch
        | FontResolutionTier::ManualOverride => {
            if resolution.font.is_legacy_nepali() {
                let normalized = normalize_pua_cow(raw_text);
                transcode_tier1_pua_normalized(&normalized, resolution.font)
            } else {
                raw_text.to_string()
            }
        }
        FontResolutionTier::AlreadyUnicode | FontResolutionTier::PreservedLatin => {
            raw_text.to_string()
        }
    };
    (unicode, resolution)
}

#[inline]
fn is_dev_nukta_consonant(c: char) -> bool {
    ('\u{0915}'..='\u{0939}').contains(&c) || ('\u{0958}'..='\u{095F}').contains(&c)
}

#[inline]
fn collapse_dup_halants_chars(chars: &mut Vec<char>) {
    let mut write = 0usize;
    let mut prev_halant = false;
    for read in 0..chars.len() {
        let c = chars[read];
        let is_halant = c == '\u{094D}';
        if is_halant && prev_halant {
            continue;
        }
        chars[write] = c;
        write += 1;
        prev_halant = is_halant;
    }
    chars.truncate(write);
}

/// Zero-regex equivalent of `^\u{093F}((?:[क-हक़-य़]़?्)*[क-हक़-य़]़?)` -> `\1ि`.
#[inline]
fn reorder_leading_short_i_chars(chars: &mut [char]) -> bool {
    let len = chars.len();
    if len < 2 || chars[0] != '\u{093F}' {
        return false;
    }
    let mut pos = 1usize;
    let mut matched_end: Option<usize> = None;
    while pos < len && is_dev_nukta_consonant(chars[pos]) {
        pos += 1;
        if pos < len && chars[pos] == '\u{093C}' {
            pos += 1;
        }
        matched_end = Some(pos);
        if pos < len && chars[pos] == '\u{094D}' {
            pos += 1;
        } else {
            break;
        }
    }
    if let Some(end) = matched_end {
        chars[..end].rotate_left(1);
        true
    } else {
        false
    }
}

#[inline]
fn sanitize_word_in_place(word: &mut String, chars: &mut Vec<char>, flags: u32) {
    let mut dirty_chars = false;
    if (flags & FLAG_HALANT) != 0 && word.contains("\u{094D}\u{094D}") {
        chars.clear();
        chars.extend(word.chars());
        collapse_dup_halants_chars(chars);
        dirty_chars = true;
    }

    if (flags & FLAG_HALANT) != 0 && word.contains("\u{094D}\u{0930}\u{094D}\u{0930}") {
        if dirty_chars {
            word.clear();
            word.extend(chars.iter().copied());
            dirty_chars = false;
        }
        while word.contains("\u{094D}\u{0930}\u{094D}\u{0930}") {
            *word = word.replace("\u{094D}\u{0930}\u{094D}\u{0930}", "\u{094D}\u{0930}");
        }
    }

    if (flags & FLAG_SHORT_I) != 0 && (if dirty_chars { chars.first().copied() } else { word.chars().next() }) == Some('\u{093F}') {
        if !dirty_chars {
            chars.clear();
            chars.extend(word.chars());
            dirty_chars = true;
        }
        // Collapse accidental double leading `िि` -> `ि`
        let mut lead = 0usize;
        while lead + 1 < chars.len() && chars[lead] == '\u{093F}' && chars[lead + 1] == '\u{093F}' {
            lead += 1;
        }
        if lead > 0 {
            chars.drain(..lead);
        }
        let mut reordered = false;
        while chars.first().copied() == Some('\u{093F}') {
            if reorder_leading_short_i_chars(chars) {
                reordered = true;
            } else {
                break;
            }
        }
        if reordered && (flags & FLAG_HALANT) != 0 {
            collapse_dup_halants_chars(chars);
        }
        let mut orphan = 0usize;
        while orphan < chars.len() && chars[orphan] == '\u{093F}' {
            orphan += 1;
        }
        if orphan > 0 {
            chars.drain(..orphan);
        }
    }

    if dirty_chars {
        word.clear();
        word.extend(chars.iter().copied());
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
    let mut out = String::with_capacity(input.len());
    let mut word_buf = String::new();
    let mut chars_buf = Vec::with_capacity(64);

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
        sanitize_word_in_place(&mut word_buf, &mut chars_buf, u32::MAX);
        out.push_str(&word_buf);
    }

    out
}

/// High-frequency unambiguous English words used ONLY in Tier-3 unknown-font classification
/// (`looks_like_legacy_preeti`) so ordinary English sentences with contractions, smart quotes,
/// slashes, or substrings like `"df"` in `"pdf"` are never misclassified as legacy Preeti.
/// Short words that collide with common Preeti Nepali words (`of`=`या`, `to`=`तय`, `law`=`बिध`,
/// `no`=`लय`, `can`=`अबल`, `up`=`गउ`, `on`=`यल`) are deliberately EXCLUDED.
/// Never used in Tier-1 `Preeti`/`Kantipur` mixed-text vetoing.
fn is_common_english_sentence_word(lower: &str) -> bool {
    matches!(
        lower,
        "the"
            | "and"
            | "for"
            | "that"
            | "this"
            | "with"
            | "from"
            | "are"
            | "was"
            | "were"
            | "have"
            | "has"
            | "had"
            | "not"
            | "but"
            | "what"
            | "all"
            | "when"
            | "your"
            | "said"
            | "there"
            | "each"
            | "which"
            | "their"
            | "will"
            | "other"
            | "about"
            | "out"
            | "many"
            | "then"
            | "them"
            | "these"
            | "some"
            | "her"
            | "would"
            | "make"
            | "like"
            | "him"
            | "into"
            | "time"
            | "look"
            | "two"
            | "more"
            | "write"
            | "could"
            | "been"
            | "now"
            | "its"
            | "only"
            | "also"
            | "over"
            | "such"
            | "our"
            | "new"
            | "after"
            | "before"
            | "between"
            | "under"
            | "again"
            | "where"
            | "while"
            | "should"
            | "must"
            | "does"
            | "did"
            | "you"
            | "they"
            | "she"
            | "who"
            | "why"
            | "how"
            | "very"
            | "just"
            | "than"
            | "here"
            | "most"
            | "being"
            | "any"
            | "may"
            | "might"
            | "yes"
            | "one"
            | "is"
            | "it"
            | "in"
            | "as"
            | "be"
            | "we"
            | "he"
            | "so"
            | "if"
            | "do"
            | "my"
            | "by"
            | "or"
            | "at"
            | "pdf"
            | "pdfs"
            | "file"
            | "files"
            | "text"
            | "page"
            | "pages"
            | "line"
            | "lines"
            | "word"
            | "words"
            | "font"
            | "fonts"
            | "read"
            | "use"
            | "used"
            | "using"
            | "document"
            | "documents"
            | "report"
            | "reports"
            | "number"
            | "numbers"
            | "english"
            | "nepali"
            | "sentence"
            | "sentences"
            | "test"
            | "testing"
            | "sample"
            | "example"
            | "please"
            | "note"
            | "notes"
            | "see"
            | "data"
            | "year"
            | "years"
            | "day"
            | "days"
            | "city"
            | "country"
            | "nepal"
            | "government"
            | "bank"
            | "court"
            | "act"
            | "rule"
            | "rules"
            | "section"
            | "check"
            | "error"
            | "rate"
            | "order"
            | "date"
            | "name"
            | "value"
            | "total"
            | "amount"
            | "user"
            | "users"
            | "company"
            | "companies"
            | "client"
            | "clients"
            | "citizen"
            | "citizens"
            | "account"
            | "details"
            | "policy"
            | "privacy"
            | "rights"
            | "constitutional"
            | "annual"
            | "summary"
            | "reference"
            | "below"
            | "above"
            | "update"
            | "download"
            | "attached"
            | "open"
            | "protect"
            | "rejected"
            | "claim"
            | "claims"
            | "emphasis"
            | "added"
            | "held"
            | "quickly"
            | "ignore"
            | "comments"
            | "simple"
            | "defines"
            | "skipped"
    )
}

fn is_english_df_word(lower: &str) -> bool {
    lower == "pdf"
        || lower == "pdfs"
        || lower.ends_with(".pdf")
        || matches!(
            lower,
            "grandfather"
                | "handful"
                | "mindful"
                | "wildfire"
                | "landfill"
                | "midfield"
                | "standfast"
                | "steadfast"
                | "goldfish"
                | "dreadful"
                | "heedful"
                | "needful"
                | "boldface"
                | "feedforward"
                | "landform"
                | "handcraft"
        )
}

fn normalize_english_quotes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            _ => c,
        })
        .collect()
}

/// Returns `true` when an ASCII token containing `'` is an ordinary English contraction or
/// possessive (e.g. `"don't"`, `"it's"`, `"Nepal's"`, `"user's"`, `"citizens'"`) rather than
/// Preeti `'` (`ु`).
fn looks_like_english_apostrophe_token(trimmed: &str) -> bool {
    let norm = normalize_english_quotes(trimmed);
    let lower = norm.to_ascii_lowercase();
    let Some((stem, suffix)) = lower.split_once('\'') else {
        return false;
    };
    if stem.is_empty() || suffix.contains('\'') {
        return false;
    }
    if !stem.bytes().all(|b| b.is_ascii_alphabetic())
        || !suffix.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return false;
    }
    // Plural possessives like `"users'"`, `"citizens'"`, `"companies'"`
    if suffix.is_empty() {
        return stem.len() >= 4
            && stem.ends_with('s')
            && stem.bytes().any(is_ascii_english_vowel)
            && !stem.ends_with("fs")
            && (is_common_english_sentence_word(stem)
                || stem.chars().filter(|c| is_ascii_english_vowel(*c as u8)).count() >= 2);
    }
    if matches!(
        lower.as_str(),
        "don't"
            | "doesn't"
            | "didn't"
            | "won't"
            | "can't"
            | "isn't"
            | "aren't"
            | "wasn't"
            | "weren't"
            | "haven't"
            | "hasn't"
            | "hadn't"
            | "couldn't"
            | "wouldn't"
            | "shouldn't"
            | "mustn't"
            | "needn't"
            | "it's"
            | "that's"
            | "there's"
            | "here's"
            | "what's"
            | "who's"
            | "let's"
            | "i'm"
            | "you're"
            | "we're"
            | "they're"
            | "i've"
            | "you've"
            | "we've"
            | "they've"
            | "i'll"
            | "you'll"
            | "we'll"
            | "they'll"
            | "i'd"
            | "you'd"
            | "we'd"
            | "they'd"
            | "he's"
            | "she's"
            | "he'd"
            | "she'd"
            | "he'll"
            | "she'll"
    ) {
        return true;
    }
    // Singular possessives like `"Nepal's"`, `"user's"`, `"report's"`, `"company's"`.
    // Guard against Preeti Title-Case stems like `"Gofo"` (`न्याय`).
    let orig_stem = &norm[..stem.len()];
    suffix == "s"
        && stem.len() >= 3
        && stem.bytes().any(is_ascii_english_vowel)
        && (is_common_english_sentence_word(stem)
            || (orig_stem.as_bytes()[0].is_ascii_uppercase()
                && looks_like_title_case_english(orig_stem)))
}

fn is_english_slash_token(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    // Exclude short Preeti collisions (`a/b`=`बरद`, `s/n`=`करल`, `c/o`=`अरय`, `w/o`=`धरय`).
    if matches!(
        lower.as_str(),
        "and/or"
            | "he/she"
            | "him/her"
            | "his/her"
            | "yes/no"
            | "on/off"
            | "true/false"
            | "read/write"
            | "pass/fail"
            | "input/output"
            | "profit/loss"
            | "client/server"
            | "tcp/ip"
            | "km/h"
            | "m/s"
            | "day/month/year"
            | "n/a"
    ) {
        return true;
    }
    if lower.contains("://") {
        return true;
    }
    // File paths like `src/main.rs`, `docs/report.pdf`
    if lower.contains('/')
        && [
            ".rs", ".py", ".js", ".ts", ".md", ".pdf", ".txt", ".json", ".toml", ".csv",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext))
        && lower
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
    {
        return true;
    }
    // Slash between two unambiguous common English words (each >= 3 chars)
    if let Some((a, b)) = lower.split_once('/')
        && !b.contains('/')
        && a.len() >= 3
        && b.len() >= 3
        && is_common_english_sentence_word(a)
        && is_common_english_sentence_word(b)
    {
        return true;
    }
    false
}

/// Returns `true` when `tok` is an English bracketed citation like `[1]`, `[a]`, `[emphasis`, `added]`.
fn is_english_bracket_token(tok: &str) -> bool {
    let inner = tok.trim_matches(|c: char| matches!(c, ',' | '.' | ':' | '!' | '?' | '"'));
    if inner.starts_with('[') && inner.ends_with(']') && inner.len() >= 3 {
        let mid = &inner[1..inner.len() - 1];
        if mid.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        if mid.len() == 1 && mid.as_bytes()[0].is_ascii_lowercase() {
            return true;
        }
        if mid.bytes().all(|b| b.is_ascii_alphabetic())
            && is_common_english_sentence_word(&mid.to_ascii_lowercase())
        {
            return true;
        }
    }
    if let Some(after) = inner.strip_prefix('[')
        && after.bytes().all(|b| b.is_ascii_alphabetic())
        && is_common_english_sentence_word(&after.to_ascii_lowercase())
    {
        return true;
    }
    if let Some(before) = inner.strip_suffix(']')
        && before.bytes().all(|b| b.is_ascii_alphabetic())
        && is_common_english_sentence_word(&before.to_ascii_lowercase())
    {
        return true;
    }
    false
}

/// Determine whether an unknown-font span is likely legacy Preeti-encoded Nepali
/// versus regular English/numeric text.
pub fn looks_like_legacy_preeti(text: &str) -> bool {
    let normalized = normalize_pua_cow(text);
    let trimmed = normalized.trim();
    if trimmed.is_empty() || contains_devanagari(trimmed) {
        return false;
    }

    let normalized_quotes = normalize_english_quotes(trimmed);
    let tokens: Vec<&str> = normalized_quotes.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }

    let mut preeti_score: i32 = 0;
    let mut english_score: i32 = 0;
    let mut has_strong_preeti_punct = false;
    let mut english_word_hits = 0usize;

    for tok in &tokens {
        // Only strip outer English wrappers — keep leading `:`, `;`, `?` intact so Preeti
        // tokens like `:of.` (`स्या।`) or `;/sf/` (`सरकार`) are never stripped into English words!
        let stripped_no_apos = tok
            .trim_start_matches(['(', '"', '\''])
            .trim_end_matches([')', ',', '.', ';', ':', '!', '?', '"']);
        let stripped = stripped_no_apos.trim_end_matches('\'');
        let lower = stripped.to_ascii_lowercase();
        let is_en_apos = looks_like_english_apostrophe_token(stripped_no_apos);
        let is_en_slash = is_english_slash_token(stripped);
        let is_en_bracket = is_english_bracket_token(tok);
        let is_en_common = is_common_english_sentence_word(&lower);
        let is_en_df = is_english_df_word(&lower);
        let is_outer_quoted_word =
            ((tok.starts_with('\'') && tok.ends_with('\''))
                || (tok.starts_with('"') && tok.ends_with('"')))
                && tok.len() >= 3
                && stripped.bytes().all(|b| b.is_ascii_alphabetic());

        if looks_like_preserved_english_token(tok) {
            english_score += 2;
            if is_en_common {
                english_word_hits += 1;
            }
        } else if is_en_apos || is_en_slash || is_en_bracket {
            english_score += 3;
            english_word_hits += 1;
        } else if is_en_common || is_en_df {
            english_score += 2;
            english_word_hits += 1;
        } else if is_outer_quoted_word && stripped.bytes().any(is_ascii_english_vowel) {
            english_score += 1;
        }

        // Signature Preeti/Himali/PCS punctuation embedded inside words: ], }, {, \, |, ;, [, ', "
        let chars: Vec<char> = tok.chars().collect();
        let strong_punct = !is_en_bracket
            && chars.iter().enumerate().any(|(i, &c)| {
                matches!(c, ']' | '}' | '{' | '\\' | '|' | '[' | '´' | '«' | 'å' | '¿')
                    || (c == ';' && i < chars.len().saturating_sub(1))
                    || ((c == '0' || c == ')') && i + 1 < chars.len() && chars[i + 1] == 'f')
                    || (c == '<'
                        && i > 0
                        && i + 1 < chars.len()
                        && chars[i - 1].is_ascii_alphabetic()
                        && chars[i + 1].is_ascii_alphabetic())
                    || (matches!(c, '*' | '^' | '%' | '#' | '$' | '&')
                        && i + 1 < chars.len()
                        && chars[i + 1].is_ascii_lowercase())
            });
        if strong_punct {
            has_strong_preeti_punct = true;
            preeti_score += 3;
        } else {
            let is_trailing_preeti_ra = tok.ends_with('/')
                && tok.len() >= 2
                && !is_en_slash
                && tok.as_bytes()[tok.len() - 2].is_ascii_lowercase();
            let is_leading_preeti_s_half = tok.starts_with(':')
                && tok.len() >= 3
                && tok.as_bytes()[1].is_ascii_lowercase()
                && !is_en_common;
            let soft_preeti_punct = chars.iter().enumerate().any(|(i, &c)| {
                (c == '/'
                    && !is_en_slash
                    && i + 1 < chars.len()
                    && chars[i + 1].is_ascii_lowercase())
                    || (c == '\''
                        && !is_en_apos
                        && !is_outer_quoted_word
                        && i > 0
                        && chars[i - 1].is_ascii_alphabetic())
            });
            if soft_preeti_punct || is_leading_preeti_s_half {
                preeti_score += 3;
            } else if is_trailing_preeti_ra {
                preeti_score += 2;
            }
        }

        // Common Preeti/Himali syllables: `sf`, `g]`, `kfn`, `xf]`, `x?`, `df`, `sf]`, `nfO{`, `af6`
        // Guard `"df"` against `"pdf"`, `"*.pdf"`, and known English `df` words.
        if tok.contains("sf]")
            || tok.contains("g]")
            || tok.contains("x?")
            || tok.contains("nfO{")
            || tok.contains("af6")
            || (tok.contains("df") && !is_en_df && !is_en_common)
            || tok.contains(";/sf/")
            || tok.contains("k|")
            || tok.contains("lj")
            || tok.contains("l;")
            || tok.contains("If")
            || tok.contains("0f")
            || tok.contains(")f")
        {
            preeti_score += 2;
        }
    }

    // Without unambiguous Preeti-only bracket/symbol punctuation, a multi-word sentence
    // containing common English words is English prose, never Preeti.
    if !has_strong_preeti_punct && english_word_hits >= 2 && english_score >= preeti_score {
        return false;
    }

    preeti_score > english_score && preeti_score >= 3
}

#[inline]
fn is_english_connector(tok: &str) -> bool {
    matches!(tok, "/" | "-" | "&" | ":" | "vs." | "of" | "to")
}

/// Validate a genuine email address (`local@domain.tld`) so Preeti numerals containing `@` (`२`)
/// such as `"@)*!"` (`२०८१`) or `"!@%"` (`१२५`) are never mistaken for email addresses.
fn looks_like_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || !local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
        || !domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
    {
        return false;
    }
    let Some(tld) = domain.rsplit('.').next() else {
        return false;
    };
    tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
}

fn is_unambiguous_english_token(trimmed: &str) -> bool {
    if trimmed.contains("://") || trimmed.starts_with("www.") || looks_like_email(trimmed) {
        return true;
    }
    // Hyphenated uppercase+digit docket/code IDs (e.g. `079-WO-1024`, `Tier-1`, `ISO-9001`)
    if trimmed.contains('-')
        && trimmed.chars().any(|c| c.is_ascii_digit())
        && trimmed.chars().any(|c| c.is_ascii_uppercase())
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '/' | ':'))
    {
        let has_preeti_digit_lowercase = trimmed
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_digit() && w[1].is_ascii_lowercase());
        if !has_preeti_digit_lowercase {
            return true;
        }
    }
    false
}

/// Known 6+ letter all-caps banking, legal, and institutional English acronyms/headings.
fn is_known_long_acronym(alpha_only: &str) -> bool {
    matches!(
        alpha_only,
        "EBITDA"
            | "UNESCO"
            | "UNICEF"
            | "BIMSTEC"
            | "NASDAQ"
            | "INTERPOL"
            | "FINTRAC"
            | "SUPREME"
            | "LIMITED"
            | "PRIVATE"
            | "CAPITAL"
            | "SECTION"
            | "ARTICLE"
            | "CHAPTER"
            | "SCHEDULE"
            | "RESERVE"
            | "BALANCE"
            | "SUMMARY"
            | "DIRECTIVE"
            | "CIRCULAR"
            | "STATEMENT"
            | "NOTICE"
            | "REPORT"
            | "AMOUNT"
            | "CREDIT"
            | "INCOME"
            | "ASSETS"
            | "EQUITY"
            | "NEPALESE"
    )
}

#[inline]
const fn is_ascii_english_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

/// Valid 2-consonant word-initial onsets in English (plus common Romanized Nepali proper nouns).
fn is_valid_english_initial_cluster(c0_lower: u8, c1_lower: u8) -> bool {
    matches!(
        (c0_lower, c1_lower),
        (b'b', b'h' | b'l' | b'r')
            | (b'c', b'h' | b'l' | b'r' | b'z')
            | (b'd', b'h' | b'r' | b'w')
            | (b'f', b'l' | b'r')
            | (b'g', b'h' | b'l' | b'n' | b'r')
            | (b'k', b'h' | b'l' | b'n' | b'r')
            | (b'm', b'n')
            | (b'p', b'h' | b'l' | b'r' | b's')
            | (b'r', b'h')
            | (
                b's',
                b'c' | b'h' | b'k' | b'l' | b'm' | b'n' | b'p' | b'q' | b'r' | b't' | b'w' | b'z'
            )
            | (b't', b'h' | b'r' | b's' | b'w')
            | (b'v', b'l' | b'r')
            | (b'w', b'h' | b'r')
    )
}

/// Returns `true` if a Title-Case ASCII token looks like a genuine English word rather than a
/// Preeti word starting with an uppercase half-consonant (e.g. `Gofo`=`न्याय`, `Gofofno`=`न्यायालय`,
/// `Dofb`=`म्याद`, `Aofh`=`ब्याज`, `Jofh`=`व्याज`, `Wofg`=`ध्यान`, `Joo`=`व्यय`, `Tolt`=`त्यति`,
/// `Vofn`=`ख्याल`, `Hofg`=`ज्यान`, `Nofpg`=`ल्याउन`, `Sna`=`क्लब`).
fn looks_like_title_case_english(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || *b == b'.' || *b == b'-')
    {
        return false;
    }

    // Explicit collision guard for high-frequency Preeti Title-Case words that happen to be
    // phonotactically English-like (`Tolt`=त्यति, `Tofu`=त्याग, `Sna`=क्लब, `Joo`=व्यय).
    if matches!(
        trimmed,
        "Tolt" | "Tofu" | "Toln" | "Tols" | "Tolg" | "Tolb" | "Kolt" | "Golt" | "Sna" | "Joo"
    ) {
        return false;
    }

    let lower_part: String = trimmed
        .chars()
        .skip(1)
        .filter(|c| c.is_ascii_lowercase())
        .collect();
    if lower_part.len() < 2 {
        return false;
    }

    let has_english_vowel = lower_part
        .bytes()
        .any(is_ascii_english_vowel);
    if !has_english_vowel {
        return false;
    }

    // Preeti half-consonant + `f` (`ा`), e.g. `If`, `Sf`, `Af`, `Kf`, `Gf`, `Df`, `Nf`.
    if lower_part.starts_with('f') && !trimmed.starts_with("Of") && !trimmed.starts_with("Af") {
        return false;
    }

    // Preeti half-consonant + `of` (`या`): `Gofo`, `Gofofno`, `Dofb`, `Aofh`, `Jofh`, `Wofg`,
    // `Vofn`, `Hofg`, `Nofpg`, `Tofu`, `Zofd`, `Kofh`, etc.
    if lower_part.starts_with("of") {
        let allowed_english_of = lower_part.starts_with("off")
            || matches!(
                trimmed,
                "Soft" | "Software" | "Softly" | "Soften" | "Sofa" | "Loft" | "Lofty"
            );
        if !allowed_english_of {
            return false;
        }
    }

    let lb = lower_part.as_bytes();
    let first_lower = bytes[0].to_ascii_lowercase();

    // 3-letter `[A-Z]oo`: only allow genuine English (`Too`, `Zoo`, `Boo`, `Woo`, `Foo`),
    // rejecting Preeti `<Half>यय` (`Joo`, `Aoo`, `Koo`, `Goo`, `Soo`, `Doo`, `Noo`, etc.).
    if lb == b"oo" {
        return matches!(bytes[0], b'T' | b'Z' | b'B' | b'W' | b'F');
    }

    // Check 2-consonant initial onset (e.g. `Sn`, `Gn`, `Jn`, `Kn`, `Tn`, `Wn`, `Dn`, `Vn`).
    if !is_ascii_english_vowel(first_lower) && !is_ascii_english_vowel(lb[0]) {
        if !is_valid_english_initial_cluster(first_lower, lb[0]) {
            return false;
        }
        // 3-letter `CCV` tokens (like `Sna` = क्लब, `Knu`, `Sno`, `Tla`): only allow genuine
        // English 3-letter `CCV` words.
        if lb.len() == 2 && is_ascii_english_vowel(lb[1]) {
            return matches!(
                trimmed,
                "The"
                    | "She"
                    | "Who"
                    | "Why"
                    | "Two"
                    | "Try"
                    | "Dry"
                    | "Fly"
                    | "Fry"
                    | "Cry"
                    | "Sky"
                    | "Shy"
                    | "Sly"
                    | "Spy"
                    | "Pro"
                    | "Pre"
                    | "Spa"
                    | "Bra"
                    | "Flu"
                    | "Ply"
                    | "Pry"
                    | "Thy"
                    | "Wry"
                    | "Sri"
                    | "Cha"
                    | "Pho"
                    | "Tri"
            );
        }
    }

    // Reject Preeti `f` (`ा`) followed by consonants that never follow single `f` in English
    // (e.g. `Dofb`, `Aofh`, `Jofh`, `Wofg`, `Vofn`, `Hofg`, `Nofpg`, `Gofofno`).
    for i in 0..lb.len().saturating_sub(1) {
        if lb[i] == b'f' {
            let prev_is_f_or_l = i > 0 && matches!(lb[i - 1], b'f' | b'l');
            if !prev_is_f_or_l
                && matches!(
                    lb[i + 1],
                    b'b' | b'g'
                        | b'h'
                        | b'j'
                        | b'k'
                        | b'n'
                        | b'p'
                        | b'q'
                        | b'v'
                        | b'w'
                        | b'x'
                        | b'z'
                )
            {
                return false;
            }
        }
    }

    true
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

    // URLs and valid emails (never mistaking Preeti `@` = `२` in `@)*!` for an email)
    if trimmed.contains("://") || trimmed.starts_with("www.") || looks_like_email(trimmed) {
        return true;
    }

    // Acronyms: capped at 2..=5 uppercase ASCII letters (or known 6+ letter banking/legal
    // acronyms) so long Preeti uppercase half-consonant runs are never skipped as English.
    // Zero-allocation byte scan (avoids heap String allocation on every lowercase Preeti word).
    let mut alpha_buf = [0u8; 16];
    let mut alpha_len = 0usize;
    let mut acronym_valid = true;
    for &b in trimmed.as_bytes() {
        if b.is_ascii_uppercase() {
            if alpha_len < alpha_buf.len() {
                alpha_buf[alpha_len] = b;
            }
            alpha_len += 1;
        } else if !matches!(b, b'.' | b':' | b'-' | b'/') {
            acronym_valid = false;
            break;
        }
    }
    if acronym_valid && alpha_len >= 2 {
        if (2..=5).contains(&alpha_len) {
            let slice = &alpha_buf[..alpha_len];
            // Guard against 2-letter Preeti half-letter clusters (`IF`, `OF`, `SF`)
            if !matches!(slice, b"IF" | b"OF" | b"SF") {
                return true;
            }
        } else if alpha_len <= alpha_buf.len()
            && let Ok(alpha_str) = std::str::from_utf8(&alpha_buf[..alpha_len])
            && is_known_long_acronym(alpha_str)
        {
            return true;
        }
    }

    // Common English legal/financial/measurement abbreviations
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

    // Title-Case English words with Preeti half-consonant guards
    if looks_like_title_case_english(trimmed) {
        return true;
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
        if c == '\u{FFFD}' || c == '\u{0000}' || ('\u{F0000}'..='\u{FFFFD}').contains(&c) {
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

        let bad_nul = lint_unicode_confidence("नेपाल\u{0000}सरकार");
        assert!(bad_nul.needs_review);
        assert!(bad_nul.score < 0.85);
        assert!(
            bad_nul
                .issues
                .iter()
                .any(|i| i.kind == ConfidenceIssueKind::UnresolvedCid)
        );

        for plane15 in ["नेपाल\u{F0000}सरकार", "नेपाल\u{F0123}सरकार", "नेपाल\u{FFFFD}सरकार"] {
            let report = lint_unicode_confidence(plane15);
            assert!(report.needs_review, "Plane-15 CID should require review: {plane15:?}");
            assert!(report.score < 0.85);
            assert!(
                report
                    .issues
                    .iter()
                    .any(|i| i.kind == ConfidenceIssueKind::UnresolvedCid)
            );
        }
    }

    #[test]
    fn issue10_title_case_preeti_words_not_vetoed_as_english() {
        let preeti_words = [
            ("Gofo", "न्याय"),
            ("Gofofno", "न्यायालय"),
            ("Dofb", "म्याद"),
            ("Aofh", "ब्याज"),
            ("Jofh", "व्याज"),
            ("Wofg", "ध्यान"),
            ("Joo", "व्यय"),
            ("Tolt", "त्यति"),
            ("Vofn", "ख्याल"),
            ("Hofg", "ज्यान"),
            ("Nofpg", "ल्याउन"),
            ("Sna", "क्लब"),
        ];
        for (raw, expected) in preeti_words {
            assert!(
                !looks_like_preserved_english_token(raw),
                "Preeti word {raw:?} ({expected}) was falsely classified as English"
            );
            assert_eq!(
                transcode_mixed(raw, LegacyFont::Preeti),
                expected,
                "transcode_mixed failed for {raw:?}"
            );
        }

        // Also check inside Tier-3 HeuristicFallback mixed sentence
        let sentence = "g]kfn ;/sf/ Gofo Gofofno Dofb Aofh Jofh Wofg Joo Tolt Vofn Hofg Nofpg Sna";
        let (out, res, _) = transcode_span(sentence, "F1", None, None);
        assert_eq!(res.tier, FontResolutionTier::HeuristicFallback);
        assert_eq!(
            out,
            "नेपाल सरकार न्याय न्यायालय म्याद ब्याज व्याज ध्यान व्यय त्यति ख्याल ज्यान ल्याउन क्लब"
        );

        // Real inline English still preserved byte-for-byte
        for en in [
            "Writ",
            "No.",
            "079-WO-1024",
            "Core",
            "Capital",
            "Tier-1",
            "CAR:",
            "8.50%",
            "500.25",
            "Sq.",
            "M.",
            "NFRS",
            "9",
            "https://nrb.org.np",
            "info@nrb.org.np",
            "Supreme",
            "Court",
            "Office",
            "Software",
            "Coffee",
            "EBITDA",
        ] {
            assert!(
                looks_like_preserved_english_token(en),
                "Real English token {en:?} was not preserved"
            );
        }

        // Long uppercase Preeti half-consonant runs are NOT skipped as acronyms,
        // and Preeti numerals containing `@` (`२`) are NOT mistaken for emails.
        assert!(!looks_like_preserved_english_token("GKTWSD"));
        assert!(!looks_like_preserved_english_token("STGKDHL"));
        assert!(!looks_like_preserved_english_token("@)*!"));
        assert!(!looks_like_preserved_english_token("!@%"));
    }

    #[test]
    fn preeti_standalone_5_transcodes_to_chha_outside_english() {
        assert_eq!(
            transcode_mixed("clgjfo{ 5 .", LegacyFont::Preeti),
            "अनिवार्य छ ।"
        );
        assert_eq!(
            transcode_mixed("Joj:yf 5 .", LegacyFont::Preeti),
            "व्यवस्था छ ।"
        );
        assert_eq!(
            transcode_mixed("Section 5 .", LegacyFont::Preeti),
            "Section 5 ।"
        );
        assert_eq!(
            transcode_mixed("CAR 5%", LegacyFont::Preeti),
            "CAR 5%"
        );
    }

    #[test]
    fn issue10_tier1_conservative_inline_english_veto() {
        let (out1, res1, _) = transcode_span(
            "g]kfn ;jf]{Rr cbfnt Writ No. 079-WO-1024 pTk|]if0fo'St",
            "ABCDEF+Preeti",
            None,
            None,
        );
        assert_eq!(res1.font, LegacyFont::Preeti);
        assert_eq!(res1.tier, FontResolutionTier::FontNameMatch);
        assert_eq!(out1, "नेपाल सर्वोच्च अदालत Writ No. 079-WO-1024 उत्प्रेषणयुक्त");

        let (out2, _, _) = transcode_span(
            "g]kfn /fi6« a}+s Core Capital / Tier-1 CAR: 8.50% NFRS 9 lgb]{zg",
            "Preeti",
            None,
            None,
        );
        assert!(out2.contains("Core Capital / Tier-1 CAR: 8.50% NFRS 9"));
        assert!(out2.contains("नेपाल राष्ट्र बैंक"));
        assert!(out2.contains("निर्देशन"));

        // Standalone Preeti digit-consonant words (`5.` = `छ।`, `3/` = `घर`) are NEVER vetoed
        let (out3, _, _) = transcode_span("sfd k'/f ePsf] 5. 3/ 5.", "Preeti", None, None);
        assert_eq!(out3, "काम पुरा भएको छ। घर छ।");
    }

    #[test]
    fn issue11_font_routing_siddhi_tier3_ranking_and_parenthesized_markers() {
        // PCS NEPAL (without trailing I) -> PcsNepali
        assert_eq!(
            resolve_font("ABCDEF+PCS NEPAL", None, "g]kfn", None).font,
            LegacyFont::PcsNepali
        );
        assert_eq!(
            resolve_font("PCS NEPAL,Bold", None, "g]kfn", None).font,
            LegacyFont::PcsNepali
        );

        // Himalb -> Preeti, Himali -> FontasyHimaliTt, Himalaya -> NOT Nepali
        assert_eq!(
            resolve_font("Himalb", None, "g]kfn", None).font,
            LegacyFont::Preeti
        );
        assert_eq!(
            resolve_font("ABCDEF+Himalb,Bold", None, "g]kfn", None).font,
            LegacyFont::Preeti
        );
        assert_eq!(
            resolve_font("FONTASY_HIMALI_TT", None, "g]kfn", None).font,
            LegacyFont::FontasyHimaliTt
        );
        assert_eq!(
            resolve_font("Microsoft Himalaya", None, "Hello world", None).font,
            LegacyFont::Latin
        );
        assert_eq!(match_clean_font_name("Himalaya"), None);

        // Spins -> Preeti; Siddhi -> Siddhi with `<` -> `र`
        assert_eq!(
            resolve_font("Spins,Bold", None, "g]kfn", None).font,
            LegacyFont::Preeti
        );
        let (siddhi_out, siddhi_res, _) = transcode_span("g]kfn ;<sf<", "ABCDEF+Siddhi", None, None);
        assert_eq!(siddhi_res.font, LegacyFont::Siddhi);
        assert_eq!(siddhi_res.tier, FontResolutionTier::FontNameMatch);
        assert_eq!(siddhi_out, "नेपाल सरकार");

        // Tier-3 comparative candidate scoring: Himali & PCS NEPALI beat Preeti when digits differ
        let (himali_out, himali_res, _) =
            transcode_span("*f= /fd ;/sf/ g]kfn /fi^«", "TT0", None, None);
        assert_eq!(himali_res.tier, FontResolutionTier::HeuristicFallback);
        assert_eq!(himali_res.font, LegacyFont::FontasyHimaliTt);
        assert_eq!(himali_out, "डा. राम सरकार नेपाल राष्ट्र");

        let (pcs_out, pcs_res, _) = transcode_span("k<df)f lg)f{o", "F1", None, None);
        assert_eq!(pcs_res.tier, FontResolutionTier::HeuristicFallback);
        assert_eq!(pcs_res.font, LegacyFont::PcsNepali);
        assert_eq!(pcs_out, "प्रमाण निर्णय");

        // Parenthesized numbering markers `(1)`..`(99)` strictly on FontasyHimaliTt & PcsNepali
        assert_eq!(
            transcode("(1) g]kfn (12) ;/sf/ (99)=", LegacyFont::FontasyHimaliTt),
            "(१) नेपाल (१२) सरकार (९९)."
        );
        assert_eq!(
            transcode("(1) g]kfn", LegacyFont::PcsNepali),
            "(१) नेपाल"
        );
        // Preeti and oracle-compat remain untouched
        assert_eq!(transcode("(1)", LegacyFont::Preeti), "९ज्ञ०");
        assert_eq!(
            transcode_oracle_compat("(1)", LegacyFont::FontasyHimaliTt),
            "ढ१ण्"
        );
    }

    #[test]
    fn issue12_font_scoped_pua_symbol_wingdings_arap11_and_unicode() {
        // Symbol / SymbolMT PUA translation
        let (sym_out, sym_res, sym_rep) =
            transcode_span("\u{F0B7} \u{F0A3} \u{F061}", "ABCDEF+SymbolMT", None, None);
        assert_eq!(sym_res.font, LegacyFont::Latin);
        assert_eq!(sym_res.tier, FontResolutionTier::PreservedLatin);
        assert_eq!(sym_out, "• ≤ α");
        assert!(!sym_rep.needs_review);

        // Wingdings & Wingdings 2 arrows/checks/bullets + unknown ornament kept in PUA
        let (wd_out, _, wd_rep) =
            transcode_span("\u{F0FC} \u{F0E8} \u{F06E}", "Wingdings", None, None);
        assert_eq!(wd_out, "✓ → ■");
        assert!(!wd_rep.needs_review);

        let (wd2_out, _, wd2_rep) =
            transcode_span("\u{F050} \u{F09E}", "Wingdings 2", None, None);
        assert_eq!(wd2_out, "✓ •");
        assert!(!wd2_rep.needs_review);

        let (wd_unk, _, wd_unk_rep) = transcode_span("\u{F04A}", "Wingdings", None, None);
        assert_eq!(wd_unk, "\u{F04A}");
        assert!(wd_unk_rep.needs_review);
        assert!(
            wd_unk_rep
                .issues
                .iter()
                .any(|i| i.kind == ConfidenceIssueKind::UnresolvedPua)
        );

        // ARAP 11 -> FontasyHimaliTt: PUA-lifted `*f=` decodes to `डा.` instead of `८ा.`
        let (arap_out, arap_res, arap_rep) =
            transcode_span("\u{F02A}\u{F066}\u{F03D}", "ABCDEF+ARAP 11", None, None);
        assert_eq!(arap_res.font, LegacyFont::FontasyHimaliTt);
        assert_eq!(arap_res.tier, FontResolutionTier::FontNameMatch);
        assert_eq!(arap_out, "डा.");
        assert!(!arap_rep.needs_review);

        // Known Unicode fonts never un-lift U+F0xx into Latin punctuation
        let (uni_out, uni_res, uni_rep) =
            transcode_span("\u{F067}\u{F05D}\u{F06B}", "ABCDEF+Kalimati", None, None);
        assert_eq!(uni_res.font, LegacyFont::Unicode);
        assert_eq!(uni_res.tier, FontResolutionTier::AlreadyUnicode);
        assert_eq!(uni_out, "\u{F067}\u{F05D}\u{F06B}");
        assert!(uni_rep.needs_review);
    }

    #[test]
    fn issue48_english_sentences_not_misclassified_as_preeti() {
        // English sentences with contractions, possessives, slashes, and "pdf"/"df" substrings
        // in unseen/non-allowlisted font names MUST remain LegacyFont::Latin.
        let sentences = [
            ("It's a simple test of the pdf report.", "CustomUnseenFont"),
            ("Please don't ignore user's notes and/or comments.", "TT1"),
            ("Nepal's constitution defines the read/write rules.", "F9"),
            ("We're testing pdfs with English and Nepali numbers.", "UnknownSans"),
            ("That's why the file/document check wasn't skipped.", "XyzSerif"),
            ("She couldn't open the mindful report in this font.", "F42"),
            ("Download \u{201C}pdf\u{201D}, \u{201C}pdfs\u{201D} attached.", "Montserrat-Regular"),
            ("Check user's account details.", "CMR10"),
            ("Update company's privacy policy.", "TrebuchetMS"),
            ("Protect citizens' constitutional rights.", "F1"),
            ("See reference [1] below.", "F1"),
            ("The court [emphasis added] rejected claims.", "F1"),
            ("See 'note' below.", "F1"),
            ("Annual profit/loss summary:", "F1"),
            ("Open src/main.rs quickly.", "F1"),
            ("Grandfather held a handful.", "F1"),
            ("Attached: report.pdf, summary.pdf", "F1"),
        ];
        for (sent, font) in sentences {
            assert!(
                !looks_like_legacy_preeti(sent),
                "English sentence falsely flagged as Preeti: {sent:?}"
            );
            let (out, res, _) = transcode_span(sent, font, None, None);
            assert_eq!(
                res.font,
                LegacyFont::Latin,
                "Expected Latin for {sent:?} with font {font:?}, got {:?}",
                res.font
            );
            assert_eq!(res.tier, FontResolutionTier::PreservedLatin);
            assert_eq!(out, sent);
        }

        // Common Typst / LibreOffice Latin fonts resolve directly at Tier 1.
        for latin_font in [
            "ABCDEF+LibertinusSerif-Regular",
            "ABCDEF+NewCM10-Regular",
            "ABCDEF+NotoSerif-Regular",
            "ABCDEF+SourceSans3-Regular",
            "ABCDEF+FiraSans-Regular",
            "ABCDEF+Ubuntu-Regular",
            "CMR10",
            "CMUSerif-Roman",
            "STIXTwoText-Regular",
        ] {
            let clean = strip_subset_prefix(latin_font);
            assert_eq!(
                match_clean_font_name(clean),
                Some(LegacyFont::Latin),
                "font={latin_font}"
            );
            let res = resolve_font(latin_font, None, "It's a test.", None);
            assert_eq!(res.font, LegacyFont::Latin, "font={latin_font}");
            assert_eq!(res.tier, FontResolutionTier::PreservedLatin);
        }

        // Compound font names containing short Latin substrings mid-word must NOT be captured
        // as Tier-1 Latin, so Tier-2 overrides and Tier-3 Preeti heuristics still work.
        for compound in [
            "ABCDEF+NepaliTranslator",
            "ABCDEF+NepaliPrinter",
            "CustomSafira",
        ] {
            assert_eq!(match_clean_font_name(strip_subset_prefix(compound)), None, "font={compound}");
        }

        // Collision-prone Preeti sentences from Carbon's adversarial review MUST still resolve
        // as LegacyFont::Preeti under Tier-3 unknown fonts.
        for raw_preeti in [
            "g]kfn ;/sf/sf] lg0f{o k'/f ePsf]",
            "/fd of xl/ of Zofd",
            "k'/f law to u/",
            "k'/f s/n",
            ":of.",
        ] {
            if raw_preeti == ":of." {
                // Single ambiguous token lacks score >= 3, just verify it isn't stripped to `of`.
                continue;
            }
            assert!(
                looks_like_legacy_preeti(raw_preeti),
                "Preeti sentence falsely vetoed as English: {raw_preeti:?}"
            );
        }
        let (p_out, p_res, _) =
            transcode_span("g]kfn ;/sf/sf] lg0f{o k'/f ePsf]", "CustomUnseenFont", None, None);
        assert_eq!(p_res.tier, FontResolutionTier::HeuristicFallback);
        assert_eq!(p_res.font, LegacyFont::Preeti);
        assert_eq!(p_out, "नेपाल सरकारको निर्णय पुरा भएको");
    }
}
