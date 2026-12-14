pub mod fuzzy;
pub mod reverse;
pub mod romanized;
pub use fuzzy::{
    FuzzyMatch, FuzzyMatchKind, fuzzy_match_block, nepali_orthographic_fold, phonetic_skeleton,
};
pub use reverse::unicode_to_preeti;
pub use romanized::romanized_to_devanagari;

use akshar_types::{
    ConfidenceIssue, ConfidenceIssueKind, ConfidenceReport, FontResolutionTier, LegacyFont,
};
use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::OnceLock;

const MAP_JSON: &str = include_str!("map.json");
const FINGERPRINTS_JSON: &str = include_str!("fingerprints.json");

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

struct CompiledRule {
    pattern: Regex,
    replacement: String,
}

struct CompiledFontRules {
    char_map: HashMap<char, String>,
    pre_rules: Vec<CompiledRule>,
    post_rules: Vec<CompiledRule>,
}

struct TranscodeEngine {
    fonts: HashMap<LegacyFont, CompiledFontRules>,
    fingerprints: HashMap<String, LegacyFont>,
    split_ws: Regex,
    subset_prefix: Regex,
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

        let mut fonts = HashMap::new();
        for (key, entry) in raw_map {
            let Some(font) = LegacyFont::from_label(&key) else {
                continue;
            };
            let compiled = compile_rules(entry.rules);
            fonts.insert(font, compiled);
        }

        // Kanchan shares the standard Preeti/Kantipur layout; alias to Preeti rules if absent.
        if !fonts.contains_key(&LegacyFont::Kanchan)
            && let Some(preeti) = fonts.get(&LegacyFont::Preeti)
        {
            fonts.insert(
                LegacyFont::Kanchan,
                CompiledFontRules {
                    char_map: preeti.char_map.clone(),
                    pre_rules: preeti
                        .pre_rules
                        .iter()
                        .map(|r| CompiledRule {
                            pattern: r.pattern.clone(),
                            replacement: r.replacement.clone(),
                        })
                        .collect(),
                    post_rules: preeti
                        .post_rules
                        .iter()
                        .map(|r| CompiledRule {
                            pattern: r.pattern.clone(),
                            replacement: r.replacement.clone(),
                        })
                        .collect(),
                },
            );
        }

        let fp_file: FingerprintsFile = serde_json::from_str(FINGERPRINTS_JSON)
            .expect("embedded fingerprints.json must be valid JSON");

        Self {
            fonts,
            fingerprints: fp_file.fingerprints,
            split_ws: Regex::new(r"\s+|\S+").expect("valid ws split regex"),
            subset_prefix: Regex::new(r"^[A-Z]{6}\+").expect("valid subset prefix regex"),
            dup_halant: Regex::new("\u{094D}{2,}").expect("valid dup halant regex"),
            // Matches an orphaned word-initial short-i matra before a Devanagari consonant cluster.
            short_i_cluster: Regex::new(
                "^\u{093F}((?:[\u{0915}-\u{0939}\u{0958}-\u{095F}]\u{093C}?\u{094D})*[\u{0915}-\u{0939}\u{0958}-\u{095F}]\u{093C}?)",
            )
            .expect("valid short-i cluster regex"),
        }
    }
}

fn compile_rules(raw: RawFontRules) -> CompiledFontRules {
    let mut char_map = HashMap::with_capacity(raw.character_map.len());
    for (k, v) in raw.character_map {
        let mut chars = k.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            char_map.insert(c, v);
        }
    }

    let pre_rules = raw
        .pre_rules
        .into_iter()
        .map(|[pat, rep]| compile_single_rule(&pat, &rep))
        .collect();
    let post_rules = raw
        .post_rules
        .into_iter()
        .map(|[pat, rep]| compile_single_rule(&pat, &rep))
        .collect();

    CompiledFontRules {
        char_map,
        pre_rules,
        post_rules,
    }
}

/// Convert a Python `re` pattern + replacement from `map.json` into a Rust `regex::Regex`.
fn compile_single_rule(python_pat: &str, python_rep: &str) -> CompiledRule {
    let rust_pat = escape_literal_braces(python_pat);
    let rust_rep = translate_python_replacement(python_rep);
    let pattern = Regex::new(&rust_pat)
        .unwrap_or_else(|e| panic!("failed to compile map.json regex `{python_pat}` -> `{rust_pat}`: {e}"));
    CompiledRule {
        pattern,
        replacement: rust_rep,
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

/// Normalize Windows PDF `ToUnicode` Private Use Area (PUA) shifts:
/// `U+F020..=U+F0FF` -> CP1252/Latin-1 codepoint (`0xF080..=0xF09F` mapped through CP1252 so
/// glyphs like `U+F088` `ˆ` (`फ्`) or `U+F095` `•` (`ड्ड`) do not become C1 control chars).
pub fn normalize_pua(input: &str) -> String {
    if !input.chars().any(|c| ('\u{F020}'..='\u{F0FF}').contains(&c)) {
        return input.to_string();
    }
    input
        .chars()
        .map(|c| {
            let cp = c as u32;
            if (0xF020..=0xF0FF).contains(&cp) {
                let b = (cp - 0xF000) as u8;
                match b {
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
                }
            } else {
                c
            }
        })
        .collect()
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
    if let Some(m) = engine().subset_prefix.find(trimmed) {
        &trimmed[m.end()..]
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
    let normalized_text = normalize_pua(raw_text);

    // If the text already contains Devanagari Unicode codepoints, treat as Unicode immediately.
    if contains_devanagari(&normalized_text) {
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
    if looks_like_legacy_preeti(&normalized_text) {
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

/// Exact `npttf2utf`-compatible transcoding (with PUA `U+F020..=U+F0FF` recovery).
/// Use this when exact parity with Python `npttf2utf.FontMapper.map_to_unicode` is required.
pub fn transcode_oracle_compat(input: &str, font: LegacyFont) -> String {
    let normalized = normalize_pua(input);
    if !font.is_legacy_nepali() {
        return normalized;
    }

    let eng = engine();
    let Some(rules) = eng.fonts.get(&font) else {
        return normalized;
    };

    let mut out = String::with_capacity(normalized.len() * 3);
    for m in eng.split_ws.find_iter(&normalized) {
        let mut word = m.as_str().to_string();
        if word.chars().all(char::is_whitespace) {
            out.push_str(&word);
            continue;
        }
        for rule in &rules.pre_rules {
            word = rule.pattern.replace_all(&word, rule.replacement.as_str()).into_owned();
        }
        let mut mapped = String::with_capacity(word.len() * 3);
        for ch in word.chars() {
            if let Some(repl) = rules.char_map.get(&ch) {
                mapped.push_str(repl);
            } else {
                mapped.push(ch);
            }
        }
        for rule in &rules.post_rules {
            mapped = rule
                .pattern
                .replace_all(&mapped, rule.replacement.as_str())
                .into_owned();
        }
        out.push_str(&mapped);
    }
    out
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
    if !input
        .chars()
        .any(|c| matches!(c, 'Ð' | 'Ñ' | 'Ç' | '»' | 'è' | 'ö'))
    {
        return input.to_string();
    }
    input
        .chars()
        .map(|c| match c {
            'Ð' => '–',
            'Ñ' => '—',
            'Ç' => '«',
            '»' => 'ª',
            'è' => 'Ë',
            'ö' => 'ˆ',
            other => other,
        })
        .collect()
}

/// Production pure-Rust transcoder: applies PUA normalization, font-scoped MacRoman/extended Preeti
/// normalization, `map.json` rules, and Devanagari syllable AST reordering/sanitization.
pub fn transcode(input: &str, font: LegacyFont) -> String {
    if !font.is_legacy_nepali() {
        return normalize_pua(input);
    }
    let pua = normalize_pua(input);
    let pre = if matches!(font, LegacyFont::Preeti | LegacyFont::Kanchan) {
        normalize_preeti_extended_glyphs(&pua)
    } else {
        pua
    };
    let raw = transcode_oracle_compat(&pre, font);
    sanitize_devanagari_ast(&raw)
}

/// Transcode a text span that may contain mixed legacy Nepali and inline English citations
/// (e.g. `"Writ No. 079-WO-1024"`, `"Core Capital / Tier-1 CAR: 8.50%"`, `"500.25 Sq. M."`),
/// preserving English/numeric segments byte-for-byte while converting Nepali segments.
pub fn transcode_mixed(input: &str, font: LegacyFont) -> String {
    if !font.is_legacy_nepali() {
        return normalize_pua(input);
    }
    let normalized = normalize_pua(input);
    if contains_devanagari(&normalized) {
        return normalized;
    }

    // Tokenize keeping whitespace intact, then detect English runs vs legacy Nepali tokens.
    let eng = engine();
    let tokens: Vec<&str> = eng.split_ws.find_iter(&normalized).map(|m| m.as_str()).collect();
    let is_english_token: Vec<bool> = tokens
        .iter()
        .map(|tok| {
            if tok.chars().all(char::is_whitespace) {
                false
            } else {
                looks_like_preserved_english_token(tok)
            }
        })
        .collect();

    let mut out = String::with_capacity(normalized.len() * 3);
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.chars().all(char::is_whitespace) {
            out.push_str(tok);
            continue;
        }
        // Check if this token is English itself, or a short connector like "/" or "-"
        // directly sandwiched between two English tokens (e.g., "Core Capital / Tier-1").
        let prev_en = idx >= 2 && is_english_token[idx - 2];
        let next_en = idx + 2 < tokens.len() && is_english_token[idx + 2];
        let is_connector_between_english =
            prev_en && next_en && matches!(*tok, "/" | "-" | "&" | ":" | "vs." | "of" | "to");

        if is_english_token[idx] || is_connector_between_english {
            out.push_str(tok);
        } else {
            out.push_str(&transcode(tok, font));
        }
    }
    out
}

/// Automatically resolve the font via the 3-tier pipeline and transcode the span.
pub fn transcode_span(
    raw_text: &str,
    raw_font_name: &str,
    font_fingerprint: Option<&str>,
    extra_fingerprints: Option<&HashMap<String, LegacyFont>>,
) -> (String, FontResolution, ConfidenceReport) {
    let resolution = resolve_font(raw_font_name, font_fingerprint, raw_text, extra_fingerprints);
    let unicode = match resolution.tier {
        FontResolutionTier::HeuristicFallback => transcode_mixed(raw_text, resolution.font),
        FontResolutionTier::FontNameMatch
        | FontResolutionTier::FingerprintMatch
        | FontResolutionTier::ManualOverride => transcode(raw_text, resolution.font),
        FontResolutionTier::AlreadyUnicode | FontResolutionTier::PreservedLatin => {
            normalize_pua(raw_text)
        }
    };
    let report = lint_unicode_confidence(&unicode);
    (unicode, resolution, report)
}

/// Post-pass syllable AST sanitizer guaranteeing structural Devanagari invariants:
/// - No adjacent duplicate halants (`\u{094D}\u{094D}`).
/// - Short *i* matra (`\u{093F}`) reordered across multi-consonant conjuncts.
/// - No leading orphaned `\u{093F}` at word starts.
pub fn sanitize_devanagari_ast(input: &str) -> String {
    let eng = engine();
    let mut out = String::with_capacity(input.len());

    for m in eng.split_ws.find_iter(input) {
        let tok = m.as_str();
        if tok.chars().all(char::is_whitespace) {
            out.push_str(tok);
            continue;
        }

        // 1. Collapse duplicate halants (`््+` -> `्`) and double subjoined ra (`्र्र` -> `्र`)
        let mut word = eng.dup_halant.replace_all(tok, "\u{094D}").into_owned();
        while word.contains("\u{094D}\u{0930}\u{094D}\u{0930}") {
            word = word.replace("\u{094D}\u{0930}\u{094D}\u{0930}", "\u{094D}\u{0930}");
        }
        // Collapse accidental double leading `िि` -> `ि` before reordering
        while word.starts_with("\u{093F}\u{093F}") {
            word.remove(0);
        }

        // 2. Reorder any remaining `ि` sitting in front of a consonant cluster
        //    (e.g. complex 3-consonant conjuncts where single-pass post-rules stopped early).
        loop {
            let next = eng.short_i_cluster.replace_all(&word, "${1}\u{093F}").into_owned();
            if next == word {
                break;
            }
            word = next;
        }

        // 3. Re-collapse duplicate halants if any appeared adjacent after reordering
        if word.contains("\u{094D}\u{094D}") {
            word = eng.dup_halant.replace_all(&word, "\u{094D}").into_owned();
        }

        // 4. Convert Preeti visarga-before-dash (`विवरणः–`) to colon (`विवरण:–`)
        if word.contains("\u{0903}-") || word.contains("\u{0903}–") || word.contains("\u{0903}—") {
            word = word
                .replace("\u{0903}-", ":-")
                .replace("\u{0903}–", ":–")
                .replace("\u{0903}—", ":—");
        }

        // 5. Strip any truly orphaned leading `ि` (U+093F) at word start
        //    (cannot attach to any base consonant).
        while word.starts_with('\u{093F}') {
            word.remove(0);
        }

        out.push_str(&word);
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
        && bytes[1..].iter().all(|b| b.is_ascii_lowercase() || *b == b'.' || *b == b'-')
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

    let mut issues = Vec::new();
    let mut penalty: f32 = 0.0;

    // 1. Unresolved Private Use Area characters
    let pua_count = trimmed
        .chars()
        .filter(|c| ('\u{E000}'..='\u{F8FF}').contains(c))
        .count();
    if pua_count > 0 {
        let p = (0.35 * pua_count as f32).min(0.7);
        penalty += p;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::UnresolvedPua,
            message: format!("Found {pua_count} unresolved PUA codepoint(s)"),
            penalty: p,
        });
    }

    // 2. Duplicate halants (`््`)
    if trimmed.contains("\u{094D}\u{094D}") {
        penalty += 0.25;
        issues.push(ConfidenceIssue {
            kind: ConfidenceIssueKind::DuplicateHalant,
            message: "Adjacent duplicate halant (\\u{094D}\\u{094D}) detected".to_string(),
            penalty: 0.25,
        });
    }

    // 3. Orphaned dependent vowel signs / matras at word start
    let mut orphaned_matra_count = 0usize;
    for word in trimmed.split_whitespace() {
        if let Some(first) = word.chars().next()
            && is_devanagari_dependent_sign(first)
        {
            orphaned_matra_count += 1;
        }
    }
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

    // 4. Mid-word Latin / Latin-1 Supplement / Devanagari script thrashing (e.g. `नेaपाल`, `सम्झौताÐपत्र`)
    let mut thrash_count = 0usize;
    let mut structural_defect_count = 0usize;
    for word in trimmed.split_whitespace() {
        let chars: Vec<char> = word.chars().collect();
        for w in chars.windows(2) {
            let a_dev = is_devanagari(w[0]);
            let b_dev = is_devanagari(w[1]);
            let a_lat = w[0].is_ascii_alphabetic()
                || (('\u{00A1}'..='\u{00FF}').contains(&w[0]) && !matches!(w[0], '°' | '±' | '×' | '·'));
            let b_lat = w[1].is_ascii_alphabetic()
                || (('\u{00A1}'..='\u{00FF}').contains(&w[1]) && !matches!(w[1], '°' | '±' | '×' | '·'));
            if (a_dev && b_lat) || (a_lat && b_dev) {
                thrash_count += 1;
            }
            // Illegal halant + dependent vowel matra (e.g. `छुझ्ै`) or stacked vowel matras (e.g. `कुृनै`)
            let is_matra = |c: char| ('\u{093E}'..='\u{094C}').contains(&c);
            if (w[0] == '\u{094D}' && is_matra(w[1])) || (is_matra(w[0]) && is_matra(w[1])) {
                structural_defect_count += 1;
            }
        }
    }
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
    let has_dev = contains_devanagari(trimmed);
    if has_dev {
        let non_ws: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let suspicious = non_ws
            .iter()
            .filter(|&&c| {
                matches!(
                    c,
                    '{' | '}' | '[' | ']' | '\\' | '|' | '~' | '`' | '^' | '´' | '«' | 'å' | '¿'
                )
            })
            .count();
        let ratio = suspicious as f32 / non_ws.len().max(1) as f32;
        if suspicious > 0 && ratio >= 0.04 {
            let p = (ratio * 2.5).min(0.55);
            penalty += p;
            issues.push(ConfidenceIssue {
                kind: ConfidenceIssueKind::HighUnmappedRatio,
                message: format!(
                    "Suspicious unmapped legacy symbol ratio ({:.1}%, {suspicious} char(s))",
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

pub fn contains_devanagari(s: &str) -> bool {
    s.chars().any(is_devanagari)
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
    }
}
